//! Per-target-ref Delivery Queue: serial replay, retained conflict worktrees,
//! re-verification, crash recovery (C8), and atomic CAS landing (C1-C5, C14).
use super::{
    daemon, mediation, open_store, open_store_read_only, project_identity, register_run_from_db,
};
use crate::{backend, background, delivery_ext, git};
use anyhow::{Context, Result, bail, ensure};
use qiao_core::{
    Inbox,
    coord_store::{CoordStore, EnqueueDeliveryInput},
    export::Glob,
    pipeline::{ConflictResolver, Project},
    review::{DeliveryMode, DeliveryOptions},
    review_evidence::ReviewPin,
    state_machine::now_epoch_ms,
};
use qiao_protocol::coordination::*;
use serde_json::json;
use std::{
    collections::BTreeSet,
    fs,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
};

pub struct EnqueueRequest {
    pub db: PathBuf,
    pub project: Option<PathBuf>,
    pub task: i64,
    pub expect: String,
    pub review_revision: i64,
    pub mode: DeliveryMode,
    pub target_branch: Option<String>,
    pub message: Option<String>,
    pub approval_policy: Option<ApprovalPolicy>,
    pub no_daemon: bool,
}

pub fn enqueue(req: EnqueueRequest) -> Result<CoordDeliveryEntry> {
    ensure!(
        matches!(req.mode, DeliveryMode::FfOnly | DeliveryMode::Squash),
        "delivery queue supports ff-only or squash mode; use direct approve --mode branch for separate branches"
    );
    let inbox = backend::existing(&req.db)?;
    let run_uuid = inbox
        .run_uuid()?
        .context("run database missing run_uuid; cannot enqueue")?;
    let pinned = inbox
        .project()?
        .context("delivery queue requires a Git project")?;
    ensure!(
        pinned.workspace_kind == qiao_core::pipeline::WorkspaceKind::Git,
        "delivery queue requires a Git project"
    );
    let project_path = req.project.as_deref().unwrap_or(&pinned.root);
    let target = delivery_ext::Target {
        project: project_path.to_owned(),
        task: req.task,
    };
    let candidate = delivery_ext::Candidate::read(&inbox, &target)?;
    candidate.pin(&req.expect, req.review_revision)?;
    ensure!(
        inbox.approval_state()?.is_none(),
        "run is already entering or has completed approval"
    );
    ensure!(
        inbox.owns_run_artifacts()? != Some(false),
        "run worktrees belong to another database"
    );
    backend::verify_included(&inbox, &candidate.project, req.task, &req.expect)?;
    let _ = candidate.checks(&inbox, req.task)?;

    let target_ref = match &req.target_branch {
        Some(name) => {
            ensure!(
                !name.starts_with("refs/")
                    && git::git(&pinned.root, &["check-ref-format", "--branch", name])? == *name,
                "expected a literal short Git branch name"
            );
            format!("refs/heads/{name}")
        }
        None => pinned
            .branch
            .clone()
            .context("delivery queue requires a pinned branch or --target-branch")?,
    };

    // Ensure the run is registered in the coordination database before enqueuing.
    register_run_from_db(&req.db, false)?;
    let (_, mut store) = open_store(&pinned.root)?;
    // Block enqueuing a stacked child whose pinned parent candidate became stale.
    for dep in store.list_run_deps(Some(&run_uuid))? {
        ensure!(
            !dep.stale,
            "run_dep_stale: parent run {} updated its candidate (pinned {:?}); rebase and run `qiao coord refresh-dep` before enqueuing",
            dep.parent_run_uuid,
            dep.pinned_parent_oid
        );
    }
    let meta = store.meta()?;
    let policy = req.approval_policy.unwrap_or(meta.default_approval_policy);
    let mode_str = match req.mode {
        DeliveryMode::FfOnly => "ff-only",
        DeliveryMode::Squash => "squash",
        DeliveryMode::Branch | DeliveryMode::Apply | DeliveryMode::Export => unreachable!(),
    };

    let entry = store.enqueue_delivery(&EnqueueDeliveryInput {
        target_ref,
        run_uuid,
        source_task_id: req.task,
        source_commit_oid: req.expect,
        source_review_revision: req.review_revision,
        delivery_mode: mode_str.into(),
        squash_message: req.message,
        approval_policy: policy,
        approved_to_queue: true,
    })?;

    if !req.no_daemon {
        let _ = daemon::ensure(&pinned.root);
    }
    Ok(entry)
}

pub fn list(
    project_root: &Path,
    target_ref: Option<&str>,
    include_terminal: bool,
) -> Result<CoordQueueResponse> {
    let root = git::project_root(project_root)?;
    let (project_id, _, _) = project_identity(&root)?;
    let entries = match open_store_read_only(&root)? {
        Some(store) => store.list_delivery_queue(target_ref, include_terminal)?,
        None => Vec::new(),
    };
    let daemon_status = daemon::status(&root)?;
    Ok(CoordQueueResponse {
        project_id,
        target_ref: target_ref.map(str::to_owned),
        entries,
        daemon: daemon_status,
    })
}

pub fn reorder(
    project_root: &Path,
    target_ref: &str,
    order: &[i64],
) -> Result<CoordQueueResponse> {
    let root = git::project_root(project_root)?;
    let (project_id, mut store) = open_store(&root)?;
    let entries = store.reorder_delivery_queue(target_ref, order)?;
    let daemon_status = daemon::status(&root)?;
    Ok(CoordQueueResponse {
        project_id,
        target_ref: Some(target_ref.to_owned()),
        entries,
        daemon: daemon_status,
    })
}

