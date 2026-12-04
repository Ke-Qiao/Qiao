use anyhow::{Context, Result, bail, ensure};
use nix::{
    sys::signal::{Signal, killpg},
    unistd::Pid,
};
use qiao_core::{
    contracts::{DEFAULT_INTEGRATOR_IDLE_TIMEOUT_SECS, DEFAULT_INTEGRATOR_WALL_TIMEOUT_SECS},
    crypto::sha256_hex,
    pipeline::{CheckCommand, CheckStep, Project},
    retry::CheckLogIdentity,
    review::{DeliveryMode, DeliveryOptions, DeliveryReceipt},
};
use qiao_sys::supervisor::ExecutionTimeouts;
use serde::{Deserialize, Serialize};
use std::{
    ffi::{OsStr, OsString},
    fs::{self, DirBuilder, OpenOptions},
    io::{ErrorKind, Read, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

mod conflict;
pub(crate) mod folder;
pub(crate) use folder::{matches_project, project_for_run, workspace_root};
mod contract;
pub(crate) use conflict::{
    agent_merge, resolution_diff, resolution_in, resolution_paths, resolved_commit,
};
pub(crate) use contract::{contract_input, verify_contract_capture};

pub const DEFAULT_CHECK_TIMEOUTS: ExecutionTimeouts = ExecutionTimeouts {
    idle: Some(Duration::from_secs(DEFAULT_INTEGRATOR_IDLE_TIMEOUT_SECS)),
    wall: Duration::from_secs(DEFAULT_INTEGRATOR_WALL_TIMEOUT_SECS as u64),
};

#[derive(Clone, Debug)]
pub struct IntegrateOptions<'a> {
    pub check_mode: crate::CheckMode,
    pub timeouts: ExecutionTimeouts,
    pub visual: Option<crate::visual_gate::Gate<'a>>,
    pub steps: &'a [CheckStep],
    pub setup: Option<&'a crate::config::WorktreeSetup>,
    pub build_cache_dir: Option<&'a Path>,
    /// Outer environment value used for both cache selection and the child check.
    pub cargo_target_dir: Option<OsString>,
}

impl Default for IntegrateOptions<'_> {
    fn default() -> Self {
        Self {
            check_mode: crate::CheckMode::Auto,
            timeouts: DEFAULT_CHECK_TIMEOUTS,
            visual: None,
            steps: &[],
            setup: None,
            build_cache_dir: None,
            cargo_target_dir: std::env::var_os("CARGO_TARGET_DIR"),
        }
    }
}

/// A pinned local candidate. Integration evidence lives in Git's worktree
/// administration directory so it cannot become part of the tested commit.
#[derive(Debug, Serialize, Deserialize)]
pub struct Change {
    pub project: Project,
    pub worktree: PathBuf,
    pub commit: String,
    pub summary: String,
    pub diffstat: String,
    pub check_log: Option<PathBuf>,
    #[serde(skip)]
    pub verification: Option<qiao_core::review_evidence::Verification>,
    #[serde(skip)]
    pub artifacts: Option<tempfile::TempDir>,
}

pub(crate) fn local_command(program: &str) -> Command {
    let mut cmd = Command::new(program);
    // A caller running inside a Git hook can inherit an unrelated index or repo.
    for (key, _) in std::env::vars_os() {
        if key.as_encoded_bytes().starts_with(b"GIT_") {
            cmd.env_remove(key);
        }
    }
    cmd
}

pub(crate) fn git_command(root: &Path, args: &[&str]) -> Command {
    let mut cmd = local_command("git");
    cmd.current_dir(root)
        .stdin(Stdio::null())
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "commit.gpgSign=false",
            "-c",
            "merge.gpgSign=false",
            "-c",
            "rerere.enabled=false",
        ])
        .args(args);
    cmd
}

fn run_git(root: &Path, args: &[&str]) -> Result<Output> {
    let mut cmd = git_command(root, args);
    if matches!(
        args.first(),
        Some(&("commit" | "commit-tree" | "merge" | "tag"))
    ) {
        for (key, author, committer, fallback) in [
            ("user.name", "GIT_AUTHOR_NAME", "GIT_COMMITTER_NAME", "Qiao"),
            (
                "user.email",
                "GIT_AUTHOR_EMAIL",
                "GIT_COMMITTER_EMAIL",
                "qiao@localhost",
            ),
        ] {
            let config = git_command(root, &["config", "--get", key]).output()?;
            let value = match config.status.code() {
                Some(0) if !config.stdout.trim_ascii().is_empty() => {
                    OsStr::from_bytes(config.stdout.trim_ascii())
                }
                Some(0 | 1) => OsStr::new(fallback),
                _ => bail!("cannot read Git configuration for {key}"),
            };
            cmd.env(author, value).env(committer, value);
        }
    }
    cmd.output().context("start local git")
}

pub(crate) fn git_bytes(root: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let output = run_git(root, args)?;
    ensure!(
        output.status.success(),
        "git {} at {} failed: {}",
        args[0],
        root.display(),
        String::from_utf8_lossy(&output.stderr).trim_end()
    );
    Ok(output.stdout)
}

pub(crate) fn git(root: &Path, args: &[&str]) -> Result<String> {
    Ok(String::from_utf8(git_bytes(root, args)?)?
        .trim_end_matches('\n')
        .to_owned())
}

fn branch(root: &Path) -> Result<Option<String>> {
    let output = run_git(root, &["symbolic-ref", "--quiet", "HEAD"])?;
    match output.status.code() {
        Some(1) => Ok(None),
        Some(0) => Ok(Some(
            String::from_utf8(output.stdout)?.trim_end().to_owned(),
        )),
        _ => bail!("cannot resolve branch in {}", root.display()),
    }
}

fn oid(value: &str) -> Result<()> {
    ensure!(
        matches!(value.len(), 40 | 64)
            && value
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "expected a full lowercase Git commit id"
    );
    Ok(())
}

fn path_arg(path: &Path) -> Result<&str> {
    path.to_str().context("expected a UTF-8 Git worktree path")
}

pub fn default_database() -> PathBuf {
    let cwd = Path::new(".");
    if project(cwd).is_ok()
        && let Ok(dir) = git(cwd, &["rev-parse", "--absolute-git-dir"])
    {
        return PathBuf::from(dir).join("qiao/run.sqlite");
    }
    let root = std::env::current_dir().unwrap_or_default();
    let id = sha256_hex(root.as_os_str().as_bytes());
    crate::setup::default_library()
        .unwrap_or_else(|_| std::env::temp_dir().join("Qiao/Runs"))
        .join(format!("folder-{}", &id[..24]))
        .join("run.sqlite")
}

pub fn project_root(path: &Path) -> Result<PathBuf> {
    Ok(PathBuf::from(git(path, &["rev-parse", "--show-toplevel"])?).canonicalize()?)
}

pub fn project(path: &Path) -> Result<Project> {
    let root = project_root(path)?;
    let base = git(&root, &["rev-parse", "--verify", "HEAD^{commit}"])?;
    oid(&base)?;
    Ok(Project {
        workspace_kind: Default::default(),
        shadow_repo: None,
        branch: branch(&root)?,
        root,
        base,
    })
}

pub(crate) fn common_dir(path: &Path) -> Result<PathBuf> {
    Ok(PathBuf::from(git(
        path,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?)
    .canonicalize()?)
}

pub(crate) fn is_ancestor(root: &Path, base: &str, candidate: &str) -> Result<bool> {
    let result = run_git(root, &["merge-base", "--is-ancestor", base, candidate])?;
    match result.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => bail!(
            "cannot compare Git ancestry: {}",
            String::from_utf8_lossy(&result.stderr).trim()
        ),
    }
}

pub(crate) fn check_ancestor(root: &Path, base: &str, candidate: &str) -> Result<()> {
    oid(base)?;
    oid(candidate)?;
    ensure!(
        is_ancestor(root, base, candidate)?,
        "candidate {candidate} does not descend from {base}"
    );
    Ok(())
}

pub fn worktree(source: &Project, path: &Path) -> Result<PathBuf> {
    worktree_at(source, path, &source.base)
}

pub fn worktree_from_change(source: &Project, path: &Path, previous: &Change) -> Result<PathBuf> {
    validate_stored_commit(source, previous)?;
    worktree_at(source, path, &previous.commit)
}

fn validate_stored_commit(source: &Project, change: &Change) -> Result<()> {
    ensure!(
        &change.project == source,
        "stored change belongs to a different project baseline"
    );
    validate_commit(source, &change.commit)
}

pub fn validate_commit(source: &Project, commit: &str) -> Result<()> {
    check_ancestor(source.git_root()?, &source.base, commit)?;
    ensure!(
        git(source.git_root()?, &["cat-file", "-t", commit])? == "commit",
        "stored object must be a commit"
    );
    Ok(())
}

pub fn ensure_included(source: &Project, candidate: &str, workers: &[Change]) -> Result<()> {
    validate_commit(source, candidate)?;
    for worker in workers {
        validate_stored_commit(source, worker)?;
        ensure!(
            is_ancestor(source.git_root()?, &worker.commit, candidate)?,
            "tested candidate {candidate} omits upstream worker commit {}",
            worker.commit
        );
    }
    Ok(())
}

#[cfg(test)]
pub fn worktree_with_inputs(
    source: &Project,
    path: &Path,
    prior: Option<&Change>,
    ancestors: &[Change],
) -> Result<PathBuf> {
    worktree_with_inputs_bound(source, path, prior, ancestors, &|_| Ok(()))
}

pub fn worktree_with_inputs_bound(
    source: &Project,
    path: &Path,
    prior: Option<&Change>,
    ancestors: &[Change],
    created: &dyn Fn(&Path) -> Result<()>,
) -> Result<PathBuf> {
    for change in ancestors {
        validate_stored_commit(source, change)?;
    }
    let path = match prior {
        Some(previous) => worktree_from_change(source, path, previous)?,
        None => worktree(source, path)?,
    };
    created(&path)?;
    for change in ancestors {
        if !is_ancestor(&path, &change.commit, "HEAD")? {
            merge_commit(&path, &change.commit).with_context(|| {
                format!(
                    "cannot merge upstream {}; coding worktree retained at {}",
                    change.commit,
                    path.display()
                )
            })?;
        }
    }
    Ok(path)
}

fn merge_commit(path: &Path, commit: &str) -> Result<()> {
    let output = run_git(
        path,
        &[
            "merge",
            "--no-edit",
            "--no-gpg-sign",
            "--no-overwrite-ignore",
            commit,
        ],
    )?;
    if output.status.success() {
        return Ok(());
    }
    if let Some(conflict) = conflict::diagnose(path, commit)? {
        return Err(conflict.into());
    }
    bail!(
        "git merge at {} failed: {}",
        path.display(),
        qiao_protocol::redaction::diagnostic_tail(&String::from_utf8_lossy(&output.stderr), 2048)
    )
}

pub(crate) fn worktree_at(source: &Project, path: &Path, commit: &str) -> Result<PathBuf> {
    let name = path
        .file_name()
        .context("expected a new worktree directory name")?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .canonicalize()?;
    let dest = parent.join(name);
    let root = source.root.canonicalize()?;
    ensure!(
        !folder::within(&dest, &root)? && !folder::within(&dest, source.git_root()?)?,
        "place worktrees outside the source project"
    );
    match dest.symlink_metadata() {
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Ok(_) => bail!("worktree destination already exists: {}", dest.display()),
        Err(e) => return Err(e.into()),
    }
    oid(commit)?;
    git(
        source.git_root()?,
        &[
            "worktree",
            "add",
            "--detach",
            "--",
            path_arg(&dest)?,
            commit,
        ],
    )?;
    let mut origin = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(admin(&dest)?.join("qiao-origin.json"))?;
    serde_json::to_writer(&mut origin, source)?;
    Ok(dest)
}

fn scratch(source: &Project, path: &Path) -> Result<PathBuf> {
    let path = path.canonicalize()?;
    let actual = project(&path)?;
    ensure!(
        path == actual.root
            && !path.starts_with(source.root.canonicalize()?)
            && actual.branch.is_none(),
        "expected an independent, detached Git worktree"
    );
    ensure!(
        common_dir(&path)? == common_dir(source.git_root()?)?,
        "worktree belongs to another repository"
    );
    let origin: Project = serde_json::from_reader(
        open_evidence(&admin(&path)?.join("qiao-origin.json"))
            .context("worktree was not created for a Qiao task")?,
    )?;
    ensure!(
        &origin == source,
        "worktree belongs to another project baseline"
    );
    check_ancestor(&path, &source.base, &actual.base)?;
    Ok(path)
}

fn clean(path: &Path) -> Result<()> {
    ensure!(
        git(
            path,
            &[
                "status",
                "--porcelain=v1",
                "--untracked-files=all",
                "--ignore-submodules=none"
            ]
        )?
        .is_empty(),
        "worktree has pending changes: {}",
        path.display()
    );
    Ok(())
}

