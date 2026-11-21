use crate::{RunOptions, background, git, process_tree, project_for, runner};
use anyhow::{Context, Result, ensure};
use qiao_core::retry::{ModelChoice, NativeLineage, ProcessCheck};
use qiao_core::{Inbox, Task, pipeline::Pipeline};
use std::{collections::BTreeMap, path::Path};

pub fn existing(db: &Path) -> Result<Inbox> {
    ensure!(db.is_file(), "select an existing run database");
    Inbox::open(db)
}

pub fn select_model(
    db: &Path,
    task: i64,
    expected_attempt: u32,
    model: Option<&str>,
    default_model: bool,
) -> Result<Task> {
    ensure!(
        model.is_some() != default_model,
        "select one model or the native default"
    );
    let mut inbox = existing(db)?;
    if let Some(model) = model {
        qiao_agents::models::ensure_available(&inbox.get(task)?.agent, model)?;
    }
    inbox.select_model(task, expected_attempt, model)
}

fn model_choice<'a>(
    inbox: &Inbox,
    task: i64,
    model: Option<&'a str>,
    default_model: bool,
) -> Result<ModelChoice<'a>> {
    ensure!(
        model.is_none() || !default_model,
        "select one model or the native default"
    );
    Ok(match model {
        Some(model) => {
            qiao_agents::models::ensure_available(&inbox.get(task)?.agent, model)?;
            ModelChoice::Set(model)
        }
        None if default_model => ModelChoice::Default,
        None => ModelChoice::Inherit,
    })
}

pub fn retry(
    db: &Path,
    task: i64,
    abandon_claim: bool,
    expected_attempt: Option<u32>,
    model: Option<&str>,
    default_model: bool,
) -> Result<Task> {
    let mut inbox = existing(db)?;
    let choice = model_choice(&inbox, task, model, default_model)?;
    let _guard = if abandon_claim && is_local(&inbox.get(task)?.agent) {
        Some(background::try_task_guard(db, task)?.context(
            "the local worker still owns this task; resume the run to collect its result",
        )?)
    } else {
        None
    };
    inbox.retry_with_process_check(
        task,
        abandon_claim,
        expected_attempt,
        choice,
        check_native_processes,
    )
}

fn check_native_processes(lineage: &NativeLineage) -> Result<ProcessCheck> {
    ensure!(
        process_tree::host_id()? == lineage.host,
        "cannot verify a native attempt launched on another host"
    );
    if process_tree::boot_id()? != lineage.boot {
        return Ok(ProcessCheck {
            observed: Vec::new(),
            refusal: None,
        });
    }
    ensure!(
        process_tree::observer_id()? == lineage.observer,
        "cannot verify this attempt from a different user or process namespace"
    );
    let inspection = process_tree::inspect(lineage.root, &lineage.descendants)?;
    let refusal = if let Some(process) = inspection
        .live
        .iter()
        .find(|p| **p == lineage.root)
        .or(inspection.live.first())
    {
        Some(format!(
            "retry refused: original native process or descendant still alive (PID {}, generation {}); the task retains its claim",
            process.pid, process.generation
        ))
    } else {
        inspection.unresolved.first().map(|p| {
            format!(
                "retry refused: cannot exclude a live descendant (PID {}, generation {}); the task retains its claim",
                p.pid, p.generation
            )
        })
    };
    Ok(ProcessCheck {
        observed: inspection.live,
        refusal,
    })
}

fn is_local(agent: &str) -> bool {
    matches!(agent, "claude" | "codex" | "integrator")
}

fn has_claimed_worker(db: &Path, tasks: &[Task]) -> Result<bool> {
    for task in tasks {
        if task.status == "claimed"
            && is_local(&task.agent)
            && background::try_task_guard(db, task.id)?.is_none()
        {
            return Ok(true);
        }
    }
    Ok(false)
}

pub fn submit(
    db: &Path,
    flow: &Pipeline,
    request: &str,
    project: Option<&Path>,
) -> Result<BTreeMap<String, i64>> {
    ensure!(
        project.is_some() || !flow.requires_project(),
        "provide a project to pin a Git baseline for native pipeline workers"
    );
    let pinned = project.map(git::project).transpose()?;
    Inbox::open(db)?.submit_pipeline(flow, request, pinned.as_ref())
}

pub fn start(db: &Path, options: &RunOptions) -> Result<background::DriverStatus> {
    launch(db, options, false)
}

pub fn resume(db: &Path) -> Result<background::DriverStatus> {
    let options = background::saved_config(db)?.context(
        "no saved background configuration for this run; use 'start' with its project, work directory and check",
    )?;
    if let Some(driver) = background::wake_active(db)? {
        return Ok(driver);
    }
    // Another client may have started the driver since the status read.
    launch(db, &options, true).or_else(|error| background::wake_active(db)?.ok_or(error))
}

fn launch(db: &Path, options: &RunOptions, resuming: bool) -> Result<background::DriverStatus> {
    let inbox = existing(db)?;
    let project = project_for(&inbox, &options.project)?;
    let snapshot = inbox.snapshot()?;
    if snapshot.status == "failed" {
        if !runner::has_ready_work(&inbox, &options.check)?
            && !has_claimed_worker(db, &snapshot.tasks)?
        {
            if let Some(task) = snapshot.tasks.iter().find(|t| t.status == "failed") {
                return Err(runner::failed_task(task));
            }
            anyhow::bail!("run has blocked tasks; inspect 'qiao status'");
        }
    } else {
        ensure!(
            matches!(snapshot.status, "pending" | "running"),
            "run is not ready to start; inspect its status"
        );
    }
    let dir = runner::prepare(&inbox, &project, &options.work_dir, &options.check)?;
    background::start(db, &project.root, &dir, &options.check, resuming)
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

pub fn revise(
    db: &Path,
    id: i64,
    attempt: u32,
    feedback: &str,
    model: Option<&str>,
    default_model: bool,
) -> Result<Task> {
    let mut inbox = existing(db)?;
    let choice = model_choice(&inbox, id, model, default_model)?;
    inbox.revise_with_model(id, attempt, feedback, choice, |pinned| {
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

#[cfg(test)]
mod tests {
    use super::*;
    use qiao_core::retry::ProcessInstance;

    #[test]
    fn proves_a_previous_boot_only_on_the_original_host() -> Result<()> {
        let mut launch = NativeLineage {
            host: "different-host".into(),
            boot: "previous-boot".into(),
            observer: "different-observer".into(),
            root: ProcessInstance {
                pid: 1,
                generation: 1,
            },
            descendants: vec![],
        };
        assert!(check_native_processes(&launch).is_err());
        launch.host = process_tree::host_id()?;
        assert!(check_native_processes(&launch)?.refusal.is_none());
        launch.boot = process_tree::boot_id()?;
        assert!(check_native_processes(&launch).is_err());
        Ok(())
    }
}
