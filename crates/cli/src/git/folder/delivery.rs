//! Preflight the pinned candidate, then publish a recoverable apply or an atomic export.
use super::{ENTRY_LIMIT, FILE_LIMIT, TOTAL_LIMIT, bounded, child, directory, sibling, within};
use crate::git::destination;
use anyhow::{Context, Result, bail, ensure};
use nix::{
    dir::Dir,
    errno::Errno,
    fcntl::{AtFlags, OFlag, renameat},
    sys::stat::{Mode, SFlag, fstatat, mkdirat},
    unistd::{UnlinkatFlags, linkat, unlinkat},
};
use qiao_core::{
    crypto::sha256_hex,
    export::normalize_path,
    frozen_git::{TreeEntry, blob, entries, tree_of},
    pipeline::Project,
    review::{DeliveryMode, DeliveryOptions, DeliveryReceipt},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions, Permissions},
    io::{ErrorKind, Write},
    os::{
        fd::AsRawFd,
        unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    },
    path::{Path, PathBuf},
};

pub(crate) fn validate_options(options: &DeliveryOptions) -> Result<()> {
    ensure!(
        matches!(options.mode, DeliveryMode::Apply | DeliveryMode::Export),
        "choose apply or export for an ordinary folder"
    );
    ensure!(
        options.message.is_none() && options.target_branch.is_none(),
        "branch and message options require a Git project"
    );
    ensure!(
        options.target_dir.is_some() == (options.mode == DeliveryMode::Export),
        "provide an absolute target_dir only for export"
    );
    Ok(())
}

type Tree = BTreeMap<String, TreeEntry>;

fn tree(p: &Project, commit: &str) -> Result<Tree> {
    let repo = p.git_root()?;
    let entries = entries(repo, &tree_of(repo, commit)?)?;
    ensure!(
        entries.len() <= ENTRY_LIMIT,
        "candidate exceeds 20,000 files"
    );
    let mut total = 0;
    let mut files = Tree::new();
    for item in entries {
        ensure!(
            normalize_path(&item.path)? == item.path
                && matches!(item.mode.as_str(), "100644" | "100755"),
            "unsafe folder entry {}",
            item.path
        );
        total += item.size;
        ensure!(
            item.size <= FILE_LIMIT && total <= TOTAL_LIMIT,
            "candidate exceeds folder delivery size limits"
        );
        files.insert(item.path.clone(), item);
    }
    Ok(files)
}

/// All parent components come from the normalized Git path. A replaced parent,
/// symlink or special file fails closed. Missing parents are created only on write.
fn parent(root: &File, relative: &str, create: bool) -> Result<Option<File>> {
    let mut dir = root.try_clone()?;
    if let Some((parents, _)) = relative.rsplit_once('/') {
        for name in parents.split('/') {
            let flags = OFlag::O_RDONLY | OFlag::O_DIRECTORY;
            dir = match child(&dir, name, flags) {
                Ok(next) => next,
                Err(Errno::ENOENT) if !create => return Ok(None),
                Err(Errno::ENOENT) => {
                    match mkdirat(Some(dir.as_raw_fd()), name, Mode::S_IRWXU) {
                        Ok(()) | Err(Errno::EEXIST) => (),
                        Err(e) => return Err(e.into()),
                    }
                    child(&dir, name, flags)?
                }
                Err(e) => {
                    return Err(e).with_context(|| {
                        format!("unsafe or replaced parent of {relative}; choose export")
                    });
                }
            };
        }
    }
    Ok(Some(dir))
}

fn leaf(path: &str) -> &str {
    path.rsplit('/').next().expect("validated path")
}

struct Contents {
    bytes: Vec<u8>,
    mode: u32,
}

fn read_at(root: &File, path: &str) -> Result<Option<Contents>> {
    let Some(dir) = parent(root, path, false)? else {
        return Ok(None);
    };
    match child(&dir, leaf(path), OFlag::O_RDONLY) {
        Ok(file) => {
            let (bytes, mode) =
                bounded(file).with_context(|| format!("{path} was replaced; choose export"))?;
            Ok(Some(Contents { bytes, mode }))
        }
        Err(Errno::ENOENT) => Ok(None),
        Err(e) => Err(e).with_context(|| format!("cannot safely read {path}; choose export")),
    }
}