pub fn reapprove(
    project_root: &Path,
    entry_id: i64,
    attempt: u32,
    expected_commit: &str,
    no_daemon: bool,
) -> Result<CoordDeliveryEntry> {
    let root = git::project_root(project_root)?;
    let (_, mut store) = open_store(&root)?;
    let updated = store.reapprove_delivery(entry_id, attempt, expected_commit)?;
    if !no_daemon {
        let _ = daemon::ensure(&root);
    }
    Ok(updated)
}

pub fn set_paused(project_root: &Path, entry_id: i64, paused: bool) -> Result<CoordDeliveryEntry> {
    let root = git::project_root(project_root)?;
    let (_, mut store) = open_store(&root)?;
    store.set_delivery_paused(entry_id, paused)
}

pub fn cancel(project_root: &Path, entry_id: i64) -> Result<CoordDeliveryEntry> {
    let root = git::project_root(project_root)?;
    let (_, mut store) = open_store(&root)?;
    store.cancel_delivery(entry_id)
}

/// Continue manual resolution in a retained conflicted delivery worktree.
/// Validates clean merge, no leftover conflict markers, and same-batch landed contract protection,
/// then runs integration checks and publishes a new review revision awaiting re-approval.
pub fn continue_manual_resolution(
    project_root: &Path,
    entry_id: i64,
) -> Result<CoordDeliveryEntry> {
    let root = git::project_root(project_root)?;
    let (project_id, mut store) = open_store(&root)?;
    let entry = store
        .get_delivery_entry(entry_id)?
        .with_context(|| format!("delivery entry #{entry_id} not found"))?;
    ensure!(
        entry.state == DeliveryQueueState::Conflicted,
        "delivery entry #{entry_id} is not conflicted (state={})",
        entry.state.as_str()
    );
    let last_attempt = entry
        .attempts
        .last()
        .context("conflicted entry missing attempt record")?
        .clone();
    let wt = last_attempt
        .worktree_path
        .as_ref()
        .context("conflicted attempt has no retained worktree")?;
    ensure!(wt.is_dir(), "retained conflict worktree no longer exists");

    // Verify conflict markers & unmerged paths are resolved and committed.
    let unmerged = git::git_bytes(wt, &["diff", "--name-only", "--diff-filter=U", "-z", "--"])?;
    ensure!(
        unmerged.is_empty(),
        "conflict worktree still has unmerged paths"
    );
    let status = git::git(wt, &["status", "--porcelain=v1", "--untracked-files=all"])?;
    ensure!(
        status.is_empty(),
        "commit all resolved changes in {} before continuing",
        wt.display()
    );
    let head = git::git(wt, &["rev-parse", "--verify", "HEAD^{commit}"])?;
    ensure!(
        head != last_attempt.expected_target_oid,
        "expected a new resolved commit on top of {}",
        last_attempt.expected_target_oid
    );
    ensure!(
        git::is_ancestor(&root, &last_attempt.expected_target_oid, &head)?,
        "resolved commit does not descend from {}",
        last_attempt.expected_target_oid
    );

    // Check no leftover conflict markers in previously conflicted files.
    for path in &last_attempt.conflicted_paths {
        let code = git::git_command(
            wt,
            &[
                "--literal-pathspecs",
                "grep",
                "-a",
                "-q",
                "-E",
                "-e",
                "^[[:blank:]]*(<{7}|={7}|>{7})",
                &head,
                "--",
                path,
            ],
        )
        .status()?
        .code();
        ensure!(
            code == Some(1),
            "resolved commit still contains conflict markers in {path}"
        );
    }

    let run = store
        .get_run(&entry.run_uuid)?
        .context("delivery entry references unknown run")?;

    // Check same-batch landed contracts (RFC Decision 8.3 & C14).
    check_landed_contracts_for_run(
        &store,
        &root,
        &entry.target_ref,
        &run.base_oid,
        &last_attempt.expected_target_oid,
        &head,
    )?;

    let mut inbox = backend::existing(&run.db_path)?;
    let target = delivery_ext::Target {
        project: root.clone(),
        task: entry.source_task_id,
    };
    let cand = delivery_ext::Candidate::read(&inbox, &target)?;
    let (checks, _) = cand.checks(&inbox, entry.source_task_id)?;

    let tip = resolve_target_tip(&root, &entry.target_ref)?;
    ensure!(
        tip == last_attempt.expected_target_oid,
        "target branch {} moved while resolving conflict; re-enqueue or tick to rebase",
        entry.target_ref
    );

    let rebased_project = Project {
        base: last_attempt.expected_target_oid.clone(),
        ..cand.project.clone()
    };
    let pinned_ref = format!(
        "refs/qiao/coord/{project_id}/queue/{}/{}",
        entry.entry_id, last_attempt.attempt
    );
    git::git(
        &root,
        &["update-ref", "--no-deref", &pinned_ref, &head],
    )?;

    store.set_delivery_state(entry.entry_id, DeliveryQueueState::Verifying, None)?;
    let started = now_epoch_ms();
    let tested = match git::verify_worktree(
        &rebased_project,
        wt.clone(),
        &head,
        &checks.command,
        checks.options(&run.db_path, entry.source_task_id, cand.attempt + 1),
        &|| Ok(false),
        &|_, _, _| Ok(()),
    ) {
        Ok(tested) => tested,
        Err(err) => {
            let msg = format!("{err:#}");
            store.update_delivery_attempt(
                entry.entry_id,
                last_attempt.attempt,
                None,
                Some(&pinned_ref),
                Some(ReplayKind::ManualMediated),
                Some(&head),
                None,
                None,
                None,
                Some(CheckStatus::Failed),
                None,
                true,
            )?;
            store.set_delivery_state(entry.entry_id, DeliveryQueueState::Failed, Some(&msg))?;
            return Err(err);
        }
    };

    let pin = ReviewPin {
        task: entry.source_task_id,
        commit: &cand.change.commit,
        revision: cand.revision,
    };
    let verification = tested
        .verification
        .as_ref()
        .context("missing verification evidence")?;
    let (_, new_rev) = inbox.publish_rebase(
        &pin,
        &cand.project,
        &rebased_project,
        &serde_json::to_string(&tested)?,
        wt,
        started,
        verification,
    )?;
    if let Some(dir) = tested.artifacts {
        let _ = dir.keep();
    }

    let diff_excerpt = git::git(
        wt,
        &[
            "diff",
            "--no-color",
            "--no-ext-diff",
            &last_attempt.expected_target_oid,
            &tested.commit,
            "--",
        ],
    )
    .unwrap_or_default();
    let truncated = diff_excerpt.len() > 256 * 1024;
    let excerpt = if truncated {
        &diff_excerpt[..diff_excerpt.floor_char_boundary(256 * 1024)]
    } else {
        &diff_excerpt
    };

    store.update_delivery_attempt(
        entry.entry_id,
        last_attempt.attempt,
        None,
        Some(&pinned_ref),
        Some(ReplayKind::ManualMediated),
        Some(&tested.commit),
        None,
        None,
        Some((excerpt, truncated)),
        Some(CheckStatus::Passed),
        tested.check_log.as_deref(),
        true,
    )?;
    // Mediated resolution ALWAYS requires human re-approval (RFC Invariant 2).
    store.set_delivery_state(entry.entry_id, DeliveryQueueState::NeedsReapproval, None)?;
    // Update stored source revision/commit pointer so reapproval lands cleanly.
    let _ = update_run_candidate_pointer(&mut store, &run.run_uuid, &tested.commit, new_rev);

    store
        .get_delivery_entry(entry.entry_id)?
        .context("delivery entry missing")
}

