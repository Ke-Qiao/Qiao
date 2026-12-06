//! Project-level coordination module: project identity, auto-registration, radar,
//! brief, ticket intake/triage, delivery queue, and on-demand background coordinator.
pub mod brief;
pub mod daemon;
pub mod leases;
pub mod mediation;
pub mod merge_tree;
pub mod negotiator;
pub mod preview;
pub mod queue;
pub mod radar;
pub mod semantic_review;
pub mod symbols;
pub mod tickets;
pub mod triage;
pub mod triage_ai;

use crate::{backend, git};
use anyhow::{Context, Result, ensure};
use clap::{Args, Subcommand};
use qiao_core::{
    Inbox,
    coord_store::{CoordStore, GcProtection, RegisterRunInput},
    crypto::sha256_hex,
};
use qiao_protocol::coordination::*;
use serde_json::{Value, json, to_value};
use std::{
    env,
    path::{Path, PathBuf},
};

/// Resolve stable local project identity `(project_id, canonical_common_dir, state_dir)`
/// using normalized `git --git-common-dir` (RFC Decision 1 & C9).
pub fn project_identity(project_root: &Path) -> Result<(String, PathBuf, PathBuf)> {
    let common_dir = git::common_dir(project_root)?.canonicalize()?;
    let common_str = common_dir
        .to_str()
        .context("non-UTF8 Git common directory")?;
    let project_id = sha256_hex(common_str.as_bytes())[..32].to_owned();
    let base = match env::var_os("QIAO_COORD_STATE_DIR").filter(|v| !v.is_empty()) {
        Some(custom) => PathBuf::from(custom),
        None => qiao::network::state_dir(None, "Projects")?,
    };
    let state_dir = base.join(&project_id);
    Ok((project_id, common_dir, state_dir))
}

pub fn open_store(project_root: &Path) -> Result<(String, CoordStore)> {
    let (project_id, common_dir, state_dir) = project_identity(project_root)?;
    let common_str = common_dir
        .to_str()
        .context("non-UTF8 Git common directory")?;
    let store = CoordStore::open(&state_dir, &project_id, common_str)?;
    Ok((project_id, store))
}

pub fn open_store_read_only(project_root: &Path) -> Result<Option<CoordStore>> {
    let (_, _, state_dir) = project_identity(project_root)?;
    CoordStore::open_read_only(&state_dir)
}

/// Auto-register or sync a run database into its project's `coordination.sqlite` (C21).
/// Respects both explicit `disable_coord` and the run's persisted `qiao_coord_opt_out` marker.
pub fn register_run_from_db(db: &Path, disable_coord: bool) -> Result<()> {
    if disable_coord || !db.is_file() {
        return Ok(());
    }
    let inbox = Inbox::open_read_only(db)?;
    if inbox.is_coord_opted_out()? {
        return Ok(());
    }
    let Some(project) = inbox.project()? else {
        return Ok(());
    };
    if project.workspace_kind != qiao_core::pipeline::WorkspaceKind::Git {
        return Ok(());
    }
    let (_, mut store) = open_store(&project.root)?;
    sync_run_record_if_present(&mut store, db)
}

