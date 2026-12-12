use crate::delivery_ext::{AttemptResult, Checks};
use crate::{CheckMode, background, git, process_tree};
use anyhow::{Context, Result, bail, ensure};
use qiao_agents::{ExecutionOptions, ExecutionTimeouts};
use qiao_core::contracts::{
    DEFAULT_INTEGRATOR_IDLE_TIMEOUT_SECS, DEFAULT_INTEGRATOR_WALL_TIMEOUT_SECS,
    DEFAULT_NATIVE_IDLE_TIMEOUT_SECS, DEFAULT_NATIVE_WALL_TIMEOUT_SECS, MAX_TIMEOUT_SECS,
    MIN_TIMEOUT_SECS, NATIVE_AGENT_IDS, RequiredOutput, TaskRole,
};
use qiao_core::{Inbox, Task, pipeline::Project};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread::{self, ScopedJoinHandle};
use std::time::{Duration, Instant};

#[path = "conflict_resolver.rs"]
mod conflict;
mod remote;
pub(crate) use conflict::resolve_conflict;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct TimeoutOverrides {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wall_secs: Option<u64>,
}

impl TimeoutOverrides {
    pub fn is_empty(&self) -> bool {
        self.idle_secs.is_none() && self.wall_secs.is_none()
    }

    pub fn validate(&self, label: &str) -> Result<()> {
        if let Some(idle) = self.idle_secs {
            ensure!(
                (MIN_TIMEOUT_SECS..=MAX_TIMEOUT_SECS).contains(&idle),
                "{label} idle timeout must be within {MIN_TIMEOUT_SECS}..={MAX_TIMEOUT_SECS} seconds"
            );
        }
        if let Some(wall) = self.wall_secs {
            ensure!(
                (MIN_TIMEOUT_SECS..=MAX_TIMEOUT_SECS).contains(&wall),
                "{label} wall timeout must be within {MIN_TIMEOUT_SECS}..={MAX_TIMEOUT_SECS} seconds"
            );
        }
        Ok(())
    }

    pub fn with_fallback(self, fallback: Self) -> Self {
        Self {
            idle_secs: self.idle_secs.or(fallback.idle_secs),
            wall_secs: self.wall_secs.or(fallback.wall_secs),
        }
    }
}

fn parse_env_timeout(name: &str, raw: Option<&OsStr>) -> Result<Option<u64>> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let text = raw
        .to_str()
        .with_context(|| format!("{name} must be valid UTF-8"))?
        .trim();
    if text.is_empty() {
        return Ok(None);
    }
    let secs: u64 = text
        .parse()
        .with_context(|| format!("{name} must be an integer number of seconds"))?;
    ensure!(
        (MIN_TIMEOUT_SECS..=MAX_TIMEOUT_SECS).contains(&secs),
        "{name} must be within {MIN_TIMEOUT_SECS}..={MAX_TIMEOUT_SECS} seconds"
    );
    Ok(Some(secs))
}

fn env_agent_timeouts() -> Result<TimeoutOverrides> {
    Ok(TimeoutOverrides {
        idle_secs: parse_env_timeout(
            "QIAO_AGENT_IDLE_TIMEOUT_SECS",
            std::env::var_os("QIAO_AGENT_IDLE_TIMEOUT_SECS").as_deref(),
        )?,
        wall_secs: parse_env_timeout(
            "QIAO_AGENT_WALL_TIMEOUT_SECS",
            std::env::var_os("QIAO_AGENT_WALL_TIMEOUT_SECS").as_deref(),
        )?,
    })
}

fn env_check_timeouts() -> Result<TimeoutOverrides> {
    Ok(TimeoutOverrides {
        idle_secs: parse_env_timeout(
            "QIAO_CHECK_IDLE_TIMEOUT_SECS",
            std::env::var_os("QIAO_CHECK_IDLE_TIMEOUT_SECS").as_deref(),
        )?,
        wall_secs: parse_env_timeout(
            "QIAO_CHECK_WALL_TIMEOUT_SECS",
            std::env::var_os("QIAO_CHECK_WALL_TIMEOUT_SECS").as_deref(),
        )?,
    })
}

fn env_codex_share_build_cache() -> bool {
    std::env::var_os("QIAO_CODEX_SHARE_BUILD_CACHE")
        .and_then(|s| s.into_string().ok())
        .map(|s| s.trim().to_ascii_lowercase())
        .is_some_and(|s| matches!(s.as_str(), "1" | "true" | "yes"))
}

pub(crate) fn resolve_timeouts(
    env_override: TimeoutOverrides,
    cli_override: TimeoutOverrides,
    node: TimeoutOverrides,
    adapter: Option<&qiao_core::contracts::AdapterBinding>,
    default_idle_secs: u64,
    default_wall_secs: u64,
) -> ExecutionTimeouts {
    let top = env_override.with_fallback(cli_override);
    let idle_secs = top
        .idle_secs
        .or(node.idle_secs)
        .or_else(|| adapter.and_then(|a| a.idle_timeout_secs))
        .unwrap_or(default_idle_secs);
    let wall_secs = top
        .wall_secs
        .or(node.wall_secs)
        .or_else(|| adapter.and_then(|a| a.max_wall_time_secs.map(u64::from)))
        .unwrap_or(default_wall_secs);
    ExecutionTimeouts {
        idle: Some(Duration::from_secs(idle_secs)),
        wall: Duration::from_secs(wall_secs),
    }
}

fn local_roles(inbox: &Inbox) -> Result<Vec<&'static str>> {
    let mut roles = Vec::new();
    for agent in NATIVE_AGENT_IDS.into_iter().chain(qiao_protocol::DESKTOP_AGENT_IDS) {
        if crate::backend::is_local(Some(inbox), agent)? {
            roles.push(agent);
        }
    }
    roles.push("integrator");
    Ok(roles)
}

pub(super) fn has_ready_work(inbox: &Inbox) -> Result<bool> {
    for role in local_roles(inbox)? {
        if inbox.has_ready_task(role)? {
            return Ok(true);
        }
    }
    Ok(!inbox.ready_remote_eligible_attempts()?.is_empty())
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
    work: impl FnOnce(&Inbox, &Task) -> Result<AttemptResult>,
) -> Result<Option<Task>> {
    let Some((task, _guard)) = inbox.claim_with_guard(agent, |id| {
        background::try_task_guard(db_path, id)?.context("task already has a local worker")
    })?
    else {
        return Ok(None);
    };
    let outcome = work(inbox, &task);
    let task = resolve_claim(inbox, &task, outcome)?;
    if task.status == "failed" {
        return Err(failed_task(&task));
    }
    Ok(Some(task))
}