/// Resolve a conflicted delivery queue entry using an AI conflict resolver agent (RFC 4.4 & C11).
/// Enforces zero leftover markers, same-batch landed contract protection, full re-verification,
/// and ALWAYS stops at `needs_reapproval` with `remerge-diff` regardless of project approval policy.
pub fn resolve_with_agent(
    project_root: &Path,
    entry_id: i64,
    resolver: ConflictResolver,
) -> Result<CoordDeliveryEntry> {
    let root = git::project_root(project_root)?;
    let (project_id, mut store) = open_store(&root)?;
    mediate_conflicted_entry(&mut store, &root, &project_id, entry_id, &resolver)
}

fn mediate_conflicted_entry(
    store: &mut CoordStore,
    root: &Path,
    project_id: &str,
    entry_id: i64,
    resolver: &ConflictResolver,
) -> Result<CoordDeliveryEntry> {
    resolver.validate()?;
    let entry = store
        .get_delivery_entry(entry_id)?
        .with_context(|| format!("delivery entry #{entry_id} not found"))?;
    ensure!(
        entry.state == DeliveryQueueState::Conflicted,
        "delivery entry #{entry_id} is not conflicted (state={})",
        entry.state.as_str()
    );
    let last_attempt = entry
        .attempts
        .last()
        .context("conflicted entry missing attempt record")?
        .clone();
    let wt = last_attempt
        .worktree_path
        .as_ref()
        .context("conflicted attempt has no retained worktree")?;
    ensure!(wt.is_dir(), "retained conflict worktree no longer exists");

    let tip = resolve_target_tip(root, &entry.target_ref)?;
    ensure!(
        tip == last_attempt.expected_target_oid,
        "target branch {} moved while preparing AI mediation; tick to rebase",
        entry.target_ref
    );

    let run = store
        .get_run(&entry.run_uuid)?
        .context("delivery entry references unknown run")?;
    let protected_contracts =
        active_protected_contract_paths(store, root, &entry.target_ref, &run.base_oid)?;
    let target_log = git::git(
        root,
        &[
            "log",
            "--oneline",
            "-n",
            "10",
            &format!("{}..{}", run.base_oid, last_attempt.expected_target_oid),
        ],
    )
    .unwrap_or_default();
    let incoming_stat = git::git(
        root,
        &[
            "diff",
            "--stat",
            &run.base_oid,
            &entry.source_commit_oid,
            "--",
        ],
    )
    .unwrap_or_default();
    let ours_context = json!({
        "target_ref": entry.target_ref,
        "target_tip_oid": last_attempt.expected_target_oid,
        "recent_commits_since_base": target_log.lines().collect::<Vec<_>>(),
    });
    let theirs_context = json!({
        "run_uuid": run.run_uuid,
        "request_summary": run.request_summary,
        "source_commit_oid": entry.source_commit_oid,
        "diffstat": incoming_stat,
    });

    store.update_delivery_attempt(
        entry.entry_id,
        last_attempt.attempt,
        None,
        None,
        Some(ReplayKind::AiMediated),
        None,
        Some(&resolver.agent),
        None,
        None,
        Some(CheckStatus::Pending),
        None,
        false,
    )?;
    store.set_delivery_state(entry.entry_id, DeliveryQueueState::Mediating, None)?;

    let mediated = match mediation::mediate_delivery_conflict(&mediation::MediationRequest {
        project_root: root,
        worktree: wt,
        base_oid: &run.base_oid,
        expected_target_oid: &last_attempt.expected_target_oid,
        source_commit_oid: &entry.source_commit_oid,
        conflicted_paths: &last_attempt.conflicted_paths,
        ours_context,
        theirs_context,
        protected_contracts: &protected_contracts,
        resolver,
    }) {
        Ok(outcome) => outcome,
        Err(err) => {
            let msg = format!("AI mediation failed (worktree retained at {}): {err:#}", wt.display());
            store.set_delivery_state(entry.entry_id, DeliveryQueueState::Conflicted, Some(&msg))?;
            return Err(err);
        }
    };

    // Same-batch landed contract protection (RFC Decision 8.3 & C14).
    if let Err(err) = check_landed_contracts_for_run(
        store,
        root,
        &entry.target_ref,
        &run.base_oid,
        &last_attempt.expected_target_oid,
        &mediated.commit_oid,
    ) {
        let msg = format!("{err:#}");
        store.update_delivery_attempt(
            entry.entry_id,
            last_attempt.attempt,
            None,
            None,
            Some(ReplayKind::AiMediated),
            Some(&mediated.commit_oid),
            Some(&mediated.resolver_agent),
            None,
            Some((&mediated.remerge_diff_excerpt, mediated.remerge_diff_truncated)),
            Some(CheckStatus::Failed),
            None,
            true,
        )?;
        store.set_delivery_state(entry.entry_id, DeliveryQueueState::Failed, Some(&msg))?;
        return Err(err);
    }

    let mut inbox = backend::existing(&run.db_path)?;
    let target = delivery_ext::Target {
        project: root.to_owned(),
        task: entry.source_task_id,
    };
    let cand = delivery_ext::Candidate::read(&inbox, &target)?;
    let (checks, _) = cand.checks(&inbox, entry.source_task_id)?;

    let rebased_project = Project {
        base: last_attempt.expected_target_oid.clone(),
        ..cand.project.clone()
    };
    let pinned_ref = format!(
        "refs/qiao/coord/{project_id}/queue/{}/{}",
        entry.entry_id, last_attempt.attempt
    );
    git::git(
        root,
        &["update-ref", "--no-deref", &pinned_ref, &mediated.commit_oid],
    )?;

    store.update_delivery_attempt(
        entry.entry_id,
        last_attempt.attempt,
        None,
        Some(&pinned_ref),
        Some(ReplayKind::AiMediated),
        Some(&mediated.commit_oid),
        Some(&mediated.resolver_agent),
        None,
        Some((&mediated.remerge_diff_excerpt, mediated.remerge_diff_truncated)),
        Some(CheckStatus::Running),
        None,
        false,
    )?;
    store.set_delivery_state(entry.entry_id, DeliveryQueueState::Verifying, None)?;

    let started = now_epoch_ms();
    let tested = match git::verify_worktree(
        &rebased_project,
        wt.clone(),
        &mediated.commit_oid,
        &checks.command,
        checks.options(&run.db_path, entry.source_task_id, cand.attempt + 1),
        &|| Ok(false),
        &|_, _, _| Ok(()),
    ) {
        Ok(tested) => tested,
        Err(err) => {
            let msg = format!("AI-mediated verification failed: {err:#}");
            store.update_delivery_attempt(
                entry.entry_id,
                last_attempt.attempt,
                None,
                Some(&pinned_ref),
                Some(ReplayKind::AiMediated),
                Some(&mediated.commit_oid),
                Some(&mediated.resolver_agent),
                None,
                Some((&mediated.remerge_diff_excerpt, mediated.remerge_diff_truncated)),
                Some(CheckStatus::Failed),
                None,
                true,
            )?;
            store.set_delivery_state(entry.entry_id, DeliveryQueueState::Failed, Some(&msg))?;
            return Err(err);
        }
    };

    let pin = ReviewPin {
        task: entry.source_task_id,
        commit: &cand.change.commit,
        revision: cand.revision,
    };
    let verification = tested
        .verification
        .as_ref()
        .context("missing verification evidence")?;
    let (_, new_rev) = inbox.publish_rebase(
        &pin,
        &cand.project,
        &rebased_project,
        &serde_json::to_string(&tested)?,
        wt,
        started,
        verification,
    )?;
    if let Some(dir) = tested.artifacts {
        let _ = dir.keep();
    }

    store.update_delivery_attempt(
        entry.entry_id,
        last_attempt.attempt,
        None,
        Some(&pinned_ref),
        Some(ReplayKind::AiMediated),
        Some(&tested.commit),
        Some(&mediated.resolver_agent),
        None,
        Some((&mediated.remerge_diff_excerpt, mediated.remerge_diff_truncated)),
        Some(CheckStatus::Passed),
        tested.check_log.as_deref(),
        true,
    )?;
    // C11 / RFC Invariant 2: AI mediation ALWAYS requires human re-approval even under `auto_on_clean_replay`!
    store.set_delivery_state(entry.entry_id, DeliveryQueueState::NeedsReapproval, None)?;
    let _ = update_run_candidate_pointer(store, &run.run_uuid, &tested.commit, new_rev);

    store
        .get_delivery_entry(entry.entry_id)?
        .context("delivery entry missing")
}