fn untouched(path: &Path, commit: &str) -> Result<bool> {
    Ok(git(path, &["rev-parse", "HEAD"])? == commit
        && git_bytes(
            path,
            &[
                "status",
                "--porcelain=v1",
                "--untracked-files=all",
                "--ignored",
                "--ignore-submodules=none",
            ],
        )?
        .is_empty())
}

pub(crate) fn remove_untouched_worktree(
    project: &Project,
    db: &Path,
    task: i64,
    path: &Path,
    initial_head: &str,
) -> Result<bool> {
    if cleanup_tree(project, db, task, path, true)?.is_none() || !untouched(path, initial_head)? {
        return Ok(false);
    }
    git(
        project.git_root()?,
        &["worktree", "remove", "--", path_arg(path)?],
    )?;
    Ok(true)
}

pub(crate) fn verify_review_tree(project: &Project, path: &Path, commit: &str) -> Result<()> {
    scratch(project, path)?;
    ensure!(
        untouched(path, commit)?,
        "read-only reviewer modified its pinned worktree"
    );
    Ok(())
}

fn change(
    source: &Project,
    path: PathBuf,
    summary: &str,
    check_log: Option<PathBuf>,
) -> Result<Change> {
    let commit = git(&path, &["rev-parse", "--verify", "HEAD^{commit}"])?;
    check_ancestor(&path, &source.base, &commit)?;
    let diffstat = git(
        &path,
        &[
            "diff",
            "--no-ext-diff",
            "--stat",
            &source.base,
            &commit,
            "--",
        ],
    )?;
    Ok(Change {
        project: source.clone(),
        worktree: path,
        commit,
        summary: summary.into(),
        diffstat,
        check_log,
        verification: None,
        artifacts: None,
    })
}

pub fn capture(source: &Project, path: &Path, summary: &str) -> Result<Change> {
    let path = scratch(source, path)?;
    capture_changes(source, path, summary, None)
}

pub(crate) fn capture_changes(
    source: &Project,
    path: PathBuf,
    summary: &str,
    input: Option<&str>,
) -> Result<Change> {
    git(&path, &["add", "-A", "--", "."])?;
    if let Some(input) = input {
        let staged = run_git(
            &path,
            &["diff", "--cached", "--no-ext-diff", "--quiet", input, "--"],
        )?;
        match staged.status.code() {
            Some(1) => {}
            Some(0) => bail!("no Git changes against this task's frozen input"),
            _ => bail!(
                "cannot compare staged changes with the frozen input: {}",
                String::from_utf8_lossy(&staged.stderr).trim()
            ),
        }
    }
    let diff = run_git(&path, &["diff", "--cached", "--quiet", "--exit-code", "--"])?;
    match diff.status.code() {
        Some(1) => {
            git(
                &path,
                &["commit", "--no-gpg-sign", "-m", "Capture Qiao task changes"],
            )?;
        }
        Some(0) => {}
        _ => bail!("cannot inspect staged changes in {}", path.display()),
    }
    clean(&path)?;
    change(source, path, summary, None)
}

/// Identifies a single host-created worktree, not any checkout that shares its repository.
#[derive(Serialize, Deserialize)]
pub(crate) struct ManagedTree {
    pub path: PathBuf,
    pub base: String,
    root_identity: (u64, u64),
    admin_path: PathBuf,
    admin_identity: (u64, u64),
    git_link_hash: String,
}

#[derive(Serialize, Deserialize, PartialEq, Debug)]
struct TreeOwner {
    database: (u64, u64),
    directory: (u64, u64),
    task: i64,
}

pub(crate) fn bind_owner(inbox: &qiao_core::Inbox, task: i64, path: &Path) -> Result<()> {
    let meta = fs::metadata(inbox.database_path()?)?;
    let owner = TreeOwner {
        database: (meta.dev(), meta.ino()),
        directory: directory_identity(path)?,
        task,
    };
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(admin(path)?.join("qiao-owner.json"))?;
    serde_json::to_writer(file, &owner)?;
    Ok(())
}

fn directory_identity(path: &Path) -> Result<(u64, u64)> {
    let metadata = fs::symlink_metadata(path)?;
    ensure!(metadata.is_dir(), "expected original worktree directory");
    Ok((metadata.dev(), metadata.ino()))
}

/// GC accepts paths recorded by the worktree host. Check Git's backlink as well as
/// Qiao's origin, so a replacement checkout or a forged .git file cannot redirect removal.
pub(crate) fn cleanup_tree(
    project: &Project,
    db: &Path,
    task: i64,
    path: &Path,
    require_owner: bool,
) -> Result<Option<PathBuf>> {
    ensure!(
        path.is_absolute()
            && !db.starts_with(path)
            && !path.starts_with(&project.root)
            && !project.root.starts_with(path),
        "unexpected cleanup path for the run database or source project"
    );
    let registry = common_dir(project.git_root()?)?.join("worktrees");
    let (dir, identity) = match fs::symlink_metadata(path) {
        Ok(_) => {
            ensure!(path.canonicalize()? == path, "worktree path was replaced");
            scratch(project, path)?;
            let dir = admin(path)?;
            ensure!(
                dir.parent() == Some(&registry),
                "unexpected Git worktree admin directory"
            );
            verify_backlink(&dir, path)?;
            (dir, Some(directory_identity(path)?))
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {
            let Some(dir) = missing_registration(&registry, path)? else {
                return Ok(None);
            };
            let origin: Project = serde_json::from_slice(
                &qiao_sys::fs_private::read_regular_bounded(&dir.join("qiao-origin.json"), 65536)?,
            )?;
            ensure!(
                origin == *project,
                "stale worktree belongs to another project baseline"
            );
            let head = qiao_sys::fs_private::read_regular_bounded(&dir.join("HEAD"), 128)?;
            oid(std::str::from_utf8(head.trim_ascii())?)?;
            (dir, None)
        }
        Err(e) => return Err(e.into()),
    };
    match qiao_sys::fs_private::read_regular_bounded(&dir.join("qiao-owner.json"), 4096) {
        Ok(body) => {
            let meta = fs::metadata(db)?;
            let owner: TreeOwner = serde_json::from_slice(&body)?;
            ensure!(
                owner.database == (meta.dev(), meta.ino())
                    && owner.task == task
                    && identity.is_none_or(|ino| ino == owner.directory),
                "worktree belongs to a different run, task or directory"
            );
        }
        Err(e)
            if !require_owner
                && e.downcast_ref::<std::io::Error>()
                    .is_some_and(|e| e.kind() == ErrorKind::NotFound) => {}
        Err(e) => return Err(e),
    }
    Ok(Some(dir))
}

fn missing_registration(registry: &Path, tree: &Path) -> Result<Option<PathBuf>> {
    let dirs = match fs::read_dir(registry) {
        Ok(d) => d,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    for dir in dirs {
        let dir = dir?;
        if !dir.file_type()?.is_dir() {
            continue;
        }
        let admin = dir.path();
        let back = qiao_sys::fs_private::read_regular_bounded(&admin.join("gitdir"), 16 * 1024)?;
        let backlink = OsStr::from_bytes(back.strip_suffix(b"\n").unwrap_or(&back));
        if destination(&admin.join(backlink))? == tree.join(".git") {
            return Ok(Some(admin));
        }
    }
    Ok(None)
}

pub(crate) fn worktree_origin(tree: &Path) -> Result<Project> {
    let src =
        qiao_sys::fs_private::read_regular_bounded(&admin(tree)?.join("qiao-origin.json"), 65536)?;
    Ok(serde_json::from_slice(&src)?)
}

fn verify_backlink(dir: &Path, tree: &Path) -> Result<()> {
    let back = qiao_sys::fs_private::read_regular_bounded(&dir.join("gitdir"), 16 * 1024)?;
    let backlink = OsStr::from_bytes(back.strip_suffix(b"\n").unwrap_or(&back));
    ensure!(
        dir.join(backlink).canonicalize()? == tree.join(".git"),
        "Git administrative record belongs to another worktree"
    );
    Ok(())
}

pub(crate) fn remove_worktree(project: &Project, path: &Path) -> Result<()> {
    git(
        project.git_root()?,
        &["worktree", "remove", "--force", "--", path_arg(path)?],
    )?;
    Ok(())
}

pub(crate) fn prune_worktrees(root: &Path) -> Result<()> {
    // remove already unregisters each selected tree. Never expire unrelated missing checkouts.
    git(root, &["worktree", "prune", "--expire=never"])?;
    Ok(())
}

pub(crate) fn run_refs(project: &Project, uuid: &str) -> Result<Vec<(String, String)>> {
    ensure!(
        uuid.len() == 36
            && uuid
                .bytes()
                .enumerate()
                .all(|(i, b)| if [8, 13, 18, 23].contains(&i) {
                    b == b'-'
                } else {
                    b.is_ascii_hexdigit()
                }),
        "invalid run UUID"
    );
    let prefix = format!("refs/qiao/runs/{uuid}/");
    git(
        project.git_root()?,
        &["for-each-ref", "--format=%(objectname) %(refname)", &prefix],
    )?
    .lines()
    .map(|line| {
        let (tip, name) = line.split_once(' ').context("invalid Git ref record")?;
        oid(tip)?;
        ensure!(name.starts_with(&prefix), "unexpected Git ref namespace");
        Ok((name.into(), tip.into()))
    })
    .collect()
}

pub(crate) fn remove_run_ref(project: &Project, name: &str, tip: &str) -> Result<()> {
    git(
        project.git_root()?,
        &["update-ref", "--no-deref", "-d", name, tip],
    )?;
    Ok(())
}

fn git_link_hash(path: &Path) -> Result<String> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(path.join(".git"))?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.nlink() == 1,
        "expected a Git worktree pointer"
    );
    let mut link = Vec::new();
    file.take(8193).read_to_end(&mut link)?;
    ensure!(link.len() <= 8192, "invalid Git worktree pointer");
    Ok(sha256_hex(&link))
}

impl ManagedTree {
    pub fn create(source: &Project, path: &Path, base: String) -> Result<Self> {
        validate_commit(source, &base)?;
        let path = worktree_at(source, path, &base)?;
        let admin_path = admin(&path)?;
        Ok(Self {
            root_identity: directory_identity(&path)?,
            admin_identity: directory_identity(&admin_path)?,
            git_link_hash: git_link_hash(&path)?,
            admin_path,
            path,
            base,
        })
    }

    pub(crate) fn checked_path(&self, source: &Project) -> Result<PathBuf> {
        ensure!(
            self.path.canonicalize()? == self.path
                && directory_identity(&self.path)? == self.root_identity
                && self.admin_path.canonicalize()? == self.admin_path
                && directory_identity(&self.admin_path)? == self.admin_identity
                && git_link_hash(&self.path)? == self.git_link_hash,
            "managed worktree identity changed"
        );
        let path = scratch(source, &self.path)?;
        ensure!(
            admin(&path)? == self.admin_path,
            "Git administration path changed"
        );
        let head = git(&path, &["rev-parse", "--verify", "HEAD^{commit}"])?;
        check_ancestor(&path, &self.base, &head)?;
        Ok(path)
    }

    pub fn preview(&self, source: &Project) -> Result<(String, String)> {
        let path = self.checked_path(source)?;
        let status = git(&path, &["status", "--short", "--untracked-files=all"])?;
        let diffstat = git(
            &path,
            &[
                "diff",
                "--stat",
                "--no-ext-diff",
                "--no-textconv",
                &self.base,
                "--",
            ],
        )?;
        Ok((status, diffstat))
    }

    pub fn capture(&self, source: &Project, summary: &str) -> Result<Change> {
        capture_changes(
            source,
            self.checked_path(source)?,
            summary,
            Some(&self.base),
        )
    }
}

struct WorktreeStatus {
    tracked_or_staged: Vec<String>,
    untracked: Vec<String>,
}

fn inspect_worktree_status(path: &Path) -> Result<WorktreeStatus> {
    let output = run_git(
        path,
        &[
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--ignore-submodules=none",
        ],
    )?;
    ensure!(
        output.status.success(),
        "git status at {} failed: {}",
        path.display(),
        String::from_utf8_lossy(&output.stderr).trim_end()
    );
    let mut tracked_or_staged = Vec::new();
    let mut untracked = Vec::new();
    let mut entries = output.stdout.split(|&b| b == 0);
    while let Some(entry) = entries.next() {
        if entry.is_empty() {
            continue;
        }
        let text = String::from_utf8_lossy(entry);
        if let Some(rel) = text.strip_prefix("?? ") {
            untracked.push(rel.to_owned());
        } else {
            if entry.len() >= 2
                && (entry[0] == b'R' || entry[0] == b'C' || entry[1] == b'R' || entry[1] == b'C')
            {
                let _ = entries.next();
            }
            tracked_or_staged.push(text.into_owned());
        }
    }
    Ok(WorktreeStatus {
        tracked_or_staged,
        untracked,
    })
}

