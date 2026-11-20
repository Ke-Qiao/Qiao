use anyhow::{Context, Result, bail, ensure};
use nix::{
    sys::signal::{Signal, killpg},
    unistd::Pid,
};
use qiao_core::pipeline::Project;
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, OpenOptions},
    io::{ErrorKind, Write},
    os::unix::{fs::OpenOptionsExt, process::CommandExt},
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

fn run_git(root: &Path, args: &[&str]) -> Result<Output> {
    local_command("git")
        .current_dir(root)
        .stdin(Stdio::null())
        .env("GIT_TERMINAL_PROMPT", "0")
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
        .args(args)
        .output()
        .context("start local git")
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

fn check_ancestor(root: &Path, base: &str, candidate: &str) -> Result<()> {
    oid(base)?;
    oid(candidate)?;
    ensure!(
        run_git(root, &["merge-base", "--is-ancestor", base, candidate])?
            .status
            .success(),
        "candidate {candidate} does not descend from {base}"
    );
    Ok(())
}

pub fn worktree(source: &Project, path: &Path) -> Result<PathBuf> {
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
    oid(&source.base)?;
    git(
        &root,
        &[
            "worktree",
            "add",
            "--detach",
            "--",
            path_arg(&dest)?,
            &source.base,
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
        fs::File::open(admin(&path)?.join("qiao-origin.json"))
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
    git(&path, &["add", "-A", "--", "."])?;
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

fn check_command(path: &Path, log: &Path, check: &[String], timeout: Duration) -> Result<()> {
    const MAX_LOG: u64 = 16 * 1024 * 1024;
    let mut file = OpenOptions::new()
        .append(true)
        .create_new(true)
        .mode(0o600)
        .open(log)?;
    writeln!(file, "Command {}", serde_json::to_string(check)?)?;
    let mut child = local_command(&check[0])
        .args(&check[1..])
        .current_dir(path)
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(file.try_clone()?)
        .stderr(file.try_clone()?)
        .spawn()
        .with_context(|| format!("start check; log {}", log.display()))?;
    let pgid = Pid::from_raw(child.id() as i32);
    let start = Instant::now();
    loop {
        let status = child.try_wait()?;
        if file.metadata()?.len() > MAX_LOG || (status.is_none() && start.elapsed() >= timeout) {
            let _ = killpg(pgid, Signal::SIGKILL);
            let _ = child.wait();
            if file.metadata()?.len() > MAX_LOG {
                file.set_len(MAX_LOG)?;
            }
            writeln!(file, "\nCheck exceeded its time or log size limit")?;
            bail!(
                "check exceeded its time or log size limit; log {}",
                log.display()
            );
        }
        if let Some(status) = status {
            // A check may leave background helpers running after the parent exits.
            let _ = killpg(pgid, Signal::SIGKILL);
            writeln!(file, "\nExit {status}")?;
            ensure!(
                status.success(),
                "check failed ({status}); log {}",
                log.display()
            );
            return Ok(());
        }
        thread::sleep(Duration::from_millis(25));
    }
}

pub fn integrate(
    source: &Project,
    path: &Path,
    changes: &[Change],
    check: &[String],
) -> Result<Change> {
    ensure!(!changes.is_empty(), "no worker candidates to integrate");
    ensure!(
        check.first().is_some_and(|c| !c.is_empty()),
        "provide a test command and its arguments"
    );
    for candidate in changes {
        check_candidate(source, candidate)?;
    }
    let path = worktree(source, path)?;
    for candidate in changes {
        git(
            &path,
            &[
                "merge",
                "--no-edit",
                "--no-gpg-sign",
                "--no-overwrite-ignore",
                &candidate.commit,
            ],
        )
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
    check_command(&path, &log, check, Duration::from_secs(120))?;
    // Reject checks that change the candidate or leave material out of the reviewed tree.
    check_candidate(source, &candidate)?;
    let mut evidence = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(git_dir.join("qiao-integration.json"))?;
    serde_json::to_writer(&mut evidence, &candidate)?;
    evidence.sync_all()?;
    Ok(candidate)
}

pub fn approve(source: &Project, candidate: &Change, expect: &str) -> Result<()> {
    oid(expect)?;
    ensure!(
        expect == candidate.commit,
        "approval hash differs from the candidate"
    );
    let path = check_candidate(source, candidate)?;
    let git_dir = admin(&path)?;
    let verified: Change = serde_json::from_reader(
        fs::File::open(git_dir.join("qiao-integration.json"))
            .context("this candidate has no successful integration check")?,
    )?;
    let log = git_dir.join("qiao-check.log");
    ensure!(
        verified.project == *source
            && verified.worktree == path
            && verified.commit == expect
            && verified.check_log.as_deref() == Some(log.as_path())
            && log.is_file(),
        "candidate is missing matching integration evidence"
    );
    let current = project(&source.root)?;
    ensure!(
        source.branch.is_some()
            && current.branch == source.branch
            && current.root == source.root
            && (current.base == source.base || current.base == expect),
        "target branch or baseline changed; re-integrate and review"
    );
    clean(&source.root)?;
    if current.base == expect {
        return Ok(());
    }
    git(
        &source.root,
        &["merge", "--ff-only", "--no-overwrite-ignore", expect],
    )?;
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
        assert_eq!(project(&source.root)?, source);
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
                Duration::from_millis(60)
            )
            .is_err()
        );
        assert!(start.elapsed() < Duration::from_secs(3));
        assert!(fs::read_to_string(log)?.contains("limit"));
        Ok(())
    }
}