/// Recover interrupted queue entries after a crash (RFC 4.3 & C8).
pub fn recover_queue(project_root: &Path) -> Result<()> {
    let root = git::project_root(project_root)?;
    let (_, mut store) = open_store(&root)?;
    let entries = store.list_delivery_queue(None, false)?;
    for entry in entries {
        match entry.state {
            DeliveryQueueState::Applying => {
                let tip = resolve_target_tip(&root, &entry.target_ref)?;
                let last = entry.attempts.last();
                let cand_oid = last.and_then(|a| a.candidate_oid.as_deref());
                let expected = last.map(|a| a.expected_target_oid.as_str());
                let already_landed = match (cand_oid, expected) {
                    (Some(cand), _) if tip == cand => true,
                    (Some(cand), Some(exp)) if entry.delivery_mode == "squash" => {
                        // For squash mode, commit OID is newly minted with parent == exp and tree == cand^{tree}.
                        let tip_parent = git::git(&root, &["rev-parse", &format!("{tip}^")]).ok();
                        let tip_tree = git::git(&root, &["rev-parse", &format!("{tip}^{{tree}}")]).ok();
                        let cand_tree = git::git(&root, &["rev-parse", &format!("{cand}^{{tree}}")]).ok();
                        tip_parent.as_deref() == Some(exp) && tip_tree.is_some() && tip_tree == cand_tree
                    }
                    _ => false,
                };
                if already_landed {
                    finalize_delivered(&mut store, &root, &entry, &tip)?;
                } else if expected == Some(tip.as_str()) {
                    store.set_delivery_state(entry.entry_id, DeliveryQueueState::ReadyToLand, None)?;
                } else {
                    store.set_delivery_state(
                        entry.entry_id,
                        DeliveryQueueState::Queued,
                        Some("target branch moved during crash recovery; requeuing for replay"),
                    )?;
                }
            }
            DeliveryQueueState::Rebasing
            | DeliveryQueueState::Mediating
            | DeliveryQueueState::Verifying => {
                store.set_delivery_state(
                    entry.entry_id,
                    DeliveryQueueState::Queued,
                    Some("recovered interrupted replay/mediation/verification; requeued"),
                )?;
            }
            _ => {}
        }
    }
    Ok(())
}