fn check_candidate(
    source: &Project,
    candidate: &Change,
    allow_untracked: bool,
) -> Result<(PathBuf, Vec<String>)> {
    ensure!(
        &candidate.project == source,
        "candidate project or base differs from this run"
    );
    let path = scratch(source, &candidate.worktree)?;
    oid(&candidate.commit)?;
    ensure!(
        git(&path, &["rev-parse", "--verify", "HEAD^{commit}"])? == candidate.commit,
        "candidate HEAD changed"
    );
    ensure!(
        !admin(&path)?.join("MERGE_HEAD").try_exists()?,
        "candidate worktree has an unfinished merge"
    );
    let status = inspect_worktree_status(&path)?;
    ensure!(
        status.tracked_or_staged.is_empty(),
        "worktree has tracked or staged changes: {}",
        path.display()
    );
    if !allow_untracked {
        ensure!(
            status.untracked.is_empty(),
            "worktree has pending changes: {}",
            path.display()
        );
    }
    Ok((path, status.untracked))
}

fn env_flag_enabled(raw: Option<&OsStr>) -> bool {
    raw.and_then(|s| s.to_str())
        .map(|s| s.trim().to_ascii_lowercase())
        .is_some_and(|s| matches!(s.as_str(), "1" | "true" | "yes"))
}

fn ensure_dir_exists_private(dir: &Path, require_owner_only: bool) -> Result<()> {
    match fs::symlink_metadata(dir) {
        Ok(_) => {}
        Err(e) if e.kind() == ErrorKind::NotFound => {
            DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(dir)
                .with_context(|| format!("create private build cache dir {}", dir.display()))?;
        }
        Err(e) => return Err(e.into()),
    }
    let meta = fs::symlink_metadata(dir)?;
    ensure!(
        !meta.file_type().is_symlink() && meta.is_dir(),
        "build cache path must be a non-symlink directory: {}",
        dir.display()
    );
    if require_owner_only {
        ensure!(
            meta.permissions().mode() & 0o077 == 0,
            "build cache directory must be owner-private (0700): {}",
            dir.display()
        );
    }
    Ok(())
}

/// Plan the project-isolated private build cache directory path outside the source repo
/// and outside individual worktrees (`<work_dir>/.qiao-cache/<project-hash>/` by default,
/// or `<QIAO_CACHE_DIR>/<project-hash>/`, or `None` when `QIAO_DISABLE_BUILD_CACHE=1`).
///
/// Directories are created lazily by `prepare_cargo_target_dir` only when a build
/// ecosystem (such as `Cargo.toml`) actually activates the cache.
pub fn resolve_project_cache_dir(project: &Project, work_dir: &Path) -> Result<Option<PathBuf>> {
    resolve_project_cache_dir_with_env(
        project,
        work_dir,
        std::env::var_os("QIAO_CACHE_DIR").as_deref(),
        std::env::var_os("QIAO_DISABLE_BUILD_CACHE").as_deref(),
    )
}

pub(crate) fn resolve_project_cache_dir_with_env(
    project: &Project,
    work_dir: &Path,
    env_cache_dir: Option<&OsStr>,
    env_disable: Option<&OsStr>,
) -> Result<Option<PathBuf>> {
    if env_flag_enabled(env_disable) {
        return Ok(None);
    }
    let project_root = project.root.canonicalize()?;
    let project_hash = &sha256_hex(project_root.as_os_str().as_encoded_bytes())[..32];
    let custom_base = env_cache_dir.filter(|v| !v.is_empty());
    let base = match custom_base {
        Some(custom) => PathBuf::from(custom),
        None => work_dir.join(".qiao-cache"),
    };
    let base = if base.is_absolute() {
        base
    } else {
        std::path::absolute(&base)?
    };
    let checked_base = destination(&base)?;
    ensure!(
        !checked_base.starts_with(&project_root),
        "build cache directory must be outside the source project: {}",
        checked_base.display()
    );
    // Keep the caller's spelling for a cache not yet created (e.g. macOS /var).
    // Creation rechecks the canonical destination before using the directory.
    let planned_base = if base.try_exists()? { checked_base } else { base };
    Ok(Some(planned_base.join(project_hash)))
}

/// Resolve existing symlinks before any directory creation, including when the final
/// components are missing. This also normalizes macOS /var and /private/var aliases.
pub fn destination(path: &Path) -> Result<PathBuf> {
    let mut parent = std::path::absolute(path)?;
    let mut missing = Vec::new();
    loop {
        match fs::symlink_metadata(&parent) {
            Ok(_) => break,
            Err(e) if e.kind() == ErrorKind::NotFound => {
                missing.push(
                    parent
                        .file_name()
                        .context("invalid directory path")?
                        .to_owned(),
                );
                ensure!(parent.pop(), "missing directory root");
            }
            Err(e) => return Err(e.into()),
        }
    }
    let mut resolved = parent.canonicalize()?;
    resolved.extend(missing.into_iter().rev());
    Ok(resolved)
}

pub fn prepare_cargo_target_dir(
    cache_dir: &Path,
    project_root: &Path,
    worktree: &Path,
) -> Result<PathBuf> {
    prepare_cache_subdir(cache_dir, project_root, worktree, Path::new("cargo-target"))
}

pub(crate) fn prepare_cache_subdir(
    cache_dir: &Path,
    project_root: &Path,
    worktree: &Path,
    name: &Path,
) -> Result<PathBuf> {
    let root = project_root.canonicalize()?;
    let tree = worktree.canonicalize()?;
    let planned = destination(cache_dir)?;
    ensure!(
        !planned.starts_with(&root) && !planned.starts_with(&tree),
        "build cache directory must be outside both the source project and worktree: {}",
        planned.display()
    );
    if let Some(parent) = cache_dir.parent() {
        let require_parent_private = parent.file_name() == Some(OsStr::new(".qiao-cache"));
        ensure_dir_exists_private(parent, require_parent_private)?;
    }
    ensure_dir_exists_private(cache_dir, true)?;
    let canonical_cache = cache_dir.canonicalize()?;
    ensure!(
        !canonical_cache.starts_with(&root) && !canonical_cache.starts_with(&tree),
        "build cache directory must be outside both the source project and worktree: {}",
        canonical_cache.display()
    );
    let mut target = canonical_cache;
    for component in name.components() {
        let std::path::Component::Normal(child) = component else {
            bail!("invalid cache directory")
        };
        target.push(child);
        ensure_dir_exists_private(&target, true)?;
    }
    let target = target.canonicalize()?;
    ensure!(
        !target.starts_with(&root) && !target.starts_with(&tree),
        "Cargo target cache directory must be outside both the source project and worktree: {}",
        target.display()
    );
    Ok(target)
}

fn contains_shell_var_assignment(script: &str, var: &str) -> bool {
    let bytes = script.as_bytes();
    let needle = format!("{var}=");
    let mut offset = 0;
    while let Some(pos) = script[offset..].find(&needle) {
        let idx = offset + pos;
        let boundary_ok = idx == 0 || {
            let prev = bytes[idx - 1];
            !(prev.is_ascii_alphanumeric() || prev == b'_')
        };
        if boundary_ok {
            return true;
        }
        offset = idx + needle.len();
    }
    false
}

fn check_overrides_env_var(check: &[String], var: &str) -> bool {
    let Some(first) = check.first() else {
        return false;
    };
    let program = Path::new(first)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(first.as_str());
    let assign_prefix = format!("{var}=");
    let unset_eq = format!("--unset={var}");

    if program == "env" {
        let mut i = 1;
        while i < check.len() {
            let arg = check[i].as_str();
            if arg == "--" {
                break;
            }
            if arg == "-u" || arg == "--unset" {
                if check.get(i + 1).is_some_and(|v| v == var) {
                    return true;
                }
                i += 2;
                continue;
            }
            if arg == unset_eq || arg.starts_with(&assign_prefix) {
                return true;
            }
            if arg.starts_with('-') || arg.contains('=') {
                i += 1;
                continue;
            }
            break;
        }
    }

    if check.iter().any(|arg| arg.starts_with(&assign_prefix)) {
        return true;
    }

    if matches!(program, "sh" | "bash" | "zsh" | "dash" | "ksh") {
        for pair in check.windows(2) {
            let flag = pair[0].as_str();
            if flag.starts_with('-')
                && !flag.starts_with("--")
                && flag.contains('c')
                && contains_shell_var_assignment(&pair[1], var)
            {
                return true;
            }
        }
    }
    false
}

/// Extensible per-ecosystem build-cache environment planning for worktree checks.
/// Currently activates Rust/Cargo (`Cargo.toml` -> `CARGO_TARGET_DIR`); additional
/// ecosystems (e.g. SwiftPM `.build` or Node caches) can plug in here.
fn build_cache_env_for_check(
    project_root: &Path,
    worktree: &Path,
    check: &[String],
    cache_dir: Option<&Path>,
    process_cargo_target_dir: Option<&OsStr>,
) -> Result<Vec<(String, Option<PathBuf>)>> {
    let target = if let Some(cache_dir) = cache_dir
        && process_cargo_target_dir.is_none_or(OsStr::is_empty)
        && worktree.join("Cargo.toml").is_file()
        && !check_overrides_env_var(check, "CARGO_TARGET_DIR")
    {
        Some(prepare_cargo_target_dir(cache_dir, project_root, worktree)?)
    } else {
        process_cargo_target_dir.map(PathBuf::from)
    };
    Ok(vec![("CARGO_TARGET_DIR".to_owned(), target)])
}

pub(crate) fn configured_cache_env(
    setup: &crate::config::WorktreeSetup,
    project: &Project,
    tree: &Path,
    cache: Option<&Path>,
) -> Result<Vec<(String, PathBuf)>> {
    setup.validate()?;
    let mut env = Vec::new();
    if let Some(cache) = cache {
        for (key, name) in &setup.cache_env {
            if std::env::var_os(key).is_none_or(|v| v.is_empty()) {
                env.push((
                    key.clone(),
                    prepare_cache_subdir(cache, &project.root, tree, name)?,
                ));
            }
        }
    }
    Ok(env)
}

fn check_cache_env(
    project: &Project,
    tree: &Path,
    argv: &[String],
    cache_dir: Option<&Path>,
    outer_cargo: Option<&OsStr>,
    mapped: &[(String, PathBuf)],
) -> Result<Vec<(String, Option<PathBuf>)>> {
    let cargo = mapped
        .iter()
        .find(|(k, _)| k == "CARGO_TARGET_DIR")
        .map(|(_, v)| v.as_os_str())
        .or(outer_cargo);
    let mut env = build_cache_env_for_check(&project.root, tree, argv, cache_dir, cargo)?;
    env.extend(
        mapped
            .iter()
            .filter(|(k, _)| k != "CARGO_TARGET_DIR")
            .map(|(k, v)| (k.clone(), Some(v.clone()))),
    );
    Ok(env)
}

pub(crate) fn setup_worktree(
    setup: &crate::config::WorktreeSetup,
    project: &Project,
    tree: &Path,
    cache_dir: Option<&Path>,
    env: &[(String, PathBuf)],
    cancel: &dyn Fn() -> Result<bool>,
) -> Result<()> {
    if let Some(command) = &setup.command {
        let mut log = StepLog::create(&admin(tree)?.join("qiao-setup.log"))?;
        let argv = command.argv();
        let env = check_cache_env(
            project,
            tree,
            &argv,
            cache_dir,
            std::env::var_os("CARGO_TARGET_DIR").as_deref(),
            env,
        )?;
        run_check_step(
            &mut log,
            tree,
            "worktree setup",
            false,
            &argv,
            DEFAULT_CHECK_TIMEOUTS,
            &env,
            cancel,
            &|_, _, _| Ok(()),
        )?;
    }
    Ok(())
}

pub(crate) fn admin(path: &Path) -> Result<PathBuf> {
    Ok(PathBuf::from(git(path, &["rev-parse", "--absolute-git-dir"])?).canonicalize()?)
}

fn check_cancel(cancel: &dyn Fn() -> Result<bool>) -> Result<()> {
    ensure!(
        !cancel().context("read integration cancellation state")?,
        "integration cancelled"
    );
    Ok(())
}

fn check_exited(pid: Pid) -> std::io::Result<bool> {
    use nix::libc;
    // SAFETY: waitid writes a siginfo_t for our direct child. Zero initialization
    // makes si_pid zero on a nonblocking wait with no exit event.
    unsafe {
        let mut info: libc::siginfo_t = std::mem::zeroed();
        let flags = libc::WEXITED | libc::WNOHANG | libc::WNOWAIT;
        if libc::waitid(libc::P_PID, pid.as_raw() as libc::id_t, &mut info, flags) == -1 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(info.si_pid() == pid.as_raw())
    }
}

pub(crate) const MAX_CHECK_LOG: u64 = 16 * 1024 * 1024;

fn log_header(nonce: u128) -> String {
    format!("Qiao check {nonce:032x}\n")
}

type RecordCheck<'a> = dyn Fn(&Path, u32, &CheckLogIdentity) -> Result<()> + 'a;

struct StepLog {
    file: fs::File,
    identity: CheckLogIdentity,
}

