use crate::{background, git, project_for, runner};
use anyhow::{Context, Result, ensure};
use qiao_core::{Inbox, Task, pipeline::Pipeline};
use std::{collections::BTreeMap, path::Path};

pub fn existing(db: &Path) -> Result<Inbox> {
    ensure!(db.is_file(), "select an existing run database");
    Inbox::open(db)
}

pub fn submit(
    db: &Path,
    flow: &Pipeline,
    request: &str,
    project: Option<&Path>,
) -> Result<BTreeMap<String, i64>> {
    ensure!(
        project.is_some()
            || !flow
                .nodes
                .iter()
                .any(|n| matches!(n.agent.as_str(), "codex" | "claude" | "integrator")),
        "provide a project to pin a Git baseline for native pipeline workers"
    );
    let pinned = project.map(git::project).transpose()?;
    Inbox::open(db)?.submit_pipeline(flow, request, pinned.as_ref())
}

pub fn start(
    db: &Path,
    path: &Path,
    dir: &Path,
    check: &[String],
) -> Result<background::DriverStatus> {
    let inbox = existing(db)?;
    let project = project_for(&inbox, path)?;
    ensure!(
        matches!(inbox.snapshot()?.status, "pending" | "running"),
        "run is not ready to start; inspect its status"
    );
    let dir = runner::prepare(&inbox, &project, dir, check)?;
    background::start(db, &project.root, &dir, check)
}

#[derive(serde::Serialize)]
pub struct Review {
    task_id: i64,
    attempt: u32,
    commit: String,
    #[serde(flatten)]
    artifacts: git::ReviewArtifacts,
}

pub fn review(db: &Path, id: i64) -> Result<Review> {
    let (project, record, attempt) = Inbox::open_read_only(db)?.review_candidate(id)?;
    let change: git::Change =
        serde_json::from_str(record.result.as_deref().context("no candidate result")?)
            .context("task has no Git candidate")?;
    let artifacts = git::review_artifacts(&project, &change)?;
    Ok(Review {
        task_id: id,
        attempt,
        commit: change.commit,
        artifacts,
    })
}

pub fn revise(db: &Path, id: i64, attempt: u32, feedback: &str) -> Result<Task> {
    existing(db)?.revise_checked(id, attempt, feedback, |pinned| {
        ensure!(
            git::project(&pinned.root)? == *pinned,
            "target branch or baseline changed; submit a new pipeline"
        );
        Ok(())
    })
}

pub fn approve(db: &Path, path: &Path, id: i64, expect: &str) -> Result<()> {
    let mut inbox = existing(db)?;
    let project = project_for(&inbox, path)?;
    inbox.approve_review(id, expect, |record| {
        let change =
            serde_json::from_str(record.result.as_deref().context("no integration result")?)?;
        let workers = Inbox::open_read_only(db)?
            .coding_ancestors(id)?
            .into_iter()
            .map(|task| -> Result<git::Change> {
                Ok(serde_json::from_str(
                    task.result
                        .as_deref()
                        .context("missing upstream Git result")?,
                )?)
            })
            .collect::<Result<Vec<_>>>()?;
        git::ensure_included(&project, expect, &workers)?;
        git::approve(&project, &change, expect)
    })
}