/// Advance the delivery queue by one deterministic pass across all target refs.
/// Returns `true` if any state transition / progress occurred.
pub fn tick_queue(project_root: &Path) -> Result<bool> {
    let root = git::project_root(project_root)?;
    let (project_id, common_dir, state_dir) = project_identity(&root)?;
    let _ = common_dir;
    let (_, mut store) = open_store(&root)?;
    let entries = store.list_delivery_queue(None, false)?;
    if entries.is_empty() {
        return Ok(false);
    }

    // Group entries by target_ref.
    let mut by_ref: std::collections::BTreeMap<String, Vec<CoordDeliveryEntry>> =
        std::collections::BTreeMap::new();
    for entry in entries {
        by_ref
            .entry(entry.target_ref.clone())
            .or_default()
            .push(entry);
    }

    let mut progressed = false;
    for (target_ref, mut group) in by_ref {
        group.sort_by_key(|e| (e.position, e.entry_id));
        let tip = match resolve_target_tip(&root, &target_ref) {
            Ok(t) => t,
            Err(_) => continue,
        };

        // First invalidate any ready_to_land / needs_reapproval entry whose expected_target_oid diverged (C5).
        for entry in &mut group {
            if matches!(
                entry.state,
                DeliveryQueueState::ReadyToLand | DeliveryQueueState::NeedsReapproval
            ) {
                let stale = entry
                    .attempts
                    .last()
                    .is_some_and(|a| a.expected_target_oid != tip);
                if stale {
                    store.set_delivery_state(
                        entry.entry_id,
                        DeliveryQueueState::Queued,
                        Some("target branch advanced; invalidating stale candidate for replay"),
                    )?;
                    entry.state = DeliveryQueueState::Queued;
                    progressed = true;
                }
            }
        }

        // Strict per-target-ref serialization: pick only the head entry.
        let Some(head) = group.first() else {
            continue;
        };
        if head.paused {
            continue;
        }
        // Guard stacked dependent runs: block stale candidates and wait for undelivered parents.
        let run_deps = store.list_run_deps(Some(&head.run_uuid))?;
        if let Some(stale_dep) = run_deps.iter().find(|d| d.stale) {
            if head.state != DeliveryQueueState::Failed {
                let msg = format!(
                    "run_dep_stale: parent run {} updated its candidate (pinned {:?}); rebase and run `qiao coord refresh-dep`",
                    stale_dep.parent_run_uuid, stale_dep.pinned_parent_oid
                );
                store.set_delivery_state(head.entry_id, DeliveryQueueState::Failed, Some(&msg))?;
                progressed = true;
            }
            continue;
        }
        let mut waiting_parent = false;
        for dep in &run_deps {
            if let Some(parent) = store.get_run(&dep.parent_run_uuid)? {
                let _ = super::sync_run_record_if_present(&mut store, &parent.db_path);
                if let Some(refreshed) = store.get_run(&dep.parent_run_uuid)?
                    && refreshed.run_status != "delivered"
                {
                    waiting_parent = true;
                    break;
                }
            }
        }
        if waiting_parent {
            continue;
        }
        match head.state {
            DeliveryQueueState::Queued => {
                process_queued_head(&mut store, &root, &project_id, &state_dir, head, &tip)?;
                progressed = true;
            }
            DeliveryQueueState::ReadyToLand => {
                if attempt_land_head(&mut store, &root, head, &tip)? {
                    progressed = true;
                }
            }
            // Conflicted, NeedsReapproval, Failed, Mediating wait for operator/resolver action.
            _ => {}
        }
    }
    Ok(progressed)
}