impl StepLog {
    fn create(log: &Path) -> Result<Self> {
        let mut file = OpenOptions::new()
            .append(true)
            .create_new(true)
            .mode(0o600)
            .open(log)?;
        let meta = file.metadata()?;
        let identity = CheckLogIdentity {
            path: log.to_owned(),
            device: meta.dev(),
            inode: meta.ino(),
            nonce: qiao_protocol::crypto::random_u128()?,
        };
        file.write_all(log_header(identity.nonce).as_bytes())?;
        Ok(Self { file, identity })
    }
}

fn run_check_step(
    output: &mut StepLog,
    path: &Path,
    name: &str,
    is_test: bool,
    check: &[String],
    timeouts: ExecutionTimeouts,
    extra_env: &[(String, Option<PathBuf>)],
    cancel: &dyn Fn() -> Result<bool>,
    record: &RecordCheck<'_>,
) -> Result<()> {
    run_check_exit(
        output,
        path,
        name,
        is_test,
        check,
        timeouts,
        extra_env,
        cancel,
        Some(record),
    )?;
    Ok(())
}

fn run_check_exit(
    output: &mut StepLog,
    path: &Path,
    name: &str,
    is_test: bool,
    check: &[String],
    timeouts: ExecutionTimeouts,
    extra_env: &[(String, Option<PathBuf>)],
    cancel: &dyn Fn() -> Result<bool>,
    record: Option<&RecordCheck<'_>>,
) -> Result<std::process::ExitStatus> {
    check_cancel(cancel)?;
    let file = &mut output.file;
    let identity = &output.identity;
    let log = &identity.path;
    let command_failure = |message: String| -> anyhow::Error {
        if is_test {
            crate::adversarial_review::FailedCheck(message).into()
        } else {
            anyhow::Error::msg(message)
        }
    };
    writeln!(file, "Command {}", serde_json::to_string(check)?)?;
    writeln!(file, "=== {name} ===")?;
    // EOF means the worker died before authorizing the check. exec preserves the
    // recorded process identity. The operator's command is always passed as argv.
    // Resolve leading dashes so exec cannot consume the name as an option.
    // The dot protects trailing newlines from command substitution.
    const GATE: &str = r#"
IFS= read -r permit && [ "$permit" = start ] || exit 125
case "$1" in
    -*) program=$(command -v -- "$1" && printf .) || exit 127
        program=${program%??}
        case "$program" in -*) program=./$program ;; esac
        shift
        set -- "$program" "$@"
        ;;
esac
exec "$@" </dev/null
"#;
    let mut command = if record.is_some() {
        let mut cmd = local_command("/bin/sh");
        cmd.args(["-c", GATE, "qiao-check"])
            .args(check)
            .stdin(Stdio::piped());
        cmd
    } else {
        // Spawn the Red command directly: an exec failure is never a test exit code.
        let mut cmd = local_command(&check[0]);
        cmd.args(&check[1..]).stdin(Stdio::null());
        cmd
    };
    command
        .env(
            "PATH",
            crate::checks::executable_path(
                std::env::var_os("PATH").as_deref(),
                std::env::var_os("HOME").as_deref().map(Path::new),
            )?,
        )
        .current_dir(path)
        .stdout(file.try_clone()?)
        .stderr(file.try_clone()?);
    for (key, value) in extra_env {
        if let Some(value) = value {
            command.env(key, value);
        } else {
            command.env_remove(key);
        }
    }
    #[cfg(target_os = "linux")]
    // SAFETY: setsid is async-signal-safe and does not allocate.
    unsafe {
        command.pre_exec(|| {
            nix::unistd::setsid()
                .map(|_| ())
                .map_err(std::io::Error::from)
        });
    }
    #[cfg(not(target_os = "linux"))]
    command.process_group(0);
    let mut child = command
        .spawn()
        .with_context(|| format!("start check; log {}", log.display()))?;
    let pgid = Pid::from_raw(child.id() as i32);
    let mut last_log_len = file.metadata()?.len();
    let outcome = (|| {
        if let Some(record) = record {
            record(path, child.id(), identity).context("record integration check process")?;
            check_cancel(cancel)?;
            child
                .stdin
                .take()
                .context("missing integration check gate")?
                .write_all(b"start\n")
                .context("release integration check")?;
        }
        let start = Instant::now();
        let mut last_activity = start;
        loop {
            check_cancel(cancel)?;
            let exited = check_exited(pgid)?;
            let log_len = file.metadata()?.len();
            ensure!(
                log_len <= MAX_CHECK_LOG,
                "check exceeded log size limit ({MAX_CHECK_LOG} bytes)"
            );
            if log_len > last_log_len {
                last_log_len = log_len;
                last_activity = Instant::now();
            }
            if exited {
                return Ok(());
            }
            let now = Instant::now();
            if now.duration_since(start) >= timeouts.wall {
                return Err(command_failure(format!(
                    "check timed out after {:.1}s (wall-time timeout limit)",
                    timeouts.wall.as_secs_f32()
                )));
            }
            if let Some(idle) = timeouts.idle
                && now.duration_since(last_activity) >= idle
            {
                return Err(command_failure(format!(
                    "check timed out after {:.1}s without output (idle timeout limit)",
                    idle.as_secs_f32()
                )));
            }
            thread::sleep(Duration::from_millis(25));
        }
    })();
    drop(child.stdin.take());
    // Keep the leader unreaped until after group cleanup to reserve its PID.
    // If waitid cannot confirm ownership, try_wait can still prove a live child.
    let reaped = (|| -> Result<_> {
        if check_exited(pgid).is_err()
            && let Some(status) = child.try_wait()?
        {
            return Ok(status);
        }
        if killpg(pgid, Signal::SIGKILL).is_err() && child.try_wait()?.is_none() {
            child.kill()?;
        }
        Ok(child.wait()?)
    })();
    if file.metadata()?.len() > MAX_CHECK_LOG {
        file.set_len(MAX_CHECK_LOG)?;
    }
    match outcome.and(reaped) {
        Ok(status) => {
            writeln!(file, "\nExit {status}")?;
            if record.is_some() && !status.success() {
                check_cancel(cancel)?;
                return Err(command_failure(format!(
                    "check failed ({status}); log {}",
                    log.display()
                )));
            }
            check_cancel(cancel)?;
            Ok(status)
        }
        Err(error) => {
            writeln!(file, "\nCheck stopped: {error:#}")?;
            Err(error).with_context(|| format!("check stopped; log {}", log.display()))
        }
    }
}

#[cfg(test)]
fn check_command(
    path: &Path,
    log: &Path,
    check: &[String],
    timeouts: ExecutionTimeouts,
    env: &[(String, Option<PathBuf>)],
    cancel: &dyn Fn() -> Result<bool>,
    record: &RecordCheck<'_>,
) -> Result<()> {
    run_check_step(
        &mut StepLog::create(log)?,
        path,
        "check",
        true,
        check,
        timeouts,
        env,
        cancel,
        record,
    )
}

#[cfg(test)]
pub fn integrate(
    source: &Project,
    path: &Path,
    changes: &[Change],
    check: &[String],
) -> Result<Change> {
    integrate_cancellable(source, path, changes, check, &|| Ok(false), &|_, _, _| {
        Ok(())
    })
}

#[cfg(test)]
pub fn integrate_cancellable(
    source: &Project,
    path: &Path,
    changes: &[Change],
    check: &[String],
    cancel: &dyn Fn() -> Result<bool>,
    record: &RecordCheck<'_>,
) -> Result<Change> {
    integrate_cancellable_with_options(
        source,
        path,
        changes,
        check,
        IntegrateOptions::default(),
        &|_| Ok(()),
        cancel,
        record,
    )
}

pub fn integrate_cancellable_with_options(
    source: &Project,
    path: &Path,
    changes: &[Change],
    check: &[String],
    options: IntegrateOptions<'_>,
    created: &dyn Fn(&Path) -> Result<()>,
    cancel: &dyn Fn() -> Result<bool>,
    record: &RecordCheck<'_>,
) -> Result<Change> {
    integrate_with_worktree(
        source,
        || {
            let path = worktree(source, path)?;
            created(&path)?;
            Ok(path)
        },
        changes,
        check,
        options,
        cancel,
        record,
    )
}

pub(crate) fn integrate_with_worktree(
    source: &Project,
    prepare: impl FnOnce() -> Result<PathBuf>,
    changes: &[Change],
    check: &[String],
    options: IntegrateOptions<'_>,
    cancel: &dyn Fn() -> Result<bool>,
    record: &RecordCheck<'_>,
) -> Result<Change> {
    check_cancel(cancel)?;
    ensure!(!changes.is_empty(), "no worker candidates to integrate");
    ensure!(
        options.check_mode != crate::CheckMode::Custom
            || !options.steps.is_empty()
            || check.first().is_some_and(|c| !c.is_empty()),
        "provide a test command and its arguments"
    );
    for candidate in changes {
        check_cancel(cancel)?;
        check_candidate(source, candidate, false)?;
    }
    check_cancel(cancel)?;
    let path = prepare()?;
    for candidate in changes {
        check_cancel(cancel)?;
        merge_commit(&path, &candidate.commit)
            .with_context(|| format!("integration worktree retained at {}", path.display()))?;
    }
    let head = git(&path, &["rev-parse", "HEAD"])?;
    ensure_included(source, &head, changes)?;
    verify_worktree(source, path, &head, check, options, cancel, record)
}

/// Run the same checks and bind the same kind of evidence for an integration or a replay.
pub(crate) fn verify_worktree(
    source: &Project,
    path: PathBuf,
    expected: &str,
    check: &[String],
    mut options: IntegrateOptions<'_>,
    cancel: &dyn Fn() -> Result<bool>,
    record: &RecordCheck<'_>,
) -> Result<Change> {
    let ai_only = options.check_mode == crate::CheckMode::AiReviewOnly;
    if ai_only {
        // Store the effective recipe for delivery and replay, including only steps that ran.
        options.steps = &[];
        options.setup = None;
        options.visual = None;
    }
    let steps = options.steps;
    let command = if ai_only {
        Vec::new()
    } else if !check.is_empty() {
        CheckCommand::normalize_argv(check)
    } else if steps.is_empty() {
        ensure!(
            options.check_mode != crate::CheckMode::Custom,
            "missing custom integration check"
        );
        crate::checks::detect(&path)?.unwrap_or_default()
    } else {
        Vec::new()
    };
    let integrity_only = command.is_empty() && steps.is_empty();
    let summary = if ai_only {
        crate::checks::AI_ONLY.to_owned()
    } else if integrity_only {
        crate::checks::NO_TESTS.to_owned()
    } else if !command.is_empty() {
        format!(
            "集成检查通过：{}",
            qiao_protocol::redaction::scrub_diagnostic(&serde_json::to_string(&command)?)
        )
    } else {
        format!(
            "集成检查通过：{}",
            steps
                .iter()
                .map(|step| step.name.as_str())
                .collect::<Vec<_>>()
                .join("、")
        )
    };
    let git_dir = admin(&path)?;
    let log = git_dir.join("qiao-check.log");
    let mut candidate = change(source, path.clone(), &summary, Some(log.clone()))?;

    ensure!(
        candidate.commit == expected,
        "integration HEAD changed before checking"
    );
    check_candidate(source, &candidate, !integrity_only)?;
    if integrity_only {
        // Traverse the immutable tree and verify that its file objects are available.
        let root = source.git_root()?;
        let tree = qiao_core::frozen_git::tree_of(root, expected)?;
        qiao_core::frozen_git::entries(root, &tree).context("cannot read the merged Git tree")?;
    }
    let mut output = StepLog::create(&log)?;
    let setup = options.setup.cloned().unwrap_or_default();
    let mapped = configured_cache_env(&setup, source, &path, options.build_cache_dir)?;
    let mut execute = |cwd: &Path,
                       name: &str,
                       is_test: bool,
                       argv: &[String],
                       timeouts,
                       out: Option<&Path>|
     -> Result<()> {
        let mut env = check_cache_env(
            source,
            cwd,
            argv,
            options.build_cache_dir,
            options.cargo_target_dir.as_deref(),
            &mapped,
        )?;
        if let Some(dir) = out {
            env.push(("QIAO_SNAPSHOT_DIR".into(), Some(dir.to_owned())));
        }
        // All steps share the integration attempt's log and process record.
        run_check_step(
            &mut output,
            cwd,
            name,
            is_test,
            argv,
            timeouts,
            &env,
            cancel,
            &|_, pid, log| record(&path, pid, log),
        )
        .with_context(|| format!("step {name} failed"))
    };
    if let Some(command) = &setup.command {
        execute(
            &path,
            "worktree setup",
            false,
            &command.argv(),
            options.timeouts,
            None,
        )?;
    }
    if command.is_empty() {
        for step in steps {
            let timeouts = ExecutionTimeouts {
                idle: step
                    .idle_timeout_secs
                    .map(Duration::from_secs)
                    .or(options.timeouts.idle),
                wall: step
                    .wall_timeout_secs
                    .map(Duration::from_secs)
                    .unwrap_or(options.timeouts.wall),
            };
            execute(
                &path,
                &step.name,
                true,
                &step.command.argv(),
                timeouts,
                None,
            )?;
        }
    } else {
        execute(&path, "check", true, &command, options.timeouts, None)?;
    }
    let captures = if let Some(gate) = options.visual {
        crate::visual_gate::capture(
            gate,
            &candidate,
            options.build_cache_dir,
            options.setup,
            cancel,
            |cwd, name, argv, out| execute(cwd, name, false, argv, options.timeouts, out),
        )?
    } else {
        Default::default()
    };
    // Reject checks that change HEAD, modify tracked files, or alter the index.
    // Untracked temporary test artifacts are never included in the pinned candidate
    // commit and are noted at the end of qiao-check.log.
    let (_, untracked) = check_candidate(source, &candidate, !integrity_only)?;
    if integrity_only {
        writeln!(output.file, "{summary}")?;
    }
    if !untracked.is_empty() {
        let mut file = OpenOptions::new().append(true).open(&log)?;
        const MAX_LISTED: usize = 20;
        let listed: Vec<&str> = untracked
            .iter()
            .take(MAX_LISTED)
            .map(String::as_str)
            .collect();
        let extra = untracked.len().saturating_sub(listed.len());
        if extra > 0 {
            writeln!(
                file,
                "Note: ignored {} untracked test artifact(s) not included in candidate commit: {} (+{} more)",
                untracked.len(),
                listed.join(", "),
                extra
            )?;
        } else {
            writeln!(
                file,
                "Note: ignored {} untracked test artifact(s) not included in candidate commit: {}",
                untracked.len(),
                listed.join(", ")
            )?;
        }
    }
    check_cancel(cancel)?;
    let mut evidence = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(git_dir.join("qiao-integration.json"))?;
    serde_json::to_writer(&mut evidence, &candidate)?;
    evidence.sync_all()?;
    candidate.verification = Some(qiao_core::review_evidence::Verification {
        recipe: serde_json::to_string(&crate::delivery_ext::Checks::effective(&command, &options))?,
        sha256: crate::delivery_ext::log_hash(qiao_core::snapshot_read::open_bound_check_log(
            source,
            &output.identity,
        )?)?,
        log: output.identity,
        pairs: captures.pairs,
    });
    candidate.artifacts = captures.directory;
    Ok(candidate)
}

