//! Folder projects use Git only in a private run directory. All access inside
//! the user's folder is relative to open directory descriptors.
use super::{branch, destination, git, project, project_root, run_git};
mod delivery;
use anyhow::{Context, Result, ensure};
pub(crate) use delivery::{deliver, prepare, validate_options};
use nix::{
    dir::Dir,
    fcntl::{AtFlags, OFlag, openat},
    sys::stat::{Mode, SFlag, fstatat},
};
use qiao_core::{
    export::normalize_path,
    pipeline::{Project, WorkspaceKind},
};
use std::{
    fs::{self, File, OpenOptions, Permissions},
    io::{ErrorKind, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    },
    path::{Path, PathBuf},
};

const ENTRY_LIMIT: usize = 20_000;
const FILE_LIMIT: usize = 64 * 1024 * 1024;
const TOTAL_LIMIT: usize = 512 * 1024 * 1024;

fn directory(path: &Path) -> Result<File> {
    Ok(OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_DIRECTORY | nix::libc::O_NOFOLLOW)
        .open(path)
        .with_context(|| format!("open directory {}", path.display()))?)
}

fn child(dir: &File, name: &str, flags: OFlag) -> nix::Result<File> {
    let fd = openat(
        Some(dir.as_raw_fd()),
        name,
        flags | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC | OFlag::O_NONBLOCK,
        Mode::S_IRUSR | Mode::S_IWUSR,
    )?;
    // openat returns a new descriptor and File takes sole ownership.
    Ok(unsafe { File::from_raw_fd(fd) })
}

fn bounded(file: File) -> Result<(Vec<u8>, u32)> {
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.len() <= FILE_LIMIT as u64,
        "expected a regular file of at most 64 MiB"
    );
    let mut bytes = Vec::new();
    file.take(FILE_LIMIT as u64 + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= FILE_LIMIT, "file exceeds 64 MiB");
    Ok((bytes, meta.mode() & 0o777))
}

fn snapshot_files(
    dir: &File,
    out: &Path,
    count: &mut usize,
    bytes: &mut usize,
    depth: usize,
) -> Result<()> {
    ensure!(depth <= 128, "folder nesting exceeds 128 levels");
    let mut children = Dir::from(dir.try_clone()?)?;
    for entry in children.iter() {
        let entry = entry?;
        let name = entry
            .file_name()
            .to_str()
            .context("folder contains a non-UTF-8 filename")?;
        if matches!(name, "." | "..") || name.eq_ignore_ascii_case(".git") {
            continue;
        }
        *count += 1;
        ensure!(
            *count <= ENTRY_LIMIT,
            "folder exceeds the 20,000 entry limit; select a smaller folder"
        );
        let info = fstatat(Some(dir.as_raw_fd()), name, AtFlags::AT_SYMLINK_NOFOLLOW)?;
        match SFlag::from_bits_truncate(info.st_mode) & SFlag::S_IFMT {
            SFlag::S_IFDIR => {
                normalize_path(name)?;
                let sub = child(dir, name, OFlag::O_DIRECTORY | OFlag::O_RDONLY)?;
                let dest = out.join(name);
                fs::create_dir(&dest)?;
                snapshot_files(&sub, &dest, count, bytes, depth + 1)?;
            }
            SFlag::S_IFREG => {
                normalize_path(name)?;
                let (body, mode) = bounded(child(dir, name, OFlag::O_RDONLY)?)?;
                *bytes += body.len();
                ensure!(
                    *bytes <= TOTAL_LIMIT,
                    "folder exceeds 512 MiB; select a smaller folder"
                );
                let mut file = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(out.join(name))?;
                file.write_all(&body)?;
                file.set_permissions(Permissions::from_mode(if mode & 0o100 != 0 {
                    0o700
                } else {
                    0o600
                }))?;
            }
            _ => (), // Snapshot regular files only. Never follow symlinks or open devices.
        }
    }
    Ok(())
}