fn resolve_claim(inbox: &mut Inbox, task: &Task, outcome: Result<AttemptResult>) -> Result<Task> {
    let token = task.token.as_deref().context("missing claim receipt")?;
    let outcome = outcome.and_then(|output| {
        ensure!(
            !output.text.trim().is_empty() && output.text.len() <= 1024 * 1024,
            "task result must fit within 1 MiB"
        );
        Ok(output)
    });
    match outcome {
        Ok(result) => result.finish(inbox, task, token),
        Err(err) => {
            if inbox.is_cancelled()? {
                bail!("run cancelled");
            }
            let detail = format!("{err:#}").replace(token, "[REDACTED:claim_receipt]");
            let feedback = if err.is::<crate::adversarial_review::FailedCheck>() {
                let attempt = inbox.claimed_attempt_number(task.id, token)?;
                inbox.failed_check_feedback(task.id, attempt, &detail)?
            } else {
                None
            };
            if let Some(diagnostic) = err.downcast_ref::<qiao_core::retry::MergeConflict>() {
                let context = err.downcast_ref::<conflict::ConflictChecks>();
                let checks = context
                    .map(|c| serde_json::to_string(&c.checks))
                    .transpose()?;
                let resolver = if context.is_some_and(|c| c.automatic) {
                    let used = inbox.resolution_attempts_used(
                        task.id,
                        inbox.claimed_attempt_number(task.id, token)?,
                        diagnostic,
                    )?;
                    inbox
                        .task_conflict_resolver(task.id)?
                        .filter(|r| used < r.max_attempts.unwrap_or(1))
                } else {
                    None
                };
                let message = qiao_protocol::redaction::scrub_diagnostic(&detail)
                    .chars()
                    .take(8192)
                    .collect::<String>();
                return inbox.fail_merge_with_check(
                    task.id,
                    token,
                    &message,
                    diagnostic,
                    checks.as_deref(),
                    resolver.as_ref(),
                    feedback.as_deref(),
                );
            }
            if let Some(feedback) = feedback {
                let message = qiao_protocol::redaction::diagnostic_tail(&detail, 8192);
                return inbox.fail_check(task.id, token, &message, &feedback);
            }
            let message = detail.chars().take(8192).collect::<String>();
            if let Some(class) = err.downcast_ref::<qiao_core::pipeline::TransientClass>() {
                return inbox.fail_transient(task.id, token, &message, *class);
            }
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
            qiao_protocol::validate_agent_reasoning_effort(agent, &effort)?;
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
    worktree: Option<PathBuf>,
) -> Result<Option<Task>> {
    ensure!(
        (NATIVE_AGENT_IDS.contains(&agent) || qiao_protocol::DESKTOP_AGENT_IDS.contains(&agent))
            && crate::backend::is_local(Some(inbox), agent)?,
        "use an MCP host for role {agent}"
    );
    if worktree.is_none()
        && inbox.project()?.is_some()
        && let Some((id, _)) = inbox.ready_direct_attempt(agent)?
    {
        ensure!(
            inbox.task_contract(id)?.required_output != RequiredOutput::GitCandidate,
            "provide --worktree for a coding task or run drive"
        );
    }
    let env_effort = env_codex_reasoning_effort()?;
    let env_timeouts = env_agent_timeouts()?;
    let codex_share_cache = env_codex_share_build_cache();
    let config = crate::config::Config::load(Some(&project.root))?;
    execute_claim(db_path, inbox, agent, |db, task| {
        native_output(
            db,
            task,
            Some(project),
            |_, _| worktree,
            env_effort.as_deref(),
            env_timeouts,
            None,
            codex_share_cache,
            config.worktree_setup.as_ref(),
        )
        .map(AttemptResult::from)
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

fn classify_native_error(error: anyhow::Error) -> anyhow::Error {
    use qiao_core::pipeline::TransientClass;
    let detail = format!("{error:#}").to_ascii_lowercase();
    let rate_limited = detail
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|word| word == "429");
    let contains = |terms: &[&str]| terms.iter().any(|term| detail.contains(term));
    if contains(&[
        "insufficient_quota",
        "insufficient credit",
        "insufficient organization credit",
        "credit balance is too low",
        "payment required",
        "invalid api key",
        "unauthorized",
        "authentication failed",
        "not logged in",
        "please run /login",
        "permission denied",
        "unknown option",
        "unexpected argument",
        "invalid timeout",
    ]) {
        return error;
    }
    let class = if rate_limited
        || contains(&[
            "rate limit",
            "rate-limit",
            "rate_limit",
            "too many requests",
            "usage limit",
            "hit your limit",
            "at capacity",
            "overloaded",
            "resource_exhausted",
            "resource exhausted",
            "http 529",
            "status 529",
        ]) {
        TransientClass::RateLimit
    } else if contains(&[
        "connection reset",
        "connection refused",
        "connection closed",
        "temporary failure in name resolution",
        "network is unreachable",
        "network error",
        "econnreset",
        "econnrefused",
        "eai_again",
        "temporarily unavailable",
        "bad gateway",
        "service unavailable",
        "gateway timeout",
        "stream disconnected",
        "http 502",
        "http 503",
        "http 504",
        "transient_network",
    ]) {
        TransientClass::TransientNetwork
    } else if contains(&["timed out", "timeout", "etimedout", "deadline exceeded"]) {
        TransientClass::Timeout
    } else {
        return error;
    };
    error.context(class)
}

#[allow(clippy::too_many_arguments)]
fn native_output(
    inbox: &Inbox,
    task: &Task,
    project: Option<&Project>,
    target: impl FnOnce(i64, u32) -> Option<PathBuf>,
    fallback_effort: Option<&str>,
    agent_timeouts: TimeoutOverrides,
    build_cache_dir: Option<&Path>,
    codex_share_build_cache: bool,
    setup: Option<&crate::config::WorktreeSetup>,
) -> Result<String> {
    let agent = task.agent.as_str();
    let proxy = crate::config::worker_proxy()?;
    let token = task.token.as_deref().context("missing claim receipt")?;
    let cancel = || inbox.claim_should_stop(task.id, token);
    let model = inbox.claimed_model(task.id, token)?;
    let claimed_effort = inbox.claimed_reasoning_effort(task.id, token)?;
    let reasoning_effort = resolve_reasoning_effort(agent, claimed_effort, fallback_effort)?;
    let (node_idle, node_wall) = inbox.task_node_timeouts(task.id)?;
    let adapter = inbox.service_adapter(agent)?;
    let timeouts = resolve_timeouts(
        agent_timeouts,
        TimeoutOverrides::default(),
        TimeoutOverrides {
            idle_secs: node_idle,
            wall_secs: node_wall,
        },
        adapter.as_ref(),
        DEFAULT_NATIVE_IDLE_TIMEOUT_SECS,
        u64::from(DEFAULT_NATIVE_WALL_TIMEOUT_SECS),
    );
    let desktop = qiao::app::Host::for_agent(agent);
    if desktop.is_some() {
        ensure!(adapter.as_ref().is_some_and(|a| a.transport == qiao_core::contracts::TransportKind::DesktopApp),
            "not a registered desktop worker");
        ensure!(model.is_none() && reasoning_effort.is_none(), "desktop assistant uses the host's model");
    } else if let Some(id) = &model {
        qiao_agents::models::ensure_available_with_proxy(agent, id, &proxy, &cancel)
            .map_err(classify_native_error)?;
    }
    let contract = inbox.task_contract(task.id)?;
    let attempt = inbox.claimed_attempt_number(task.id, token)?;
    let interactive = contract.required_role != TaskRole::Review;
    let agy_questions = interactive && agent == "agy-cli";
    let ask_mcp = if interactive && matches!(agent, "codex" | "claude") {
        Some(qiao_agents::AskMcpConfig {
            qiao_bin: std::env::current_exe()?,
            db_path: inbox.database_path()?.to_owned(),
            task_id: task.id,
            attempt,
            token: token.to_owned(),
        })
    } else {
        None
    };
    let run_native = |cwd: &Path,
                      edit: bool,
                      codex_cargo_target_dir: Option<&Path>,
                      cache_env: &[(String, PathBuf)]| {
        let mut instruction = task.instruction.clone();
        if ask_mcp.is_some() && contract.required_output == RequiredOutput::GitCandidate {
            instruction.push_str("\nUse ask_user only for a product decision or destructive action that the request and codebase cannot resolve. Decide routine implementation details yourself.");
        }
        let sidecar = edit
            .then(|| crate::steering::NativeGuidance::new(cwd))
            .transpose()?;
        if let Some(file) = &sidecar {
            file.describe(&mut instruction);
        }
        let guidance = inbox.operator_prompt(task.id, token, &mut instruction)?;
        let poll = || {
            if cancel()? {
                return Ok(true);
            }
            if let Some(file) = &sidecar {
                file.refresh(inbox, task.id, token)?;
            }
            Ok(false)
        };
        if let Some(host) = desktop {
            use qiao::app::{Assignment, Bridge, Dispatch, Progress};
            use qiao_protocol::activity::{ActivityKind, Observation};
            let key = format!("{}:{}", inbox.run_uuid()?.context("missing run UUID")?, task.id);
            let (require_browser, require_computer_use) = inbox.desktop_requirements(task.id)?;
            return Bridge::new(host)?.dispatch(
                Dispatch {
                    thread_key: &key,
                    assignment: Assignment {
                        cwd: cwd.to_owned(),
                        instruction,
                        edit,
                        require_browser,
                        require_computer_use,
                    },
                    timeout: timeouts.wall,
                },
                &poll,
                &|step| {
                    if step == Progress::Claimed {
                        inbox.record_operator_delivery(task.id, token, &guidance, true)?;
                    }
                    inbox.record_activity(task.id, token, &Observation {
                        kind: ActivityKind::Message, usage: None, tool_name: None,
                        detail: Some(step.message().to_owned()),
                    })?;
                    Ok(())
                },
            );
        }
        let waiting = || inbox.has_pending_question(task.id, attempt);
        let question_owner = std::cell::RefCell::new(None);
        let ask = |input| {
            let (card, owner) = inbox.ask_task_question_with_owner(task.id, attempt, token, input)?;
            question_owner.replace(Some(owner));
            Ok(card.id)
        };
        let answer = |id| {
            let card = inbox.get_question(id)?;
            match card.status.as_str() {
                "pending" => Ok(None),
                "answered" | "skipped" => Ok(Some(qiao_agents::QuestionResolution {
                    skipped: card.status == "skipped",
                    answers: card.answers.unwrap_or_default(),
                })),
                "cancelled" => bail!("question cancelled"),
                status => bail!("unknown question status {status}"),
            }
        };
        let outcome = qiao_agents::run_observed_with_options(
            agent,
            cwd,
            &instruction,
            edit,
            ExecutionOptions {
                model: model.as_deref(),
                reasoning_effort: reasoning_effort.as_deref(),
                timeouts,
                codex_cargo_target_dir,
                ask_mcp: ask_mcp.as_ref(),
                cache_env,
                worker_proxy: Some(&proxy),
                ..Default::default()
            },
            &poll,
            qiao_agents::WorkerHooks {
                is_waiting_for_user: interactive.then_some(&waiting),
                on_question: agy_questions.then_some(&ask),
                poll_question: agy_questions.then_some(&answer),
                on_start: &|pid| {
                    record_process(inbox, task.id, token, cwd, pid, None)?;
                    inbox.record_operator_delivery(task.id, token, &guidance, true)
                },
                on_activity: &|observation| {
                    inbox.record_activity(task.id, token, observation)?;
                    Ok(())
                },
            },
        )
        .map_err(classify_native_error);
        if interactive {
            inbox.cancel_pending_questions_for_task(task.id, attempt)?;
        }
        outcome
    };
    if contract.required_role == TaskRole::Review {
        return crate::adversarial_review::run(inbox, task, project, target, |cwd| {
            run_native(cwd, false, None, &[])
        });
    }
    let output = contract.required_output;
    let inputs = || {
        inbox
            .worktree_inputs(task.id)?
            .into_iter()
            .map(|task| -> Result<git::Change> {
                Ok(serde_json::from_str(task.result.as_deref().context("upstream task has no Git candidate")?)?)
            })
            .collect::<Result<Vec<_>>>()
    };
    if output != RequiredOutput::GitCandidate {
        let empty;
        let tree;
        let mut pinned = None;
        let cwd = match project {
            Some(project) if desktop.is_some() => {
                // Desktop tools have their own sandbox. Never hand out the user's checkout.
                let path = match target(task.id, attempt) {
                    Some(path) => path,
                    None => {
                        let root = inbox.database_path()?.with_extension("worktrees");
                        work_directory(&root, Some(project))?.join(format!("{}-read-{attempt}", task.id))
                    }
                };
                tree = git::worktree_with_inputs_bound(project, &path, None, &inputs()?, &|p| {
                    git::bind_owner(inbox, task.id, p)?;
                    inbox.record_local_worktree(task.id, token, p)
                })?;
                pinned = Some((project, git::git(&tree, &["rev-parse", "--verify", "HEAD^{commit}"])?));
                tree.as_path()
            }
            Some(project) => project.git_root()?,
            None => {
                empty = tempfile::tempdir()?;
                empty.path()
            }
        };
        let result = run_native(cwd, false, None, &[])?;
        if let Some((project, base)) = pinned {
            git::verify_review_tree(project, cwd, &base)?;
        } else if desktop.is_some() {
            ensure!(cwd.read_dir()?.next().is_none(), "read-only desktop task modified its directory");
        }
        if output == RequiredOutput::DispatchPlan {
            inbox.preview_dispatch(task.id, agent, token, &result)?;
        }
        return Ok(result);
    }
    let project = project.context("a Git project is required for a coding task")?;
    if let Some(path) = target(task.id, inbox.claimed_attempt_number(task.id, token)?) {
        let attempt_num = inbox.claimed_attempt_number(task.id, token)?;
        let exclusive_resources = inbox.task_exclusive_resources(task.id).unwrap_or_default();
        let lease_guard = if !exclusive_resources.is_empty()
            && !inbox.is_coord_opted_out().unwrap_or(false)
            && let Ok(Some(run_uuid)) = inbox.run_uuid()
        {
            Some(crate::coord::leases::TaskLeaseGuard::acquire_all(
                &project.root,
                &run_uuid,
                task.id,
                attempt_num,
                &exclusive_resources,
            )?)
        } else {
            None
        };
        let previous = crate::steering::prior_change(inbox, task.id, attempt_num)?;
        let ancestors = inputs()?;
        let dir =
            git::worktree_with_inputs_bound(project, &path, previous.as_ref(), &ancestors, &|p| {
                git::bind_owner(inbox, task.id, p)?;
                inbox.record_local_worktree(task.id, token, p)
            })?;
        let scope_base = git::git(&dir, &["rev-parse", "--verify", "HEAD^{commit}"])?;
        let (contract, initial_head) = git::contract_input(inbox, task.id, &dir)?;
        let owned_cache_dir =
            if build_cache_dir.is_none() && (codex_share_build_cache || setup.is_some()) {
                dir.parent()
                    .map(|parent| git::resolve_project_cache_dir(project, parent))
                    .transpose()?
                    .flatten()
            } else {
                None
            };
        let effective_cache = build_cache_dir.or(owned_cache_dir.as_deref());
        let setup = setup.cloned().unwrap_or_default();
        let cache_env = git::configured_cache_env(&setup, project, &dir, effective_cache)?;
        let has_explicit_cargo_target =
            std::env::var_os("CARGO_TARGET_DIR").is_some_and(|v| !v.is_empty());
        let codex_cargo_target = if agent == "codex"
            && codex_share_build_cache
            && !has_explicit_cargo_target
            && !cache_env.iter().any(|(k, _)| k == "CARGO_TARGET_DIR")
            && dir.join("Cargo.toml").is_file()
            && let Some(cache) = effective_cache
        {
            Some(git::prepare_cargo_target_dir(cache, &project.root, &dir)?)
        } else {
            None
        };
        git::setup_worktree(&setup, project, &dir, effective_cache, &cache_env, &cancel)?;
        let summary =
            run_native(&dir, true, codex_cargo_target.as_deref(), &cache_env).map_err(|error| {
                if error.is::<qiao_core::pipeline::TransientClass>()
                    && inbox
                        .database_path()
                        .and_then(|db| {
                            git::remove_untouched_worktree(
                                project,
                                db,
                                task.id,
                                &dir,
                                &initial_head,
                            )
                        })
                        .unwrap_or(false)
                {
                    return error;
                }
                error.context(format!("inspect retained worktree {}", dir.display()))
            })?;
        ensure!(!cancel()?, "run cancelled");
        let change = git::capture(project, &dir, &summary)?;
        if let Some(gate) = contract {
            git::verify_contract_capture(gate, inbox, task.id, token, &initial_head, &change)?;
        }
        let change_json = serde_json::to_string(&change)?;
        if let Err(err) = inbox.verify_write_scope(
            task.id,
            token,
            project,
            &scope_base,
            &change.commit,
            &change.worktree,
            &change_json,
        ) {
            if let Ok(db_path) = inbox.database_path() {
                let _ = crate::coord::register_run_from_db(&db_path, false);
            }
            return Err(err);
        }
        if let Some(guard) = lease_guard {
            guard.commit_unlanded()?;
        }
        return Ok(change_json);
    }
    ensure!(
        desktop.is_none() && inbox.project()?.is_none(),
        "provide --worktree for a coding task or run drive"
    );
    run_native(project.git_root()?, false, None, &[])
}

#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn integrate(
    db_path: &Path,
    inbox: &mut Inbox,
    project: &Project,
    target: impl FnOnce(i64, u32) -> PathBuf,
    check: &[String],
) -> Result<Option<Task>> {
    integrate_with_timeouts(
        db_path,
        inbox,
        project,
        target,
        check,
        TimeoutOverrides::default(),
        Default::default(),
    )
}

pub(super) fn integrate_with_timeouts(
    db_path: &Path,
    inbox: &mut Inbox,
    project: &Project,
    target: impl FnOnce(i64, u32) -> PathBuf,
    check: &[String],
    cli_check_timeouts: TimeoutOverrides,
    mut visual: crate::visual_gate::Options,
) -> Result<Option<Task>> {
    let config = crate::config::Config::load(Some(&project.root))?;
    visual.fill(config.visual);
    visual.validate()?;
    let mode = config.check_mode.unwrap_or_default();
    if mode == CheckMode::Custom
        && let Some((id, attempt)) = inbox.ready_direct_attempt("integrator")?
    {
        ensure!(
            !check.is_empty()
                || config.checks.is_some()
                || inbox.task_checks(id)?.is_some()
                || inbox.pending_resolution(id, attempt)?.is_some(),
            "provide an integration test command after -- or configure checks"
        );
    }
    cli_check_timeouts.validate("check")?;
    let env_timeouts = env_check_timeouts()?;
    let task = execute_claim(db_path, inbox, "integrator", |db, task| {
        integration_output(
            db,
            task,
            project,
            target,
            check,
            env_timeouts,
            cli_check_timeouts,
            None,
            mode,
            config.checks.as_deref(),
            config.worktree_setup.as_ref(),
            &visual,
        )
    })?;
    if let Some(ref task) = task
        && task.status == "queued"
    {
        let Some(_guard) = background::try_task_guard(db_path, task.id)? else {
            return Ok(Some(inbox.get(task.id)?));
        };
        return Ok(Some(conflict::run_queued(inbox, task.id)?));
    }
    Ok(task)
}

fn integration_parents(inbox: &Inbox, id: i64) -> Result<Vec<git::Change>> {
    let mut changes = Vec::new();
    for parent in inbox.parents(id)? {
        let contract = inbox.task_contract(parent.id)?;
        if contract.required_role == TaskRole::Code
            && contract.required_output == RequiredOutput::GitCandidate
        {
            changes.push(
                serde_json::from_str(&parent.result.context("missing parent result")?)
                    .context("parent has no Git change record; use an isolated write worktree")?,
            );
        }
    }
    ensure!(
        !changes.is_empty(),
        "integrator requires at least one parent change"
    );
    Ok(changes)
}

#[allow(clippy::too_many_arguments)]
fn integration_output(
    inbox: &Inbox,
    task: &Task,
    project: &Project,
    target: impl FnOnce(i64, u32) -> PathBuf,
    check: &[String],
    env_check_timeouts: TimeoutOverrides,
    cli_check_timeouts: TimeoutOverrides,
    build_cache_dir: Option<&Path>,
    check_mode: CheckMode,
    defaults: Option<&[qiao_core::pipeline::CheckStep]>,
    setup: Option<&crate::config::WorktreeSetup>,
    visual: &crate::visual_gate::Options,
) -> Result<AttemptResult> {
    let token = task.token.as_deref().context("missing claim receipt")?;
    let attempt = inbox.claimed_attempt_number(task.id, token)?;
    if let Some(pending) = inbox.pending_resolution(task.id, attempt)? {
        return conflict::resume(inbox, task, project, attempt, pending);
    }
    let changes = integration_parents(inbox, task.id)?;
    let (node_idle, node_wall) = inbox.task_node_timeouts(task.id)?;
    let adapter = inbox.service_adapter("integrator")?;
    let timeouts = resolve_timeouts(
        env_check_timeouts,
        cli_check_timeouts,
        TimeoutOverrides {
            idle_secs: node_idle,
            wall_secs: node_wall,
        },
        adapter.as_ref(),
        DEFAULT_INTEGRATOR_IDLE_TIMEOUT_SECS,
        u64::from(DEFAULT_INTEGRATOR_WALL_TIMEOUT_SECS),
    );
    let target_path = target(task.id, attempt);
    let owned_cache_dir = if build_cache_dir.is_none() {
        target_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(|parent| git::resolve_project_cache_dir(project, parent))
            .transpose()?
            .flatten()
    } else {
        None
    };
    let effective_cache = build_cache_dir.or(owned_cache_dir.as_deref());
    let mut steps = if check.is_empty() {
        inbox
            .task_checks(task.id)?
            .unwrap_or_else(|| defaults.unwrap_or_default().to_vec())
    } else {
        Vec::new()
    };
    let overrides = env_check_timeouts.with_fallback(cli_check_timeouts);
    for step in &mut steps {
        step.idle_timeout_secs = overrides.idle_secs.or(step.idle_timeout_secs);
        step.wall_timeout_secs = overrides.wall_secs.or(step.wall_timeout_secs);
    }
    let change = git::integrate_cancellable_with_options(
        project,
        &target_path,
        &changes,
        check,
        git::IntegrateOptions {
            check_mode,
            timeouts,
            visual: Some(crate::visual_gate::Gate {
                db: inbox.database_path()?,
                task: task.id,
                attempt,
                settings: visual,
            }),
            build_cache_dir: effective_cache,
            steps: &steps,
            setup,
            ..Default::default()
        },
        &|path| {
            git::bind_owner(inbox, task.id, path)?;
            inbox.record_local_worktree(task.id, token, path)
        },
        &|| inbox.claim_should_stop(task.id, token),
        &|cwd, pid, log| record_process(inbox, task.id, token, cwd, pid, Some(log)),
    )
    .map_err(|e| {
        if e.is::<qiao_core::retry::MergeConflict>() {
            e.context(conflict::ConflictChecks {
                checks: Checks {
                    check_mode,
                    command: check.to_owned(),
                    visual: visual.clone(),
                    steps,
                    setup: setup.cloned(),
                    cache: effective_cache.map(Path::to_owned),
                    idle: timeouts.idle.map(|d| d.as_secs()),
                    wall: timeouts.wall.as_secs(),
                },
                automatic: true,
            })
        } else {
            e
        }
    })?;
    AttemptResult::verified(change)
}

pub(super) fn work_directory(dir: &Path, project: Option<&Project>) -> Result<PathBuf> {
    let dir = git::destination(dir)?;
    ensure!(
        match project {
            Some(p) =>
                !git::folder::within(&dir, &p.root)? && !git::folder::within(&dir, p.git_root()?)?,
            None => true,
        },
        "work directory must be outside the source checkout"
    );
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(&dir)?;
    ensure!(dir.is_dir(), "expected a work directory");
    Ok(dir)
}

pub(super) fn prepare(
    reader: &Inbox,
    project: Option<&Project>,
    dir: &Path,
    check: &[String],
    checks: Option<&[qiao_core::pipeline::CheckStep]>,
    check_mode: CheckMode,
) -> Result<PathBuf> {
    let tasks = reader.list()?;
    ensure!(!tasks.is_empty(), "submit a pipeline or task first");
    ensure!(!reader.is_cancelled()?, "run cancelled");
    if project.is_none() {
        for task in &tasks {
            ensure!(
                reader.task_contract(task.id)?.required_output != RequiredOutput::GitCandidate,
                "provide --project to run a coding or integration task"
            );
        }
    }
    for t in tasks.iter().filter(|t| {
        check_mode == CheckMode::Custom && t.agent == "integrator" && t.status == "queued"
    }) {
        ensure!(
            check.first().is_some_and(|cmd| !cmd.is_empty())
                || checks.is_some()
                || reader.task_checks(t.id)?.is_some()
                || reader
                    .pending_resolution(t.id, reader.attempt_number(t.id)?)?
                    .is_some(),
            "integrator requires a test command after -- or configured checks"
        );
    }
    work_directory(dir, project)
}

#[derive(serde::Serialize, serde::Deserialize)]
struct WorkerSettings {
    database: (u64, u64),
    project: Option<Project>,
    work_dir: PathBuf,
    check: Vec<String>,
    #[serde(default)]
    check_mode: CheckMode,
    #[serde(default)]
    checks: Option<Vec<qiao_core::pipeline::CheckStep>>,
    #[serde(default)]
    setup: Option<crate::config::WorktreeSetup>,
    #[serde(default)]
    visual: crate::visual_gate::Options,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reasoning_effort: Option<String>,
    #[serde(default, skip_serializing_if = "TimeoutOverrides::is_empty")]
    agent_timeouts: TimeoutOverrides,
    #[serde(default, skip_serializing_if = "TimeoutOverrides::is_empty")]
    check_timeouts: TimeoutOverrides,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    build_cache_dir: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    codex_share_build_cache: bool,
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
    if let Some(effort) = options.reasoning_effort.as_deref() {
        qiao_agents::models::validate_reasoning_effort(effort)?;
    }
    options.agent_timeouts.validate("agent")?;
    options.check_timeouts.validate("check")?;
    let effective_agent_timeouts = env_agent_timeouts()?.with_fallback(options.agent_timeouts);
    let effective_check_timeouts = env_check_timeouts()?.with_fallback(options.check_timeouts);
    ensure!(
        database_identity(db)? == options.database,
        "worker database was replaced"
    );
    let mut inbox = crate::backend::existing(db)?;
    ensure!(
        local_roles(&inbox)?.contains(&role),
        "invalid local worker role"
    );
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
            .is_none_or(|pinned| options.project.as_ref() == Some(&pinned)),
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
            options
                .project
                .as_ref()
                .context("integration requires a Git project")?,
            |id, n| dir.join(format!("{id}-integration-{n}")),
            &options.check,
            effective_check_timeouts,
            TimeoutOverrides::default(),
            options.build_cache_dir.as_deref(),
            options.check_mode,
            options.checks.as_deref(),
            options.setup.as_ref(),
            &options.visual,
        )
    } else {
        native_output(
            &inbox,
            &task,
            options.project.as_ref(),
            |id, n| Some(dir.join(format!("{id}-{role}-{n}"))),
            options.reasoning_effort.as_deref(),
            effective_agent_timeouts,
            options.build_cache_dir.as_deref(),
            options.codex_share_build_cache,
            options.setup.as_ref(),
        )
        .map(AttemptResult::from)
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

// The watchdog runs in its own helper so even a zero-wait foreground driver can exit immediately.
pub(super) fn external_ready_hook() -> Result<()> {
    let hook = std::env::var_os("QIAO_ON_EXTERNAL_READY").context("missing external-ready hook")?;
    let mut cmd = if Path::new(&hook).is_file() {
        tokio::process::Command::new(Path::new(&hook).canonicalize()?)
    } else {
        let mut cmd = tokio::process::Command::new("/bin/sh");
        cmd.arg("-c").arg(hook);
        cmd
    };
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(qiao_sys::supervisor::invoke(
            &mut cmd,
            Path::new("."),
            b"",
            Duration::from_secs(5),
            &|| Ok(false),
            None,
            None,
        ))?;
    Ok(())
}

fn notify_external_ready(db: &Path, agent: &str, id: i64, attempt: u32) -> Result<()> {
    let mut child = Command::new(std::env::current_exe()?)
        .arg("__external-ready")
        .env("QIAO_DB", db.canonicalize()?)
        .env("QIAO_AGENT", agent)
        .env("QIAO_TASK_ID", id.to_string())
        .env("QIAO_ATTEMPT", attempt.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    thread::Builder::new().spawn(move || {
        let _ = child.wait();
    })?;
    Ok(())
}

pub(super) fn drive(
    db: &Path,
    project: Option<&Project>,
    wait: Option<Duration>,
    opts: &crate::RunOptions,
) -> Result<bool> {
    opts.validate()?;
    let cli_check_timeouts = opts.check_timeouts();
    let check = &opts.check;
    let database = database_identity(db)?;
    let mut reader = Inbox::open(db)?;
    ensure!(
        database_identity(db)? == database,
        "run database was replaced during startup"
    );
    let work_dir = prepare(
        &reader,
        project,
        opts.work_dir()?,
        check,
        opts.checks.as_deref(),
        opts.check_mode.unwrap_or_default(),
    )?;
    let build_cache_dir = project
        .map(|p| git::resolve_project_cache_dir(p, &work_dir))
        .transpose()?
        .flatten();
    let settings = WorkerSettings {
        database,
        project: project.cloned(),
        work_dir,
        check: check.to_owned(),
        check_mode: opts.check_mode.unwrap_or_default(),
        checks: opts.checks.clone(),
        setup: opts.worktree_setup.clone(),
        visual: opts.visual.clone(),
        reasoning_effort: env_codex_reasoning_effort()?,
        agent_timeouts: env_agent_timeouts()?,
        check_timeouts: env_check_timeouts()?.with_fallback(cli_check_timeouts),
        build_cache_dir,
        codex_share_build_cache: env_codex_share_build_cache(),
    };
    let limit = opts
        .concurrency
        .unwrap_or(qiao_core::inbox::DEFAULT_CONCURRENCY);
    reader.set_concurrency(limit)?;
    let roles = local_roles(&reader)?;
    let stop = wait
        .is_none()
        .then(|| background::stop_marker(db))
        .transpose()?;
    let hub_dir = qiao::network::state_dir(None, "Hub").ok();
    thread::scope(|scope| {
        let mut active = BTreeMap::<i64, ScopedJoinHandle<'_, Result<()>>>::new();
        let mut active_remote = BTreeSet::<i64>::new();
        let hook_enabled =
            std::env::var_os("QIAO_ON_EXTERNAL_READY").is_some_and(|s| !s.is_empty());
        let mut external_ready = BTreeSet::new();
        let mut other_claims = Vec::new();
        let mut last_seq = None;
        let mut retry_at = None;
        let mut waiting_for_remote = false;
        let mut last_remote_poll = Instant::now();
        let mut idle_since = Instant::now();
        loop {
            // Process database events even while another native process is working.
            let seq = reader.latest_event_seq()?;
            let remote_poll_due =
                waiting_for_remote && last_remote_poll.elapsed() >= Duration::from_millis(400);
            let mut changed = last_seq != Some(seq)
                || remote_poll_due
                || retry_at.is_some_and(|at| qiao_core::state_machine::now_epoch_ms() >= at);
            let finished: Vec<_> = active
                .iter()
                .filter(|(_, w)| w.is_finished())
                .map(|(&id, _)| id)
                .collect();
            for id in finished {
                active_remote.remove(&id);
                active
                    .remove(&id)
                    .unwrap()
                    .join()
                    .map_err(|_| anyhow::anyhow!("worker for task {id} panicked"))??;
                changed = true;
                idle_since = Instant::now();
            }
            // Scope exit joins in-flight workers. Never invalidate their receipts on stop.
            if let Some(marker) = &stop
                && marker.try_exists()?
            {
                return Ok(false);
            }
            if changed {
                last_seq = Some(seq);
                if remote_poll_due {
                    last_remote_poll = Instant::now();
                }
                waiting_for_remote = false;
                retry_at = reader.retry_wakeup_ms()?;
                ensure!(!reader.is_cancelled()?, "run cancelled");
                if reader.advance_auto_heal(git::validate_commit)? {
                    continue;
                }
                if hook_enabled && let Ok(attempts) = reader.external_ready_attempts() {
                    let ready: BTreeSet<_> = attempts.into_iter().collect();
                    for (id, agent, attempt) in ready.difference(&external_ready) {
                        let _ = notify_external_ready(db, agent, *id, *attempt);
                    }
                    external_ready = ready;
                }
                let (_, tasks) = reader.inventory_tasks()?;
                other_claims.clear();
                other_claims.extend(
                    tasks
                        .iter()
                        .filter(|t| {
                            t.status == "claimed"
                                && (roles.contains(&t.agent.as_str()) || t.agent == "integrator")
                                && !active.contains_key(&t.id)
                        })
                        .map(|t| t.id),
                );
                if active.is_empty() && tasks.iter().all(|t| t.status == "completed") {
                    if reader.latest_event_seq()? != seq {
                        continue;
                    }
                    crate::adversarial_review::require_approval(&reader)?;
                    return Ok(true);
                }
                // Route ready native tasks across paired remote Hub workers when placement or pool selects one.
                if let Some(ref hub_path) = hub_dir {
                    for (id, role, attempt) in reader.ready_remote_eligible_attempts()? {
                        if active.contains_key(&id) || !roles.contains(&role.as_str()) {
                            continue;
                        }
                        let (pool, placement, _) = reader.node_placement(id)?;
                        if !placement.allows_remote(pool) {
                            continue;
                        }
                        match qiao::hub::select_node_for_task(&reader, Some(hub_path), id)? {
                            Some(node) if !node.is_local => {
                                let settings = &settings;
                                let hub_clone = hub_path.clone();
                                active_remote.insert(id);
                                active.insert(
                                    id,
                                    scope.spawn(move || {
                                        remote::execute_remote_attempt(
                                            db, &role, id, attempt, &node, &hub_clone, settings,
                                        )
                                    }),
                                );
                                idle_since = Instant::now();
                            }
                            None => {
                                waiting_for_remote = true;
                                last_remote_poll = Instant::now();
                            }
                            Some(_) => {}
                        }
                    }
                }
                // Each claim enforces its own dependencies. A failed branch may have a ready sibling.
                for (id, role, attempt) in reader.ready_local_attempts()? {
                    let local_active = active.len().saturating_sub(active_remote.len());
                    if local_active + other_claims.len() >= limit as usize {
                        break;
                    }
                    if active.contains_key(&id) || !roles.contains(&role.as_str()) {
                        continue;
                    }
                    let settings = &settings;
                    active.insert(
                        id,
                        scope.spawn(move || {
                            if wait.is_none() {
                                run_background_attempt(db, &role, id, attempt, settings)
                            } else {
                                execute_attempt(db, &role, id, attempt, settings)
                            }
                        }),
                    );
                }
                if active.is_empty()
                    && other_claims.is_empty()
                    && retry_at.is_none()
                    && !reader.cancelled_branch_has_external_work()?
                    && !reader.has_pending_auto_heal()?
                    && reader.latest_event_seq()? == seq
                {
                    if let Some(failed) = tasks.iter().find(|t| t.status == "failed") {
                        let task = reader.get(failed.id)?;
                        if task.status == "failed" {
                            if let Some(reason) = reader.heal_status()?.exhausted_reason {
                                return Err(failed_task(&task).context(format!(
                                    "auto_heal_budget_exhausted ({reason}); inspect heal-status and review-verdicts"
                                )));
                            }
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
            if active.is_empty()
                && retry_at.is_none()
                && wait.is_some_and(|limit| idle_since.elapsed() >= limit)
            {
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
    fn echoed_mcp_argv_does_not_expose_the_claim_receipt_in_task_history() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut db = Inbox::open(&root.path().join("run.sqlite"))?;
        let task = db.enqueue("codex", "Plan a release")?;
        let claim = db.claim_attempt("codex", task.id, 1)?.unwrap();
        let token = claim.token.as_deref().unwrap();
        let detail = format!(r#"invalid arguments ["mcp-ask","--token","{token}"]"#);
        let task = resolve_claim(&mut db, &claim, Err(anyhow::anyhow!(detail)))?;
        let message = task.result.unwrap();
        assert!(message.contains("[REDACTED:claim_receipt]"));
        assert!(!message.contains(token));
        Ok(())
    }

    #[test]
    fn a_failed_check_after_resolution_keeps_the_merge_and_queues_healing() -> Result<()> {
        use qiao_core::retry::{ConflictResolution, MergeConflict};
        let tmp = tempfile::tempdir()?;
        let repo = tmp.path().join("repo");
        fs::create_dir(&repo)?;
        git::git(&repo, &["init", "-b", "main"])?;
        git::git(&repo, &["commit", "--allow-empty", "-m", "base"])?;
        let project = git::project(&repo)?;
        let mut inbox = Inbox::open(&tmp.path().join("run.db"))?;
        let flow = serde_json::from_value(serde_json::json!({
            "auto_heal":{"max_revisions":1,"on_check_failure":true},
            "nodes":[{"id":"code","agent":"codex","instruction":"make a change"},
                {"id":"verify","agent":"integrator","instruction":"check it","needs":["code"]}]
        }))?;
        inbox.submit_pipeline(&flow, "test", Some(&project))?;
        let code = inbox.claim("codex")?.unwrap();
        let result = serde_json::json!({"project":project,"commit":project.base});
        inbox.finish(code.id, code.token.as_deref().unwrap(), &result.to_string())?;
        let first = inbox.claim("integrator")?.unwrap();
        let checks = Checks::effective(&["false".into()], &Default::default());
        let conflict = MergeConflict {
            worktree: tmp.path().join("integration"),
            conflicted_files: vec!["answer".into()],
            parent_commits: ["1".repeat(40), "2".repeat(40)],
            merge_bases: vec![project.base.clone()],
            summary: "overlapping edits".into(),
        };
        inbox.fail_merge_conflict(
            first.id,
            first.token.as_deref().unwrap(),
            "conflict",
            &conflict,
            Some(&serde_json::to_string(&checks)?),
            None,
        )?;
        let resolution = "3".repeat(40);
        inbox.queue_conflict_resolution(
            first.id,
            1,
            &ConflictResolution::Manual {
                commit: resolution.clone(),
            },
        )?;
        let second = inbox.claim("integrator")?.unwrap();
        inbox.record_resolved_merge(
            second.id,
            second.token.as_deref().unwrap(),
            &resolution,
            "+both edits",
            false,
        )?;
        let error = anyhow::Error::new(crate::adversarial_review::FailedCheck(
            "check failed".into(),
        ))
        .context(conflict)
        .context(conflict::ConflictChecks {
            checks,
            automatic: false,
        });
        assert_eq!(
            resolve_claim(&mut inbox, &second, Err(error))?.status,
            "failed"
        );
        let evidence = inbox.conflict_info(second.id)?.unwrap();
        assert_eq!(evidence.status, "check_failed");
        assert_eq!(evidence.resolution_commit, Some(resolution));
        assert!(inbox.has_pending_auto_heal()?);
        Ok(())
    }

    #[test]
    fn only_transient_native_diagnostics_are_classified() {
        use qiao_core::pipeline::TransientClass::*;
        for (detail, want) in [
            ("HTTP 429: Too many requests", Some(RateLimit)),
            ("Codex is at capacity, please try again later", Some(RateLimit)),
            (
                "agent CLI exited with exit status: 1; check the CLI configuration, permissions and model availability\nCodex reported a failed turn\nYou’ve hit your usage limit. Try again at 9:07 PM.",
                Some(RateLimit),
            ),
            ("API Error: 529 overloaded_error", Some(RateLimit)),
            (
                "Claude: You've hit your limit · resets 9pm",
                Some(RateLimit),
            ),
            ("usage limit reached", Some(RateLimit)),
            ("rate_limit_error", Some(RateLimit)),
            ("RESOURCE_EXHAUSTED: please retry", Some(RateLimit)),
            ("HTTP 504 Gateway Timeout", Some(TransientNetwork)),
            ("stream disconnected before completion", Some(TransientNetwork)),
            ("agent CLI timed out after 1.0s (idle limit)", Some(Timeout)),
            ("upstream connection reset by peer", Some(TransientNetwork)),
            ("invalid API key", None),
            ("insufficient credit", None),
            ("insufficient_quota", None),
            ("HTTP 429 rate_limit_error: insufficient_quota", None),
            ("invalid dispatch result", None),
        ] {
            let error = classify_native_error(anyhow::anyhow!(detail));
            assert_eq!(
                error
                    .downcast_ref::<qiao_core::pipeline::TransientClass>()
                    .copied(),
                want,
                "detail: {detail}"
            );
            let wrapped = error.context("inspect retained worktree /tmp/wt".to_owned());
            assert_eq!(
                wrapped
                    .downcast_ref::<qiao_core::pipeline::TransientClass>()
                    .copied(),
                want,
                "wrapped detail: {detail}"
            );
        }
    }

    #[test]
    fn delayed_worker_cannot_claim_from_a_replacement_database() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let db = tmp.path().join("run.sqlite");
        drop(Inbox::open(&db)?);
        let settings = WorkerSettings {
            database: database_identity(&db)?,
            project: Some(Project {
                workspace_kind: Default::default(),
                shadow_repo: None,
                root: tmp.path().into(),
                base: "0".repeat(40),
                branch: None,
            }),
            work_dir: tmp.path().join("trees"),
            check: vec!["false".into()],
            checks: None,
            check_mode: CheckMode::Auto,
            setup: None,
            visual: Default::default(),
            reasoning_effort: None,
            agent_timeouts: TimeoutOverrides::default(),
            check_timeouts: TimeoutOverrides::default(),
            build_cache_dir: None,
            codex_share_build_cache: false,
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

    #[test]
    fn timeout_override_precedence_and_worker_settings_roundtrip() -> Result<()> {
        use qiao_core::contracts::{AdapterBinding, builtin_services};

        let mut adapter = builtin_services()["codex"].adapter.clone();
        adapter.idle_timeout_secs = Some(420);
        adapter.max_wall_time_secs = Some(2400);

        // 1. Builtin defaults when no env/cli/node/adapter overrides exist.
        assert_eq!(
            resolve_timeouts(
                TimeoutOverrides::default(),
                TimeoutOverrides::default(),
                TimeoutOverrides::default(),
                None,
                600,
                3600,
            ),
            ExecutionTimeouts {
                idle: Some(Duration::from_secs(600)),
                wall: Duration::from_secs(3600),
            }
        );

        // 2. AdapterBinding overrides builtin defaults.
        assert_eq!(
            resolve_timeouts(
                TimeoutOverrides::default(),
                TimeoutOverrides::default(),
                TimeoutOverrides::default(),
                Some(&adapter),
                600,
                3600,
            ),
            ExecutionTimeouts {
                idle: Some(Duration::from_secs(420)),
                wall: Duration::from_secs(2400),
            }
        );

        // 2b. Legacy AdapterBinding JSON without idle_timeout_secs falls back to builtin idle
        //     while honoring persisted max_wall_time_secs.
        let legacy_adapter: AdapterBinding = serde_json::from_str(
            r#"{
                "locus": "local_process",
                "transport": "native_cli",
                "wakeup_mode": "local_spawn",
                "heartbeat_owner": "none",
                "model_control": {"mode": "native_catalog"},
                "lease_ttl_secs": null,
                "max_wall_time_secs": 900,
                "max_initial_input_bytes": 1048576
            }"#,
        )?;
        assert_eq!(
            resolve_timeouts(
                TimeoutOverrides::default(),
                TimeoutOverrides::default(),
                TimeoutOverrides::default(),
                Some(&legacy_adapter),
                600,
                3600,
            ),
            ExecutionTimeouts {
                idle: Some(Duration::from_secs(600)),
                wall: Duration::from_secs(900),
            }
        );

        // 3. Node-level timeouts override AdapterBinding.
        assert_eq!(
            resolve_timeouts(
                TimeoutOverrides::default(),
                TimeoutOverrides::default(),
                TimeoutOverrides {
                    idle_secs: Some(180),
                    wall_secs: Some(1200),
                },
                Some(&adapter),
                600,
                3600,
            ),
            ExecutionTimeouts {
                idle: Some(Duration::from_secs(180)),
                wall: Duration::from_secs(1200),
            }
        );

        // 4. CLI/API override beats Node and AdapterBinding.
        assert_eq!(
            resolve_timeouts(
                TimeoutOverrides::default(),
                TimeoutOverrides {
                    idle_secs: Some(90),
                    wall_secs: None,
                },
                TimeoutOverrides {
                    idle_secs: Some(180),
                    wall_secs: Some(1200),
                },
                Some(&adapter),
                300,
                1800,
            ),
            ExecutionTimeouts {
                idle: Some(Duration::from_secs(90)),
                wall: Duration::from_secs(1200),
            }
        );

        // 5. Environment variable beats CLI, Node, AdapterBinding, and builtin.
        assert_eq!(
            resolve_timeouts(
                TimeoutOverrides {
                    idle_secs: Some(45),
                    wall_secs: Some(600),
                },
                TimeoutOverrides {
                    idle_secs: Some(90),
                    wall_secs: Some(1000),
                },
                TimeoutOverrides {
                    idle_secs: Some(180),
                    wall_secs: Some(1200),
                },
                Some(&adapter),
                300,
                1800,
            ),
            ExecutionTimeouts {
                idle: Some(Duration::from_secs(45)),
                wall: Duration::from_secs(600),
            }
        );

        // Env parser bounds check.
        assert_eq!(parse_env_timeout("TEST", None)?, None);
        assert_eq!(parse_env_timeout("TEST", Some(OsStr::new("")))?, None);
        assert_eq!(
            parse_env_timeout("TEST", Some(OsStr::new("120")))?,
            Some(120)
        );
        assert!(parse_env_timeout("TEST", Some(OsStr::new("0"))).is_err());
        assert!(parse_env_timeout("TEST", Some(OsStr::new("86401"))).is_err());
        assert!(parse_env_timeout("TEST", Some(OsStr::new("abc"))).is_err());

        // WorkerSettings serialization round-trip preserves timeouts and cache config.
        let legacy: WorkerSettings = serde_json::from_str(
            r#"{"database":[1,2],"project":{"root":"/tmp","base":"0000000000000000000000000000000000000000","branch":null},"work_dir":"/tmp/w","check":[]}"#,
        )?;
        assert!(legacy.agent_timeouts.is_empty());
        assert!(legacy.check_timeouts.is_empty());
        assert!(legacy.build_cache_dir.is_none());
        assert!(!legacy.codex_share_build_cache);

        let full = WorkerSettings {
            agent_timeouts: TimeoutOverrides {
                idle_secs: Some(500),
                wall_secs: Some(3000),
            },
            check_timeouts: TimeoutOverrides {
                idle_secs: Some(200),
                wall_secs: Some(1500),
            },
            build_cache_dir: Some(PathBuf::from("/tmp/cache/abc")),
            codex_share_build_cache: true,
            ..legacy
        };
        let decoded: WorkerSettings = serde_json::from_slice(&serde_json::to_vec(&full)?)?;
        assert_eq!(decoded.agent_timeouts.idle_secs, Some(500));
        assert_eq!(decoded.agent_timeouts.wall_secs, Some(3000));
        assert_eq!(decoded.check_timeouts.idle_secs, Some(200));
        assert_eq!(decoded.check_timeouts.wall_secs, Some(1500));
        assert_eq!(
            decoded.build_cache_dir.as_deref(),
            Some(Path::new("/tmp/cache/abc"))
        );
        assert!(decoded.codex_share_build_cache);
        Ok(())
    }
}