const REVIEW_LIMIT: usize = 256 * 1024;

#[derive(Debug, Serialize)]
pub struct ReviewArtifacts {
    pub diff: String,
    pub diff_truncated: bool,
    pub check_log: Option<String>,
    pub log_truncated: bool,
}

fn read_limited(reader: impl Read) -> Result<(String, bool)> {
    let mut bytes = Vec::new();
    reader
        .take(REVIEW_LIMIT as u64 + 1)
        .read_to_end(&mut bytes)?;
    let mut text = String::from_utf8_lossy(&bytes[..bytes.len().min(REVIEW_LIMIT)]).into_owned();
    let truncated = bytes.len() > REVIEW_LIMIT || text.len() > REVIEW_LIMIT;
    text.truncate(text.floor_char_boundary(REVIEW_LIMIT.min(text.len())));
    Ok((text, truncated))
}

fn open_evidence(path: &Path) -> Result<fs::File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.nlink() == 1 && meta.permissions().mode() & 0o077 == 0,
        "evidence must be an owner-private regular file"
    );
    Ok(file)
}

fn verified_log(source: &Project, path: &Path, commit: &str) -> Result<fs::File> {
    let log = admin(path)?.join("qiao-check.log");
    qiao_core::snapshot_read::open_verified_integration_log(source, path, commit, &log)
}

pub fn review_artifacts(source: &Project, candidate: &Change) -> Result<ReviewArtifacts> {
    let (path, _) = check_candidate(source, candidate, candidate.check_log.is_some())?;
    let (check_log, log_truncated) = match &candidate.check_log {
        Some(stored) => {
            ensure!(
                *stored == admin(&path)?.join("qiao-check.log"),
                "unexpected integration log location"
            );
            let (content, truncated) =
                read_limited(verified_log(source, &path, &candidate.commit)?)?;
            (Some(content), truncated)
        }
        None => (None, false),
    };
    let mut child = git_command(
        &path,
        &[
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            &source.base,
            &candidate.commit,
            "--",
        ],
    )
    .stdout(Stdio::piped())
    .stderr(Stdio::null())
    .spawn()
    .context("start Git diff")?;
    let read = read_limited(child.stdout.take().expect("requested a pipe"));
    if !matches!(&read, Ok((_, false))) {
        let _ = child.kill();
    }
    let status = child.wait()?;
    let (diff, diff_truncated) = read?;
    ensure!(
        diff_truncated || status.success(),
        "Git diff failed ({status})"
    );
    Ok(ReviewArtifacts {
        diff,
        diff_truncated,
        check_log,
        log_truncated,
    })
}

pub(crate) fn tested_candidate(source: &Project, candidate: &Change, expect: &str) -> Result<()> {
    oid(expect)?;
    ensure!(
        expect == candidate.commit,
        "approval hash differs from the candidate"
    );
    let (path, _) = check_candidate(source, candidate, true)?;
    ensure!(
        candidate.check_log.as_deref() == Some(&admin(&path)?.join("qiao-check.log")),
        "expected the tested integration candidate"
    );
    verified_log(source, &path, expect)?;
    Ok(())
}

pub fn export_patch(source: &Project, candidate: &Change, writer: &mut impl Write) -> Result<()> {
    tested_candidate(source, candidate, &candidate.commit)?;
    let mut child = git_command(
        source.git_root()?,
        &[
            "diff",
            "--binary",
            "--full-index",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--no-relative",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            "--submodule=short",
            "--ignore-submodules=none",
            &source.base,
            &candidate.commit,
            "--",
        ],
    )
    .stdout(Stdio::piped())
    .spawn()
    .context("start Git patch export")?;
    let copied = std::io::copy(&mut child.stdout.take().expect("requested a pipe"), writer);
    if copied.is_err() {
        let _ = child.kill();
    }
    let status = child.wait()?;
    copied?;
    ensure!(status.success(), "Git patch export failed ({status})");
    Ok(())
}

pub fn validate_delivery_options(root: &Path, options: &DeliveryOptions) -> Result<()> {
    ensure!(
        !matches!(options.mode, DeliveryMode::Apply | DeliveryMode::Export)
            && options.target_dir.is_none(),
        "folder delivery requires an ordinary folder project"
    );
    if let Some(name) = &options.target_branch {
        ensure!(
            options.mode != DeliveryMode::FfOnly,
            "--target-branch requires branch or squash mode"
        );
        ensure!(
            !name.starts_with("refs/")
                && git(root, &["check-ref-format", "--branch", name])? == *name,
            "expected a literal short Git branch name"
        );
    }
    if let Some(message) = &options.message {
        ensure!(
            options.mode == DeliveryMode::Squash,
            "--message requires squash mode"
        );
        ensure!(
            !message.trim().is_empty() && !message.contains('\0'),
            "expected a nonempty Git commit message"
        );
    }
    Ok(())
}

pub fn prepare_delivery(
    source: &Project,
    candidate: &Change,
    expect: &str,
    options: &DeliveryOptions,
) -> Result<Option<DeliveryReceipt>> {
    tested_candidate(source, candidate, expect)?;
    if options.mode == DeliveryMode::FfOnly {
        let dest = Destination::resolve(source, expect, options, None)?;
        dest.check_move(source, dest.tip(source)?.as_deref())?;
        return Ok(None);
    }
    let target_branch = match &options.target_branch {
        Some(name) => name.clone(),
        None => branch(&source.root)?
            .as_deref()
            .and_then(|r| r.strip_prefix("refs/heads/"))
            .context("squash requires a checked-out branch or --target-branch")?
            .to_owned(),
    };
    let delivered_commit = if options.mode == DeliveryMode::Squash {
        let tree = git(
            &source.root,
            &["rev-parse", "--verify", &format!("{expect}^{{tree}}")],
        )?;
        let default_message = format!("Apply Qiao candidate {}", &expect[..12]);
        git(
            &source.root,
            &[
                "commit-tree",
                &tree,
                "-p",
                &source.base,
                "-m",
                options.message.as_deref().unwrap_or(&default_message),
            ],
        )?
    } else {
        expect.to_owned()
    };
    let receipt = DeliveryReceipt {
        mode: options.mode,
        target_dir: None,
        rollback_dir: None,
        target_branch,
        delivered_commit,
    };
    let dest = Destination::resolve(source, expect, options, Some(&receipt))?;
    dest.check_move(source, dest.tip(source)?.as_deref())?;
    Ok(Some(receipt))
}

fn checkout_head(source: &Project, target: &str) -> Result<String> {
    let current = project(&source.root)?;
    ensure!(
        current.root == source.root && current.branch.as_deref() == Some(target),
        "approval paused: target is not the pinned branch and checkout"
    );
    Ok(current.base)
}

fn ref_tip(root: &Path, target: &str) -> Result<Option<String>> {
    ensure!(
        !run_git(root, &["symbolic-ref", "--quiet", target])?
            .status
            .success(),
        "delivery target must be a direct branch"
    );
    let output = run_git(root, &["rev-parse", "--verify", "--quiet", target])?;
    match output.status.code() {
        Some(0) => {
            // On a case-insensitive filesystem rev-parse and update-ref may both
            // resolve MAIN to main, including when main is checked out. Require
            // the actual ref spelling before treating its tip as replaceable.
            let matches = git_bytes(root, &["for-each-ref", "--format=%(refname)", target])?;
            ensure!(
                matches
                    .split(|b| *b == b'\n')
                    .any(|r| r == target.as_bytes()),
                "delivery target {target} aliases a differently named ref"
            );
            let tip = String::from_utf8(output.stdout)?.trim_end().to_owned();
            oid(&tip)?;
            Ok(Some(tip))
        }
        Some(1) => Ok(None),
        _ => bail!("cannot read target branch {target}"),
    }
}

fn branch_in_use(root: &Path, reference: &str) -> Result<bool> {
    let trees = git_bytes(root, &["worktree", "list", "--porcelain", "-z"])?;
    let entry = format!("branch {reference}");
    if trees
        .split(|b| *b == 0)
        .any(|field| field == entry.as_bytes())
    {
        return Ok(true);
    }
    // An unborn branch has no ref to enumerate yet. Honor the repository's
    // filesystem case rules before creating a spelling variant under its HEAD.
    if trees
        .split(|b| *b == 0)
        .any(|field| field.eq_ignore_ascii_case(entry.as_bytes()))
        && git(
            root,
            &[
                "config",
                "--type=bool",
                "--default=false",
                "--get",
                "core.ignoreCase",
            ],
        )? == "true"
    {
        return Ok(true);
    }

    // Rebase and bisect detach HEAD while reserving a branch. Include the
    // original checkout and linked worktree admin directories, even if moved.
    let reserved = |dir: &Path| -> Result<bool> {
        for (file, name) in [
            ("rebase-merge/head-name", reference),
            ("rebase-merge/update-refs", reference),
            ("rebase-apply/head-name", reference),
            ("BISECT_START", reference.trim_start_matches("refs/heads/")),
        ] {
            match qiao_sys::fs_private::read_regular_bounded(&dir.join(file), 1024 * 1024) {
                Ok(bytes)
                    if bytes
                        .split(|b| *b == b'\n')
                        .any(|line| line == name.as_bytes()) =>
                {
                    return Ok(true);
                }
                Ok(_) => (),
                Err(e)
                    if e.downcast_ref::<std::io::Error>()
                        .is_some_and(|e| e.kind() == ErrorKind::NotFound) =>
                {
                    ()
                }
                Err(e) => return Err(e),
            }
        }
        Ok(false)
    };
    let common = common_dir(root)?;
    if reserved(&common)? {
        return Ok(true);
    }
    match fs::read_dir(common.join("worktrees")) {
        Ok(dirs) => {
            for dir in dirs {
                let dir = dir?;
                if dir.file_type()?.is_dir() && reserved(&dir.path())? {
                    return Ok(true);
                }
            }
        }
        Err(e) if e.kind() == ErrorKind::NotFound => (),
        Err(e) => return Err(e.into()),
    }
    Ok(false)
}

struct Destination<'a> {
    reference: String,
    commit: &'a str,
    checkout: bool,
}

impl<'a> Destination<'a> {
    fn resolve(
        source: &Project,
        expect: &'a str,
        options: &DeliveryOptions,
        receipt: Option<&'a DeliveryReceipt>,
    ) -> Result<Self> {
        let (reference, commit) = match receipt {
            Some(r) => (
                format!("refs/heads/{}", r.target_branch),
                r.delivered_commit.as_str(),
            ),
            None => (
                source
                    .branch
                    .clone()
                    .context("ff-only requires a pinned branch")?,
                expect,
            ),
        };
        let checkout = options.mode == DeliveryMode::FfOnly
            || (options.mode == DeliveryMode::Squash
                && (options.target_branch.is_none()
                    || branch(&source.root)?.as_ref() == Some(&reference)));
        Ok(Self {
            reference,
            commit,
            checkout,
        })
    }

