use anyhow::{Context, Result, bail, ensure};
use nix::{
    sys::signal::{Signal, killpg},
    unistd::Pid,
};
use qiao_core::{crypto::sha256_hex, pipeline::Project, retry::CheckLogIdentity};
use serde::{Deserialize, Serialize};
use std::{
    ffi::OsStr,
    fs::{self, OpenOptions},
    io::{ErrorKind, Read, Seek, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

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
}

fn local_command(program: &str) -> Command {
    let mut cmd = Command::new(program);
    // A caller running inside a Git hook can inherit an unrelated index or repo.
    for (key, _) in std::env::vars_os() {
        if key.as_encoded_bytes().starts_with(b"GIT_") {
            cmd.env_remove(key);
        }
    }
    cmd
}

fn git_command(root: &Path, args: &[&str]) -> Command {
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
            "user.name=Qiao",
            "-c",
            "user.email=qiao@localhost",
        ])
        .args(args);
    cmd
}

fn run_git(root: &Path, args: &[&str]) -> Result<Output> {
    git_command(root, args).output().context("start local git")
}

fn git(root: &Path, args: &[&str]) -> Result<String> {
    let output = run_git(root, args)?;
    ensure!(
        output.status.success(),
        "git {} at {} failed: {}",
        args[0],
        root.display(),
        String::from_utf8_lossy(&output.stderr).trim_end()
    );
    Ok(String::from_utf8(output.stdout)?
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
    git(Path::new("."), &["rev-parse", "--absolute-git-dir"])
        .map(|dir| PathBuf::from(dir).join("qiao/run.sqlite"))
        .unwrap_or_else(|_| PathBuf::from(".qiao/run.sqlite"))
}

pub fn project(path: &Path) -> Result<Project> {
    let root = PathBuf::from(git(path, &["rev-parse", "--show-toplevel"])?).canonicalize()?;
    let base = git(&root, &["rev-parse", "--verify", "HEAD^{commit}"])?;
    oid(&base)?;
    Ok(Project {
        branch: branch(&root)?,
        root,
        base,
    })
}

fn common_dir(path: &Path) -> Result<PathBuf> {
    Ok(PathBuf::from(git(
        path,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?)
    .canonicalize()?)
}

fn is_ancestor(root: &Path, base: &str, candidate: &str) -> Result<bool> {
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

fn check_ancestor(root: &Path, base: &str, candidate: &str) -> Result<()> {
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

fn validate_commit(source: &Project, commit: &str) -> Result<()> {
    check_ancestor(&source.root, &source.base, commit)?;
    ensure!(
        git(&source.root, &["cat-file", "-t", commit])? == "commit",
        "stored object must be a commit"
    );
    Ok(())
}

pub fn ensure_included(source: &Project, candidate: &str, workers: &[Change]) -> Result<()> {
    validate_commit(source, candidate)?;
    for worker in workers {
        validate_stored_commit(source, worker)?;
        ensure!(
            is_ancestor(&source.root, &worker.commit, candidate)?,
            "tested candidate {candidate} omits upstream worker commit {}",
            worker.commit
        );
    }
    Ok(())
}

pub fn worktree_with_inputs(
    source: &Project,
    path: &Path,
    prior: Option<&Change>,
    ancestors: &[Change],
) -> Result<PathBuf> {
    for change in ancestors {
        validate_stored_commit(source, change)?;
    }
    let path = match prior {
        Some(previous) => worktree_from_change(source, path, previous)?,
        None => worktree(source, path)?,
    };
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
    git(
        path,
        &[
            "merge",
            "--no-edit",
            "--no-gpg-sign",
            "--no-overwrite-ignore",
            commit,
        ],
    )?;
    Ok(())
}

fn worktree_at(source: &Project, path: &Path, commit: &str) -> Result<PathBuf> {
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
        !dest.starts_with(&root),
        "place worktrees outside the source project"
    );
    match dest.symlink_metadata() {
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Ok(_) => bail!("worktree destination already exists: {}", dest.display()),
        Err(e) => return Err(e.into()),
    }
    oid(commit)?;
    git(
        &root,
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
        common_dir(&path)? == common_dir(&source.root)?,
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
    })
}

pub fn capture(source: &Project, path: &Path, summary: &str) -> Result<Change> {
    let path = scratch(source, path)?;
    capture_changes(source, path, summary, None)
}

fn capture_changes(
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

fn directory_identity(path: &Path) -> Result<(u64, u64)> {
    let metadata = fs::symlink_metadata(path)?;
    ensure!(metadata.is_dir(), "expected original worktree directory");
    Ok((metadata.dev(), metadata.ino()))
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

    pub fn capture(&self, source: &Project, summary: &str) -> Result<Change> {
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
        capture_changes(source, path, summary, Some(&self.base))
    }
}

fn check_candidate(source: &Project, candidate: &Change) -> Result<PathBuf> {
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
    clean(&path)?;
    Ok(path)
}

fn admin(path: &Path) -> Result<PathBuf> {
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

fn check_command(
    path: &Path,
    log: &Path,
    check: &[String],
    timeout: Duration,
    cancel: &dyn Fn() -> Result<bool>,
    record: &RecordCheck<'_>,
) -> Result<()> {
    check_cancel(cancel)?;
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
    writeln!(file, "Command {}", serde_json::to_string(check)?)?;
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
    let mut command = local_command("/bin/sh");
    command
        .args(["-c", GATE, "qiao-check"])
        .args(check)
        .current_dir(path)
        .stdin(Stdio::piped())
        .stdout(file.try_clone()?)
        .stderr(file.try_clone()?);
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
    let start = Instant::now();
    let outcome = (|| {
        record(path, child.id(), &identity).context("record integration check process")?;
        check_cancel(cancel)?;
        child
            .stdin
            .take()
            .context("missing integration check gate")?
            .write_all(b"start\n")
            .context("release integration check")?;
        loop {
            check_cancel(cancel)?;
            let exited = check_exited(pgid)?;
            ensure!(
                file.metadata()?.len() <= MAX_CHECK_LOG && (exited || start.elapsed() < timeout),
                "check exceeded its time or log size limit"
            );
            if exited {
                return Ok(());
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
            ensure!(
                status.success(),
                "check failed ({status}); log {}",
                log.display()
            );
            check_cancel(cancel)
        }
        Err(error) => {
            writeln!(file, "\nCheck stopped: {error:#}")?;
            Err(error).with_context(|| format!("check stopped; log {}", log.display()))
        }
    }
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

pub fn integrate_cancellable(
    source: &Project,
    path: &Path,
    changes: &[Change],
    check: &[String],
    cancel: &dyn Fn() -> Result<bool>,
    record: &RecordCheck<'_>,
) -> Result<Change> {
    check_cancel(cancel)?;
    ensure!(!changes.is_empty(), "no worker candidates to integrate");
    ensure!(
        check.first().is_some_and(|c| !c.is_empty()),
        "provide a test command and its arguments"
    );
    for candidate in changes {
        check_cancel(cancel)?;
        check_candidate(source, candidate)?;
    }
    check_cancel(cancel)?;
    let path = worktree(source, path)?;
    for candidate in changes {
        check_cancel(cancel)?;
        merge_commit(&path, &candidate.commit)
            .with_context(|| format!("integration worktree retained at {}", path.display()))?;
    }
    let git_dir = admin(&path)?;
    let log = git_dir.join("qiao-check.log");
    let candidate = change(
        source,
        path.clone(),
        "Combined worker changes passed the operator check",
        Some(log.clone()),
    )?;
    check_command(&path, &log, check, Duration::from_secs(120), cancel, record)?;
    // Reject checks that change the candidate or leave material out of the reviewed tree.
    check_candidate(source, &candidate)?;
    check_cancel(cancel)?;
    let mut evidence = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(git_dir.join("qiao-integration.json"))?;
    serde_json::to_writer(&mut evidence, &candidate)?;
    evidence.sync_all()?;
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
    let dir = admin(path)?;
    verified_log_in(source, path, commit, &dir)
}

fn verified_log_in(source: &Project, path: &Path, commit: &str, dir: &Path) -> Result<fs::File> {
    let evidence = open_evidence(&dir.join("qiao-integration.json"))
        .context("no private successful integration record")?;
    ensure!(
        evidence.metadata()?.len() <= 1024 * 1024,
        "integration evidence is too large"
    );
    #[derive(Deserialize)]
    struct Verified {
        project: Project,
        worktree: PathBuf,
        commit: String,
        check_log: Option<PathBuf>,
    }
    let verified: Verified = serde_json::from_reader(evidence)?;
    let log = dir.join("qiao-check.log");
    ensure!(
        verified.project == *source
            && verified.worktree == path
            && verified.commit == commit
            && verified.check_log.as_deref() == Some(log.as_path()),
        "candidate is missing matching integration evidence"
    );
    open_evidence(&log).context("open verified integration log")
}

fn check_log_directory(source: &Project, log: &Path) -> Result<PathBuf> {
    let dir = log.parent().context("missing check log directory")?;
    let worktrees = common_dir(&source.root)?.join("worktrees");
    ensure!(
        dir.parent() == Some(worktrees.as_path()) && log == dir.join("qiao-check.log"),
        "check log is outside the project's Git worktree administration directory"
    );
    ensure!(
        dir.canonicalize()? == dir,
        "check log directory was redirected"
    );
    Ok(dir.to_owned())
}

pub(super) fn bound_check_log(source: &Project, identity: &CheckLogIdentity) -> Result<fs::File> {
    qiao_core::snapshot_read::open_bound_check_log(source, identity)
}

pub(super) fn legacy_check_log(source: &Project, change: &Change) -> Result<Option<fs::File>> {
    ensure!(
        &change.project == source,
        "integration project differs from this run"
    );
    let Some(path) = &change.check_log else {
        return Ok(None);
    };
    let dir = check_log_directory(source, path)?;
    ensure!(
        change.worktree.canonicalize()? == change.worktree && admin(&change.worktree)? == dir,
        "integration worktree was redirected"
    );
    let link = OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(dir.join("gitdir"))?;
    ensure!(link.metadata()?.is_file(), "invalid Git worktree backlink");
    let mut backlink = Vec::new();
    link.take(16 * 1024 + 1).read_to_end(&mut backlink)?;
    ensure!(backlink.len() <= 16 * 1024, "invalid Git worktree backlink");
    let backlink = OsStr::from_bytes(backlink.strip_suffix(b"\n").unwrap_or(&backlink));
    ensure!(
        dir.join(backlink).canonicalize()? == change.worktree.join(".git"),
        "Git administrative record belongs to another worktree"
    );
    let mut file = verified_log_in(source, &change.worktree, &change.commit, &dir)?;
    // A new run at the same path may have exactly the same candidate commit.
    // Its nonce-bearing log cannot belong to an attempt from an older worker.
    let mut prefix = [0; 8];
    if file.read(&mut prefix)? != prefix.len() || &prefix != b"Command " {
        return Ok(None);
    }
    file.rewind()?;
    Ok(Some(file))
}

pub fn review_artifacts(source: &Project, candidate: &Change) -> Result<ReviewArtifacts> {
    let path = check_candidate(source, candidate)?;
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

/// Only the pinned checkout and branch can witness an approval, even if a
/// different branch or a detached HEAD happens to point at the same commit.
pub fn approval_head(source: &Project) -> Result<String> {
    let current = project(&source.root)?;
    ensure!(
        source.branch.is_some() && current.branch == source.branch && current.root == source.root,
        "approval paused: target is not the pinned branch and checkout"
    );
    Ok(current.base)
}

pub fn approve(source: &Project, candidate: &Change, expect: &str) -> Result<()> {
    oid(expect)?;
    ensure!(
        expect == candidate.commit,
        "approval hash differs from the candidate"
    );
    let path = check_candidate(source, candidate)?;
    verified_log(source, &path, expect)?;
    clean(&source.root)?;
    let head = approval_head(source)?;
    if head != expect {
        ensure!(
            head == source.base,
            "approval paused: target HEAD {head} is neither baseline {} nor candidate {expect}",
            source.base
        );
        git(
            &source.root,
            &["merge", "--ff-only", "--no-overwrite-ignore", expect],
        )?;
    }
    ensure!(
        approval_head(source)? == expect,
        "target HEAD changed during approval; leaving approval applying"
    );
    Ok(())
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
        assert!(integrate(&source, &failed, &changes[..1], &["/usr/bin/false".into()]).is_err());
        let log = admin(&failed)?.join("qiao-check.log");
        assert!(fs::read_to_string(log)?.contains("Exit"));
        assert!(!admin(&failed)?.join("qiao-integration.json").exists());
        let conflict = temp.path().join("conflict");
        assert!(integrate(&source, &conflict, &changes, &["/usr/bin/true".into()]).is_err());
        assert!(git(&conflict, &["status", "--porcelain"])?.contains("UU base"));
        let coding = temp.path().join("coding-conflict");
        let err =
            worktree_with_inputs(&source, &coding, Some(&changes[0]), &changes[1..]).unwrap_err();
        assert!(err.to_string().contains(path_arg(&coding)?));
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
            Duration::from_secs(3),
            &|| Ok(false),
            &|_, _, _| Ok(()),
        )?;
        assert!(!tmp.path().join("injected").exists());
        assert!(
            check_command(
                tmp.path(),
                &tmp.path().join("missing"),
                &["-c".into()],
                Duration::from_secs(3),
                &|| Ok(false),
                &|_, _, _| Ok(())
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn check_log_binding_survives_git_pointer_edits_and_rejects_replacement() -> Result<()> {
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
        assert!(legacy_check_log(&source, &result)?.is_none());
        let original = fs::read_to_string(&ident.path)?;
        let git_file = fs::read(tree.join(".git"))?;
        fs::copy(worker.join(".git"), tree.join(".git"))?;
        let mut contents = String::new();
        bound_check_log(&source, &ident)?.read_to_string(&mut contents)?;
        assert_eq!(contents, original);
        assert!(legacy_check_log(&source, &result).is_err());
        fs::write(tree.join(".git"), git_file)?;

        let other = ident.path.with_extension("other");
        fs::rename(&ident.path, &other)?;
        std::os::unix::fs::symlink(&other, &ident.path)?;
        assert!(bound_check_log(&source, &ident).is_err());
        fs::remove_file(&ident.path)?;
        fs::hard_link(&other, &ident.path)?;
        assert!(bound_check_log(&source, &ident).is_err());
        fs::remove_file(&ident.path)?;
        fs::copy(&other, &ident.path)?;
        assert!(bound_check_log(&source, &ident).is_err());
        fs::rename(other, &ident.path)?;
        let (_, historical) = original.split_once('\n').unwrap();
        fs::write(&ident.path, historical)?;
        assert!(bound_check_log(&source, &ident).is_err()); // same inode, different check
        let mut contents = String::new();
        legacy_check_log(&source, &result)?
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
                Duration::from_millis(60),
                &|| Ok(false),
                &|_, _, _| Ok(())
            )
            .is_err()
        );
        assert!(start.elapsed() < Duration::from_secs(3));
        assert!(fs::read_to_string(log)?.contains("limit"));
        Ok(())
    }
}
