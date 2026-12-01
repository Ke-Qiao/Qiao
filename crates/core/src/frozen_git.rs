//! Snapshot construction uses Git objects and private refs. Contract verification also
//! creates a temporary detached checkout. Neither operation moves the source HEAD.
use crate::crypto::new_uuid_v4;
use anyhow::{Context, Result, bail, ensure};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Command, ExitStatus, Stdio},
    thread,
};

mod binding;
mod contract;
pub(crate) use binding::{Basis, Prepared};
pub(crate) use contract::{changed_paths, changed_tree_paths, check_worktree};
#[cfg(test)]
mod tests;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TreeEntry {
    pub path: String,
    pub mode: String,
    pub oid: String,
    pub size: usize,
}

const MAX_MANIFEST: usize = 32 * 1024 * 1024;
const MAX_ENTRIES: usize = 100_000;
const MAX_MERGE_FILE: usize = 8 * 1024 * 1024;

#[derive(Debug)]
struct SnapshotMergeConflict;

impl std::fmt::Display for SnapshotMergeConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("snapshot merge conflict")
    }
}

impl std::error::Error for SnapshotMergeConflict {}

pub(crate) fn valid_oid(s: &str) -> bool {
    matches!(s.len(), 40 | 64)
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn command(root: &Path, args: &[&str]) -> Command {
    // No caller-supplied index, alternate object store, replacement refs, helpers or global config.
    qiao_sys::git_env::isolated_object_git(root, args)
}

fn execute(cmd: &mut Command, input: &[u8], cap: usize) -> Result<(ExitStatus, Vec<u8>)> {
    let mut child = cmd
        .stdin(if input.is_empty() {
            Stdio::null()
        } else {
            Stdio::piped()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("start local snapshot Git")?;
    let mut stdout = child.stdout.take().context("missing Git output")?;
    let stdin = child.stdin.take();
    thread::scope(|scope| {
        let writer = stdin.map(|mut h| scope.spawn(move || h.write_all(input)));
        let mut bytes = Vec::new();
        let read = stdout
            .by_ref()
            .take((cap as u64).saturating_add(1))
            .read_to_end(&mut bytes);
        if read.is_err() || bytes.len() > cap {
            let _ = child.kill();
        }
        drop(stdout);
        let status = child.wait()?;
        if let Some(w) = writer {
            w.join()
                .map_err(|_| anyhow::anyhow!("Git input writer stopped"))??;
        }
        read?;
        ensure!(
            bytes.len() <= cap,
            "snapshot Git output exceeds safety limit"
        );
        Ok((status, bytes))
    })
}

pub(crate) fn run(root: &Path, args: &[&str], input: &[u8], cap: usize) -> Result<Vec<u8>> {
    let (status, bytes) = execute(&mut command(root, args), input, cap)?;
    ensure!(
        status.success(),
        "snapshot Git {} failed ({status})",
        args[0]
    );
    Ok(bytes)
}
fn oid_cmd(root: &Path, args: &[&str], input: &[u8]) -> Result<String> {
    let bytes = run(root, args, input, 80)?;
    let s = std::str::from_utf8(&bytes)?.trim_end_matches('\n');
    ensure!(valid_oid(s), "Git did not return a full object id");
    Ok(s.into())
}

pub(crate) fn common_dir(root: &Path) -> Result<PathBuf> {
    let raw = run(root, &["rev-parse", "--path-format=absolute", "--git-common-dir"], &[], 64 * 1024)?;
    let path = std::str::from_utf8(&raw)?.strip_suffix('\n').context("invalid Git common directory")?;
    Ok(Path::new(path).canonicalize()?)
}

pub(crate) fn tree_of(root: &Path, commit: &str) -> Result<String> {
    ensure!(valid_oid(commit), "invalid snapshot commit id");
    ensure!(
        run(root, &["cat-file", "-t", commit], &[], 16)? == b"commit\n",
        "snapshot baseline must be a commit"
    );
    oid_cmd(
        root,
        &["rev-parse", "--verify", &format!("{commit}^{{tree}}")],
        &[],
    )
}

pub(crate) fn entries(root: &Path, tree: &str) -> Result<Vec<TreeEntry>> {
    ensure!(valid_oid(tree), "invalid snapshot tree id");
    ensure!(
        run(root, &["cat-file", "-t", tree], &[], 16)? == b"tree\n",
        "snapshot must identify a tree object"
    );
    let raw = run(
        root,
        &["ls-tree", "-r", "-z", "--full-tree", tree],
        &[],
        MAX_MANIFEST,
    )?;
    let mut entries = Vec::new();
    let mut sizes = BTreeMap::new();
    for line in raw.split(|&b| b == 0).filter(|row| !row.is_empty()) {
        ensure!(
            entries.len() < MAX_ENTRIES,
            "snapshot has too many directory entries"
        );
        let split = line
            .iter()
            .position(|&b| b == b'\t')
            .context("invalid ls-tree record")?;
        let metadata = std::str::from_utf8(&line[..split])?;
        let mut fields = metadata.split(' ');
        let (mode, ty, oid) = (
            fields.next().unwrap_or_default(),
            fields.next().unwrap_or_default(),
            fields.next().unwrap_or_default(),
        );
        ensure!(
            fields.next().is_none() && valid_oid(oid) && oid.len() == tree.len(),
            "invalid ls-tree metadata"
        );
        ensure!(
            matches!(
                (mode, ty),
                ("100644" | "100755" | "120000", "blob") | ("160000", "commit")
            ),
            "unsupported Git mode"
        );
        // No lossy pathname aliases: if this wire format cannot name an entry, fail closed.
        let path = std::str::from_utf8(&line[split + 1..])
            .context("snapshot contains a non-UTF-8 Git path")?
            .to_owned();
        if ty == "blob" {
            sizes.insert(oid.to_owned(), 0usize);
        }
        entries.push(TreeEntry {
            path,
            mode: mode.into(),
            oid: oid.into(),
            size: 0,
        });
    }
    if !sizes.is_empty() {
        let mut query = String::new();
        for id in sizes.keys() {
            query.push_str(id);
            query.push('\n');
        }
        let reply = run(
            root,
            &["cat-file", "--batch-check"],
            query.as_bytes(),
            MAX_MANIFEST,
        )?;
        let mut rows = std::str::from_utf8(&reply)?.lines();
        for (id, size) in &mut sizes {
            let mut fields = rows
                .next()
                .context("incomplete batch object metadata")?
                .split(' ');
            ensure!(
                fields.next() == Some(id.as_str()) && fields.next() == Some("blob"),
                "tree entry does not name a blob"
            );
            *size = fields.next().context("missing blob size")?.parse()?;
            ensure!(fields.next().is_none(), "invalid blob metadata");
        }
        ensure!(rows.next().is_none(), "unexpected object metadata");
    }
    for e in &mut entries {
        if e.mode != "160000" {
            e.size = sizes[&e.oid];
        }
    }
    Ok(entries)
}

pub(crate) fn blob(root: &Path, entry: &TreeEntry, max_bytes: usize) -> Result<Vec<u8>> {
    ensure!(
        matches!(entry.mode.as_str(), "100644" | "100755") && valid_oid(&entry.oid),
        "not a regular Git blob"
    );
    ensure!(
        entry.size <= max_bytes,
        "snapshot blob exceeds policy limit"
    );
    let data = run(root, &["cat-file", "blob", &entry.oid], &[], entry.size)?;
    ensure!(data.len() == entry.size, "snapshot blob size mismatch");
    Ok(data)
}

/// Read each requested regular blob from one Git process. Keep at most one body in memory.
fn visit_blobs(
    root: &Path,
    sizes: &BTreeMap<&str, usize>,
    mut visit: impl FnMut(&str, &[u8]),
) -> Result<()> {
    if sizes.is_empty() {
        return Ok(());
    }
    let mut child = command(root, &["cat-file", "--batch"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("start snapshot blob batch")?;
    let result = (|| -> Result<()> {
        let mut input = child.stdin.take().context("missing batch input")?;
        let mut output = BufReader::new(child.stdout.take().context("missing batch output")?);
        let mut body = Vec::new();
        let mut header = String::new();
        for (&oid, &size) in sizes {
            writeln!(input, "{oid}")?;
            header.clear();
            (&mut output).take(128).read_line(&mut header)?;
            ensure!(
                header == format!("{oid} blob {size}\n"),
                "unexpected batch blob header"
            );
            body.resize(size, 0);
            output.read_exact(&mut body)?;
            let mut newline = [0];
            output.read_exact(&mut newline)?;
            ensure!(newline == [b'\n'], "incomplete batch blob");
            visit(oid, &body);
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = child.kill();
    }
    let status = child.wait()?;
    result?;
    ensure!(status.success(), "snapshot blob batch failed ({status})");
    Ok(())
}

pub(crate) fn ancestor(root: &Path, a: &str, b: &str) -> Result<bool> {
    ensure!(valid_oid(a) && valid_oid(b), "invalid candidate ancestry");
    let (s, _) = execute(
        &mut command(root, &["merge-base", "--is-ancestor", a, b]),
        &[],
        0,
    )?;
    match s.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => bail!("cannot verify snapshot commit ancestry"),
    }
}
fn commit(root: &Path, tree: &str, parents: &[&str]) -> Result<String> {
    let mut args = vec!["commit-tree", tree];
    for id in parents {
        args.extend(["-p", *id]);
    }
    oid_cmd(root, &args, b"Qiao frozen input\n")
}

// This path works on Git 2.34 as well as newer Git. read-tree's three-way mode operates on
// a fresh private index, never the source checkout. Divergent content in a common file is
// handled by Git's built-in merge-file below, not a repository-configured merge driver.
struct Scratch(PathBuf);
impl Scratch {
    fn create(root: &Path) -> Result<Self> {
        let temp = std::env::temp_dir().canonicalize()?;
        ensure!(
            !temp.starts_with(root.canonicalize()?),
            "snapshot merge scratch must be outside the source worktree"
        );
        let p = temp.join(format!("qiao-tree-{}", new_uuid_v4()?));
        qiao_sys::fs_private::create_private_dir_all(&p)?;
        Ok(Self(p))
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn merge_trees(root: &Path, ours: &str, theirs: &str) -> Result<String> {
    // Multiple merge bases need a recursive merge. Don't pick an arbitrary one.
    let bases = run(
        root,
        &["merge-base", "--all", ours, theirs],
        &[],
        MAX_MANIFEST,
    )?;
    let bases = std::str::from_utf8(&bases)?.trim_end();
    if bases.lines().count() > 1 {
        return Err(SnapshotMergeConflict.into());
    }
    ensure!(valid_oid(bases), "snapshot requires a merge base");
    let tmp = Scratch::create(root)?;
    let idx = tmp.0.join("index");
    let index_command = |args: &[&str], input: &[u8], cap| -> Result<(ExitStatus, Vec<u8>)> {
        execute(command(root, args).env("GIT_INDEX_FILE", &idx), input, cap)
    };
    let (status, _) = index_command(
        &[
            "read-tree",
            "-i",
            "--no-sparse-checkout",
            "-m",
            "--aggressive",
            bases,
            ours,
            theirs,
        ],
        &[],
        0,
    )?;
    ensure!(status.success(), "cannot merge frozen input trees");
    let (status, data) = index_command(&["write-tree"], &[], 80)?;
    if status.success() {
        let tree = std::str::from_utf8(&data)?.trim_end();
        ensure!(valid_oid(tree), "invalid merge tree");
        return Ok(tree.into());
    }
    // Resolve only proven three-sided regular-file content edits. Rename/delete, directory,
    // binary and conflicting edits stay unresolved and are reported; no best-effort tree.
    let map = |id: &str| -> Result<BTreeMap<String, TreeEntry>> {
        Ok(entries(root, &tree_of(root, id)?)?
            .into_iter()
            .map(|e| (e.path.clone(), e))
            .collect())
    };
    let (old, left, right) = (map(bases)?, map(ours)?, map(theirs)?);
    let mut updates = Vec::new();
    for (path, b) in &old {
        let (Some(l), Some(r)) = (left.get(path), right.get(path)) else {
            continue;
        };
        if l == b || r == b || l == r {
            continue;
        }
        if ![b, l, r]
            .iter()
            .all(|e| matches!(e.mode.as_str(), "100644" | "100755"))
        {
            continue;
        }
        let mode = if l.mode == r.mode || r.mode == b.mode {
            &l.mode
        } else if l.mode == b.mode {
            &r.mode
        } else {
            continue;
        };
        let oid = if l.oid == r.oid || r.oid == b.oid {
            l.oid.clone()
        } else if l.oid == b.oid {
            r.oid.clone()
        } else {
            for (name, e) in [("left", l), ("base", b), ("right", r)] {
                if e.size > MAX_MERGE_FILE {
                    return Err(SnapshotMergeConflict.into());
                }
                let bytes = blob(root, e, MAX_MERGE_FILE)?;
                if bytes.contains(&0) {
                    return Err(SnapshotMergeConflict.into());
                }
                fs::write(tmp.0.join(name), bytes)?;
            }
            let (s, bytes) = execute(
                command(root, &["merge-file", "--stdout", "--quiet"])
                    .arg(tmp.0.join("left"))
                    .arg(tmp.0.join("base"))
                    .arg(tmp.0.join("right")),
                &[],
                3 * MAX_MERGE_FILE,
            )?;
            if s.code().is_some_and(|n| (1..=127).contains(&n)) {
                return Err(SnapshotMergeConflict.into());
            }
            ensure!(s.success(), "cannot merge frozen file");
            oid_cmd(
                root,
                &["hash-object", "-w", "--no-filters", "--stdin"],
                &bytes,
            )?
        };
        // Drop unmerged stages, install the proven stage-zero result (NUL-delimited names).
        updates.extend_from_slice(
            format!(
                "0 {}\t{path}\0{mode} {oid}\t{path}\0",
                "0".repeat(bases.len())
            )
            .as_bytes(),
        );
    }
    if !updates.is_empty() {
        ensure!(
            index_command(&["update-index", "-z", "--index-info"], &updates, 0)?
                .0
                .success(),
            "cannot install merged blob"
        );
    }
    let (s, data) = index_command(&["write-tree"], &[], 80)?;
    if !s.success() {
        let (status, unmerged) =
            index_command(&["ls-files", "--unmerged", "-z"], &[], MAX_MANIFEST)?;
        ensure!(
            status.success() && !unmerged.is_empty(),
            "cannot write frozen input tree"
        );
        return Err(SnapshotMergeConflict.into());
    }
    let tree = std::str::from_utf8(&data)?.trim_end();
    ensure!(valid_oid(tree), "invalid merge tree");
    Ok(tree.into())
}

fn synthesis(root: &Path, origin: &str, inputs: &[String]) -> Result<(String, String)> {
    let base_tree = tree_of(root, origin)?;
    if inputs.is_empty() {
        return Ok((origin.into(), base_tree));
    }
    let mut head = origin.to_owned();
    let mut seen = BTreeSet::new();
    for id in inputs {
        if !seen.insert(id) {
            continue;
        }
        ensure!(
            valid_oid(id) && id.len() == origin.len(),
            "invalid upstream commit id"
        );
        tree_of(root, id)?;
        ensure!(
            ancestor(root, origin, id)?,
            "upstream candidate belongs to another baseline"
        );
        if ancestor(root, id, &head)? {
            continue;
        }
        if ancestor(root, &head, id)? {
            head = id.clone();
        } else {
            let tree = merge_trees(root, &head, id)?;
            head = commit(root, &tree, &[&head, id])?;
        }
    }
    let tree = tree_of(root, &head)?;
    Ok((head, tree))
}
