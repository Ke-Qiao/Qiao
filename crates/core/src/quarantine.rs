//! Audit a worker delta in a disposable object database. The source repository is only
//! read. The returned overlay contains exact Git modes and object IDs, never rewritten data.
mod bundle;
mod pack;
pub use bundle::{
    MaterializedCandidate, SanitizedSnapshot, export_sanitized_snapshot,
    verify_and_materialize_bundle,
};
use crate::{
    export::{ExportPolicy, normalize_path},
    frozen_git,
};
use anyhow::{Context, Result, ensure};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    os::unix::fs::PermissionsExt,
    path::Path,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OverlayEntry {
    pub mode: String,
    pub oid: String,
}
pub type Tree = BTreeMap<String, OverlayEntry>;

/// Freeze this choice from the worker filesystem's measured filemode capability.
#[derive(Clone, Copy)]
pub enum FileModes<'a> {
    Native,
    Inherit {
        explicit_mode_changes: &'a BTreeMap<String, String>,
    },
}

pub(super) fn regular(entry: &OverlayEntry) -> bool {
    matches!(entry.mode.as_str(), "100644" | "100755")
}

fn portable_tree(tree: &Tree) -> Result<()> {
    ensure!(tree.len() <= 100_000, "too many overlay paths");
    let mut spellings = BTreeMap::new();
    for (path, entry) in tree {
        ensure!(
            path.len() <= 4096
                && normalize_path(path)? == *path
                && frozen_git::valid_oid(&entry.oid)
                && matches!(
                    entry.mode.as_str(),
                    "100644" | "100755" | "120000" | "160000"
                ),
            "invalid overlay entry"
        );
        // Key components by parent so directory aliases (Src/a vs src/b) are caught
        // without copying every full prefix of a deeply nested path.
        let mut parent = 0usize;
        let mut components = path.split('/').peekable();
        while let Some(name) = components.next() {
            let leaf = components.peek().is_none();
            let id = spellings.len() + 1;
            let (spelling, is_file, child) = spellings
                .entry((parent, name.to_uppercase().to_lowercase()))
                .or_insert((name, leaf, id));
            ensure!(
                *spelling == name && *is_file == leaf,
                "case or file/directory collision in candidate tree"
            );
            parent = *child;
        }
    }
    Ok(())
}

pub fn verify_three_tree_overlay(
    policy: &ExportPolicy,
    real: &Tree,
    exported: &Tree,
    candidate: &Tree,
    writable: &BTreeSet<String>,
) -> Result<Tree> {
    audit_overlay(
        policy,
        real,
        exported,
        candidate,
        writable,
        FileModes::Native,
    )
}

pub(super) fn audit_overlay(
    policy: &ExportPolicy,
    real: &Tree,
    exported: &Tree,
    candidate: &Tree,
    writable: &BTreeSet<String>,
    modes: FileModes<'_>,
) -> Result<Tree> {
    portable_tree(real)?;
    portable_tree(exported)?;
    portable_tree(candidate)?;
    ensure!(
        exported
            .iter()
            .all(|(p, e)| real.contains_key(p) && !policy.denied(p) && e.mode != "160000"),
        "invalid exported path in frozen baseline"
    );
    for path in writable {
        ensure!(
            exported.get(path).is_some_and(regular)
                && real.get(path) == exported.get(path)
                && !policy.denied(path),
            "invalid frozen writable manifest"
        );
    }
    if let FileModes::Inherit {
        explicit_mode_changes,
    } = modes
    {
        for (path, mode) in explicit_mode_changes {
            ensure!(
                matches!(mode.as_str(), "100644" | "100755")
                    && candidate.get(path).is_some_and(regular)
                    && (!real.contains_key(path) || writable.contains(path))
                    && !policy.denied(path),
                "invalid explicit mode change"
            );
        }
    }
    let mut result = real.clone();
    for (path, old) in exported {
        if Some(old) == candidate.get(path) {
            continue;
        }
        ensure!(
            writable.contains(path),
            "changed or deleted protected exported path"
        );
        result.remove(path);
    }
    for (path, new) in candidate {
        let explicit = match modes {
            FileModes::Native => None,
            FileModes::Inherit {
                explicit_mode_changes,
            } => explicit_mode_changes.get(path),
        };
        if exported.get(path) == Some(new) && explicit.is_none() {
            continue;
        }
        ensure!(
            !policy.denied(path) && regular(new),
            "denied path or unsupported candidate mode"
        );
        ensure!(
            exported.contains_key(path) || !real.contains_key(path),
            "new path overwrites hidden baseline entry"
        );
        let mut entry = new.clone();
        if let FileModes::Inherit { .. } = modes
            && let Some(mode) =
                explicit.or_else(|| real.get(path).filter(|e| regular(e)).map(|e| &e.mode))
        {
            entry.mode.clone_from(mode);
        }
        result.insert(path.clone(), entry);
    }
    portable_tree(&result)?;
    for (path, entry) in real.iter().filter(|(path, _)| !writable.contains(*path)) {
        ensure!(
            result.get(path) == Some(entry),
            "protected path differs after overlay"
        );
    }
    Ok(result)
}