/// Sync a run database's live status, candidate commit, approval, or abort into `store`.
pub fn sync_run_record_if_present(store: &mut CoordStore, db: &Path) -> Result<()> {
    if !db.is_file() {
        return Ok(());
    }
    let inbox = Inbox::open_read_only(db)?;
    if inbox.is_coord_opted_out()? {
        return Ok(());
    }
    let Some(project) = inbox.project()? else {
        return Ok(());
    };
    if project.workspace_kind != qiao_core::pipeline::WorkspaceKind::Git {
        return Ok(());
    }
    let Some(run_uuid) = inbox.run_uuid()? else {
        return Ok(());
    };
    let meta = inbox.project_run_metadata()?;
    let (raw_status, _) = inbox.task_counts()?;
    let approval = inbox.approval()?;
    let canonical_db = db.canonicalize()?;

    // Find active integrator candidate if any.
    let mut candidate_task_id = None;
    let mut candidate_oid = None;
    let mut candidate_revision = None;
    if let Ok((_, tasks)) = inbox.inventory_tasks() {
        for task in tasks.iter().rev() {
            if task.agent == "integrator"
                && let Ok((_, rec, _, Some(rev))) = inbox.review_candidate_with_revision(task.id)
                && let Ok(change) = backend::task_change(&rec)
            {
                candidate_task_id = Some(task.id);
                candidate_oid = Some(change.commit);
                candidate_revision = Some(rev);
                break;
            }
        }
    }

    let previous_status = store.get_run(&run_uuid)?.map(|r| r.run_status);
    let effective_status = if approval.is_some() {
        "delivered".to_owned()
    } else if previous_status.as_deref() == Some("superseded") {
        "superseded".to_owned()
    } else {
        raw_status.to_owned()
    };
    let (relation_mode, alternative_group) = inbox.coord_relation()?;

    store.upsert_run(&RegisterRunInput {
        run_uuid: run_uuid.clone(),
        source_ticket_id: None,
        db_path: canonical_db,
        project_root: project.root.clone(),
        base_oid: project.base.clone(),
        target_ref: project.branch.clone(),
        request_summary: meta
            .request_summary
            .unwrap_or_else(|| "(untitled run)".into()),
        relation_mode,
        alternative_group,
        run_status: effective_status.clone(),
        candidate_task_id,
        candidate_oid: candidate_oid.clone(),
        candidate_revision,
    })?;

    // Register cross-run parent dependency once (never overwriting `stale=1` on subsequent syncs).
    if let Ok(Some((parent_uuid, dep_mode, pinned_oid))) = inbox.coord_parent_dep() {
        let existing = store.list_run_deps(Some(&run_uuid)).unwrap_or_default();
        if !existing.iter().any(|d| d.parent_run_uuid == parent_uuid) {
            if store
                .add_run_dep(&run_uuid, &parent_uuid, &dep_mode, pinned_oid.as_deref())
                .is_ok()
                && let Some(oid) = pinned_oid.as_deref()
                && let Ok((project_id, _, _)) = project_identity(&project.root)
            {
                pin_dep_ref(&project.root, &project_id, &run_uuid, &parent_uuid, oid);
            }
        }
    }

    if let Ok(scopes) = inbox.all_write_scopes() {
        for scope in scopes {
            let agent = inbox
                .get(scope.task_id)
                .map(|t| t.agent)
                .unwrap_or_else(|_| "worker".into());
            let attempt = inbox.attempt_number(scope.task_id).unwrap_or(1);
            let violations = (!scope.violation_paths.is_empty()).then_some(scope.violation_paths.as_slice());
            let _ = store.upsert_scope_full(
                &run_uuid,
                scope.task_id,
                attempt,
                &agent,
                &scope.expected_paths,
                &scope.allowed_paths,
                &scope.expanded_paths,
                violations,
            );
        }
    }

    if let Some(oid) = &candidate_oid {
        let _ = store.on_run_candidate_ready(&run_uuid, oid);
    }

    if let Some(app) = approval
        && previous_status.as_deref() != Some("delivered")
    {
        let landed_oid = app
            .delivery
            .as_ref()
            .map(|d| d.delivered_commit.as_str())
            .unwrap_or(app.commit.as_str());
        let target_ref = app
            .delivery
            .as_ref()
            .map(|d| format!("refs/heads/{}", d.target_branch))
            .or_else(|| project.branch.clone())
            .unwrap_or_else(|| "HEAD".into());
        let mut patterns = Vec::new();
        let mut literals = Vec::new();
        if let Ok(locks) = inbox.contract_locks() {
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
        store.on_run_delivered(&run_uuid, &target_ref, landed_oid, &patterns, &literals)?;
        let _ = queue::retire_expired_landed_contracts(store, &project.root, &target_ref);
    } else if matches!(effective_status.as_str(), "failed" | "cancelled")
        && !matches!(previous_status.as_deref(), Some("failed" | "cancelled" | "delivered"))
    {
        store.on_run_aborted(&run_uuid, &effective_status)?;
    }

    Ok(())
}

pub fn expand_scope(
    db: &Path,
    task_id: i64,
    paths: &[String],
    allow_all: bool,
) -> Result<CoordExpandScopeResponse> {
    let inbox = backend::existing(db)?;
    let (updated, commit) = inbox.approve_expanded_scope(task_id, paths, allow_all)?;
    let _ = register_run_from_db(db, false);
    if let Ok(Some(project)) = inbox.project() {
        let _ = radar::scan(&project.root, None);
    }
    Ok(CoordExpandScopeResponse {
        task_id,
        allowed_paths: updated.allowed_paths,
        expanded_paths: updated.expanded_paths,
        commit,
        status: "completed".into(),
    })
}

/// Query GC protection for a Git project (RFC 4.5 & C10).
pub fn gc_protection_for_project(project_root: &Path) -> Result<Option<GcProtection>> {
    let Ok(Some(store)) = open_store_read_only(project_root) else {
        return Ok(None);
    };
    Ok(Some(store.gc_protection()?))
}

pub fn status(project_root: &Path) -> Result<CoordStatusResponse> {
    let root = git::project_root(project_root)?;
    let (_, mut store) = open_store(&root)?;
    for run in store.list_runs(false)? {
        let _ = sync_run_record_if_present(&mut store, &run.db_path);
    }
    let meta = store.meta()?;
    let runs = store.list_runs(false)?;
    let active_runs = runs
        .iter()
        .filter(|r| matches!(r.run_status.as_str(), "pending" | "running"))
        .count();
    let unlanded_runs = runs.iter().filter(|r| r.run_status == "completed").count();
    let pending_tickets = store.list_tickets(false)?.len();
    let collisions = store.list_collisions(None, false)?;
    let open_collisions = collisions
        .iter()
        .filter(|c| c.state != CollisionState::Intentional)
        .count();
    let high_collisions = collisions
        .iter()
        .filter(|c| {
            c.state != CollisionState::Intentional
                && matches!(c.severity, CoordSeverity::High | CoordSeverity::Critical)
        })
        .count();
    let queue_depth = store.list_delivery_queue(None, false)?.len();
    let run_deps = store.list_run_deps(None)?;
    let leases = store.list_leases(false)?;
    let daemon_status = daemon::status(&root)?;
    Ok(CoordStatusResponse {
        meta,
        daemon: daemon_status,
        active_runs,
        unlanded_runs,
        pending_tickets,
        open_collisions,
        high_collisions,
        queue_depth,
        runs,
        run_deps,
        leases,
    })
}

pub fn preview(
    project_root: &Path,
    run_uuids: Option<&[String]>,
    target_ref: Option<&str>,
    verify: bool,
    check: &[String],
    force: bool,
) -> Result<CoordPreviewResponse> {
    preview::run_preview(preview::PreviewRequest {
        project_root,
        run_uuids,
        target_ref,
        verify,
        check,
        force,
    })
}

pub fn events(project_root: &Path, after: i64, limit: usize) -> Result<CoordEventsResponse> {
    let root = git::project_root(project_root)?;
    let Some(store) = open_store_read_only(&root)? else {
        return Ok(CoordEventsResponse {
            next_cursor: after,
            events: Vec::new(),
        });
    };
    let events = store.events(after, limit)?;
    let next_cursor = events.last().map_or(after, |e| e.seq);
    Ok(CoordEventsResponse {
        next_cursor,
        events,
    })
}

pub fn mark_overlap(
    project_root: &Path,
    collision_id: &str,
    intentional: bool,
) -> Result<CoordCollisionRecord> {
    let root = git::project_root(project_root)?;
    let (_, mut store) = open_store(&root)?;
    store.mark_collision_intentional(collision_id, intentional)
}

pub(crate) fn pin_dep_ref(
    project_root: &Path,
    project_id: &str,
    child_run_uuid: &str,
    parent_run_uuid: &str,
    pinned_oid: &str,
) {
    let ref_name = format!("refs/qiao/coord/{project_id}/deps/{child_run_uuid}/{parent_run_uuid}");
    let _ = git::git(
        project_root,
        &["update-ref", "--no-deref", &ref_name, pinned_oid],
    );
}

pub fn refresh_dep(
    project_root: &Path,
    child_run_uuid: &str,
    parent_run_uuid: &str,
    oid: Option<&str>,
) -> Result<CoordRunDep> {
    let root = git::project_root(project_root)?;
    let (project_id, mut store) = open_store(&root)?;
    if let Some(parent) = store.get_run(parent_run_uuid)? {
        let _ = sync_run_record_if_present(&mut store, &parent.db_path);
    }
    let resolved_oid = match oid {
        Some(explicit) if !explicit.trim().is_empty() => explicit.trim().to_owned(),
        _ => {
            let parent = store
                .get_run(parent_run_uuid)?
                .with_context(|| format!("unknown parent run {parent_run_uuid}"))?;
            parent
                .candidate_oid
                .or_else(|| {
                    parent
                        .target_ref
                        .as_deref()
                        .and_then(|r| git::git(&root, &["rev-parse", "--verify", &format!("{r}^{{commit}}")]).ok())
                })
                .context("parent run has no candidate commit to refresh onto")?
        }
    };
    store.refresh_run_dep_pin(child_run_uuid, parent_run_uuid, &resolved_oid)?;
    pin_dep_ref(&root, &project_id, child_run_uuid, parent_run_uuid, &resolved_oid);
    store
        .list_run_deps(Some(child_run_uuid))?
        .into_iter()
        .find(|d| d.parent_run_uuid == parent_run_uuid)
        .context("refreshed run dependency missing")
}

// ==================== CLI Subcommands ====================

#[derive(Args)]
pub struct PreviewArgs {
    #[arg(long)]
    pub project: PathBuf,
    #[arg(long = "run")]
    pub runs: Vec<String>,
    #[arg(long)]
    pub target_ref: Option<String>,
    /// Run L4-B combined verification in an ephemeral worktree reusing build caches.
    #[arg(long)]
    pub verify: bool,
    /// Shell verification command for `--verify` (defaults to run/project check config).
    #[arg(long)]
    pub check: Option<String>,
    /// Bypass cached L4-B verification results and re-run checks.
    #[arg(long)]
    pub force: bool,
}

#[derive(Args)]
pub struct EnqueueArgs {
    #[arg(long)]
    pub project: Option<PathBuf>,
    #[arg(long)]
    pub task: i64,
    #[arg(long)]
    pub expect: String,
    #[arg(long)]
    pub review_revision: i64,
    #[arg(long, default_value = "ff-only")]
    pub mode: qiao_core::review::DeliveryMode,
    #[arg(long)]
    pub target_branch: Option<String>,
    #[arg(long)]
    pub message: Option<String>,
    #[arg(long)]
    pub approval_policy: Option<String>,
    #[arg(long)]
    pub no_daemon: bool,
}

#[derive(Args)]
pub struct ReapproveArgs {
    #[arg(long)]
    pub project: PathBuf,
    #[arg(long)]
    pub entry: i64,
    #[arg(long)]
    pub attempt: u32,
    #[arg(long)]
    pub expect: String,
    #[arg(long)]
    pub no_daemon: bool,
}

#[derive(Args)]
pub struct ResolveDeliveryArgs {
    #[arg(long)]
    pub project: PathBuf,
    #[arg(long)]
    pub entry: i64,
    /// Optional native coding agent (e.g. codex, claude) for AI conflict mediation (C11).
    #[arg(long)]
    pub agent: Option<String>,
    #[arg(long)]
    pub model: Option<String>,
    #[arg(long)]
    pub effort: Option<String>,
}

#[derive(Args)]
pub struct RespondArgs {
    #[arg(long)]
    pub project: PathBuf,
    #[arg(long)]
    pub request_id: String,
    #[arg(long)]
    pub decision: String,
    #[arg(long = "revised-path")]
    pub revised_paths: Vec<String>,
    #[arg(long)]
    pub reason: Option<String>,
}

#[derive(Args)]
pub struct LeaseAcquireArgs {
    #[arg(long)]
    pub project: PathBuf,
    #[arg(long)]
    pub resource: String,
    #[arg(long)]
    pub run_uuid: String,
    #[arg(long)]
    pub task: Option<i64>,
    #[arg(long)]
    pub attempt: Option<u32>,
    #[arg(long)]
    pub ttl_ms: Option<i64>,
    #[arg(long = "glob")]
    pub globs: Vec<String>,
}

#[derive(Args)]
pub struct LeaseRenewArgs {
    #[arg(long)]
    pub project: PathBuf,
    #[arg(long)]
    pub resource: String,
    #[arg(long)]
    pub run_uuid: String,
    #[arg(long)]
    pub fence: i64,
    #[arg(long)]
    pub ttl_ms: Option<i64>,
}

#[derive(Args)]
pub struct LeaseReleaseArgs {
    #[arg(long)]
    pub project: PathBuf,
    #[arg(long)]
    pub resource: String,
    #[arg(long)]
    pub run_uuid: Option<String>,
    #[arg(long)]
    pub fence: Option<i64>,
    #[arg(long)]
    pub unlanded: bool,
}

#[derive(Args)]
pub struct SemanticReviewArgs {
    #[arg(long)]
    pub project: PathBuf,
    #[arg(long = "run")]
    pub runs: Vec<String>,
    #[arg(long)]
    pub target_ref: Option<String>,
    #[arg(long)]
    pub agent: Option<String>,
}

#[derive(Args)]
pub struct CoordConfigArgs {
    #[arg(long)]
    pub project: PathBuf,
    #[arg(long)]
    pub approval_policy: Option<String>,
    #[arg(long)]
    pub max_concurrent_runs: Option<u32>,
    #[arg(long)]
    pub wake_stage: Option<String>,
    #[arg(long)]
    pub triage_mode: Option<String>,
}

#[derive(Args)]
pub struct TicketSubmitArgs {
    #[arg(long)]
    pub project: PathBuf,
    #[arg(long)]
    pub title: Option<String>,
    #[arg(long = "expected-path")]
    pub expected_paths: Vec<String>,
    #[arg(long = "allowed-path")]
    pub allowed_paths: Vec<String>,
    #[arg(long = "resource")]
    pub exclusive_resources: Vec<String>,
    #[arg(long = "depends-on")]
    pub depends_on: Vec<String>,
    #[arg(long, default_value = "conflict_wait")]
    pub dep_reason: String,
    #[arg(long)]
    pub wake_on: Option<String>,
    #[arg(long, default_value = "normal")]
    pub priority: String,
    #[arg(long)]
    pub triage: Option<String>,
    #[arg(long)]
    pub dry_run: bool,
    #[arg(long)]
    pub pipeline_file: Option<PathBuf>,
    #[arg(long)]
    pub capsule: Option<PathBuf>,
    #[arg(long)]
    pub source_agent: Option<String>,
    #[arg(long)]
    pub library: Option<PathBuf>,
    #[arg(long)]
    pub no_start: bool,
    #[arg(long = "check")]
    pub check: Option<String>,
    pub request: String,
}

#[derive(Args)]
pub struct TicketResolveArgs {
    #[arg(long)]
    pub project: PathBuf,
    pub ticket_id: i64,
    #[arg(long)]
    pub action: String,
    #[arg(long)]
    pub after: Option<String>,
    #[arg(long, default_value = "conflict_wait")]
    pub dep_reason: String,
    #[arg(long, default_value = "delivered")]
    pub wake_on: String,
    #[arg(long)]
    pub into: Option<i64>,
    #[arg(long)]
    pub no_start: bool,
}

#[derive(Subcommand)]
pub enum CoordCommand {
    /// Print the bounded Active Project Board for agents before drafting tickets.
    Brief {
        #[arg(long)]
        project: PathBuf,
        #[arg(long, default_value = "json")]
        format: String,
    },
    /// Show project coordination status, active runs, ticket counts, and queue depth.
    Status {
        #[arg(long)]
        project: PathBuf,
    },
    /// Scan and list project-wide (intra-run and cross-run) collisions (L1/L2/L4-A).
    Collisions {
        #[arg(long)]
        project: PathBuf,
        #[arg(long)]
        run_uuid: Option<String>,
    },
    /// Run zero-worktree L4-A merge-tree pre-merge preview (and optional L4-B verification).
    Preview(PreviewArgs),
    /// Show the per-branch project delivery queue.
    Queue {
        #[arg(long)]
        project: PathBuf,
        #[arg(long)]
        target_ref: Option<String>,
        #[arg(long)]
        all: bool,
    },
    /// Enqueue a verified integration candidate into the project delivery queue.
    Enqueue(EnqueueArgs),
    /// Reorder active delivery queue entries for a target ref.
    Reorder {
        #[arg(long)]
        project: PathBuf,
        #[arg(long)]
        target_ref: String,
        #[arg(long = "entry", required = true)]
        order: Vec<i64>,
    },
    /// Re-approve a delivery queue attempt that requires manual confirmation.
    Reapprove(ReapproveArgs),
    /// Resolve a retained delivery queue conflict (manually, or via `--agent` AI mediation).
    Resolve(ResolveDeliveryArgs),
    /// Pause or resume a delivery queue entry.
    Pause {
        #[arg(long)]
        project: PathBuf,
        #[arg(long)]
        entry: i64,
        #[arg(long)]
        resume: bool,
    },
    /// Cancel a pending delivery queue entry.
    CancelDelivery {
        #[arg(long)]
        project: PathBuf,
        #[arg(long)]
        entry: i64,
    },
    /// Mark or unmark a collision as intentional overlap.
    MarkOverlap {
        #[arg(long)]
        project: PathBuf,
        #[arg(long)]
        collision: String,
        #[arg(long)]
        clear: bool,
    },
    /// Approve expanding `allowed_write_paths` for a task blocked by write scope violation (C12).
    ExpandScope {
        #[arg(long)]
        task: i64,
        #[arg(long = "path")]
        paths: Vec<String>,
        #[arg(long)]
        allow_all: bool,
    },
    /// Refresh a stacked dependent run's pinned parent candidate SHA and clear stale status.
    RefreshDep {
        #[arg(long)]
        project: PathBuf,
        #[arg(long)]
        child: String,
        #[arg(long)]
        parent: String,
        #[arg(long)]
        oid: Option<String>,
    },
    /// Issue layered coordination advisories (native sidecar) / structured requests (MCP) for open cross-run collisions.
    Negotiate {
        #[arg(long)]
        project: PathBuf,
    },
    /// List layered coordination advisories and structured MCP requests.
    Requests {
        #[arg(long)]
        project: PathBuf,
        #[arg(long)]
        run_uuid: Option<String>,
        #[arg(long)]
        active: bool,
    },
    /// Respond to a structured coordination request (`accepted`, `cannot_avoid`, or `deferred`).
    Respond(RespondArgs),
    /// List exclusive logical resource Fenced Leases for this project.
    Leases {
        #[arg(long)]
        project: PathBuf,
        #[arg(long)]
        all: bool,
    },
    /// Acquire a fenced exclusive lease on a logical resource key.
    LeaseAcquire(LeaseAcquireArgs),
    /// Renew an active fenced lease using its exact fencing token.
    LeaseRenew(LeaseRenewArgs),
    /// Release a fenced lease (free immediately, or hold as `released_unlanded` until run delivery).
    LeaseRelease(LeaseReleaseArgs),
    /// Run read-only cross-run AI semantic contradiction review across active/unlanded runs.
    SemanticReview(SemanticReviewArgs),
    /// Read incremental project coordination events.
    Events {
        #[arg(long)]
        project: PathBuf,
        #[arg(long, default_value_t = 0)]
        after: i64,
        #[arg(long, default_value_t = 100)]
        limit: usize,
    },
    /// Update project coordination defaults (approval policy, max concurrent runs).
    Config(CoordConfigArgs),
    /// Execute one synchronous coordinator pass (recovery + sync + queue + ticket dispatch).
    Tick {
        #[arg(long)]
        project: PathBuf,
        #[arg(long)]
        no_start: bool,
    },
    /// Ensure the background project coordinator is running.
    Ensure {
        #[arg(long)]
        project: PathBuf,
    },
    /// Stop the background project coordinator.
    Stop {
        #[arg(long)]
        project: PathBuf,
    },
    /// Internal entrypoint for the detached background project coordinator.
    #[command(hide = true)]
    Serve {
        #[arg(long)]
        project: PathBuf,
    },
}

#[derive(Subcommand)]
pub enum TicketCommand {
    /// Submit a ticket for Tier 1 admission triage and scheduling.
    Submit(Box<TicketSubmitArgs>),
    /// List tickets in the project ticket pool.
    List {
        #[arg(long)]
        project: PathBuf,
        #[arg(long)]
        all: bool,
    },
    /// Inspect one ticket's triage evidence and dependency chain.
    Show {
        #[arg(long)]
        project: PathBuf,
        ticket_id: i64,
    },
    /// Manually resolve a ticket (parallel, wait, stack, merge, alternative, cancel).
    Resolve(TicketResolveArgs),
    /// Cancel a pending ticket and release downstream conflict_wait dependencies.
    Cancel {
        #[arg(long)]
        project: PathBuf,
        ticket_id: i64,
    },
}

pub fn run_coord_command(db: &Path, cmd: CoordCommand) -> Result<Option<Value>> {
    match cmd {
        CoordCommand::Brief { project, format } => {
            let res = brief::build_brief(&project)?;
            if format == "md" || format == "markdown" {
                print!("{}", res.markdown);
                return Ok(None);
            }
            Ok(Some(to_value(res)?))
        }
        CoordCommand::Status { project } => Ok(Some(to_value(status(&project)?)?)),
        CoordCommand::Collisions { project, run_uuid } => {
            Ok(Some(to_value(radar::scan(&project, run_uuid.as_deref())?)?))
        }
        CoordCommand::Preview(PreviewArgs {
            project,
            runs,
            target_ref,
            verify,
            check,
            force,
        }) => {
            let filter = (!runs.is_empty()).then_some(runs.as_slice());
            let check_argv = match check {
                Some(script) if !script.trim().is_empty() => {
                    vec!["/bin/sh".into(), "-c".into(), script]
                }
                _ => Vec::new(),
            };
            Ok(Some(to_value(preview(
                &project,
                filter,
                target_ref.as_deref(),
                verify,
                &check_argv,
                force,
            )?)?))
        }
        CoordCommand::Queue {
            project,
            target_ref,
            all,
        } => Ok(Some(to_value(queue::list(
            &project,
            target_ref.as_deref(),
            all,
        )?)?)),
        CoordCommand::Enqueue(EnqueueArgs {
            project,
            task,
            expect,
            review_revision,
            mode,
            target_branch,
            message,
            approval_policy,
            no_daemon,
        }) => {
            let policy = approval_policy
                .as_deref()
                .map(ApprovalPolicy::parse)
                .transpose()?;
            Ok(Some(to_value(queue::enqueue(queue::EnqueueRequest {
                db: db.to_owned(),
                project,
                task,
                expect,
                review_revision,
                mode,
                target_branch,
                message,
                approval_policy: policy,
                no_daemon,
            })?)?))
        }
        CoordCommand::Reorder {
            project,
            target_ref,
            order,
        } => Ok(Some(to_value(queue::reorder(&project, &target_ref, &order)?)?)),
        CoordCommand::Reapprove(ReapproveArgs {
            project,
            entry,
            attempt,
            expect,
            no_daemon,
        }) => Ok(Some(to_value(queue::reapprove(
            &project, entry, attempt, &expect, no_daemon,
        )?)?)),
        CoordCommand::Resolve(ResolveDeliveryArgs {
            project,
            entry,
            agent,
            model,
            effort,
        }) => {
            if let Some(agent) = agent {
                let resolver = qiao_core::pipeline::ConflictResolver {
                    agent,
                    max_attempts: Some(1),
                    model,
                    reasoning_effort: effort,
                };
                Ok(Some(to_value(queue::resolve_with_agent(
                    &project, entry, resolver,
                )?)?))
            } else {
                Ok(Some(to_value(queue::continue_manual_resolution(
                    &project, entry,
                )?)?))
            }
        }
        CoordCommand::Pause {
            project,
            entry,
            resume,
        } => Ok(Some(to_value(queue::set_paused(&project, entry, !resume)?)?)),
        CoordCommand::CancelDelivery { project, entry } => {
            Ok(Some(to_value(queue::cancel(&project, entry)?)?))
        }
        CoordCommand::MarkOverlap {
            project,
            collision,
            clear,
        } => Ok(Some(to_value(mark_overlap(&project, &collision, !clear)?)?)),
        CoordCommand::ExpandScope {
            task,
            paths,
            allow_all,
        } => Ok(Some(to_value(expand_scope(db, task, &paths, allow_all)?)?)),
        CoordCommand::RefreshDep {
            project,
            child,
            parent,
            oid,
        } => Ok(Some(to_value(refresh_dep(
            &project,
            &child,
            &parent,
            oid.as_deref(),
        )?)?)),
        CoordCommand::Negotiate { project } => {
            Ok(Some(to_value(negotiator::coordinate_open_collisions(&project)?)?))
        }
        CoordCommand::Requests {
            project,
            run_uuid,
            active,
        } => Ok(Some(to_value(negotiator::list_requests(
            &project,
            run_uuid.as_deref(),
            active,
        )?)?)),
        CoordCommand::Respond(RespondArgs {
            project,
            request_id,
            decision,
            revised_paths,
            reason,
        }) => Ok(Some(to_value(negotiator::respond(
            &project,
            &request_id,
            &decision,
            &revised_paths,
            reason.as_deref(),
        )?)?)),
        CoordCommand::Leases { project, all } => {
            Ok(Some(to_value(leases::list(&project, all)?)?))
        }
        CoordCommand::LeaseAcquire(LeaseAcquireArgs {
            project,
            resource,
            run_uuid,
            task,
            attempt,
            ttl_ms,
            globs,
        }) => Ok(Some(to_value(leases::acquire(
            &project,
            &resource,
            &run_uuid,
            task,
            attempt,
            ttl_ms,
            &globs,
        )?)?)),
        CoordCommand::LeaseRenew(LeaseRenewArgs {
            project,
            resource,
            run_uuid,
            fence,
            ttl_ms,
        }) => Ok(Some(to_value(leases::renew(
            &project, &resource, &run_uuid, fence, ttl_ms,
        )?)?)),
        CoordCommand::LeaseRelease(LeaseReleaseArgs {
            project,
            resource,
            run_uuid,
            fence,
            unlanded,
        }) => Ok(Some(to_value(leases::release(
            &project,
            &resource,
            run_uuid.as_deref(),
            fence,
            unlanded,
        )?)?)),
        CoordCommand::SemanticReview(SemanticReviewArgs {
            project,
            runs,
            target_ref,
            agent,
        }) => {
            let filter = (!runs.is_empty()).then_some(runs.as_slice());
            Ok(Some(to_value(semantic_review::run_semantic_review(
                semantic_review::SemanticReviewRequest {
                    project_root: &project,
                    run_uuids: filter,
                    target_ref: target_ref.as_deref(),
                    agent: agent.as_deref(),
                },
            )?)?))
        }
        CoordCommand::Events {
            project,
            after,
            limit,
        } => Ok(Some(to_value(events(&project, after, limit)?)?)),
        CoordCommand::Config(CoordConfigArgs {
            project,
            approval_policy,
            max_concurrent_runs,
            wake_stage,
            triage_mode,
        }) => {
            let root = git::project_root(&project)?;
            let (_, mut store) = open_store(&root)?;
            let policy = approval_policy
                .as_deref()
                .map(ApprovalPolicy::parse)
                .transpose()?;
            let wake = wake_stage
                .as_deref()
                .map(TicketWakeStage::parse)
                .transpose()?;
            let triage = triage_mode.as_deref().map(TriageMode::parse).transpose()?;
            Ok(Some(to_value(store.update_config(
                policy,
                max_concurrent_runs,
                wake,
                triage,
            )?)?))
        }
        CoordCommand::Tick { project, no_start } => {
            let progressed = daemon::tick_once(&project, no_start)?;
            Ok(Some(json!({"progressed": progressed})))
        }
        CoordCommand::Ensure { project } => Ok(Some(to_value(daemon::ensure(&project)?)?)),
        CoordCommand::Stop { project } => Ok(Some(to_value(daemon::stop(&project)?)?)),
        CoordCommand::Serve { project } => {
            daemon::serve(&project)?;
            Ok(None)
        }
    }
}

pub fn run_ticket_command(cmd: TicketCommand) -> Result<Value> {
    match cmd {
        TicketCommand::Submit(args) => {
            let TicketSubmitArgs {
                project,
                title,
                expected_paths,
                allowed_paths,
                exclusive_resources,
                depends_on,
                dep_reason,
                wake_on,
                priority,
                triage,
                dry_run,
                pipeline_file,
                capsule,
                source_agent,
                library,
                no_start,
                check,
                request,
            } = *args;
            let pipeline_json = pipeline_file
                .as_deref()
                .map(|p| {
                    let bytes = qiao_sys::fs_private::read_regular_bounded(p, 1024 * 1024)?;
                    Ok::<_, anyhow::Error>(String::from_utf8(bytes)?)
                })
                .transpose()?;
            let capsule_json = capsule
                .as_deref()
                .map(|p| {
                    let bytes = qiao_sys::fs_private::read_regular_bounded(p, 256 * 1024)?;
                    Ok::<_, anyhow::Error>(String::from_utf8(bytes)?)
                })
                .transpose()?;
            let checks = match check {
                Some(script) if !script.trim().is_empty() => {
                    vec!["/bin/sh".into(), "-c".into(), script]
                }
                _ => Vec::new(),
            };
            let res = tickets::submit(tickets::SubmitTicketRequest {
                project,
                title,
                request,
                expected_paths,
                allowed_paths,
                exclusive_resources,
                depends_on,
                dep_reason: TicketDepReason::parse(&dep_reason)?,
                wake_on: wake_on.as_deref().map(TicketWakeStage::parse).transpose()?,
                priority: TicketPriority::parse(&priority)?,
                triage_mode: triage.as_deref().map(TriageMode::parse).transpose()?,
                dry_run,
                pipeline_json,
                dispatch_json: None,
                checks,
                capsule_json,
                source_agent,
                source_session_id: None,
                library,
                no_start,
            })?;
            Ok(to_value(res)?)
        }
        TicketCommand::List { project, all } => {
            Ok(to_value(json!({"tickets": tickets::list(&project, all)?}))?)
        }
        TicketCommand::Show { project, ticket_id } => {
            Ok(to_value(tickets::show(&project, ticket_id)?)?)
        }
        TicketCommand::Resolve(TicketResolveArgs {
            project,
            ticket_id,
            action,
            after,
            dep_reason,
            wake_on,
            into,
            no_start,
        }) => {
            let parsed_action: TicketResolveAction =
                serde_json::from_value(json!(action)).with_context(|| {
                    format!("unknown resolve action {action:?}; expected parallel|wait|stack|merge|alternative|cancel")
                })?;
            ensure!(
                parsed_action != TicketResolveAction::Split,
                "split action requires submitting child tickets"
            );
            Ok(to_value(tickets::resolve(
                &project,
                ticket_id,
                parsed_action,
                after.as_deref(),
                TicketDepReason::parse(&dep_reason)?,
                TicketWakeStage::parse(&wake_on)?,
                into,
                no_start,
            )?)?)
        }
        TicketCommand::Cancel { project, ticket_id } => {
            Ok(to_value(tickets::cancel(&project, ticket_id)?)?)
        }
    }
}
