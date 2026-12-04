//! Open check evidence from the pinned project's Git administration directory.
use crate::{
    frozen_git, pipeline::Project, retry::CheckLogAttempt, state_machine::open_private_regular,
};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::{
    ffi::OsStr,
    fs::{File, OpenOptions},
    io::{Read, Seek},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

pub(super) fn log_directory<'a>(project: &Project, log: &'a Path) -> Result<&'a Path> {
    let dir = log.parent().context("missing check log directory")?;
    let worktrees = frozen_git::common_dir(project.git_root()?)?.join("worktrees");
    ensure!(
        dir.parent() == Some(worktrees.as_path()) && log == dir.join("qiao-check.log"),
        "check log is outside the project's Git worktree administration directory"
    );
    ensure!(
        dir.canonicalize()? == dir,
        "check log directory was redirected"
    );
    Ok(dir)
}

#[derive(Deserialize)]
struct IntegrationRecord {
    project: Project,
    worktree: PathBuf,
    commit: String,
    check_log: Option<PathBuf>,
}

pub fn open_verified_integration_log(
    project: &Project,
    worktree: &Path,
    commit: &str,
    log: &Path,
) -> Result<File> {
    let dir = log_directory(project, log)?;
    let evidence = open_private_regular(
        &dir.join("qiao-integration.json"),
        OpenOptions::new().read(true),
    )
    .context("no private successful integration record")?;
    let mut bytes = Vec::new();
    evidence.take(1024 * 1024 + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= 1024 * 1024,
        "integration evidence is too large"
    );
    let record: IntegrationRecord = serde_json::from_slice(&bytes)?;
    ensure!(
        record.project == *project
            && record.worktree == worktree
            && record.commit == commit
            && record.check_log.as_deref() == Some(log),
        "candidate is missing matching integration evidence"
    );
    open_private_regular(log, OpenOptions::new().read(true))
        .context("open verified integration log")
}

impl CheckLogAttempt {
    pub fn open(&self, project: &Project) -> Result<Option<File>> {
        if let Some(identity) = &self.log {
            return super::open_bound_check_log(project, identity).map(Some);
        }
        let Some(record) = self
            .legacy_result
            .as_deref()
            .and_then(|raw| serde_json::from_str::<IntegrationRecord>(raw).ok())
        else {
            return Ok(None);
        };
        ensure!(
            record.project == *project,
            "integration project differs from this run"
        );
        let Some(log) = &record.check_log else {
            return Ok(None);
        };
        let mut file =
            open_verified_integration_log(project, &record.worktree, &record.commit, log)?;
        let dir = log.parent().context("missing check log directory")?;
        let tree = &record.worktree;
        // Verify both directions of the Git worktree registration before trusting an
        // old log without a recorded nonce. Only the private evidence identified this tree.
        let read_pointer =
            |path: &Path| qiao_sys::fs_private::read_regular_bounded(path, 16 * 1024);
        let backlink = read_pointer(&dir.join("gitdir"))?;
        let gitfile = tree.join(".git");
        ensure!(
            tree.canonicalize()? == *tree
                && dir
                    .join(OsStr::from_bytes(
                        backlink.strip_suffix(b"\n").unwrap_or(&backlink)
                    ))
                    .canonicalize()?
                    == gitfile,
            "Git administrative record belongs to another worktree"
        );
        let pointer = read_pointer(&gitfile)?;
        let path = pointer
            .strip_suffix(b"\n")
            .unwrap_or(&pointer)
            .strip_prefix(b"gitdir: ")
            .context("invalid Git worktree pointer")?;
        ensure!(
            tree.join(OsStr::from_bytes(path)).canonicalize()? == dir,
            "integration worktree was redirected"
        );
        // A new attempt may have the very same worktree and commit. Its nonce-bearing
        // log cannot be evidence for an older attempt.
        let mut prefix = [0; 8];
        if file.read(&mut prefix)? != prefix.len() || &prefix != b"Command " {
            return Ok(None);
        }
        file.rewind()?;
        Ok(Some(file))
    }
}