    fn tip(&self, source: &Project) -> Result<Option<String>> {
        if self.checkout {
            checkout_head(source, &self.reference).map(Some)
        } else {
            ref_tip(&source.root, &self.reference)
        }
    }

    fn check_move(&self, source: &Project, head: Option<&str>) -> Result<()> {
        let Self {
            reference,
            commit,
            checkout,
        } = self;
        if *checkout {
            ensure!(
                head == Some(source.base.as_str()) || head == Some(*commit),
                "target is neither baseline {} nor delivery commit {commit}",
                source.base
            );
            clean(&source.root)?;
        } else if head != Some(*commit) {
            ensure!(
                !branch_in_use(&source.root, reference)?,
                "delivery target {reference} is in use by a worktree"
            );
            if let Some(old) = head {
                ensure!(
                    is_ancestor(&source.root, old, commit)?,
                    "delivery would overwrite commits on {reference}"
                );
            }
        }
        Ok(())
    }

    fn update(&self, source: &Project, head: Option<&str>) -> Result<()> {
        self.check_move(source, head)?;
        if head == Some(self.commit) {
            return Ok(());
        }
        if self.checkout {
            ensure!(
                self.tip(source)?.as_deref() == head,
                "checkout changed during approval"
            );
            git(
                &source.root,
                &["merge", "--ff-only", "--no-overwrite-ignore", self.commit],
            )?;
        } else {
            // Compare and swap the previous tip, including an absent branch.
            let absent = "0".repeat(self.commit.len());
            git(
                &source.root,
                &[
                    "update-ref",
                    "--no-deref",
                    "-m",
                    "Qiao approval",
                    &self.reference,
                    self.commit,
                    head.unwrap_or(&absent),
                ],
            )?;
        }
        Ok(())
    }
}

pub fn deliver(
    source: &Project,
    candidate: &Change,
    expect: &str,
    options: &DeliveryOptions,
    receipt: Option<&DeliveryReceipt>,
    recovering: bool,
) -> Result<()> {
    let dest = Destination::resolve(source, expect, options, receipt)?;
    let head = dest.tip(source)?;
    if !(recovering && head.as_deref() == Some(dest.commit)) {
        tested_candidate(source, candidate, expect)?;
        dest.update(source, head.as_deref())
            .map_err(|e| anyhow::anyhow!("approval paused in applying: {e:#}"))?;
    }
    ensure!(
        dest.tip(source)?.as_deref() == Some(dest.commit),
        "target changed during approval; leaving approval applying"
    );
    Ok(())
}

