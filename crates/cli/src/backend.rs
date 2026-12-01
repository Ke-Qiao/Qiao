use crate::{RunOptions, background, driver_project, git, process_tree, project_for, runner};
use anyhow::{Context, Result, ensure};
use qiao_core::contracts::{RequiredOutput, TaskRole};
use qiao_core::retry::{ModelChoice, NativeLineage, ProcessCheck, ReasoningEffortChoice};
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
    effort: Option<&str>,
    default_effort: bool,
) -> Result<Task> {
    ensure!(
        model.is_none() || !default_model,
        "select one model or the native default"
    );
    ensure!(
        effort.is_none() || !default_effort,
        "select one reasoning effort or the native default"
    );
    ensure!(
        model.is_some() || default_model || effort.is_some() || default_effort,
        "select a model, a reasoning effort, or a default"
    );
    let mut inbox = existing(db)?;
    let model_choice = model_choice(&inbox, task, model, default_model)?;
    let effort_choice = effort_choice(effort, default_effort)?;
    inbox.select_model_and_effort(task, expected_attempt, model_choice, effort_choice)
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

fn effort_choice<'a>(
    effort: Option<&'a str>,
    default_effort: bool,
) -> Result<ReasoningEffortChoice<'a>> {
    ensure!(
        effort.is_none() || !default_effort,
        "select one reasoning effort or the native default"
    );
    Ok(match effort {
        Some(effort) => {
            qiao_agents::models::validate_reasoning_effort(effort)?;
            ReasoningEffortChoice::Set(effort)
        }
        None if default_effort => ReasoningEffortChoice::Default,
        None => ReasoningEffortChoice::Inherit,
    })
}

pub fn retry(
    db: &Path,
    task: i64,
    abandon_claim: bool,
    expected_attempt: Option<u32>,
    model: Option<&str>,
    default_model: bool,
    effort: Option<&str>,
    default_effort: bool,
) -> Result<Task> {
    let mut inbox = existing(db)?;
    let choice = model_choice(&inbox, task, model, default_model)?;
    let effort = effort_choice(effort, default_effort)?;
    let _guard = if abandon_claim {
        let record = inbox.get(task)?;
        let owns_worktree = if is_local(Some(&inbox), &record.agent)? {
            true
        } else if record.agent == "agy" {
            let contract = inbox.task_contract(task)?;
            contract.required_role == TaskRole::Code
                && contract.required_output == RequiredOutput::GitCandidate
        } else {
            false
        };
        if owns_worktree {
            Some(background::try_task_guard(db, task)?.context(
                "a local worker still owns this task; wait for it to release the attempt",
            )?)
        } else {
            None
        }
    } else {
        None
    };
    inbox.retry_with_choices_and_process_check(
        task,
        abandon_claim,
        expected_attempt,
        choice,
        effort,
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

pub(crate) fn is_local(inbox: Option<&Inbox>, agent: &str) -> Result<bool> {
    use qiao_core::contracts::{NATIVE_AGENT_IDS, TransportKind};
    if !NATIVE_AGENT_IDS.contains(&agent) {
        return Ok(agent == "integrator");
    }
    let adapter = inbox.map(|db| db.service_adapter(agent)).transpose()?.flatten();
    Ok(adapter.is_none_or(|a| a.transport == TransportKind::NativeCli))
}

fn has_claimed_worker(db: &Path, inbox: &Inbox, tasks: &[Task]) -> Result<bool> {
    for task in tasks {
        if task.status == "claimed"
            && is_local(Some(inbox), &task.agent)?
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
        "provide a project to pin a Git baseline for coding and integration tasks"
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
    let project = driver_project(&inbox, options.project.as_deref())?;
    let snapshot = inbox.snapshot()?;
    if snapshot.status == "failed" {
        if !runner::has_ready_work(&inbox, &options.check)?
            && !has_claimed_worker(db, &inbox, &snapshot.tasks)?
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
    options.check_timeouts().validate("check")?;
    let dir = runner::prepare(&inbox, project.as_ref(), &options.work_dir, &options.check)?;
    background::start(
        db,
        project.as_ref().map(|p| p.root.as_path()),
        &dir,
        &options.check,
        options.check_idle_timeout_secs,
        options.check_wall_timeout_secs,
        resuming,
    )
}

#[derive(serde::Serialize)]
pub struct Review {
    task_id: i64,
    attempt: u32,
    commit: String,
    review_revision: Option<i64>,
    #[serde(flatten)]
    artifacts: git::ReviewArtifacts,
}

pub fn review(db: &Path, id: i64) -> Result<Review> {
    let (project, record, attempt, review_revision) =
        Inbox::open_read_only(db)?.review_candidate_with_revision(id)?;
    let change: git::Change =
        serde_json::from_str(record.result.as_deref().context("no candidate result")?)
            .context("task has no Git candidate")?;
    let artifacts = git::review_artifacts(&project, &change)?;
    Ok(Review {
        task_id: id,
        attempt,
        commit: change.commit,
        review_revision,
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
    effort: Option<&str>,
    default_effort: bool,
) -> Result<Task> {
    let mut inbox = existing(db)?;
    let choice = model_choice(&inbox, id, model, default_model)?;
    let effort = effort_choice(effort, default_effort)?;
    inbox.revise_with_choices(id, attempt, feedback, choice, effort, |pinned| {
        ensure!(
            git::project(&pinned.root)? == *pinned,
            "target branch or baseline changed; submit a new pipeline"
        );
        Ok(())
    })
}

pub fn approve(db: &Path, path: &Path, id: i64, expect: &str, review_revision: i64) -> Result<()> {
    let mut inbox = existing(db)?;
    let project = project_for(&inbox, path)?;
    // The core owns approve.lock from begin_approval_in_db through finalization.
    // No SQLite writer is held while this callback inspects or changes Git.
    inbox.approve_review_revision(id, expect, review_revision, |record, was_applying| {
        let head = git::approval_head(&project)?;
        ensure!(
            head == expect || head == project.base,
            "approval paused in applying: target HEAD {head} is neither baseline {} nor candidate {expect}; no merge performed",
            project.base
        );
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
        if was_applying && head == expect {
            // The fast-forward is durable. Repairs to SQLite must not depend on a
            // disposable candidate worktree, or disturb later uncommitted edits.
            ensure!(git::approval_head(&project)? == expect, "target changed during recovery; leaving approval applying");
            return Ok(());
        }
        let change = serde_json::from_str(record.result.as_deref().context("no integration result")?)?;
        git::approve(&project, &change, expect)
    })
}

#[cfg(test)]
mod approval_tests;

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
