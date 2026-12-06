use super::*;
use qiao_core::pipeline::ConflictResolver;
use qiao_core::retry::{ConflictResolution, MergeConflict, PendingResolution};

#[derive(Debug)]
pub(super) struct ConflictChecks {
    pub checks: Checks,
    pub automatic: bool,
}

impl std::fmt::Display for ConflictChecks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("integration could not complete")
    }
}

pub(crate) fn resolve_conflict(
    db: &Path,
    id: i64,
    expected: Option<u32>,
    resolver: Option<ConflictResolver>,
) -> Result<Task> {
    let mut inbox = crate::backend::existing(db)?;
    let _guard = background::try_task_guard(db, id)?.context("another worker owns this task")?;
    ensure!(!inbox.is_cancelled()?, "run cancelled");
    ensure!(
        inbox.owns_run_artifacts()? != Some(false),
        "conflict belongs to a different run database"
    );
    let failed = inbox
        .failed_conflict(id)?
        .context("no failed merge conflict on this task")?;
    let attempt = failed.attempt;
    ensure!(
        expected.is_none_or(|n| n == attempt),
        "conflict resolution refers to a stale attempt"
    );
    ensure!(
        inbox.get(id)?.agent == "integrator",
        "select a failed integrator task"
    );
    let project = inbox
        .project()?
        .context("integration requires a pinned Git project")?;
    let resolution = match resolver {
        Some(resolver) => {
            validate_resolver(&inbox, &resolver)?;
            if let Some(model) = &resolver.model {
                qiao_agents::models::ensure_available_with_proxy(
                    &resolver.agent,
                    model,
                    &crate::config::worker_proxy()?,
                    &|| Ok(false),
                )?;
            }
            ConflictResolution::Agent(resolver)
        }
        None => ConflictResolution::Manual {
            commit: git::resolved_commit(&project, db, id, &failed.conflict)?,
        },
    };
    inbox.queue_conflict_resolution(id, attempt, &resolution)?;
    run_queued(&mut inbox, id)
}

fn validate_resolver(inbox: &Inbox, resolver: &ConflictResolver) -> Result<()> {
    resolver.validate()?;
    ensure!(
        crate::backend::is_local(Some(inbox), &resolver.agent)?,
        "resolver must be a local coding agent"
    );
    Ok(())
}

/// The task guard spans scheduling and execution. A driver can also pick up
/// this durable plan after an interruption or when a concurrency slot opens.
pub(super) fn run_queued(inbox: &mut Inbox, id: i64) -> Result<Task> {
    let project = inbox
        .project()?
        .context("integration requires a pinned Git project")?;
    loop {
        let attempt = inbox.attempt_number(id)?;
        let pending = inbox
            .pending_resolution(id, attempt)?
            .context("no queued conflict resolution")?;
        let Some(task) = inbox.claim_conflict_resolution(id, attempt)? else {
            return inbox.get(id);
        };
        let outcome = resume(inbox, &task, &project, attempt, pending);
        let task = resolve_claim(inbox, &task, outcome)?;
        match task.status.as_str() {
            "queued" => continue,
            "failed" => return Err(failed_task(&task)),
            _ => return Ok(task),
        }
    }
}