fn process_queued_head(
    store: &mut CoordStore,
    root: &Path,
    project_id: &str,
    state_dir: &Path,
    entry: &CoordDeliveryEntry,
    tip: &str,
) -> Result<()> {
    let run = store
        .get_run(&entry.run_uuid)?
        .context("delivery entry references unknown run")?;
    let mut inbox = backend::existing(&run.db_path)?;
    let _task_guard = background::try_task_guard(&run.db_path, entry.source_task_id)?
        .context("another worker currently owns the integration task")?;

    let target = delivery_ext::Target {
        project: root.to_owned(),
        task: entry.source_task_id,
    };
    let cand = delivery_ext::Candidate::read(&inbox, &target)?;

    // Case A: target_ref tip equals the candidate's verified base -> fast-forward, no replay needed!
    if cand.project.base == tip {
        let attempt = store.begin_delivery_attempt(entry.entry_id, tip, ReplayKind::FastForward)?;
        store.update_delivery_attempt(
            entry.entry_id,
            attempt,
            Some(&cand.change.worktree),
            None,
            Some(ReplayKind::FastForward),
            Some(&cand.change.commit),
            None,
            None,
            None,
            Some(CheckStatus::Passed),
            cand.change.check_log.as_deref(),
            true,
        )?;
        let next_state = if entry.approval_policy == ApprovalPolicy::AutoOnCleanReplay
            && entry.approved_to_queue_at_ms.is_some()
        {
            DeliveryQueueState::ReadyToLand
        } else {
            DeliveryQueueState::NeedsReapproval
        };
        store.set_delivery_state(entry.entry_id, next_state, None)?;
        return Ok(());
    }

    // Case B: target_ref moved ahead -> replay base..candidate onto tip in an isolated delivery worktree.
    let (checks, _) = cand.checks(&inbox, entry.source_task_id)?;
    let attempt = store.begin_delivery_attempt(entry.entry_id, tip, ReplayKind::CleanReplay)?;

    let delivery_dir = state_dir.join("delivery");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&delivery_dir)?;
    let wt_dest = delivery_dir.join(format!("entry-{}-attempt-{attempt}", entry.entry_id));
    let rebased_project = Project {
        base: tip.to_owned(),
        ..cand.project.clone()
    };
    let wt = git::worktree_at(&rebased_project, &wt_dest, tip)?;
    git::bind_owner(&inbox, entry.source_task_id, &wt)?;

    // Synthetic single-parent patch commit capturing exactly `cand.project.base..cand.change.commit`.
    let tree = git::git(&wt, &["rev-parse", &format!("{}^{{tree}}", cand.change.commit)])?;
    let patch = git::git(
        &wt,
        &[
            "commit-tree",
            &tree,
            "-p",
            &cand.project.base,
            "-m",
            "Replay Qiao delivery queue candidate",
        ],
    )?;

    let cherry = git::git_command(&wt, &["cherry-pick", "--no-commit", &patch]).output()?;
    if !cherry.status.success() {
        // C3: NEVER delete the conflicted worktree! Retain full conflict context for operator / AI resolver.
        let unmerged_bytes =
            git::git_bytes(&wt, &["diff", "--name-only", "-z", "--diff-filter=U", "--"])
                .unwrap_or_default();
        let conflicted: Vec<String> = unmerged_bytes
            .split(|&b| b == 0)
            .filter(|s| !s.is_empty())
            .map(|s| String::from_utf8_lossy(s).into_owned())
            .collect();
        let msg = format!(
            "replay conflict on {} ({} file(s)); worktree retained at {}",
            entry.target_ref,
            conflicted.len(),
            wt.display()
        );
        store.update_delivery_attempt(
            entry.entry_id,
            attempt,
            Some(&wt),
            None,
            Some(ReplayKind::CleanReplay),
            None,
            None,
            Some(&conflicted),
            None,
            Some(CheckStatus::Pending),
            None,
            false,
        )?;
        store.set_delivery_state(entry.entry_id, DeliveryQueueState::Conflicted, Some(&msg))?;
        // If the source pipeline configured `on_conflict`, automatically run AI conflict mediation (C11).
        // Failures keep the entry in `Conflicted` with the worktree intact; successes stop at `NeedsReapproval`.
        if let Ok(Some(resolver)) = inbox.task_conflict_resolver(entry.source_task_id) {
            drop(_task_guard);
            drop(inbox);
            let _ = mediate_conflicted_entry(store, root, project_id, entry.entry_id, &resolver);
        }
        return Ok(());
    }

    // Clean replay! Commit, pin ref, check same-batch landed contracts, then run verification checks.
    git::git(
        &wt,
        &[
            "commit",
            "--allow-empty",
            "-m",
            &format!("Replay Qiao review r{} ({})", cand.revision, cand.change.commit),
        ],
    )?;
    let replayed_oid = git::git(&wt, &["rev-parse", "--verify", "HEAD^{commit}"])?;
    let pinned_ref = format!(
        "refs/qiao/coord/{project_id}/queue/{}/{attempt}",
        entry.entry_id
    );
    git::git(
        root,
        &["update-ref", "--no-deref", &pinned_ref, &replayed_oid],
    )?;

    // Check same-batch landed contracts before spending verification compute (RFC Decision 8.3 / C14).
    if let Err(err) = check_landed_contracts_for_run(
        store,
        root,
        &entry.target_ref,
        &run.base_oid,
        tip,
        &replayed_oid,
    ) {
        let msg = format!("{err:#}");
        store.update_delivery_attempt(
            entry.entry_id,
            attempt,
            Some(&wt),
            Some(&pinned_ref),
            Some(ReplayKind::CleanReplay),
            Some(&replayed_oid),
            None,
            None,
            None,
            Some(CheckStatus::Failed),
            None,
            true,
        )?;
        store.set_delivery_state(entry.entry_id, DeliveryQueueState::Failed, Some(&msg))?;
        return Ok(());
    }

    store.update_delivery_attempt(
        entry.entry_id,
        attempt,
        Some(&wt),
        Some(&pinned_ref),
        Some(ReplayKind::CleanReplay),
        Some(&replayed_oid),
        None,
        None,
        None,
        Some(CheckStatus::Running),
        None,
        false,
    )?;
    store.set_delivery_state(entry.entry_id, DeliveryQueueState::Verifying, None)?;

    let started = now_epoch_ms();
    let tested = match git::verify_worktree(
        &rebased_project,
        wt.clone(),
        &replayed_oid,
        &checks.command,
        checks.options(&run.db_path, entry.source_task_id, cand.attempt + 1),
        &|| Ok(false),
        &|_, _, _| Ok(()),
    ) {
        Ok(t) => t,
        Err(err) => {
            let msg = format!("re-verification failed: {err:#}");
            store.update_delivery_attempt(
                entry.entry_id,
                attempt,
                Some(&wt),
                Some(&pinned_ref),
                None,
                Some(&replayed_oid),
                None,
                None,
                None,
                Some(CheckStatus::Failed),
                None,
                true,
            )?;
            store.set_delivery_state(entry.entry_id, DeliveryQueueState::Failed, Some(&msg))?;
            return Ok(());
        }
    };

    // C5: verify target_ref did not move during verification!
    let tip_after = resolve_target_tip(root, &entry.target_ref)?;
    if tip_after != tip {
        store.update_delivery_attempt(
            entry.entry_id,
            attempt,
            Some(&wt),
            Some(&pinned_ref),
            None,
            Some(&tested.commit),
            None,
            None,
            None,
            Some(CheckStatus::Passed),
            tested.check_log.as_deref(),
            true,
        )?;
        store.set_delivery_state(
            entry.entry_id,
            DeliveryQueueState::Queued,
            Some("target branch moved during verification; requeued for fresh replay"),
        )?;
        return Ok(());
    }

    // Publish rebased review revision in the source run.sqlite.
    let pin = ReviewPin {
        task: entry.source_task_id,
        commit: &cand.change.commit,
        revision: cand.revision,
    };
    let verification = tested
        .verification
        .as_ref()
        .context("missing verification evidence")?;
    let (_, new_rev) = inbox.publish_rebase(
        &pin,
        &cand.project,
        &rebased_project,
        &serde_json::to_string(&tested)?,
        &wt,
        started,
        verification,
    )?;
    if let Some(dir) = tested.artifacts {
        let _ = dir.keep();
    }

    store.update_delivery_attempt(
        entry.entry_id,
        attempt,
        Some(&wt),
        Some(&pinned_ref),
        Some(ReplayKind::CleanReplay),
        Some(&tested.commit),
        None,
        None,
        None,
        Some(CheckStatus::Passed),
        tested.check_log.as_deref(),
        true,
    )?;
    let _ = update_run_candidate_pointer(store, &run.run_uuid, &tested.commit, new_rev);

    let next_state = if entry.approval_policy == ApprovalPolicy::AutoOnCleanReplay
        && entry.approved_to_queue_at_ms.is_some()
    {
        DeliveryQueueState::ReadyToLand
    } else {
        DeliveryQueueState::NeedsReapproval
    };
    store.set_delivery_state(entry.entry_id, next_state, None)?;
    Ok(())
}

