//! Controller-side remote Worker dispatch, live activity relay, lease fencing,
//! quarantine bundle materialization and `CheckReceipt` verification.
use super::{
    TimeoutOverrides, WorkerSettings, classify_native_error, env_agent_timeouts,
    env_codex_reasoning_effort, resolve_claim, resolve_reasoning_effort, resolve_timeouts,
};
use crate::{background, delivery_ext::AttemptResult, git};
use anyhow::{Context, Result, bail, ensure};
use qiao::hub;
use qiao_core::{
    Inbox, Task,
    contracts::{
        DEFAULT_NATIVE_IDLE_TIMEOUT_SECS, DEFAULT_NATIVE_WALL_TIMEOUT_SECS, RequiredOutput,
        TaskRole,
    },
    crypto::sha256_hex,
    hub_store::HubStore,
    pipeline::{Project, TransientClass},
    quarantine::{
        FileModes, SanitizedSnapshot, export_sanitized_snapshot, verify_and_materialize_bundle,
    },
    review_loop::ReviewVerdict,
};
use qiao_protocol::hub::{
    CheckBinding, CheckReceipt, HubNode, RemoteJobKind, RemoteJobResult, RemoteJobSpec,
    verify_check_receipt,
};
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    thread,
    time::Duration,
};

struct StagingGuard(PathBuf);
impl Drop for StagingGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn now_ms() -> i64 {
    qiao_core::state_machine::now_epoch_ms()
}

fn resolve_real_base_commit(
    inbox: &Inbox,
    task: &Task,
    token: &str,
    attempt: u32,
    project: &Project,
    role: TaskRole,
    output: RequiredOutput,
) -> Result<Option<String>> {
    if role == TaskRole::Review {
        return inbox.review_base(task.id, token);
    }
    if output != RequiredOutput::GitCandidate {
        return Ok(Some(project.base.clone()));
    }
    if let Some(prev) = crate::steering::prior_change(inbox, task.id, attempt)? {
        return Ok(Some(prev.commit));
    }
    let ancestors = inbox
        .worktree_inputs(task.id)?
        .into_iter()
        .map(|parent| -> Result<git::Change> {
            Ok(serde_json::from_str(
                parent
                    .result
                    .as_deref()
                    .context("upstream task has no Git candidate")?,
            )?)
        })
        .collect::<Result<Vec<_>>>()?;
    if ancestors.is_empty() {
        return Ok(Some(project.base.clone()));
    }
    if ancestors.len() == 1 {
        return Ok(Some(ancestors[0].commit.clone()));
    }
    // Multiple upstream candidates: materialize combined commit in a disposable worktree.
    let tmp = tempfile::tempdir()?;
    let wt_path = tmp.path().join("base-merge");
    let wt = git::worktree_with_inputs_bound(project, &wt_path, None, &ancestors, &|_| Ok(()))?;
    let commit = git::git(&wt, &["rev-parse", "--verify", "HEAD^{commit}"])?;
    let _ = git::remove_worktree(project, &wt);
    Ok(Some(commit))
}

fn resolve_remote_check_command(
    inbox: &Inbox,
    task_id: i64,
    settings: &WorkerSettings,
) -> Result<Vec<String>> {
    if let Some(steps) = inbox.task_checks(task_id)?
        && let Some(first) = steps.first()
    {
        return Ok(first.command.argv());
    }
    if !settings.check.is_empty() {
        return Ok(qiao_core::pipeline::CheckCommand::normalize_argv(
            &settings.check,
        ));
    }
    Ok(Vec::new())
}

fn verify_remote_receipt(
    receipt: &CheckReceipt,
    expected: &CheckBinding,
    check_log: Option<&str>,
) -> Result<()> {
    receipt.validate()?;
    let mut frozen_expected = expected.clone();
    // Accept whichever legal containment level the remote OS supervisor actually proved
    // (`receipt.validate()` already verifies OS <-> ContainmentLevel compatibility).
    frozen_expected.containment_level = receipt.binding.containment_level;
    let log = check_log.context("missing check log for CheckReceipt verification")?;
    verify_check_receipt(receipt, &frozen_expected, log.as_bytes())
}