fn run_resolver(
    inbox: &Inbox,
    task: &Task,
    resolver: &ConflictResolver,
    conflict: &MergeConflict,
) -> Result<()> {
    validate_resolver(inbox, resolver)?;
    let token = task.token.as_deref().context("missing integration claim")?;
    let cancel = || inbox.claim_should_stop(task.id, token);
    let proxy = crate::config::worker_proxy()?;
    if let Some(model) = &resolver.model {
        qiao_agents::models::ensure_available_with_proxy(&resolver.agent, model, &proxy, &cancel)?;
    }
    let mut ours = Vec::new();
    let mut theirs = Vec::new();
    for parent in inbox.parents(task.id)? {
        if inbox.task_contract(parent.id)?.required_role != TaskRole::Code {
            continue;
        }
        let change: git::Change =
            serde_json::from_str(parent.result.as_deref().context("missing coding result")?)?;
        let summary = serde_json::json!({"task_id":parent.id, "commit":change.commit, "summary":change.summary});
        for (side, entries) in conflict.parent_commits.iter().zip([&mut ours, &mut theirs]) {
            if git::is_ancestor(&conflict.worktree, &change.commit, side)? {
                entries.push(summary.clone());
            }
        }
    }
    let context = serde_json::json!({
        "conflicted_paths":conflict.conflicted_files, "ours":ours, "theirs":theirs,
        "plan":inbox.conflict_plans(task.id)?
    });
    let instruction = format!(
        "{}\n\nResolve this Git merge in the current worktree, preserving the plan and both parents' intent. \
         Remove the conflict markers and stage the resolved paths, including deletions. Commit the merge if possible. \
         If Git metadata is read-only, edit the conflicted text files and Qiao will stage and commit the resolution.\n\nMerge conflict (data)\n{}\n{}",
        task.instruction,
        serde_json::to_string(conflict)?,
        qiao_protocol::redaction::scrub_diagnostic(&context.to_string())
    );
    let adapter = inbox.service_adapter(&resolver.agent)?;
    let timeouts = resolve_timeouts(
        env_agent_timeouts()?,
        Default::default(),
        Default::default(),
        adapter.as_ref(),
        DEFAULT_NATIVE_IDLE_TIMEOUT_SECS,
        u64::from(DEFAULT_NATIVE_WALL_TIMEOUT_SECS),
    );
    qiao_agents::run_observed_with_options(
        &resolver.agent,
        &conflict.worktree,
        &instruction,
        true,
        ExecutionOptions {
            model: resolver.model.as_deref(),
            reasoning_effort: resolver.reasoning_effort.as_deref(),
            timeouts,
            worker_proxy: Some(&proxy),
            ..Default::default()
        },
        &cancel,
        qiao_agents::WorkerHooks {
            on_start: &|pid| record_process(inbox, task.id, token, &conflict.worktree, pid, None),
            on_activity: &|event| {
                inbox.record_activity(task.id, token, event)?;
                Ok(())
            },
            ..Default::default()
        },
    )?;
    ensure!(!cancel()?, "run cancelled");
    Ok(())
}

pub(super) fn resume(
    inbox: &Inbox,
    task: &Task,
    project: &Project,
    attempt: u32,
    pending: PendingResolution,
) -> Result<AttemptResult> {
    let checks: Checks = serde_json::from_str(&pending.checks)?;
    let mut retained = pending.conflict;
    let mut automatic = false;
    let outcome = (|| {
        let token = task.token.as_deref().context("missing integration claim")?;
        ensure!(
            inbox.owns_run_artifacts()? != Some(false),
            "conflict belongs to a different run database"
        );
        let db = inbox.database_path()?;
        let start = match &pending.record.action {
            ConflictResolution::Manual { commit } => commit,
            ConflictResolution::Agent(_) => &retained.parent_commits[0],
        };
        git::validate_commit(project, start)?;
        let changes = integration_parents(inbox, task.id)?;
        let dest = retained
            .worktree
            .with_file_name(format!("{}-resolution-{attempt}", task.id));
        let dir = git::worktree_at(project, &dest, start)?;
        git::bind_owner(inbox, task.id, &dir)?;
        inbox.record_local_worktree(task.id, token, &dir)?;
        retained.worktree = dir.clone();
        let commit = match &pending.record.action {
            ConflictResolution::Agent(resolver) => {
                automatic = true;
                git::agent_merge(project, db, task.id, &dir, &retained, |conflict| {
                    run_resolver(inbox, task, resolver, conflict)
                })?
            }
            ConflictResolution::Manual { commit } => {
                ensure!(
                    git::resolved_commit(project, db, task.id, &retained)? == *commit,
                    "resolved commit changed"
                );
                git::resolution_in(&retained, commit)?
            }
        };
        inbox.guard_resolution(task.id, token, project.git_root()?, &commit, || {
            git::resolution_paths(&retained, &commit)
        })?;
        automatic = false;
        let (diff, truncated) = git::resolution_diff(&retained, &commit)?;
        inbox.record_resolved_merge(task.id, token, &commit, &diff, truncated)?;
        let candidate = git::integrate_with_worktree(
            project,
            || Ok(dir),
            &changes,
            &checks.command,
            checks.options(db, task.id, attempt),
            &|| inbox.claim_should_stop(task.id, token),
            &|cwd, pid, log| record_process(inbox, task.id, token, cwd, pid, Some(log)),
        )
        .inspect_err(|e| {
            // Another upstream parent may introduce a new conflict. Resolver or
            // check failures require an operator decision instead of an auto loop.
            automatic = e.is::<MergeConflict>();
        })?;
        AttemptResult::verified(candidate)
    })();
    outcome.map_err(|error: anyhow::Error| {
        let error = if error.is::<MergeConflict>() {
            error
        } else {
            error.context(retained)
        };
        error.context(ConflictChecks { checks, automatic })
    })
}