fn attempt_land_head(
    store: &mut CoordStore,
    root: &Path,
    entry: &CoordDeliveryEntry,
    tip: &str,
) -> Result<bool> {
    let last = entry
        .attempts
        .last()
        .context("ready_to_land entry missing attempt record")?;
    if last.expected_target_oid != tip {
        store.set_delivery_state(
            entry.entry_id,
            DeliveryQueueState::Queued,
            Some("target branch moved before landing; requeued"),
        )?;
        return Ok(true);
    }
    let cand_oid = last
        .candidate_oid
        .as_deref()
        .context("ready_to_land attempt missing candidate_oid")?;

    // C5: if target_ref is currently checked out in `root`, require clean worktree before applying.
    let checkout = git::project(root)?;
    if checkout.branch.as_deref() == Some(entry.target_ref.as_str()) {
        let dirty = git::git_bytes(
            root,
            &[
                "status",
                "--porcelain=v1",
                "-z",
                "--untracked-files=all",
                "--ignore-submodules=none",
            ],
        )?;
        if !dirty.is_empty() {
            let msg = "waiting for clean source worktree before landing (user edits preserved)";
            if entry.last_error.as_deref() != Some(msg) {
                store.set_delivery_state(
                    entry.entry_id,
                    DeliveryQueueState::ReadyToLand,
                    Some(msg),
                )?;
            }
            return Ok(false);
        }
    }

    let run = store
        .get_run(&entry.run_uuid)?
        .context("delivery entry references unknown run")?;
    let inbox = Inbox::open_read_only(&run.db_path)?;
    let (_, _, _, rev) = inbox.review_candidate_with_revision(entry.source_task_id)?;
    let review_revision = rev.context("missing active review_revision for landing")?;

    let delivery_mode: DeliveryMode = entry
        .delivery_mode
        .parse()
        .map_err(|e: &str| anyhow::anyhow!(e))?;
    let target_branch = if delivery_mode == DeliveryMode::Squash {
        entry
            .target_ref
            .strip_prefix("refs/heads/")
            .map(str::to_owned)
    } else {
        None
    };

    store.set_delivery_state(entry.entry_id, DeliveryQueueState::Applying, None)?;
    let approve_res = backend::approve_skip_coord_hook(
        &run.db_path,
        root,
        entry.source_task_id,
        cand_oid,
        review_revision,
        DeliveryOptions {
            mode: delivery_mode,
            target_branch,
            message: entry.squash_message.clone(),
            target_dir: None,
        },
    );

    match approve_res {
        Ok(approved) => {
            let landed_oid = approved
                .delivery
                .as_ref()
                .map(|d| d.delivered_commit.as_str())
                .unwrap_or(cand_oid);
            finalize_delivered(store, root, entry, landed_oid)?;
            Ok(true)
        }
        Err(err) => {
            let msg = format!("{err:#}");
            let tip_now = resolve_target_tip(root, &entry.target_ref).unwrap_or_default();
            if tip_now != tip {
                store.set_delivery_state(
                    entry.entry_id,
                    DeliveryQueueState::Queued,
                    Some(&format!("target moved during apply ({msg}); requeued")),
                )?;
            } else {
                store.set_delivery_state(
                    entry.entry_id,
                    DeliveryQueueState::ReadyToLand,
                    Some(&msg),
                )?;
            }
            Ok(false)
        }
    }
}