fn matches(repo: &Path, disk: Option<&Contents>, entry: Option<&TreeEntry>) -> Result<bool> {
    Ok(match (disk, entry) {
        (None, None) => true,
        (Some(d), Some(e)) => {
            d.bytes.len() == e.size
                && (d.mode & 0o100 != 0) == (e.mode == "100755")
                && d.bytes == blob(repo, e, FILE_LIMIT)?
        }
        _ => false,
    })
}

fn checked_target(p: &Project, db: &Path, target: &Path) -> Result<PathBuf> {
    ensure!(
        target.is_absolute() && target.file_name().is_some(),
        "export requires an absolute target directory"
    );
    let parent = destination(target.parent().context("missing target parent")?)?;
    let out = parent.join(target.file_name().unwrap());
    ensure!(
        !within(&out, &p.root)?
            && !p.root.starts_with(&out)
            && !within(&out, p.git_root()?)?
            && !destination(db)?.starts_with(&out)
            && !out
                .components()
                .any(|part| part.as_os_str().eq_ignore_ascii_case(".git")),
        "choose an export directory outside the project and run metadata"
    );
    Ok(out)
}

fn empty_or_missing(target: &Path) -> Result<bool> {
    match fs::symlink_metadata(target) {
        Ok(m) => Ok(m.is_dir() && fs::read_dir(target)?.next().transpose()?.is_none()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(true),
        Err(e) => Err(e.into()),
    }
}

struct Changes {
    old: Tree,
    new: Tree,
    paths: BTreeSet<String>,
    dirs: BTreeSet<String>,
    remove_dirs: BTreeSet<String>,
}
impl Changes {
    fn read(p: &Project, commit: &str) -> Result<Self> {
        let old = tree(p, &p.base)?;
        let new = tree(p, commit)?;
        let paths = old
            .keys()
            .chain(new.keys())
            .filter(|path| old.get(*path) != new.get(*path))
            .cloned()
            .collect();
        let dirs_of = |tree: &Tree| -> BTreeSet<String> {
            tree.keys()
                .flat_map(|path| {
                    path.match_indices('/')
                        .map(|(end, _)| path[..end].to_owned())
                })
                .collect()
        };
        let mut dirs = dirs_of(&old);
        let remove_dirs = dirs
            .iter()
            .filter(|dir| {
                new.contains_key(dir.as_str())
                    || dir
                        .match_indices('/')
                        .any(|(end, _)| new.contains_key(&dir[..end]))
            })
            .cloned()
            .collect();
        dirs.extend(dirs_of(&new));
        Ok(Self {
            old,
            new,
            paths,
            dirs,
            remove_dirs,
        })
    }

    // A tracked file can become a directory (or the reverse). Follow only
    // ordinary directories, interpreting a known file ancestor as an absent
    // descendant. Every changed ancestor is validated separately.
    fn locate(&self, root: &File, path: &str) -> Result<Option<(File, SFlag)>> {
        let mut dir = root.try_clone()?;
        let device = dir.metadata()?.dev();
        let mut start = 0;
        for part in path.split('/') {
            let end = start + part.len();
            let stat = match fstatat(Some(dir.as_raw_fd()), part, AtFlags::AT_SYMLINK_NOFOLLOW) {
                Ok(s) => s,
                Err(Errno::ENOENT) => return Ok(None),
                Err(e) => return Err(e.into()),
            };
            let kind = SFlag::from_bits_truncate(stat.st_mode) & SFlag::S_IFMT;
            ensure!(
                stat.st_dev as u64 == device,
                "{path} is on a nested mount; choose export"
            );
            if end == path.len() {
                return Ok(Some((dir, kind)));
            }
            if kind == SFlag::S_IFREG && self.paths.contains(&path[..end]) {
                return Ok(None);
            }
            ensure!(
                kind == SFlag::S_IFDIR,
                "unsafe or replaced parent of {path}; choose export"
            );
            dir = child(&dir, part, OFlag::O_DIRECTORY | OFlag::O_RDONLY)?;
            start = end + 1;
        }
        unreachable!("validated Git path is non-empty")
    }

    fn disk(&self, root: &File, path: &str) -> Result<Option<Contents>> {
        let Some((dir, kind)) = self.locate(root, path)? else {
            return Ok(None);
        };
        if kind == SFlag::S_IFDIR && self.dirs.contains(path) {
            return Ok(None);
        }
        ensure!(
            kind == SFlag::S_IFREG,
            "{path} is a symlink, directory, or special file; choose export"
        );
        let (bytes, mode) = bounded(child(&dir, leaf(path), OFlag::O_RDONLY)?)?;
        Ok(Some(Contents { bytes, mode }))
    }

    fn check_directories(&self, root: &File) -> Result<()> {
        for path in &self.remove_dirs {
            let Some((dir, SFlag::S_IFDIR)) = self.locate(root, path)? else {
                continue;
            };
            let mut list = Dir::from(child(
                &dir,
                leaf(path),
                OFlag::O_RDONLY | OFlag::O_DIRECTORY,
            )?)?;
            for item in list.iter() {
                let item = item?;
                let name = item.file_name().to_str()?;
                if matches!(name, "." | "..") {
                    continue;
                }
                let key = format!("{path}/{name}");
                ensure!(
                    self.old.contains_key(&key) || self.remove_dirs.contains(&key),
                    "{key} was added externally; keep it and choose export"
                );
            }
        }
        Ok(())
    }

    fn original(&self, p: &Project, root: &File, path: &str) -> Result<Option<Contents>> {
        let disk = self.disk(root, path)?;
        ensure!(
            matches(p.git_root()?, disk.as_ref(), self.old.get(path))?,
            "{path} changed in the original folder since this run started; keep your edit and choose export, or restore the original file and retry"
        );
        Ok(disk)
    }
}

pub(crate) fn prepare(
    p: &Project,
    db: &Path,
    commit: &str,
    options: &DeliveryOptions,
) -> Result<DeliveryReceipt> {
    validate_options(options)?;
    let (target_dir, rollback_dir) = if let Some(target) = &options.target_dir {
        let target = checked_target(p, db, target)?;
        ensure!(
            empty_or_missing(&target)?,
            "export requires a new or empty directory"
        );
        tree(p, commit)?;
        (target, None)
    } else {
        let rollback = sibling(db, ".rollback")?;
        ensure!(
            fs::symlink_metadata(&rollback).is_err_and(|e| e.kind() == ErrorKind::NotFound),
            "rollback directory already exists; choose export"
        );
        let staging = apply_stage(p, &rollback)?;
        let probe_parent = if staging.starts_with(&rollback) {
            rollback.parent()
        } else {
            staging.parent()
        }
        .context("missing staging parent")?;
        let probe = private_stage(probe_parent)
            .context("cannot stage changes on the project volume; choose export")?;
        File::create(probe.path().join("file"))?;
        fs::hard_link(probe.path().join("file"), probe.path().join("link"))
            .context("this volume does not support safe file replacement; choose export")?;
        let changes = Changes::read(p, commit)?;
        let root = directory(&p.root)?;
        changes.check_directories(&root)?;
        for path in &changes.paths {
            changes.original(p, &root, path)?;
        }
        (p.root.clone(), Some(rollback))
    };
    Ok(DeliveryReceipt {
        mode: options.mode,
        target_branch: String::new(),
        delivered_commit: commit.into(),
        target_dir: Some(target_dir),
        rollback_dir,
    })
}

#[derive(Serialize, Deserialize)]
struct Manifest {
    root: PathBuf,
    base: String,
    commit: String,
    /// Relative paths to remove when restoring, and original Unix permissions for backups.
    added: Vec<String>,
    original_modes: BTreeMap<String, u32>,
}

fn private_stage(parent: &Path) -> Result<tempfile::TempDir> {
    Ok(tempfile::Builder::new()
        .prefix(".qiao-delivery-")
        .permissions(Permissions::from_mode(0o700))
        .tempdir_in(parent)?)
}

fn backup(
    p: &Project,
    root: &File,
    changes: &Changes,
    commit: &str,
    rollback: &Path,
) -> Result<()> {
    let stage = private_stage(rollback.parent().context("missing rollback parent")?)?;
    let originals = stage.path().join("originals");
    fs::create_dir(&originals)?;
    let mut manifest = Manifest {
        root: p.root.clone(),
        base: p.base.clone(),
        commit: commit.into(),
        added: Vec::new(),
        original_modes: BTreeMap::new(),
    };
    for path in &changes.paths {
        match changes.original(p, root, path)? {
            Some(disk) => {
                let dest = originals.join(path);
                fs::create_dir_all(dest.parent().unwrap())?;
                let mut f = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(dest)?;
                f.write_all(&disk.bytes)?;
                f.sync_all()?;
                manifest.original_modes.insert(path.clone(), disk.mode);
            }
            None => manifest.added.push(path.clone()),
        }
    }
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(stage.path().join("manifest.json"))?;
    serde_json::to_writer_pretty(&mut f, &manifest)?;
    f.sync_all()?;
    ensure!(
        fs::symlink_metadata(rollback).is_err_and(|e| e.kind() == ErrorKind::NotFound),
        "rollback location already exists"
    );
    fs::rename(stage.path(), rollback)?;
    Ok(())
}

fn write_at(stage: &File, root: &File, path: &str, bytes: &[u8], mode: u32) -> Result<()> {
    let dir = parent(root, path, true)?.context("missing destination directory")?;
    let fd = Some(dir.as_raw_fd());
    let temp = format!(".qiao-write-{}", qiao_core::crypto::new_uuid_v4()?);
    let staged_fd = Some(stage.as_raw_fd());
    let mut file = child(
        stage,
        &temp,
        OFlag::O_CREAT | OFlag::O_EXCL | OFlag::O_WRONLY,
    )?;
    let result = (|| -> Result<()> {
        file.write_all(bytes)?;
        file.set_permissions(Permissions::from_mode(mode))?;
        file.sync_all()?;
        linkat(staged_fd, temp.as_str(), fd, leaf(path), AtFlags::empty())?;
        Ok(())
    })();
    let _ = unlinkat(staged_fd, temp.as_str(), UnlinkatFlags::NoRemoveDir);
    result
}

fn permissions(entry: &TreeEntry, old: Option<&Contents>) -> u32 {
    let mode = old.map_or(0o600, |d| d.mode);
    if (mode & 0o100 != 0) == (entry.mode == "100755") {
        mode
    } else if entry.mode == "100755" {
        mode | ((mode & 0o444) >> 2) | 0o100
    } else {
        mode & !0o111
    }
}

fn capture_name(path: &str) -> String {
    format!("original-{}", sha256_hex(path.as_bytes()))
}

fn apply_stage(p: &Project, rollback: &Path) -> Result<PathBuf> {
    let source_dev = fs::metadata(&p.root)?.dev();
    let private_parent = rollback.parent().context("missing rollback parent")?;
    if fs::metadata(private_parent)?.dev() == source_dev {
        return Ok(rollback.join("staging"));
    }
    let parent = p.root.parent().context("expected a folder parent")?;
    ensure!(
        fs::metadata(parent)?.dev() == source_dev,
        "cannot stage safely on this volume; choose export"
    );
    let identity = sha256_hex(p.git_root()?.as_os_str().as_encoded_bytes());
    Ok(parent.join(format!(".qiao-apply-{identity}")))
}

fn apply(p: &Project, commit: &str, rollback: &Path, recovering: bool) -> Result<()> {
    let changes = Changes::read(p, commit)?;
    let root = directory(&p.root)?;
    let repo = p.git_root()?;
    changes.check_directories(&root)?;
    let resuming = recovering && rollback.try_exists()?;
    if resuming {
        let meta = fs::symlink_metadata(rollback)?;
        ensure!(
            meta.is_dir() && meta.mode() & 0o077 == 0,
            "rollback directory is no longer private"
        );
        let manifest: Manifest =
            serde_json::from_slice(&qiao_sys::fs_private::read_regular_bounded(
                &rollback.join("manifest.json"),
                FILE_LIMIT,
            )?)?;
        ensure!(
            manifest.root == p.root && manifest.base == p.base && manifest.commit == commit,
            "rollback manifest belongs to another delivery"
        );
    } else {
        backup(p, &root, &changes, commit, rollback)?;
    }
    let stage_path = apply_stage(p, rollback)?;
    if !resuming {
        ensure!(!stage_path.try_exists()?, "delivery staging already exists");
    }
    qiao_sys::fs_private::create_private_dir_all(&stage_path)?;
    let stage = directory(&stage_path)?;
    // Read every affected path before the first mutation. On recovery a file
    // already moved aside can be missing until its new link has been published.
    for path in &changes.paths {
        let disk = changes.disk(&root, path)?;
        let saved = read_at(&stage, &capture_name(path))?;
        if let Some(saved) = saved {
            ensure!(
                matches(repo, Some(&saved), changes.old.get(path))?
                    && (disk.is_none() || matches(repo, disk.as_ref(), changes.new.get(path))?),
                "{path} changed during delivery; inspect {}",
                stage_path.display()
            );
        } else {
            ensure!(
                matches(repo, disk.as_ref(), changes.old.get(path))?
                    || (resuming && matches(repo, disk.as_ref(), changes.new.get(path))?),
                "{path} changed during delivery; restore it from the backup before retrying"
            );
        }
    }
    for path in &changes.paths {
        let new = changes.new.get(path);
        let disk = changes.disk(&root, path)?;
        if resuming && matches(repo, disk.as_ref(), new)? {
            continue;
        }
        let name = capture_name(path);
        let saved = read_at(&stage, &name)?;
        if changes.old.contains_key(path) && saved.is_none() {
            ensure!(
                matches(repo, disk.as_ref(), changes.old.get(path))?,
                "{path} changed during delivery"
            );
            let dir =
                parent(&root, path, false)?.context("file parent disappeared during delivery")?;
            let fd = Some(dir.as_raw_fd());
            let staged = Some(stage.as_raw_fd());
            // Move the actual directory entry aside before installing anything.
            // An editor could replace it between the preceding read and rename.
            renameat(fd, leaf(path), staged, name.as_str())?;
            let captured = read_at(&stage, &name)
                .and_then(|saved| matches(repo, saved.as_ref(), changes.old.get(path)));
            if !matches!(captured, Ok(true)) {
                // Restore a late edit only if its name is still free. Never
                // overwrite a second editor's newly-created entry.
                let _ = linkat(staged, name.as_str(), fd, leaf(path), AtFlags::empty());
                bail!(
                    "{path} changed during delivery; the displaced file is safe at {}",
                    stage_path.join(&name).display()
                );
            }
        }
    }
    for path in changes.remove_dirs.iter().rev() {
        if let Some((dir, SFlag::S_IFDIR)) = changes.locate(&root, path)? {
            unlinkat(Some(dir.as_raw_fd()), leaf(path), UnlinkatFlags::RemoveDir)
                .with_context(|| format!("{path} must be empty before it can become a file"))?;
        }
    }
    for path in &changes.paths {
        if let Some(e) = changes.new.get(path) {
            if resuming && matches(repo, changes.disk(&root, path)?.as_ref(), Some(e))? {
                continue;
            }
            let saved = read_at(&stage, &capture_name(path))?;
            write_at(
                &stage,
                &root,
                path,
                &blob(repo, e, FILE_LIMIT)?,
                permissions(e, saved.as_ref()),
            )?;
        }
    }
    for path in &changes.paths {
        ensure!(
            matches(
                repo,
                changes.disk(&root, path)?.as_ref(),
                changes.new.get(path)
            )?,
            "{path} changed during delivery"
        );
        if let Some(saved) = read_at(&stage, &capture_name(path))? {
            ensure!(
                matches(repo, Some(&saved), changes.old.get(path))?,
                "an editor updated the displaced {path}; its contents are safe in {}",
                stage_path.display()
            );
        }
    }
    // All original bytes are now in the completed backup. Delete only the
    // private, run-owned staging area after the whole delivered tree is checked.
    for path in &changes.paths {
        match unlinkat(
            Some(stage.as_raw_fd()),
            capture_name(path).as_str(),
            UnlinkatFlags::NoRemoveDir,
        ) {
            Ok(()) | Err(Errno::ENOENT) => (),
            Err(e) => return Err(e.into()),
        }
    }
    match fs::remove_dir(&stage_path) {
        Ok(()) => (),
        Err(e) if e.kind() == ErrorKind::DirectoryNotEmpty => (),
        Err(e) => return Err(e.into()),
    }
    Ok(())
}

fn export(p: &Project, commit: &str, target: &Path, recovering: bool) -> Result<()> {
    let files = tree(p, commit)?;
    let repo = p.git_root()?;
    let parent = target.parent().context("missing target parent")?;
    if !empty_or_missing(target)? {
        // Publication is an atomic directory rename. Verify an already-published
        // export in full, including absence of later additions and symlinks.
        ensure!(recovering, "export directory is no longer empty");
        let root = directory(target)?;
        ensure!(
            export_paths(&root, "", &mut 0)? == files.keys().cloned().collect(),
            "export directory contents changed"
        );
        for (path, e) in &files {
            ensure!(
                matches(repo, read_at(&root, path)?.as_ref(), Some(e))?,
                "exported file {path} changed"
            );
        }
        return Ok(());
    }
    // The pinned parent is canonical. Walk it one component at a time: a new
    // symlink must never redirect directory creation into the original folder.
    let mut parent_dir = directory(Path::new("/"))?;
    for component in parent.strip_prefix("/")?.components() {
        let name = component
            .as_os_str()
            .to_str()
            .context("expected a UTF-8 export path")?;
        let flags = OFlag::O_DIRECTORY | OFlag::O_RDONLY;
        parent_dir = match child(&parent_dir, name, flags) {
            Ok(dir) => dir,
            Err(Errno::ENOENT) => {
                match mkdirat(Some(parent_dir.as_raw_fd()), name, Mode::S_IRWXU) {
                    Ok(()) | Err(Errno::EEXIST) => (),
                    Err(e) => return Err(e.into()),
                }
                child(&parent_dir, name, flags)?
            }
            Err(e) => return Err(e).context("export parent was replaced"),
        };
    }
    ensure!(
        parent.canonicalize()? == parent,
        "export parent was replaced"
    );
    let stage = private_stage(parent)?;
    let root = directory(stage.path())?;
    let fd = Some(parent_dir.as_raw_fd());
    let stage_name = stage
        .path()
        .file_name()
        .context("invalid staging directory")?;
    let meta = fstatat(fd, stage_name, AtFlags::AT_SYMLINK_NOFOLLOW)?;
    ensure!(
        root.metadata()?.ino() == meta.st_ino as u64
            && root.metadata()?.dev() == meta.st_dev as u64,
        "export staging directory was replaced"
    );
    for (path, e) in files {
        let dir = self::parent(&root, &path, true)?.context("missing export file parent")?;
        let mut file = child(
            &dir,
            leaf(&path),
            OFlag::O_WRONLY | OFlag::O_CREAT | OFlag::O_EXCL,
        )?;
        file.write_all(&blob(repo, &e, FILE_LIMIT)?)?;
        file.set_permissions(Permissions::from_mode(permissions(&e, None)))?;
        file.sync_all()?;
    }
    renameat(
        fd,
        stage_name,
        fd,
        target.file_name().context("missing export name")?,
    )
    .context("export target must still be new or empty")?;
    Ok(())
}

fn export_paths(dir: &File, prefix: &str, count: &mut usize) -> Result<BTreeSet<String>> {
    ensure!(
        prefix.split('/').count() <= 128,
        "unexpected export nesting"
    );
    let mut paths = BTreeSet::new();
    let mut list = Dir::from(dir.try_clone()?)?;
    for item in list.iter() {
        let item = item?;
        let name = item.file_name().to_str()?;
        if matches!(name, "." | "..") {
            continue;
        }
        *count += 1;
        ensure!(*count <= ENTRY_LIMIT * 2, "unexpected export contents");
        let path = if prefix.is_empty() {
            name.to_owned()
        } else {
            format!("{prefix}/{name}")
        };
        normalize_path(&path)?;
        let meta = fstatat(Some(dir.as_raw_fd()), name, AtFlags::AT_SYMLINK_NOFOLLOW)?;
        match SFlag::from_bits_truncate(meta.st_mode) & SFlag::S_IFMT {
            SFlag::S_IFREG => {
                paths.insert(path);
            }
            SFlag::S_IFDIR => {
                let children = export_paths(
                    &child(dir, name, OFlag::O_DIRECTORY | OFlag::O_RDONLY)?,
                    &path,
                    count,
                )?;
                ensure!(!children.is_empty(), "unexpected empty export directory");
                paths.extend(children);
            }
            _ => bail!("unexpected special file in export"),
        }
    }
    Ok(paths)
}

pub(crate) fn deliver(
    p: &Project,
    db: &Path,
    commit: &str,
    r: &DeliveryReceipt,
    recovering: bool,
) -> Result<()> {
    ensure!(
        p.root.canonicalize()? == p.root && r.delivered_commit == commit,
        "folder or reviewed commit changed"
    );
    let target = r
        .target_dir
        .as_deref()
        .context("missing folder delivery target")?;
    match r.mode {
        DeliveryMode::Apply => {
            let rollback = sibling(db, ".rollback")?;
            ensure!(
                target == p.root && r.rollback_dir.as_ref() == Some(&rollback),
                "folder receipt differs from pinned destination"
            );
            apply(p, commit, &rollback, recovering).with_context(|| {
                format!(
                    "folder delivery paused; backup location {}",
                    rollback.display()
                )
            })
        }
        DeliveryMode::Export => {
            ensure!(
                checked_target(p, db, target)? == target,
                "export destination changed"
            );
            export(p, commit, target, recovering)
        }
        _ => bail!("invalid folder delivery mode"),
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