#[cfg(test)]
pub fn approve(source: &Project, candidate: &Change, expect: &str) -> Result<()> {
    deliver(
        source,
        candidate,
        expect,
        &DeliveryOptions::default(),
        None,
        false,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Result<(tempfile::TempDir, Project)> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("source");
        fs::create_dir(&root)?;
        git(&root, &["init", "-b", "main"])?;
        fs::write(root.join("base"), "v1\n")?;
        git(&root, &["add", "base"])?;
        git(&root, &["commit", "-m", "Baseline"])?;
        Ok((temp, project(&root)?))
    }

    #[test]
    fn gui_path_reaches_setup_and_integration_check_processes() -> Result<()> {
        // Launch this fixture with an isolated environment, independent of other test threads.
        if std::env::var_os("QIAO_TEST_GUI_CHECK_CHILD").is_none() {
            let home = tempfile::tempdir()?;
            for (bin, tool) in [
                (".cargo/bin", "qiao-test-check"),
                (".local/bin", "qiao-test-setup"),
            ] {
                let dir = home.path().join(bin);
                fs::create_dir_all(&dir)?;
                let file = dir.join(tool);
                fs::write(&file, format!("#!/bin/sh\necho launched-{tool}\n"))?;
                fs::set_permissions(&file, fs::Permissions::from_mode(0o700))?;
            }
            let out = Command::new(std::env::current_exe()?)
                .args([
                    "--exact",
                    "git::tests::gui_path_reaches_setup_and_integration_check_processes",
                ])
                .env("QIAO_TEST_GUI_CHECK_CHILD", "1")
                .env("HOME", home.path())
                .env("PATH", "/usr/bin:/bin")
                .output()?;
            assert!(
                out.status.success(),
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            return Ok(());
        }
        let (tmp, source) = fixture()?;
        let worker = worktree(&source, &tmp.path().join("worker"))?;
        let setup = crate::config::WorktreeSetup {
            command: Some(CheckCommand::Argv(vec!["qiao-test-setup".into()])),
            ..Default::default()
        };
        setup_worktree(&setup, &source, &worker, None, &[], &|| Ok(false))?;
        let log = fs::read_to_string(admin(&worker)?.join("qiao-setup.log"))?;
        assert!(log.lines().any(|l| l == "launched-qiao-test-setup"));
        let change = capture(&source, &worker, "ready")?;
        let merged = integrate(
            &source,
            &tmp.path().join("merged"),
            &[change],
            &["qiao-test-check".into()],
        )?;
        let log = review_artifacts(&source, &merged)?.check_log.unwrap();
        assert!(log.lines().any(|l| l == "launched-qiao-test-check"));
        Ok(())
    }

    #[test]
    fn integration_modes_use_the_merged_tree_and_identify_the_check_in_evidence() -> Result<()> {
        use crate::CheckMode;
        let (tmp, source) = fixture()?;
        let worker = worktree(&source, &tmp.path().join("worker"))?;
        let plain = capture(&source, &worker, "plain project")?;
        let run = |name: &str, candidate: &Change, mode, check: &[String]| {
            integrate_cancellable_with_options(
                &source,
                &tmp.path().join(name),
                std::slice::from_ref(candidate),
                check,
                IntegrateOptions {
                    check_mode: mode,
                    ..Default::default()
                },
                &|_| Ok(()),
                &|| Ok(false),
                &|_, _, _| Ok(()),
            )
        };
        let fallback = run("fallback", &plain, CheckMode::Auto, &[])?;
        assert_eq!(fallback.summary, crate::checks::NO_TESTS);
        assert!(
            review_artifacts(&source, &fallback)?
                .check_log
                .unwrap()
                .lines()
                .any(|l| l == fallback.summary)
        );
        assert!(run("custom-empty", &plain, CheckMode::Custom, &[]).is_err());

        // Only the merged candidate contains this manifest. Its test must really fail.
        fs::write(
            worker.join("Cargo.toml"),
            "[workspace]\n[package]\nname='probe'\nversion='0.1.0'\n",
        )?;
        fs::create_dir(worker.join("src"))?;
        fs::write(
            worker.join("src/lib.rs"),
            "#[test] fn regression() { assert!(false); }\n",
        )?;
        let broken = capture(&source, &worker, "failing suite")?;
        let error = run("autodetect", &broken, CheckMode::Auto, &[]).unwrap_err();
        assert!(error.is::<crate::adversarial_review::FailedCheck>());
        let failure_log =
            fs::read_to_string(admin(&tmp.path().join("autodetect"))?.join("qiao-check.log"))?;
        assert!(
            failure_log.contains(r#"Command ["cargo","test","--offline"]"#),
            "{failure_log}"
        );
        assert!(
            failure_log.contains("regression ... FAILED"),
            "{failure_log}"
        );

        let ai = integrate_cancellable_with_options(
            &source,
            &tmp.path().join("ai"),
            std::slice::from_ref(&broken),
            &["false".into()],
            IntegrateOptions {
                check_mode: CheckMode::AiReviewOnly,
                steps: &[serde_json::from_value(
                    serde_json::json!({"name":"suite","command":"false"}),
                )?],
                setup: Some(&crate::config::WorktreeSetup {
                    command: Some(CheckCommand::Shell("false".into())),
                    ..Default::default()
                }),
                visual: Some(crate::visual_gate::Gate {
                    db: tmp.path(),
                    task: 1,
                    attempt: 1,
                    settings: &crate::visual_gate::Options {
                        preview_command: Some(vec!["false".into()]),
                        ..Default::default()
                    },
                }),
                ..Default::default()
            },
            &|_| Ok(()),
            &|| Ok(false),
            &|_, _, _| bail!("AI-only launched a script"),
        )?;
        let log = review_artifacts(&source, &ai)?.check_log.unwrap();
        assert_eq!(ai.summary, crate::checks::AI_ONLY);
        assert!(log.lines().any(|l| l == ai.summary));
        assert!(!log.contains("Command "));
        let recipe: crate::delivery_ext::Checks =
            serde_json::from_str(&ai.verification.unwrap().recipe)?;
        assert_eq!(recipe.check_mode, CheckMode::AiReviewOnly);
        assert!(recipe.command.is_empty() && recipe.steps.is_empty() && recipe.setup.is_none());
        assert_eq!(recipe.visual, Default::default());

        let script = "cd src && test -f lib.rs && echo explicit-ok";
        for (name, mode) in [("explicit", CheckMode::Auto), ("custom", CheckMode::Custom)] {
            let checked = run(name, &broken, mode, &[script.into()])?;
            let log = review_artifacts(&source, &checked)?.check_log.unwrap();
            assert!(log.lines().any(|l| l == "explicit-ok"));
            assert!(checked.summary.contains("explicit-ok"));
            assert!(!log.contains("cargo"));
        }
        assert!(!source.root.join("Cargo.toml").exists());
        Ok(())
    }

    #[test]
    fn empty_retry_cleanup_checks_owner_head_index_and_untracked_files() -> Result<()> {
        let (temp, project) = fixture()?;
        let inbox = qiao_core::Inbox::open(&temp.path().join("run.sqlite"))?;
        let task = inbox.enqueue("codex", "work")?;
        let tree = worktree(&project, &temp.path().join("attempt"))?;
        bind_owner(&inbox, task.id, &tree)?;
        let cleanup = || {
            remove_untouched_worktree(
                &project,
                inbox.database_path()?,
                task.id,
                &tree,
                &project.base,
            )
        };
        assert!(
            remove_untouched_worktree(
                &project,
                inbox.database_path()?,
                task.id + 1,
                &tree,
                &project.base
            )
            .is_err()
        );
        fs::write(tree.join("base"), "edit")?;
        assert!(!cleanup()?);
        git(&tree, &["add", "base"])?;
        assert!(!cleanup()?);
        git(&tree, &["reset", "--hard", "HEAD"])?;
        fs::write(tree.join("partial"), "untracked")?;
        assert!(!cleanup()?);
        fs::write(common_dir(&tree)?.join("info/exclude"), "partial\n")?;
        assert!(!cleanup()?);
        fs::remove_file(tree.join("partial"))?;
        git(&tree, &["commit", "--allow-empty", "-m", "worker commit"])?;
        assert!(!cleanup()?);
        git(&tree, &["reset", "--hard", &project.base])?;
        assert!(cleanup()?);
        assert!(!tree.exists());
        assert!(
            !git(&project.root, &["worktree", "list", "--porcelain"])?
                .contains(tree.to_str().unwrap())
        );
        Ok(())
    }

    #[test]
    fn parallel_candidates_must_pass_combined_check_before_approval() -> Result<()> {
        let (temp, source) = fixture()?;
        assert!(worktree(&source, &source.root.join("nested")).is_err());
        let mut changes = vec![];
        for name in ["frontend", "backend"] {
            let path = worktree(&source, &temp.path().join(name))?;
            assert!(worktree(&source, &path).is_err());
            fs::write(path.join(name), name)?;
            changes.push(capture(&source, &path, name)?);
        }
        assert!(capture(&source, &source.root, "invalid").is_err());
        assert!(approve(&source, &changes[0], &changes[0].commit).is_err());
        assert!(!source.root.join("frontend").exists());
        let check = [
            "/bin/sh".into(),
            "-c".into(),
            "test -f frontend && test -f backend".into(),
        ];
        let merged = integrate(&source, &temp.path().join("integration"), &changes, &check)?;
        assert!(merged.diffstat.contains("frontend"));
        assert!(merged.check_log.as_ref().unwrap().is_file());
        assert!(approve(&source, &merged, &source.base).is_err());
        fs::write(source.root.join("local"), "unsaved")?;
        assert!(approve(&source, &merged, &merged.commit).is_err());
        assert_eq!(fs::read_to_string(source.root.join("local"))?, "unsaved");
        fs::remove_file(source.root.join("local"))?;
        git(&source.root, &["switch", "-c", "other"])?;
        assert!(approve(&source, &merged, &merged.commit).is_err());
        git(&source.root, &["switch", "main"])?;
        approve(&source, &merged, &merged.commit)?;
        approve(&source, &merged, &merged.commit)?;
        assert_eq!(git(&source.root, &["rev-parse", "HEAD"])?, merged.commit);
        assert!(source.root.join("frontend").is_file() && source.root.join("backend").is_file());
        Ok(())
    }

    #[test]
    fn failed_checks_and_conflicts_preserve_main_and_inspection_worktrees() -> Result<()> {
        let (temp, source) = fixture()?;
        let mut changes = vec![];
        for name in ["one", "two"] {
            let path = worktree(&source, &temp.path().join(name))?;
            fs::write(path.join("base"), name)?;
            changes.push(capture(&source, &path, name)?);
        }
        let failed = temp.path().join("failed");
        let check_error =
            integrate(&source, &failed, &changes[..1], &["/usr/bin/false".into()]).unwrap_err();
        assert!(check_error.is::<crate::adversarial_review::FailedCheck>());
        let log = admin(&failed)?.join("qiao-check.log");
        assert!(fs::read_to_string(log)?.contains("Exit"));
        assert!(!admin(&failed)?.join("qiao-integration.json").exists());
        let conflict = temp.path().join("conflict");
        let merge_error =
            integrate(&source, &conflict, &changes, &["/usr/bin/true".into()]).unwrap_err();
        assert!(merge_error.is::<qiao_core::retry::MergeConflict>());
        assert!(!merge_error.is::<crate::adversarial_review::FailedCheck>());
        assert!(git(&conflict, &["status", "--porcelain"])?.contains("UU base"));
        let coding = temp.path().join("coding-conflict");
        let err =
            worktree_with_inputs(&source, &coding, Some(&changes[0]), &changes[1..]).unwrap_err();
        assert!(err.to_string().contains(path_arg(&coding.canonicalize()?)?));
        assert!(git(&coding, &["status", "--porcelain"])?.contains("UU base"));
        assert_eq!(project(&source.root)?, source);
        Ok(())
    }

    #[test]
    fn cancelled_or_unobservable_checks_kill_helpers_and_keep_no_approval_evidence() -> Result<()> {
        let (tmp, source) = fixture()?;
        let worker = worktree(&source, &tmp.path().join("worker"))?;
        let changes = [capture(&source, &worker, "ready")?];
        let cmd = [
            "/bin/sh".into(),
            "-c".into(),
            "(sleep 0.7; touch surviving-helper) & touch started; sleep 2".into(),
        ];
        let unopened = tmp.path().join("unopened");
        assert!(
            integrate_cancellable(
                &source,
                &unopened,
                &changes,
                &cmd,
                &|| Ok(true),
                &|_, _, _| Ok(())
            )
            .is_err()
        );
        assert!(!unopened.exists());
        for (label, read_error) in [("cancel", false), ("lost-db", true)] {
            let dir = tmp.path().join(label);
            let error = integrate_cancellable(
                &source,
                &dir,
                &changes,
                &cmd,
                &|| {
                    if !dir.join("started").exists() {
                        return Ok(false);
                    }
                    ensure!(!read_error, "database unavailable");
                    Ok(true)
                },
                &|_, _, _| Ok(()),
            )
            .unwrap_err();
            let reason = if read_error {
                "database unavailable"
            } else {
                "cancelled"
            };
            assert!(format!("{error:#}").contains(reason));
            assert!(fs::read_to_string(admin(&dir)?.join("qiao-check.log"))?.contains(reason));
            assert!(!admin(&dir)?.join("qiao-integration.json").exists());
        }
        thread::sleep(Duration::from_millis(800));
        assert!(!tmp.path().join("cancel/surviving-helper").exists());
        assert!(!tmp.path().join("lost-db/surviving-helper").exists());
        Ok(())
    }

    #[test]
    fn registration_failure_reaps_check_before_operator_code_runs() -> Result<()> {
        let (tmp, source) = fixture()?;
        let worker = worktree(&source, &tmp.path().join("worker"))?;
        let changes = [capture(&source, &worker, "ready")?];
        let dir = tmp.path().join("integration");
        let pid = std::cell::Cell::new(None);
        let error = integrate_cancellable(
            &source,
            &dir,
            &changes,
            &["/usr/bin/touch".into(), "operator-ran".into()],
            &|| Ok(false),
            &|cwd, id, _| {
                assert_eq!(cwd, dir.canonicalize()?);
                pid.set(Some(Pid::from_raw(id as i32)));
                bail!("registration unavailable")
            },
        )
        .unwrap_err();
        assert!(format!("{error:#}").contains("registration unavailable"));
        assert_eq!(
            nix::sys::signal::kill(pid.get().unwrap(), None),
            Err(nix::errno::Errno::ESRCH)
        );
        assert!(!dir.join("operator-ran").exists());
        let git_dir = admin(&dir)?;
        assert!(
            fs::read_to_string(git_dir.join("qiao-check.log"))?
                .contains("registration unavailable")
        );
        assert!(!git_dir.join("qiao-integration.json").exists());
        Ok(())
    }

    #[test]
    fn check_gate_preserves_literal_arguments_and_null_stdin() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let bin = tmp.path().join("-bin");
        fs::create_dir(&bin)?;
        let script = bin.join("check");
        fs::write(
            &script,
            r#"test "$#" = 3 && test "$1" = "" && test "$2" = '$(touch injected); *' && test "$3" = '-x' && ! read -r line
"#,
        )?;
        fs::set_permissions(&script, fs::Permissions::from_mode(0o700))?;
        check_command(
            tmp.path(),
            &tmp.path().join("log"),
            &[
                "-bin/check".into(),
                "".into(),
                "$(touch injected); *".into(),
                "-x".into(),
            ],
            ExecutionTimeouts::wall_only(Duration::from_secs(3)),
            &[],
            &|| Ok(false),
            &|_, _, _| Ok(()),
        )?;
        assert!(!tmp.path().join("injected").exists());
        assert!(
            check_command(
                tmp.path(),
                &tmp.path().join("missing"),
                &["-c".into()],
                ExecutionTimeouts::wall_only(Duration::from_secs(3)),
                &[],
                &|| Ok(false),
                &|_, _, _| Ok(())
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn check_log_binding_survives_git_pointer_edits_and_rejects_replacement() -> Result<()> {
        use qiao_core::{retry::CheckLogAttempt, snapshot_read::open_bound_check_log};
        let (tmp, source) = fixture()?;
        let worker = worktree(&source, &tmp.path().join("worker"))?;
        let change = capture(&source, &worker, "ready")?;
        let ident = std::cell::RefCell::new(None);
        let tree = tmp.path().join("check");
        let result = integrate_cancellable(
            &source,
            &tree,
            &[change],
            &["/bin/echo".into(), "passed".into()],
            &|| Ok(false),
            &|_, _, log| {
                ident.replace(Some(log.clone()));
                Ok(())
            },
        )?;
        let ident = ident.into_inner().unwrap();
        let legacy = CheckLogAttempt {
            status: "completed".into(),
            log: None,
            legacy_result: Some(serde_json::to_string(&result)?),
        };
        assert!(legacy.open(&source)?.is_none());
        let original = fs::read_to_string(&ident.path)?;
        let git_file = fs::read(tree.join(".git"))?;
        fs::copy(worker.join(".git"), tree.join(".git"))?;
        let mut contents = String::new();
        open_bound_check_log(&source, &ident)?.read_to_string(&mut contents)?;
        assert_eq!(contents, original);
        assert!(legacy.open(&source).is_err());
        fs::write(tree.join(".git"), git_file)?;

        let other = ident.path.with_extension("other");
        fs::rename(&ident.path, &other)?;
        std::os::unix::fs::symlink(&other, &ident.path)?;
        assert!(open_bound_check_log(&source, &ident).is_err());
        fs::remove_file(&ident.path)?;
        fs::hard_link(&other, &ident.path)?;
        assert!(open_bound_check_log(&source, &ident).is_err());
        fs::remove_file(&ident.path)?;
        fs::copy(&other, &ident.path)?;
        assert!(open_bound_check_log(&source, &ident).is_err());
        fs::rename(other, &ident.path)?;
        let (_, historical) = original.split_once('\n').unwrap();
        fs::write(&ident.path, historical)?;
        assert!(open_bound_check_log(&source, &ident).is_err()); // same inode, different check
        let mut contents = String::new();
        legacy
            .open(&source)?
            .unwrap()
            .read_to_string(&mut contents)?;
        assert_eq!(contents, historical);
        Ok(())
    }

    #[test]
    fn bounded_verified_artifacts_come_from_git_and_its_private_admin_directory() -> Result<()> {
        let (tmp, source) = fixture()?;
        let worker = worktree(&source, &tmp.path().join("worker"))?;
        fs::write(
            worker.join("change.txt"),
            "sample line\n".repeat(REVIEW_LIMIT / 4),
        )?;
        let stored = capture(&source, &worker, "worker summary only")?;
        let worker_review = review_artifacts(&source, &stored)?;
        assert!(worker_review.diff.contains("diff --git a/change.txt"));
        assert!(worker_review.diff_truncated && worker_review.diff.len() <= REVIEW_LIMIT);
        assert!(worker_review.check_log.is_none() && !worker_review.log_truncated);
        let candidate = integrate(
            &source,
            &tmp.path().join("test"),
            &[stored],
            &["/bin/echo".into(), "test passed".into()],
        )?;
        let good = review_artifacts(&source, &candidate)?;
        assert!(good.check_log.unwrap().contains("test passed") && !good.log_truncated);
        let log = candidate.check_log.clone().unwrap();
        let mut file = OpenOptions::new().append(true).open(&log)?;
        file.write_all(&vec![b'x'; REVIEW_LIMIT])?;
        let long = review_artifacts(&source, &candidate)?;
        assert!(long.log_truncated && long.check_log.unwrap().len() == REVIEW_LIMIT);
        let mut changed = candidate;
        changed.check_log = Some(source.root.join("outside"));
        assert!(review_artifacts(&source, &changed).is_err());
        changed.check_log = Some(log.clone());
        fs::rename(&log, log.with_extension("saved"))?;
        std::os::unix::fs::symlink(log.with_extension("saved"), &log)?;
        assert!(review_artifacts(&source, &changed).is_err());
        assert!(approve(&source, &changed, &changed.commit).is_err());
        Ok(())
    }

    #[test]
    fn revision_uses_pinned_previous_commit_even_after_removing_its_old_worktree() -> Result<()> {
        let (tmp, source) = fixture()?;
        let first = worktree(&source, &tmp.path().join("first"))?;
        fs::write(first.join("version-one"), "first change")?;
        let prev = capture(&source, &first, "first iteration")?;
        git(&source.root, &["worktree", "remove", path_arg(&first)?])?;
        let revision = worktree_from_change(&source, &tmp.path().join("revision"), &prev)?;
        assert_eq!(git(&revision, &["rev-parse", "HEAD"])?, prev.commit);
        fs::write(revision.join("version-two"), "second change")?;
        let change = capture(&source, &revision, "revised")?;
        assert_eq!(change.project.base, source.base);
        assert!(change.diffstat.contains("version-one") && change.diffstat.contains("version-two"));
        let (_other_repo, other) = fixture()?;
        assert!(worktree_from_change(&other, &tmp.path().join("wrong-repo"), &prev).is_err());
        Ok(())
    }

    #[test]
    fn managed_capture_requires_new_changes_against_frozen_input_and_its_own_worktree() -> Result<()>
    {
        let (tmp, source) = fixture()?;
        let upstream = worktree(&source, &tmp.path().join("upstream"))?;
        fs::write(upstream.join("upstream.txt"), "inherited")?;
        let upstream_change = capture(&source, &upstream, "upstream applied")?;
        let here = ManagedTree::create(
            &source,
            &tmp.path().join("managed"),
            upstream_change.commit.clone(),
        )?;
        assert!(here.path.is_absolute());
        assert!(here.capture(&source, "upstream alone is not work").is_err());

        let original = fs::read(here.path.join(".git"))?;
        fs::copy(upstream.join(".git"), here.path.join(".git"))?;
        assert!(here.capture(&source, "another worktree").is_err());
        fs::write(here.path.join(".git"), original)?;

        fs::write(here.path.join("new.txt"), "real edit")?;
        let captured = here.capture(&source, "real action")?;
        ensure_included(&source, &captured.commit, &[upstream_change])?;
        assert!(captured.diffstat.contains("new.txt"));
        assert!(!source.root.join("new.txt").exists());
        assert_eq!(
            captured.commit,
            here.capture(&source, "real action")?.commit
        );
        assert_eq!(project(&source.root)?, source);
        Ok(())
    }

    #[test]
    fn dependent_workers_keep_their_previous_changes_and_new_upstream_commits() -> Result<()> {
        let (tmp, source) = fixture()?;
        let upstream = worktree(&source, &tmp.path().join("upstream"))?;
        fs::write(upstream.join("contract"), "one")?;
        let a1 = capture(&source, &upstream, "interface one")?;
        let worker = worktree_with_inputs(
            &source,
            &tmp.path().join("worker"),
            None,
            std::slice::from_ref(&a1),
        )?;
        assert_eq!(fs::read_to_string(worker.join("contract"))?, "one");
        fs::write(worker.join("implementation"), "kept")?;
        let b1 = capture(&source, &worker, "implementation")?;

        let revision = worktree_from_change(&source, &tmp.path().join("upstream-next"), &a1)?;
        fs::write(revision.join("contract"), "two")?;
        let a2 = capture(&source, &revision, "interface two")?;
        // Results supply immutable commit IDs even if the old upstream checkout is gone.
        git(&source.root, &["worktree", "remove", path_arg(&revision)?])?;
        let inputs = [a2, a1];
        let dest = tmp.path().join("worker-next");
        let next = worktree_with_inputs(&source, &dest, Some(&b1), &inputs)?;
        assert_eq!(fs::read_to_string(next.join("contract"))?, "two");
        assert_eq!(fs::read_to_string(next.join("implementation"))?, "kept");
        assert!(is_ancestor(&next, &b1.commit, "HEAD")?);
        assert!(is_ancestor(&next, &inputs[0].commit, "HEAD")?);
        clean(&next)?;
        assert_eq!(project(&source.root)?, source);
        assert!(!source.root.join("contract").exists());

        let (_other_repo, other) = fixture()?;
        let invalid = tmp.path().join("invalid");
        assert!(worktree_with_inputs(&other, &invalid, None, &inputs).is_err());
        assert!(!invalid.exists());
        Ok(())
    }

    #[test]
    fn absent_and_non_commit_inputs_are_rejected_before_creating_a_worktree() -> Result<()> {
        let (tmp, source) = fixture()?;
        let worker = worktree(&source, &tmp.path().join("worker"))?;
        let mut input = capture(&source, &worker, "saved")?;
        git(
            &source.root,
            &["tag", "-a", "annotation", "-m", "points at the baseline"],
        )?;
        let dest = tmp.path().join("next");
        for invalid in [
            "f".repeat(source.base.len()),
            git(&source.root, &["rev-parse", "refs/tags/annotation"])?,
        ] {
            input.commit = invalid;
            assert!(
                worktree_with_inputs(&source, &dest, None, std::slice::from_ref(&input)).is_err()
            );
            assert!(!dest.exists());
        }
        Ok(())
    }

    #[test]
    fn approval_requires_every_worker_commit_even_after_its_checkout_is_removed() -> Result<()> {
        let (tmp, source) = fixture()?;
        let mut workers = vec![];
        for name in ["upstream", "downstream"] {
            let path = worktree(&source, &tmp.path().join(name))?;
            fs::write(path.join(name), name)?;
            workers.push(capture(&source, &path, name)?);
            git(&source.root, &["worktree", "remove", path_arg(&path)?])?;
        }
        // Older runners could start the downstream worker from the original baseline.
        let rejection = ensure_included(&source, &workers[1].commit, &workers).unwrap_err();
        assert!(rejection.to_string().contains(&workers[0].commit));
        let merged = worktree_with_inputs(&source, &tmp.path().join("combined"), None, &workers)?;
        let candidate = git(&merged, &["rev-parse", "HEAD"])?;
        ensure_included(&source, &candidate, &workers)?;
        Ok(())
    }

    #[test]
    fn check_timeout_keeps_a_log() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let log = temp.path().join("log");
        let start = Instant::now();
        assert!(
            check_command(
                temp.path(),
                &log,
                &["/bin/sleep".into(), "5".into()],
                ExecutionTimeouts::wall_only(Duration::from_millis(60)),
                &[],
                &|| Ok(false),
                &|_, _, _| Ok(())
            )
            .is_err()
        );
        assert!(start.elapsed() < Duration::from_secs(3));
        assert!(fs::read_to_string(log)?.contains("limit"));
        Ok(())
    }

    #[test]
    fn check_command_distinguishes_active_log_growth_idle_timeout_and_wall_timeout() -> Result<()> {
        let temp = tempfile::tempdir()?;

        // Continuous log output beyond idle (200ms) but within wall (3s) passes.
        let active_log = temp.path().join("active.log");
        check_command(
            temp.path(),
            &active_log,
            &[
                "/bin/sh".into(),
                "-c".into(),
                "for i in 1 2 3 4 5 6; do echo tick-$i; sleep 0.08; done".into(),
            ],
            ExecutionTimeouts {
                idle: Some(Duration::from_millis(220)),
                wall: Duration::from_secs(3),
            },
            &[],
            &|| Ok(false),
            &|_, _, _| Ok(()),
        )?;
        assert!(fs::read_to_string(&active_log)?.contains("tick-6"));

        // Silent process exceeding idle (180ms) fails specifically with idle timeout.
        let idle_log = temp.path().join("idle.log");
        let err = check_command(
            temp.path(),
            &idle_log,
            &["/bin/sh".into(), "-c".into(), "echo start; sleep 5".into()],
            ExecutionTimeouts {
                idle: Some(Duration::from_millis(180)),
                wall: Duration::from_secs(5),
            },
            &[],
            &|| Ok(false),
            &|_, _, _| Ok(()),
        )
        .unwrap_err();
        let idle_msg = format!("{err:#}");
        assert!(idle_msg.contains("idle timeout"), "got: {idle_msg}");
        assert!(fs::read_to_string(&idle_log)?.contains("idle timeout"));

        // Noisy process exceeding wall (380ms) fails specifically with wall-time timeout.
        let wall_log = temp.path().join("wall.log");
        let err = check_command(
            temp.path(),
            &wall_log,
            &[
                "/bin/sh".into(),
                "-c".into(),
                "while true; do echo busy; sleep 0.05; done".into(),
            ],
            ExecutionTimeouts {
                idle: Some(Duration::from_millis(250)),
                wall: Duration::from_millis(380),
            },
            &[],
            &|| Ok(false),
            &|_, _, _| Ok(()),
        )
        .unwrap_err();
        let wall_msg = format!("{err:#}");
        assert!(wall_msg.contains("wall-time timeout"), "got: {wall_msg}");
        assert!(fs::read_to_string(&wall_log)?.contains("wall-time timeout"));
        Ok(())
    }

    #[test]
    fn integration_allows_untracked_test_artifacts_and_rejects_tracked_or_head_mutations()
    -> Result<()> {
        let (tmp, source) = fixture()?;
        let worker = worktree(&source, &tmp.path().join("worker"))?;
        fs::write(worker.join("feature.txt"), "hello\n")?;
        let change = capture(&source, &worker, "add feature")?;

        // 1. Untracked temporary files left by test command still pass, stay excluded from
        //    the candidate commit, are noted in qiao-check.log, and remain reviewable/approvable.
        let untracked_tree = tmp.path().join("integration-untracked");
        let candidate = integrate_cancellable(
            &source,
            &untracked_tree,
            std::slice::from_ref(&change),
            &[
                "/bin/sh".into(),
                "-c".into(),
                "mkdir -p tmp-out && echo scratch > tmp-out/test.tmp && echo passed".into(),
            ],
            &|| Ok(false),
            &|_, _, _| Ok(()),
        )?;
        let log_body = fs::read_to_string(candidate.check_log.as_ref().unwrap())?;
        assert!(log_body.contains("ignored 1 untracked test artifact"));
        assert!(log_body.contains("tmp-out/test.tmp"));
        let committed_files = git(
            &untracked_tree,
            &["ls-tree", "-r", "--name-only", &candidate.commit],
        )?;
        assert!(committed_files.lines().any(|l| l == "feature.txt"));
        assert!(!committed_files.contains("test.tmp"));
        let review = review_artifacts(&source, &candidate)?;
        assert!(review.diff.contains("feature.txt"));
        assert!(!review.diff.contains("test.tmp"));

        // 2. Modifying a tracked file must still fail strictly.
        let tracked_tree = tmp.path().join("integration-tracked");
        let err = integrate_cancellable(
            &source,
            &tracked_tree,
            std::slice::from_ref(&change),
            &["/bin/sh".into(), "-c".into(), "echo dirty >> base".into()],
            &|| Ok(false),
            &|_, _, _| Ok(()),
        )
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("tracked or staged"),
            "got: {err:#}"
        );
        assert!(!admin(&tracked_tree)?.join("qiao-integration.json").exists());

        // 3. Staging a new file into the index must still fail strictly.
        let staged_tree = tmp.path().join("integration-staged");
        let err = integrate_cancellable(
            &source,
            &staged_tree,
            std::slice::from_ref(&change),
            &[
                "/bin/sh".into(),
                "-c".into(),
                "echo extra > staged.txt && git add staged.txt".into(),
            ],
            &|| Ok(false),
            &|_, _, _| Ok(()),
        )
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("tracked or staged"),
            "got: {err:#}"
        );

        // 4. Moving HEAD during tests must still fail strictly.
        let head_tree = tmp.path().join("integration-head");
        let err = integrate_cancellable(
            &source,
            &head_tree,
            std::slice::from_ref(&change),
            &[
                "/bin/sh".into(),
                "-c".into(),
                "git -c user.name=T -c user.email=t@t commit --allow-empty -m drift".into(),
            ],
            &|| Ok(false),
            &|_, _, _| Ok(()),
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("HEAD changed"), "got: {err:#}");

        // 5. Approving the untracked-artifact candidate merges only the clean commit into source.
        approve(&source, &candidate, &candidate.commit)?;
        assert!(source.root.join("feature.txt").is_file());
        assert!(!source.root.join("tmp-out").exists());
        Ok(())
    }

    #[test]
    fn integration_injects_private_cargo_cache_and_respects_overrides_and_disable_flag()
    -> Result<()> {
        let (tmp, source) = fixture()?;
        // Add a Cargo.toml in the worker commit so the integration worktree is a Rust project.
        let worker = worktree(&source, &tmp.path().join("worker"))?;
        fs::write(
            worker.join("Cargo.toml"),
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
        )?;
        let change = capture(&source, &worker, "rust crate")?;

        let work_dir = tmp.path().join("work");
        fs::create_dir(&work_dir)?;

        // Disabled via QIAO_DISABLE_BUILD_CACHE=1 returns None.
        assert!(
            resolve_project_cache_dir_with_env(&source, &work_dir, None, Some(OsStr::new("1")))?
                .is_none()
        );

        // Default cache dir is planned as <work_dir>/.qiao-cache/<hash> and created lazily.
        let cache_dir = resolve_project_cache_dir_with_env(&source, &work_dir, None, None)?
            .expect("cache enabled");
        assert!(cache_dir.starts_with(work_dir.join(".qiao-cache")));
        assert!(!cache_dir.starts_with(source.root.canonicalize()?));
        assert!(!cache_dir.exists(), "cache dir should be created lazily");

        // Custom QIAO_CACHE_DIR overrides base while keeping per-project hash isolation and 0700.
        let custom_base = tmp.path().join("custom-cache");
        let custom_cache = resolve_project_cache_dir_with_env(
            &source,
            &work_dir,
            Some(custom_base.as_os_str()),
            None,
        )?
        .expect("custom cache enabled");
        assert!(custom_cache.starts_with(&custom_base));
        let custom_target = prepare_cargo_target_dir(&custom_cache, &source.root, &worker)?;
        assert_eq!(
            fs::metadata(&custom_cache)?.permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(&custom_target)?.permissions().mode() & 0o777,
            0o700
        );

        let observed_target = |name: &str,
                               build_cache_dir: Option<&Path>,
                               outer_target: Option<&OsStr>,
                               command_target: Option<&Path>|
         -> Result<String> {
            let tree = work_dir.join(name);
            let mut check = Vec::new();
            if let Some(target) = command_target {
                check.extend([
                    "/usr/bin/env".to_owned(),
                    format!("CARGO_TARGET_DIR={}", target.display()),
                ]);
            }
            check.extend([
                "/bin/sh".to_owned(),
                "-c".to_owned(),
                r#"printf '%s' "${CARGO_TARGET_DIR-UNSET}" > observed-target"#.to_owned(),
            ]);
            integrate_cancellable_with_options(
                &source,
                &tree,
                std::slice::from_ref(&change),
                &check,
                IntegrateOptions {
                    timeouts: DEFAULT_CHECK_TIMEOUTS,
                    build_cache_dir,
                    cargo_target_dir: outer_target.map(OsStr::to_owned),
                    ..Default::default()
                },
                &|_| Ok(()),
                &|| Ok(false),
                &|_, _, _| Ok(()),
            )?;
            Ok(fs::read_to_string(tree.join("observed-target"))?)
        };

        let outer = tmp.path().join("outer-target");
        assert_eq!(
            observed_target(
                "int-preset",
                Some(&cache_dir),
                Some(outer.as_os_str()),
                None
            )?,
            outer.to_string_lossy()
        );
        let explicit = tmp.path().join("explicit-target");
        assert_eq!(
            observed_target("int-override", Some(&cache_dir), None, Some(&explicit))?,
            explicit.to_string_lossy()
        );
        assert!(!cache_dir.exists(), "overrides must skip cache creation");
        assert_eq!(observed_target("int-disabled", None, None, None)?, "UNSET");

        let observed = PathBuf::from(observed_target("int-auto", Some(&cache_dir), None, None)?);
        let expected_target = cache_dir.join("cargo-target").canonicalize()?;
        assert_eq!(observed, expected_target);
        assert!(!observed.starts_with(source.root.canonicalize()?));
        assert!(!observed.starts_with(work_dir.join("int-auto").canonicalize()?));
        assert_eq!(
            fs::metadata(&cache_dir)?.permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(fs::metadata(&observed)?.permissions().mode() & 0o777, 0o700);

        Ok(())
    }
}