fn finalize_delivered(
    store: &mut CoordStore,
    root: &Path,
    entry: &CoordDeliveryEntry,
    landed_oid: &str,
) -> Result<()> {
    let run = store.get_run(&entry.run_uuid)?;
    let mut patterns = Vec::new();
    let mut literals = Vec::new();
    if let Some(run) = &run
        && let Ok(inbox) = Inbox::open_read_only(&run.db_path)
        && let Ok(locks) = inbox.contract_locks()
    {
        for lock in locks.locks.into_iter().filter(|l| l.active) {
            for p in lock.locked_paths {
                if p.contains('*') || p.contains('?') || p.ends_with('/') {
                    patterns.push(p);
                } else {
                    literals.push(p);
                }
            }
        }
    }

    store.set_delivery_state(entry.entry_id, DeliveryQueueState::Delivered, None)?;
    store.on_run_delivered(
        &entry.run_uuid,
        &entry.target_ref,
        landed_oid,
        &patterns,
        &literals,
    )?;
    retire_expired_landed_contracts(store, root, &entry.target_ref)?;
    Ok(())
}

fn active_protected_contract_paths(
    store: &CoordStore,
    root: &Path,
    target_ref: &str,
    run_base_oid: &str,
) -> Result<Vec<String>> {
    let contracts = store.active_landed_contracts(Some(target_ref))?;
    let mut paths = BTreeSet::new();
    for c in &contracts {
        if git::is_ancestor(root, &c.delivered_commit_oid, run_base_oid).unwrap_or(false) {
            continue;
        }
        paths.extend(c.patterns.iter().cloned());
        paths.extend(c.literal_paths.iter().cloned());
    }
    Ok(paths.into_iter().collect())
}

/// RFC Decision 8.3 & C14: enforce landed batch contracts ONLY for older parallel runs
/// whose `run_base_oid` does NOT descend from `contract.delivered_commit_oid`.
pub fn check_landed_contracts_for_run(
    store: &CoordStore,
    root: &Path,
    target_ref: &str,
    run_base_oid: &str,
    replay_base_oid: &str,
    candidate_oid: &str,
) -> Result<()> {
    let contracts = store.active_landed_contracts(Some(target_ref))?;
    if contracts.is_empty() {
        return Ok(());
    }
    let changed_bytes = git::git_bytes(
        root,
        &[
            "diff",
            "--name-only",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
            "-z",
            replay_base_oid,
            candidate_oid,
            "--",
        ],
    )?;
    let changed: Vec<String> = changed_bytes
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect();
    if changed.is_empty() {
        return Ok(());
    }

    let mut violated = BTreeSet::new();
    for c in &contracts {
        // Only applies to parallel runs started BEFORE `c.delivered_commit_oid` was in their ancestry!
        if git::is_ancestor(root, &c.delivered_commit_oid, run_base_oid).unwrap_or(false) {
            continue;
        }
        let globs: Vec<Glob> = c
            .patterns
            .iter()
            .filter_map(|p| Glob::parse(p.strip_suffix('/').unwrap_or(p).to_owned()).ok())
            .collect();
        let literals: BTreeSet<&str> = c.literal_paths.iter().map(String::as_str).collect();
        for path in &changed {
            let parts: Vec<_> = path.split('/').collect();
            if literals.contains(path.as_str()) || globs.iter().any(|g| g.matches_rooted(&parts)) {
                violated.insert(path.clone());
            }
        }
    }
    if !violated.is_empty() {
        bail!(
            "contract_path_violation: cross-run replay modified protected landed contract paths {}",
            serde_json::to_string(&violated)?
        );
    }
    Ok(())
}

/// Automatically retire landed batch contracts once every active/unlanded run's base includes `delivered_commit_oid`.
pub fn retire_expired_landed_contracts(
    store: &mut CoordStore,
    root: &Path,
    target_ref: &str,
) -> Result<()> {
    let contracts = store.active_landed_contracts(Some(target_ref))?;
    if contracts.is_empty() {
        return Ok(());
    }
    let live_runs = store.list_runs(false)?;
    let mut to_retire = Vec::new();
    for c in contracts {
        let any_older_parallel = live_runs.iter().any(|r| {
            r.run_uuid != c.source_run_uuid
                && !matches!(r.run_status.as_str(), "delivered" | "cancelled" | "superseded" | "failed")
                && !git::is_ancestor(root, &c.delivered_commit_oid, &r.base_oid).unwrap_or(false)
        });
        if !any_older_parallel {
            to_retire.push(c.id);
        }
    }
    store.retire_landed_contracts(&to_retire)?;
    Ok(())
}

fn resolve_target_tip(root: &Path, target_ref: &str) -> Result<String> {
    git::git(
        root,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{target_ref}^{{commit}}"),
        ],
    )
}

fn update_run_candidate_pointer(
    store: &mut CoordStore,
    run_uuid: &str,
    commit: &str,
    revision: i64,
) -> Result<()> {
    if let Some(run) = store.get_run(run_uuid)? {
        store.upsert_run(&qiao_core::coord_store::RegisterRunInput {
            run_uuid: run.run_uuid,
            source_ticket_id: run.source_ticket_id,
            db_path: run.db_path,
            project_root: run.project_root,
            base_oid: run.base_oid,
            target_ref: run.target_ref,
            request_summary: run.request_summary,
            relation_mode: run.relation_mode,
            alternative_group: run.alternative_group,
            run_status: run.run_status,
            candidate_task_id: run.candidate_task_id,
            candidate_oid: Some(commit.to_owned()),
            candidate_revision: Some(revision),
        })?;
    }
    Ok(())
}
