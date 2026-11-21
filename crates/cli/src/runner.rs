use crate::git;
use anyhow::{Context, Result, bail, ensure};
use qiao_core::{Inbox, Task, pipeline::Project};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

fn execute_claim(
    inbox: &mut Inbox,
    agent: &str,
    work: impl FnOnce(&Inbox, &Task) -> Result<String>,
) -> Result<Option<Task>> {
    let Some(task) = inbox.claim(agent)? else {
        return Ok(None);
    };
    let token = task.token.as_deref().context("missing claim receipt")?;
    let outcome = work(inbox, &task).and_then(|output| {
        ensure!(
            !output.trim().is_empty() && output.len() <= 1024 * 1024,
            "task result must fit within 1 MiB"
        );
        Ok(output)
    });
    match outcome {
        Ok(result) => Ok(Some(inbox.finish(task.id, token, &result)?)),
        Err(err) => {
            if inbox.is_cancelled()? {
                bail!("run cancelled");
            }
            let message = format!("{err:#}").chars().take(8192).collect::<String>();
            inbox.fail(task.id, token, &message)?;
            Err(err).with_context(|| format!("task {} ({agent}) failed", task.id))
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
    execute_claim(inbox, agent, |inbox, task| {
        let cancel = || inbox.is_cancelled();
        if let Some(path) = target(
            task.id,
            inbox.claimed_attempt_number(
                task.id,
                task.token.as_deref().context("missing claim receipt")?,
            )?,
        ) {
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
            let summary =
                qiao_agents::run_cancellable(agent, &dir, &task.instruction, true, &cancel)
                    .with_context(|| format!("inspect retained worktree {}", dir.display()))?;
            ensure!(!cancel()?, "run cancelled");
            return Ok(serde_json::to_string(&git::capture(
                project, &dir, &summary,
            )?)?);
        }
        qiao_agents::run_cancellable(agent, &project.root, &task.instruction, false, &cancel)
    })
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
    execute_claim(inbox, "integrator", |inbox, task| {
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
    })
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
    let mut reader = Inbox::open(db)?;
    let dir = prepare(&reader, project, dir, check)?;
    let mut idle_since = Instant::now();
    loop {
        ensure!(!reader.is_cancelled()?, "run cancelled");
        // Capture the cursor before claiming so concurrent MCP completions wake the driver.
        let cursor = reader.latest_event_seq()?;
        let mut progress = false;
        let workers = std::thread::scope(|scope| {
            ["codex", "claude"]
                .map(|agent| {
                    let directory = &dir;
                    scope.spawn(move || {
                        let mut inbox = Inbox::open(db)?;
                        native(&mut inbox, agent, project, |id, attempt| {
                            Some(directory.join(format!("{id}-{agent}-{attempt}")))
                        })
                    })
                })
                .map(|handle| {
                    handle
                        .join()
                        .unwrap_or_else(|_| Err(anyhow::anyhow!("worker panicked")))
                })
        });
        for worker in workers {
            if let Some(task) = worker? {
                eprintln!("{}: {} {}", task.id, task.agent, task.status);
                progress = true;
            }
        }
        if !check.is_empty() {
            progress |= integrate(
                &mut reader,
                project,
                |id, attempt| dir.join(format!("{id}-integration-{attempt}")),
                check,
            )?
            .is_some();
        }
        let tasks = reader.list()?;
        if tasks.iter().all(|t| t.status == "completed") {
            return Ok(true);
        }
        if tasks
            .iter()
            .any(|t| matches!(t.status.as_str(), "failed" | "blocked"))
        {
            bail!("run has failed or blocked tasks; inspect 'qiao status'");
        }
        if progress {
            idle_since = Instant::now();
            continue;
        }
        while reader.latest_event_seq()? == cursor {
            if wait.is_some_and(|limit| idle_since.elapsed() >= limit) {
                return Ok(false);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}