pub(super) fn manifest(root: &Path, commit: &str) -> Result<Tree> {
    let tree = frozen_git::tree_of(root, commit)?;
    Ok(frozen_git::entries(root, &tree)?
        .into_iter()
        .map(|e| {
            (
                e.path,
                OverlayEntry {
                    mode: e.mode,
                    oid: e.oid,
                },
            )
        })
        .collect())
}

/// The three commits and writable set come from the controller's frozen snapshot record.
/// Only S_base is copied to quarantine. In particular an uploaded tree cannot name a hidden
/// object from B_real by guessing its OID and relying on a host object-store alternate.
pub fn verify_quarantined_bundle(
    repo: &Path,
    real_commit: &str,
    exported_commit: &str,
    writable: &BTreeSet<String>,
    policy: &ExportPolicy,
    modes: FileModes<'_>,
    bundle: &[u8],
) -> Result<Tree> {
    ensure!(
        frozen_git::valid_oid(exported_commit)
            && frozen_git::valid_oid(real_commit)
            && real_commit.len() == exported_commit.len(),
        "invalid frozen commit"
    );
    let candidate = pack::validate_bundle(bundle, exported_commit)?;
    let repo = repo.canonicalize()?;
    let real = manifest(&repo, real_commit)?;
    let exported = manifest(&repo, exported_commit)?;
    // Only seed an orphan commit, without exposing any unsanitized history.
    let parents = frozen_git::run(
        &repo,
        &["rev-list", "--parents", "-1", exported_commit],
        &[],
        256,
    )?;
    ensure!(
        std::str::from_utf8(&parents)?.trim_end() == exported_commit,
        "export is not an orphan commit"
    );

    let tmp = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir()?;
    let root = tmp.path();
    let format = if exported_commit.len() == 40 {
        "--object-format=sha1"
    } else {
        "--object-format=sha256"
    };
    frozen_git::run(root, &["init", "--bare", "--template=", format], &[], 4096)?;
    let seed = frozen_git::run(
        &repo,
        &["pack-objects", "--stdout", "--revs"],
        format!("{exported_commit}\n").as_bytes(),
        256 * 1024 * 1024,
    )?;
    frozen_git::run(root, &["index-pack", "--stdin", "--strict"], &seed, 256)?;
    drop(seed);
    frozen_git::run(
        root,
        &["update-ref", "refs/qiao/export", exported_commit],
        &[],
        64,
    )?;
    let path = root.join("delta.bundle");
    fs::write(&path, bundle)?;
    let path = path.to_str().context("non-UTF8 quarantine directory")?;
    frozen_git::run(root, &["bundle", "unbundle", path], &[], 2048)?;
    frozen_git::run(
        root,
        &[
            "fsck",
            "--strict",
            "--no-dangling",
            "--no-reflogs",
            &candidate,
        ],
        &[],
        8192,
    )?;
    let roots = frozen_git::run(root, &["rev-list", "--max-parents=0", &candidate], &[], 256)?;
    ensure!(
        std::str::from_utf8(&roots)?.trim_end() == exported_commit && candidate != exported_commit,
        "candidate ancestry mismatch"
    );
    let delta = manifest(root, &candidate)?;
    let result = audit_overlay(policy, &real, &exported, &delta, writable, modes)?;
    check_eol_flips(root, exported_commit, &exported, &delta, policy)?;
    Ok(result)
}

pub(super) fn check_eol_flips(
    root: &Path,
    exported_commit: &str,
    exported: &Tree,
    delta: &Tree,
    policy: &ExportPolicy,
) -> Result<()> {
    for (name, new) in delta.iter().filter(|(p, e)| exported.get(*p) != Some(*e)) {
        ensure!(regular(new), "unsupported delta entry");
        // Read the unmodified blob through the same bounded Git object path as frozen exports.
        let bytes = frozen_git::run(
            root,
            &["cat-file", "blob", &new.oid],
            &[],
            policy.max_blob_bytes,
        )?;
        if let Some(old) = exported.get(name)
            && bytes.windows(2).any(|w| w == b"\r\n")
            && regular(old)
        {
            let previous = frozen_git::run(
                root,
                &["cat-file", "blob", &old.oid],
                &[],
                policy.max_blob_bytes,
            )?;
            if !previous.contains(&b'\r') && previous.contains(&b'\n') {
                let mut crlf = Vec::new();
                for &b in &previous {
                    if b == b'\n' {
                        crlf.push(b'\r');
                    }
                    crlf.push(b);
                }
                if bytes == crlf {
                    let attribute = frozen_git::run(
                        root,
                        &[
                            "check-attr",
                            &format!("--source={exported_commit}"),
                            "eol",
                            "--",
                            name,
                        ],
                        &[],
                        8192,
                    )?;
                    ensure!(attribute.ends_with(b": eol: crlf\n"), "unexpected_eol_flip");
                }
            }
        }
    }
    Ok(())
}