fn detect(path: &Path) -> Result<(PathBuf, Option<Project>)> {
    ensure!(path.is_dir(), "select an existing project folder");
    if let Ok(p) = project(path) {
        return Ok((p.root.clone(), Some(p)));
    }
    ensure!(
        fs::symlink_metadata(path)?.is_dir(),
        "select a real folder, not a symlink"
    );
    let root = path.canonicalize()?;
    ensure!(
        root.parent().is_some(),
        "select a project folder, not the filesystem root"
    );
    if let Ok(repo) = project_root(&root) {
        let head = branch(&repo)?.context("invalid Git checkout HEAD")?;
        ensure!(
            run_git(&repo, &["show-ref", "--verify", "--quiet", &head])?
                .status
                .code()
                == Some(1)
                && git(&repo, &["for-each-ref", "--format=%(refname)"])?.is_empty(),
            "cannot read existing Git history; repair the repository before starting"
        );
    } else {
        for dir in root.ancestors() {
            ensure!(
                !dir.join(".git").try_exists()?,
                "cannot open existing Git repository at {}",
                dir.display()
            );
        }
        ensure!(
            !run_git(&root, &["rev-parse", "--git-dir"])?
                .status
                .success(),
            "select a working folder outside Git metadata"
        );
    }
    Ok((root, None))
}

/// Include filesystem identity for case-insensitive mounts and differently
/// normalized spellings of the same directory.
pub(crate) fn within(path: &Path, root: &Path) -> Result<bool> {
    if path.starts_with(root) {
        return Ok(true);
    }
    let root = fs::metadata(root)?;
    for ancestor in path.ancestors() {
        match fs::metadata(ancestor) {
            Ok(meta) if meta.dev() == root.dev() && meta.ino() == root.ino() => return Ok(true),
            Ok(_) => (),
            Err(e) if e.kind() == ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
        }
    }
    Ok(false)
}

pub(crate) fn workspace_root(path: &Path) -> Result<PathBuf> {
    Ok(detect(path)?.0)
}

pub(crate) fn matches_project(p: &Project, path: &Path) -> Result<bool> {
    match p.workspace_kind {
        WorkspaceKind::Git => Ok(project_root(path)? == p.root),
        WorkspaceKind::Folder => {
            Ok(fs::symlink_metadata(path)?.is_dir() && path.canonicalize()? == p.root)
        }
    }
}

fn sibling(db: &Path, suffix: &str) -> Result<PathBuf> {
    let parent = db
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut name = db
        .file_name()
        .context("expected a run database filename")?
        .to_owned();
    name.push(suffix);
    Ok(destination(parent)?.join(name))
}

/// Keep a new shadow only once the submission that references it commits.
pub(crate) struct RunProject {
    pub project: Project,
    private: Option<tempfile::TempDir>,
}
impl RunProject {
    pub fn persist(self) {
        if let Some(dir) = self.private {
            let _ = dir.keep();
        }
    }
}

pub(crate) fn project_for_run(path: &Path, db: &Path) -> Result<RunProject> {
    let (root, existing) = detect(path)?;
    if let Some(project) = existing {
        return Ok(RunProject {
            project,
            private: None,
        });
    }
    ensure!(
        std::env::var_os("HOME")
            .and_then(|h| fs::canonicalize(h).ok())
            .as_ref()
            != Some(&root),
        "select a project folder inside your home directory"
    );
    let prefix = sibling(db, ".shadow-")?;
    let parent = prefix.parent().context("missing database parent")?;
    ensure!(
        !within(parent, &root)?,
        "choose a run database outside the original folder"
    );
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(parent)?;
    let shadow = tempfile::Builder::new()
        .prefix(prefix.file_name().unwrap())
        .permissions(Permissions::from_mode(0o700))
        .tempdir_in(parent)?;
    let repo = shadow.path();
    git(repo, &["init", "--template=", "-b", "baseline"])?;
    // Keep the snapshot byte-exact even with global autocrlf, LFS or project clean filters.
    fs::create_dir_all(repo.join(".git/info"))?;
    fs::write(
        repo.join(".git/info/attributes"),
        b"* -text -filter -ident !working-tree-encoding\n",
    )?;
    snapshot_files(&directory(&root)?, repo, &mut 0, &mut 0, 0)?;
    git(repo, &["add", "--force", "--all", "--", "."])?;
    git(
        repo,
        &["commit", "--allow-empty", "-m", "Initial folder snapshot"],
    )?;
    let project = Project {
        root,
        base: git(repo, &["rev-parse", "HEAD^{commit}"])?,
        workspace_kind: WorkspaceKind::Folder,
        shadow_repo: Some(repo.to_owned()),
        branch: None,
    };
    Ok(RunProject {
        project,
        private: Some(shadow),
    })
}
