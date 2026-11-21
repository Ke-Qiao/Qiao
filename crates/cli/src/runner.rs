use crate::git;
use anyhow::{Context, Result, bail, ensure};
use qiao_core::{Inbox, Task, pipeline::Project};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::thread::{self, ScopedJoinHandle};
use std::time::{Duration, Instant};

fn local_roles(check: &[String]) -> impl Iterator<Item = &'static str> {
    ["codex", "claude"]
        .into_iter()
        .chain((!check.is_empty()).then_some("integrator"))
}

pub(super) fn has_ready_work(inbox: &Inbox, check: &[String]) -> Result<bool> {
    for role in local_roles(check) {
        if inbox.has_ready_task(role)? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn failed_task(task: &Task) -> anyhow::Error {
    anyhow::anyhow!(
        "task {} ({}) failed: {}",
        task.id,
        task.agent,
        task.result.as_deref().unwrap_or("unknown error")
    )
}

fn execute_claim(
    inbox: &mut Inbox,
    agent: &str,
    work: impl FnOnce(&Inbox, &Task) -> Result<String>,
) -> Result<Option<Task>> {
    let Some(task) = inbox.claim(agent)? else {
        return Ok(None);
    };
    let outcome = work(inbox, &task);
    let task = resolve_claim(inbox, &task, outcome)?;
    if task.status != "completed" {
        return Err(failed_task(&task));
    }
    Ok(Some(task))
}

fn resolve_claim(inbox: &mut Inbox, task: &Task, outcome: Result<String>) -> Result<Task> {
    let token = task.token.as_deref().context("missing claim receipt")?;
    let outcome = outcome.and_then(|output| {
        ensure!(
            !output.trim().is_empty() && output.len() <= 1024 * 1024,
            "task result must fit within 1 MiB"
        );
        Ok(output)
    });
    match outcome {
        Ok(result) => inbox.finish(task.id, token, &result),
        Err(err) => {
            if inbox.is_cancelled()? {
                bail!("run cancelled");
            }
            let message = format!("{err:#}").chars().take(8192).collect::<String>();
            inbox.fail(task.id, token, &message)
        }
    }
}

pub(super) fn native(
    inbox: &mut Inbox,
    agent: &str,
    project: &Project,
    target: impl FnOnce(i64, u32) -> Option<PathBuf>,
) -> Result<Option<Task>> {
    ensure!(
        matches!(agent, "claude" | "codex"),
        "use an MCP host for role {agent}"
    );
    execute_claim(inbox, agent, |db, task| {
        native_output(db, task, project, target)
    })
}

fn native_output(
    inbox: &Inbox,
    task: &Task,
    project: &Project,
    target: impl FnOnce(i64, u32) -> Option<PathBuf>,
) -> Result<String> {
    let agent = task.agent.as_str();
    let cancel = || inbox.is_cancelled();
    let token = task.token.as_deref().context("missing claim receipt")?;
    let model = inbox.claimed_model(task.id, token)?;
    if let Some(id) = &model {
        qiao_agents::models::ensure_available_cancellable(agent, id, &cancel)?;
    }
    if let Some(path) = target(task.id, inbox.claimed_attempt_number(task.id, token)?) {
        let previous = inbox
            .attempts(task.id)?
            .into_iter()
            .rev()
            .find(|attempt| attempt.status == "completed")
            .map(|attempt| -> Result<git::Change> {
                Ok(serde_json::from_str(
                    attempt
                        .result
                        .as_deref()
                        .context("prior attempt has no Git candidate")?,
                )?)
            })
            .transpose()?;
        let ancestors = inbox
            .coding_ancestors(task.id)?
            .into_iter()
            .map(|task| -> Result<git::Change> {
                Ok(serde_json::from_str(
                    task.result
                        .as_deref()
                        .context("upstream task has no Git candidate")?,
                )?)
            })
            .collect::<Result<Vec<_>>>()?;
        let dir = git::worktree_with_inputs(project, &path, previous.as_ref(), &ancestors)?;
        let summary = qiao_agents::run_cancellable_with_model(
            agent,
            &dir,
            &task.instruction,
            true,
            model.as_deref(),
            &cancel,
        )
        .with_context(|| format!("inspect retained worktree {}", dir.display()))?;
        ensure!(!cancel()?, "run cancelled");
        return Ok(serde_json::to_string(&git::capture(
            project, &dir, &summary,
        )?)?);
    }
    qiao_agents::run_cancellable_with_model(
        agent,
        &project.root,
        &task.instruction,
        false,
        model.as_deref(),
        &cancel,
    )
}

pub(super) fn integrate(
    inbox: &mut Inbox,
    project: &Project,
    target: impl FnOnce(i64, u32) -> PathBuf,
    check: &[String],
) -> Result<Option<Task>> {
    ensure!(
        !check.is_empty(),
        "provide an integration test command after --"
    );
    execute_claim(inbox, "integrator", |db, task| {
        integration_output(db, task, project, target, check)
    })
}

fn integration_output(
    inbox: &Inbox,
    task: &Task,
    project: &Project,
    target: impl FnOnce(i64, u32) -> PathBuf,
    check: &[String],
) -> Result<String> {
    let changes = inbox
        .parents(task.id)?
        .into_iter()
        // A dispatch planner stays attached for context. Only its workers supply Git commits.
        .filter(|parent| matches!(parent.agent.as_str(), "codex" | "claude"))
        .map(|parent| {
            let output = parent.result.context("missing parent result")?;
            serde_json::from_str::<git::Change>(&output)
                .context("parent has no Git change record; use an isolated write worktree")
        })
        .collect::<Result<Vec<_>>>()?;
    ensure!(
        !changes.is_empty(),
        "integrator requires at least one parent change"
    );
    let change = git::integrate_cancellable(
        project,
        &target(
            task.id,
            inbox.claimed_attempt_number(
                task.id,
                task.token.as_deref().context("missing claim receipt")?,
            )?,
        ),
        &changes,
        check,
        &|| inbox.is_cancelled(),
    )?;
    Ok(serde_json::to_string(&change)?)
}

fn work_directory(dir: &Path, project: &Path) -> Result<PathBuf> {
    let dir = if dir.try_exists()? {
        dir.canonicalize()?
    } else {
        let parent = dir
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        parent
            .canonicalize()
            .context("work directory parent must exist")?
            .join(dir.file_name().context("expected a work directory name")?)
    };
    ensure!(
        !dir.starts_with(project),
        "work directory must be outside the source checkout"
    );
    fs::create_dir_all(&dir)?;
    ensure!(dir.is_dir(), "expected a work directory");
    Ok(dir)
}

pub(super) fn prepare(
    reader: &Inbox,
    project: &Project,
    dir: &Path,
    check: &[String],
) -> Result<PathBuf> {
    let tasks = reader.list()?;
    ensure!(!tasks.is_empty(), "submit a pipeline or task first");
    ensure!(!reader.is_cancelled()?, "run cancelled");
    if tasks
        .iter()
        .any(|t| t.agent == "integrator" && t.status == "queued")
    {
        ensure!(
            check.first().is_some_and(|cmd| !cmd.is_empty()),
            "integrator requires a test command after --"
        );
    }
    work_directory(dir, &project.root)
}

pub(super) fn drive(
    db: &Path,
    project: &Project,
    dir: &Path,
    wait: Option<Duration>,
    check: &[String],
) -> Result<bool> {
    let reader = Inbox::open(db)?;
    let dir = prepare(&reader, project, dir, check)?;
    thread::scope(|scope| {
        let mut active = BTreeMap::<&str, ScopedJoinHandle<'_, Result<Task>>>::new();
        let mut last_seq = None;
        let mut idle_since = Instant::now();
        loop {
            // Process database events even while another native process is working.
            let seq = reader.latest_event_seq()?;
            let mut changed = last_seq != Some(seq);
            for role in local_roles(check) {
                if active.get(role).is_some_and(|worker| worker.is_finished()) {
                    let task = active
                        .remove(role)
                        .unwrap()
                        .join()
                        .map_err(|_| anyhow::anyhow!("{role} worker panicked"))??;
                    eprintln!("{}: {} {}", task.id, task.agent, task.status);
                    changed = true;
                    idle_since = Instant::now();
                }
            }
            if changed {
                last_seq = Some(seq);
                ensure!(!reader.is_cancelled()?, "run cancelled");
                let (_, tasks) = reader.inventory_tasks()?;
                if active.is_empty() && tasks.iter().all(|t| t.status == "completed") {
                    return Ok(true);
                }
                // Each claim enforces its own dependencies. A failed branch may have a ready sibling.
                for role in local_roles(check) {
                    if active.contains_key(role) {
                        continue;
                    }
                    let mut worker_db = Inbox::open(db)?;
                    let Some(task) = worker_db.claim(role)? else {
                        continue;
                    };
                    let directory = &dir;
                    active.insert(
                        role,
                        scope.spawn(move || {
                            let output = if role == "integrator" {
                                integration_output(
                                    &worker_db,
                                    &task,
                                    project,
                                    |id, attempt| {
                                        directory.join(format!("{id}-integration-{attempt}"))
                                    },
                                    check,
                                )
                            } else {
                                native_output(&worker_db, &task, project, |id, attempt| {
                                    Some(directory.join(format!("{id}-{role}-{attempt}")))
                                })
                            };
                            resolve_claim(&mut worker_db, &task, output)
                        }),
                    );
                }
                if active.is_empty() && reader.latest_event_seq()? == seq {
                    if let Some(failed) = tasks.iter().find(|t| t.status == "failed") {
                        let task = reader.get(failed.id)?;
                        if task.status == "failed" {
                            return Err(failed_task(&task));
                        }
                        continue;
                    }
                    if tasks.iter().any(|t| t.status == "blocked") {
                        bail!("run has blocked tasks; inspect 'qiao status'");
                    }
                }
                continue;
            }
            if active.is_empty() && wait.is_some_and(|limit| idle_since.elapsed() >= limit) {
                return Ok(false);
            }
            thread::sleep(Duration::from_millis(100));
        }
    })
}
