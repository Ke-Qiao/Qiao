use crate::{background, git, process_tree};
use anyhow::{Context, Result, bail, ensure};
use qiao_core::contracts::{RequiredOutput, TaskRole};
use qiao_core::{Inbox, Task, pipeline::Project};
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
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
    db_path: &Path,
    inbox: &mut Inbox,
    agent: &str,
    work: impl FnOnce(&Inbox, &Task) -> Result<String>,
) -> Result<Option<Task>> {
    let Some((task, _guard)) = inbox.claim_with_guard(agent, |id| {
        background::try_task_guard(db_path, id)?.context("task already has a local worker")
    })?
    else {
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

fn env_codex_reasoning_effort() -> Result<Option<String>> {
    let Some(raw) = std::env::var_os("QIAO_CODEX_REASONING_EFFORT") else {
        return Ok(None);
    };
    let value = raw
        .into_string()
        .map_err(|_| anyhow::anyhow!("QIAO_CODEX_REASONING_EFFORT must be valid UTF-8"))?;
    if value.is_empty() {
        return Ok(None);
    }
    qiao_agents::models::validate_reasoning_effort(&value)
        .context("invalid QIAO_CODEX_REASONING_EFFORT")?;
    Ok(Some(value))
}

fn resolve_reasoning_effort(
    agent: &str,
    claimed: qiao_core::models::ClaimedReasoningEffort,
    env_codex_effort: Option<&str>,
) -> Result<Option<String>> {
    use qiao_core::models::ClaimedReasoningEffort;
    match claimed {
        ClaimedReasoningEffort::Set(effort) => {
            qiao_agents::models::validate_reasoning_effort(&effort)?;
            Ok(Some(effort))
        }
        ClaimedReasoningEffort::Default => Ok(None),
        ClaimedReasoningEffort::Unset => {
            if agent == "codex"
                && let Some(effort) = env_codex_effort
            {
                qiao_agents::models::validate_reasoning_effort(effort)?;
                return Ok(Some(effort.to_owned()));
            }
            Ok(None)
        }
    }
}

pub(super) fn native(
    db_path: &Path,
    inbox: &mut Inbox,
    agent: &str,
    project: &Project,
    target: impl FnOnce(i64, u32) -> Option<PathBuf>,
) -> Result<Option<Task>> {
    ensure!(
        matches!(agent, "claude" | "codex"),
        "use an MCP host for role {agent}"
    );
    let env_effort = env_codex_reasoning_effort()?;
    execute_claim(db_path, inbox, agent, |db, task| {
        native_output(db, task, project, target, env_effort.as_deref())
    })
}

fn record_process(
    inbox: &Inbox,
    id: i64,
    token: &str,
    cwd: &Path,
    pid: u32,
    log: Option<&qiao_core::retry::CheckLogIdentity>,
) -> Result<()> {
    let root = process_tree::identify_native(pid)?
        .context("process exited before its launch could be recorded")?;
    inbox.record_tracked_launch_with_log(
        id,
        token,
        cwd,
        qiao_core::retry::NativeLineage {
            root,
            boot: process_tree::boot_id()?,
            host: process_tree::host_id()?,
            observer: process_tree::observer_id()?,
            descendants: Vec::new(),
        },
        log,
    )
}

fn native_output(
    inbox: &Inbox,
    task: &Task,
    project: &Project,
    target: impl FnOnce(i64, u32) -> Option<PathBuf>,
    fallback_effort: Option<&str>,
) -> Result<String> {
    let agent = task.agent.as_str();
    let cancel = || inbox.is_cancelled();
    let token = task.token.as_deref().context("missing claim receipt")?;
    let model = inbox.claimed_model(task.id, token)?;
    let claimed_effort = inbox.claimed_reasoning_effort(task.id, token)?;
    let reasoning_effort = resolve_reasoning_effort(agent, claimed_effort, fallback_effort)?;
    if let Some(id) = &model {
        qiao_agents::models::ensure_available_cancellable(agent, id, &cancel)?;
    }
    let run_native = |cwd: &Path, edit: bool| {
        let accept_events = std::cell::Cell::new(true);
        qiao_agents::run_observed_with_effort(
            agent,
            cwd,
            &task.instruction,
            edit,
            model.as_deref(),
            reasoning_effort.as_deref(),
            &cancel,
            qiao_agents::WorkerHooks {
                on_start: &|pid| record_process(inbox, task.id, token, cwd, pid, None),
                on_activity: &|observation| {
                    if accept_events.get() || observation.usage.is_some() {
                        accept_events.set(inbox.record_activity(task.id, token, observation)?);
                    }
                    Ok(())
                },
            },
        )
    };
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
        let summary = run_native(&dir, true)
            .with_context(|| format!("inspect retained worktree {}", dir.display()))?;
        ensure!(!cancel()?, "run cancelled");
        return Ok(serde_json::to_string(&git::capture(
            project, &dir, &summary,
        )?)?);
    }
    run_native(&project.root, false)
}

pub(super) fn integrate(
    db_path: &Path,
    inbox: &mut Inbox,
    project: &Project,
    target: impl FnOnce(i64, u32) -> PathBuf,
    check: &[String],
) -> Result<Option<Task>> {
    ensure!(
        !check.is_empty(),
        "provide an integration test command after --"
    );
    execute_claim(db_path, inbox, "integrator", |db, task| {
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
    let mut changes = Vec::new();
    for parent in inbox.parents(task.id)? {
        // A dispatch planner stays attached for context, not as a Git change.
        let contract = inbox.task_contract(parent.id)?;
        if contract.required_role == TaskRole::Code
            && contract.required_output == RequiredOutput::GitCandidate
        {
            let output = parent.result.context("missing parent result")?;
            changes.push(
                serde_json::from_str::<git::Change>(&output)
                    .context("parent has no Git change record; use an isolated write worktree")?,
            );
        }
    }
    ensure!(
        !changes.is_empty(),
        "integrator requires at least one parent change"
    );
    let token = task.token.as_deref().context("missing claim receipt")?;
    let change = git::integrate_cancellable(
        project,
        &target(task.id, inbox.claimed_attempt_number(task.id, token)?),
        &changes,
        check,
        &|| inbox.is_cancelled(),
        &|cwd, pid, log| record_process(inbox, task.id, token, cwd, pid, Some(log)),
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

#[derive(serde::Serialize, serde::Deserialize)]
struct WorkerSettings {
    database: (u64, u64),
    project: Project,
    work_dir: PathBuf,
    check: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reasoning_effort: Option<String>,
}

fn database_identity(db: &Path) -> Result<(u64, u64)> {
    let meta = fs::symlink_metadata(db)?;
    ensure!(meta.is_file(), "expected a regular run database");
    Ok((meta.dev(), meta.ino()))
}

// The helper owns the entire claim. Losing the scheduler before the helper has read
// its settings leaves the attempt queued; losing it after the claim leaves a working owner.
pub(super) fn run_attempt(db: &Path, role: &str, id: i64, attempt: u32) -> Result<()> {
    let options: WorkerSettings = serde_json::from_reader(io::stdin().lock())?;
    execute_attempt(db, role, id, attempt, &options)
}

fn execute_attempt(
    db: &Path,
    role: &str,
    id: i64,
    attempt: u32,
    options: &WorkerSettings,
) -> Result<()> {
    ensure!(
        local_roles(&options.check).any(|r| r == role),
        "invalid local worker role"
    );
    if let Some(effort) = options.reasoning_effort.as_deref() {
        qiao_agents::models::validate_reasoning_effort(effort)?;
    }
    ensure!(
        database_identity(db)? == options.database,
        "worker database was replaced"
    );
    let mut inbox = crate::backend::existing(db)?;
    let Some(_guard) = background::try_task_guard(db, id)? else {
        return Ok(());
    };
    ensure!(
        database_identity(db)? == options.database,
        "worker database was replaced"
    );
    ensure!(
        inbox
            .project()?
            .is_none_or(|pinned| pinned == options.project),
        "worker settings do not match the run's project"
    );
    let Some(task) = inbox.claim_attempt(role, id, attempt)? else {
        return Ok(());
    };
    let dir = &options.work_dir;
    let outcome = if role == "integrator" {
        integration_output(
            &inbox,
            &task,
            &options.project,
            |id, n| dir.join(format!("{id}-integration-{n}")),
            &options.check,
        )
    } else {
        native_output(
            &inbox,
            &task,
            &options.project,
            |id, n| Some(dir.join(format!("{id}-{role}-{n}"))),
            options.reasoning_effort.as_deref(),
        )
    };
    let task = resolve_claim(&mut inbox, &task, outcome)?;
    eprintln!("{}: {} {}", task.id, task.agent, task.status);
    Ok(())
}

fn run_background_attempt(
    db: &Path,
    role: &str,
    id: i64,
    attempt: u32,
    settings: &WorkerSettings,
) -> Result<()> {
    let encoded = serde_json::to_vec(settings)?;
    let mut child = Command::new(std::env::current_exe()?)
        .arg("--db")
        .arg(db)
        .arg("__run-attempt")
        .arg(role)
        .arg(id.to_string())
        .arg(attempt.to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(background::worker_log(db)?)
        .spawn()
        .context("launch task worker")?;
    let sent = child
        .stdin
        .take()
        .expect("piped worker input")
        .write_all(&encoded);
    if let Err(error) = sent {
        child.wait()?;
        return Err(error).context("send task worker settings");
    }
    let status = child.wait()?;
    ensure!(
        status.success(),
        "worker for task {id} ({role}) attempt {attempt} exited with {status}; inspect the driver log"
    );
    Ok(())
}

pub(super) fn drive(
    db: &Path,
    project: &Project,
    dir: &Path,
    wait: Option<Duration>,
    check: &[String],
) -> Result<bool> {
    let database = database_identity(db)?;
    let reader = Inbox::open(db)?;
    ensure!(
        database_identity(db)? == database,
        "run database was replaced during startup"
    );
    let settings = WorkerSettings {
        database,
        project: project.clone(),
        work_dir: prepare(&reader, project, dir, check)?,
        check: check.to_owned(),
        reasoning_effort: env_codex_reasoning_effort()?,
    };
    thread::scope(|scope| {
        let mut active = BTreeMap::<&str, ScopedJoinHandle<'_, Result<()>>>::new();
        let mut other_claims = Vec::new();
        let mut last_seq = None;
        let mut idle_since = Instant::now();
        loop {
            // Process database events even while another native process is working.
            let seq = reader.latest_event_seq()?;
            let mut changed = last_seq != Some(seq);
            for role in local_roles(check) {
                if active.get(role).is_some_and(|worker| worker.is_finished()) {
                    active
                        .remove(role)
                        .unwrap()
                        .join()
                        .map_err(|_| anyhow::anyhow!("{role} worker panicked"))??;
                    changed = true;
                    idle_since = Instant::now();
                }
            }
            if changed {
                last_seq = Some(seq);
                ensure!(!reader.is_cancelled()?, "run cancelled");
                let (_, tasks) = reader.inventory_tasks()?;
                other_claims.clear();
                other_claims.extend(
                    tasks
                        .iter()
                        .filter(|t| {
                            t.status == "claimed"
                                && matches!(t.agent.as_str(), "claude" | "codex" | "integrator")
                                && !active.contains_key(t.agent.as_str())
                        })
                        .map(|t| t.id),
                );
                if active.is_empty() && tasks.iter().all(|t| t.status == "completed") {
                    return Ok(true);
                }
                // Each claim enforces its own dependencies. A failed branch may have a ready sibling.
                for role in local_roles(check) {
                    if active.contains_key(role) {
                        continue;
                    }
                    let Some((id, attempt)) = reader.ready_attempt(role)? else {
                        continue;
                    };
                    let settings = &settings;
                    active.insert(
                        role,
                        scope.spawn(move || {
                            if wait.is_none() {
                                run_background_attempt(db, role, id, attempt, settings)
                            } else {
                                execute_attempt(db, role, id, attempt, settings)
                            }
                        }),
                    );
                }
                if active.is_empty() && other_claims.is_empty() && reader.latest_event_seq()? == seq
                {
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
            // A previous scheduler may have left a healthy worker. Its lock and its
            // SQLite result are authoritative even though it is not our child.
            for &id in &other_claims {
                if let Some(_guard) = background::try_task_guard(db, id)?
                    && reader.get(id)?.status == "claimed"
                {
                    let attempt = reader.attempt_number(id)?;
                    bail!(
                        "task {id} attempt {attempt} is claimed without a managed worker; inspect 'attempts {id}', its worktree and original processes before using 'retry {id} --abandon-claim --expected-attempt {attempt}'"
                    );
                }
            }
            if active.is_empty() && wait.is_some_and(|limit| idle_since.elapsed() >= limit) {
                return Ok(false);
            }
            thread::sleep(Duration::from_millis(100));
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delayed_worker_cannot_claim_from_a_replacement_database() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let db = tmp.path().join("run.sqlite");
        drop(Inbox::open(&db)?);
        let settings = WorkerSettings {
            database: database_identity(&db)?,
            project: Project {
                root: tmp.path().into(),
                base: "0".repeat(40),
                branch: None,
            },
            work_dir: tmp.path().join("trees"),
            check: vec!["false".into()],
            reasoning_effort: None,
        };
        fs::rename(&db, tmp.path().join("previous.sqlite"))?;
        let inbox = Inbox::open(&db)?;
        let id = inbox.enqueue("integrator", "different run")?.id;
        let err = execute_attempt(&db, "integrator", id, 1, &settings).unwrap_err();
        assert!(err.to_string().contains("database was replaced"));
        assert_eq!(inbox.get(id)?.status, "queued");
        Ok(())
    }

    #[test]
    fn reasoning_effort_precedence_and_worker_settings_compat() -> Result<()> {
        use qiao_core::models::ClaimedReasoningEffort;

        // Explicit attempt/node effort beats env fallback.
        assert_eq!(
            resolve_reasoning_effort("codex", ClaimedReasoningEffort::Set("max".into()), Some("low"))?,
            Some("max".into())
        );
        // Explicit --default-effort clears override and beats env fallback.
        assert_eq!(
            resolve_reasoning_effort("codex", ClaimedReasoningEffort::Default, Some("high"))?,
            None
        );
        // Unset falls back to env for codex only.
        assert_eq!(
            resolve_reasoning_effort("codex", ClaimedReasoningEffort::Unset, Some("xhigh"))?,
            Some("xhigh".into())
        );
        assert_eq!(
            resolve_reasoning_effort("claude", ClaimedReasoningEffort::Unset, Some("xhigh"))?,
            None
        );
        assert_eq!(
            resolve_reasoning_effort("codex", ClaimedReasoningEffort::Unset, None)?,
            None
        );
        // Legacy WorkerSettings JSON without reasoning_effort still deserializes.
        let legacy: WorkerSettings = serde_json::from_str(
            r#"{"database":[1,2],"project":{"root":"/tmp","base":"0000000000000000000000000000000000000000","branch":null},"work_dir":"/tmp/w","check":[]}"#,
        )?;
        assert_eq!(legacy.reasoning_effort, None);
        // Round-trip with reasoning_effort preserved.
        let with_effort = WorkerSettings {
            reasoning_effort: Some("max".into()),
            ..legacy
        };
        let decoded: WorkerSettings = serde_json::from_slice(&serde_json::to_vec(&with_effort)?)?;
        assert_eq!(decoded.reasoning_effort.as_deref(), Some("max"));
        Ok(())
    }
}