/// Dispatch one ready attempt to an authenticated remote Hub Worker node, relay live
/// activity/guidance/cancellation, audit and materialize the returned Git bundle, and
/// resolve the task claim in `run.sqlite`.
#[allow(clippy::too_many_arguments)]
pub(super) fn execute_remote_attempt(
    db: &Path,
    role: &str,
    id: i64,
    attempt: u32,
    node: &HubNode,
    hub_dir: &Path,
    settings: &WorkerSettings,
) -> Result<()> {
    let Some(_guard) = background::try_task_guard(db, id)? else {
        return Ok(());
    };
    let mut inbox = crate::backend::existing(db)?;
    let job_id = HubStore::new_job_id()?;
    let Some(task) = inbox.claim_remote_attempt(role, id, attempt, node, &job_id)? else {
        return Ok(());
    };
    let token = task
        .token
        .as_deref()
        .context("missing remote claim receipt")?
        .to_owned();

    let staging_dir = hub::job_dir(hub_dir, &job_id)?;
    let _staging_guard = StagingGuard(staging_dir.clone());

    let outcome = run_remote_claimed(
        &mut inbox,
        &task,
        &token,
        attempt,
        node,
        hub_dir,
        &job_id,
        &staging_dir,
        settings,
    );
    let resolved = resolve_claim(&mut inbox, &task, outcome)?;
    eprintln!(
        "{}: {} {} [remote:{}]",
        resolved.id, resolved.agent, resolved.status, node.node_id
    );
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn run_remote_claimed(
    inbox: &mut Inbox,
    task: &Task,
    token: &str,
    attempt: u32,
    node: &HubNode,
    hub_dir: &Path,
    job_id: &str,
    staging_dir: &Path,
    settings: &WorkerSettings,
) -> Result<AttemptResult> {
    let agent = task.agent.as_str();
    let contract = inbox.task_contract(task.id)?;
    let (_, _, redispatch_policy) = inbox.node_placement(task.id)?;
    let model = inbox.claimed_model(task.id, token)?;
    let claimed_effort = inbox.claimed_reasoning_effort(task.id, token)?;
    let fallback_effort = env_codex_reasoning_effort()?;
    let reasoning_effort = resolve_reasoning_effort(
        agent,
        claimed_effort,
        settings
            .reasoning_effort
            .as_deref()
            .or(fallback_effort.as_deref()),
    )?;
    let (node_idle, node_wall) = inbox.task_node_timeouts(task.id)?;
    let adapter = inbox.service_adapter(agent)?;
    let effective_agent_timeouts = env_agent_timeouts()?.with_fallback(settings.agent_timeouts);
    let timeouts = resolve_timeouts(
        effective_agent_timeouts,
        TimeoutOverrides::default(),
        TimeoutOverrides {
            idle_secs: node_idle,
            wall_secs: node_wall,
        },
        adapter.as_ref(),
        DEFAULT_NATIVE_IDLE_TIMEOUT_SECS,
        u64::from(DEFAULT_NATIVE_WALL_TIMEOUT_SECS),
    );

    let kind = if contract.required_role == TaskRole::Review {
        RemoteJobKind::AgentReadonly
    } else if contract.required_output == RequiredOutput::GitCandidate {
        RemoteJobKind::AgentEdit
    } else {
        RemoteJobKind::AgentReadonly
    };

    let (policy, policy_digest) = inbox.active_export_policy()?;
    let mut snapshot: Option<SanitizedSnapshot> = None;
    let mut check_command = Vec::new();
    let mut expected_binding: Option<CheckBinding> = None;

    if let Some(project) = settings.project.as_ref() {
        if let Some(real_commit) = resolve_real_base_commit(
            inbox,
            task,
            token,
            attempt,
            project,
            contract.required_role,
            contract.required_output,
        )? {
            let snap_path = staging_dir.join("snapshot.bundle");
            let exported = export_sanitized_snapshot(
                project.git_root()?,
                &real_commit,
                &policy,
                &policy_digest,
                &snap_path,
            )?;
            if contract.required_role == TaskRole::Review {
                check_command = resolve_remote_check_command(inbox, task.id, settings)?;
                if !check_command.is_empty() {
                    let rev = inbox
                        .active_review_candidate()?
                        .map(|c| c.review_revision)
                        .unwrap_or(1)
                        .max(1);
                    let spec_digest = sha256_hex(serde_json::to_string(&check_command)?.as_bytes());
                    expected_binding = Some(CheckBinding {
                        candidate_commit_oid: real_commit.clone(),
                        review_revision: rev,
                        exported_test_tree_oid: exported.exported_tree_oid.clone(),
                        export_policy_digest: policy_digest.clone(),
                        check_spec_digest: spec_digest,
                        worker_node_id: node.node_id.clone(),
                        os: node.capabilities.os,
                        arch: node.capabilities.arch,
                        containment_level: qiao_protocol::lineage::ContainmentLevel::BestEffortSession,
                    });
                }
            }
            snapshot = Some(exported);
        }
    } else if kind == RemoteJobKind::AgentEdit {
        bail!("a Git project is required for a remote coding task");
    }

    let mut prompt = task.instruction.clone();
    let initial_guidance = inbox.operator_prompt(task.id, token, &mut prompt)?;
    let run_uuid = inbox
        .run_uuid()?
        .unwrap_or_else(|| format!("run-{}", task.id));

    let spec = RemoteJobSpec {
        kind,
        agent: agent.to_owned(),
        prompt,
        model,
        reasoning_effort,
        idle_timeout_secs: timeouts.idle.map_or(DEFAULT_NATIVE_IDLE_TIMEOUT_SECS, |d| d.as_secs()),
        wall_timeout_secs: timeouts.wall.as_secs(),
        exported_commit_oid: snapshot.as_ref().map(|s| s.exported_commit.clone()),
        snapshot_sha256: snapshot.as_ref().map(|s| s.bundle_sha256.clone()),
        check_command,
        check_binding: expected_binding.clone(),
    };

    let mut hub_store = HubStore::open(hub_dir)?;
    let enqueue = hub_store
        .enqueue_job(
            job_id,
            &node.node_id,
            &run_uuid,
            task.id,
            attempt,
            redispatch_policy,
            &spec,
            now_ms(),
        )
        .map_err(|e| e.context(TransientClass::TransientNetwork))?;
    inbox.record_operator_delivery(task.id, token, &initial_guidance, true)?;

    // Monitor remote execution: stream observations, forward guidance & cancellation, enforce lease TTL.
    let mut event_cursor: i64 = 0;
    let mut sent_guidance_ids = BTreeSet::new();
    let mut cancel_sent = false;
    let final_record = loop {
        for (seq, obs) in hub_store.read_job_events(job_id, event_cursor)? {
            event_cursor = seq;
            let _ = inbox.record_activity(task.id, token, &obs);
        }

        if !cancel_sent && inbox.claim_should_stop(task.id, token)? {
            let _ = hub_store.request_job_cancel(job_id, now_ms());
            cancel_sent = true;
        }

        if !cancel_sent
            && let Ok(pending_guidance) = inbox.poll_operator_guidance(task.id, token, &[])
        {
            let mut newly_pushed = Vec::new();
            for item in pending_guidance {
                if sent_guidance_ids.insert(item.guidance_id) {
                    if hub_store
                        .push_job_guidance(job_id, &item.content, now_ms())
                        .is_ok()
                    {
                        newly_pushed.push(item.guidance_id);
                    }
                }
            }
            if !newly_pushed.is_empty() {
                let _ = inbox.poll_operator_guidance(task.id, token, &newly_pushed);
            }
        }

        let Some(rec) = hub_store.inspect_job(job_id)? else {
            bail!("remote Hub job disappeared");
        };
        let now = now_ms();
        if matches!(rec.status.as_str(), "queued" | "running") && now > rec.lease_expires_ms {
            let _ = hub_store.expire_stale_job(job_id, now);
            return Err(anyhow::anyhow!(
                "remote worker {} lease expired for task {} attempt {}",
                node.node_id,
                task.id,
                attempt
            )
            .context(TransientClass::Timeout));
        }
        if matches!(
            rec.status.as_str(),
            "completed" | "failed" | "cancelled" | "expired"
        ) {
            // Drain any tail events written concurrently with completion.
            for (_, obs) in hub_store.read_job_events(job_id, event_cursor)? {
                let _ = inbox.record_activity(task.id, token, &obs);
            }
            break rec;
        }
        thread::sleep(Duration::from_millis(120));
    };

    // Release non-strict slot once terminal. Strict slots are released only by /stopped attestation.
    let _ = hub_store.release_job_slot(&enqueue.reservation_id, false);

    if inbox.is_cancelled()? || final_record.status == "cancelled" {
        bail!("run cancelled");
    }
    if final_record.status == "expired" {
        return Err(
            anyhow::anyhow!("remote worker {} job lease expired", node.node_id)
                .context(TransientClass::Timeout),
        );
    }

    let result: RemoteJobResult = final_record
        .result
        .context("remote job ended without a result payload")?;

    // Always validate and persist any CheckReceipt before acting on outcome (F15).
    if let Some(ref binding) = expected_binding {
        let receipt = result
            .check_receipt
            .as_ref()
            .context("remote worker omitted required CheckReceipt")?;
        // Verify binding & log SHA-256 first, then record receipt even if exit_code != 0.
        receipt.validate()?;
        let mut expected_match = binding.clone();
        expected_match.containment_level = receipt.binding.containment_level;
        ensure!(
            receipt.binding == expected_match,
            "remote CheckReceipt binding mismatch"
        );
        let log_str = result
            .check_log
            .as_deref()
            .context("remote worker omitted check log")?;
        ensure!(
            qiao_protocol::crypto::constant_time_eq(
                receipt.log_sha256.as_bytes(),
                sha256_hex(log_str.as_bytes()).as_bytes()
            ),
            "remote CheckReceipt log digest mismatch"
        );
        inbox.record_remote_check_receipt(task.id, attempt, receipt, Some(log_str))?;
        verify_remote_receipt(receipt, binding, Some(log_str))?;
    }

    if !result.ok {
        let msg = result
            .error
            .unwrap_or_else(|| "remote worker task failed".into());
        return Err(classify_native_error(anyhow::anyhow!(msg)));
    }

    let summary = result
        .summary
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format!("Completed on remote node {}", node.name));

    if contract.required_role == TaskRole::Review {
        let verdict = ReviewVerdict::parse(&summary)?;
        return Ok(AttemptResult::from(serde_json::to_string(&verdict)?));
    }

    if kind == RemoteJobKind::AgentEdit {
        let project = settings
            .project
            .as_ref()
            .context("missing project for remote coding delivery")?;
        let snap = snapshot
            .as_ref()
            .context("missing sanitized snapshot for remote coding delivery")?;
        ensure!(
            result.has_delta_bundle,
            "no Git changes against this task's frozen input"
        );
        let snap_bytes = fs::read(staging_dir.join("snapshot.bundle"))?;
        let delta_bytes = fs::read(staging_dir.join("delta.bundle"))?;
        if let Some(ref expected_delta_sha) = result.delta_sha256 {
            ensure!(
                sha256_hex(&delta_bytes) == *expected_delta_sha,
                "delta bundle digest mismatch"
            );
        }
        let modes = if result.filemode_native {
            FileModes::Native
        } else {
            FileModes::Inherit {
                explicit_mode_changes: &result.explicit_mode_changes,
            }
        };
        let pin_ref = format!("refs/qiao/runs/{run_uuid}/task-{}-attempt-{attempt}", task.id);
        let mat = verify_and_materialize_bundle(
            project.git_root()?,
            snap,
            &snap_bytes,
            &delta_bytes,
            &policy,
            modes,
            "Capture Qiao remote worker changes",
            Some(&pin_ref),
        )?;

        // Materialize a clean local detached review worktree at T_cand so integrator, diff,
        // collisions, write-scope and macOS DiffView work identically to local candidates.
        let wt_dest = settings
            .work_dir
            .join(format!("{}-{}-{attempt}", task.id, task.agent));
        let wt = git::worktree_at(project, &wt_dest, &mat.commit)?;
        git::bind_owner(inbox, task.id, &wt)?;
        inbox.record_local_worktree(task.id, token, &wt)?;
        let diffstat = git::git(
            &wt,
            &[
                "diff",
                "--no-ext-diff",
                "--stat",
                &project.base,
                &mat.commit,
                "--",
            ],
        )?;
        let change = git::Change {
            project: project.clone(),
            worktree: wt.clone(),
            commit: mat.commit.clone(),
            summary,
            diffstat,
            check_log: None,
            verification: None,
            artifacts: None,
        };
        let change_json = serde_json::to_string(&change)?;
        if let Err(err) = inbox.verify_write_scope(
            task.id,
            token,
            project,
            &snap.real_commit,
            &change.commit,
            &change.worktree,
            &change_json,
        ) {
            if let Ok(db_path) = inbox.database_path() {
                let _ = crate::coord::register_run_from_db(&db_path, false);
            }
            return Err(err);
        }
        return Ok(AttemptResult::from(change_json));
    }

    if contract.required_output == RequiredOutput::DispatchPlan {
        inbox.preview_dispatch(task.id, agent, token, &summary)?;
    }
    Ok(AttemptResult::from(summary))
}
