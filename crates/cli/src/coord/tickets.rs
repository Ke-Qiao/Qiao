//! Ticket intake, management, and wake-up re-grounding dispatch (RFC Decision 3 & 4.6).
use super::{
    brief, daemon, open_store, open_store_read_only, project_identity, register_run_from_db,
    triage, triage_ai,
};
use crate::{RunOptions, backend, config, git, templates};
use anyhow::{Context, Result, ensure};
use qiao_core::{
    Inbox,
    coord_store::{NewTicketInput, RegisterRunInput},
    crypto::new_uuid_v4,
    pipeline::Pipeline,
};
use qiao_protocol::coordination::*;
use serde::Deserialize;
use std::{
    fs,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Deserialize)]
pub struct SubmitTicketRequest {
    pub project: PathBuf,
    pub title: Option<String>,
    pub request: String,
    #[serde(default)]
    pub expected_paths: Vec<String>,
    #[serde(default)]
    pub allowed_paths: Vec<String>,
    #[serde(default)]
    pub exclusive_resources: Vec<String>,
    #[serde(default)]
    pub depends_on: Vec<String>,
    #[serde(default)]
    pub dep_reason: TicketDepReason,
    pub wake_on: Option<TicketWakeStage>,
    #[serde(default)]
    pub priority: TicketPriority,
    pub triage_mode: Option<TriageMode>,
    #[serde(default)]
    pub dry_run: bool,
    pub pipeline_json: Option<String>,
    pub dispatch_json: Option<String>,
    #[serde(default)]
    pub checks: Vec<String>,
    pub capsule_json: Option<String>,
    pub source_agent: Option<String>,
    pub source_session_id: Option<String>,
    /// Optional parent directory for created run databases (defaults to `<project_state_dir>/runs`).
    pub library: Option<PathBuf>,
    /// When true, avoid spawning the background agent driver (used by tests or staged submissions).
    #[serde(default)]
    pub no_start: bool,
}

pub fn parse_dep_spec(raw: &str) -> Result<(TicketDepKind, String)> {
    if let Some(rest) = raw.strip_prefix("ticket:") {
        let _: i64 = rest.parse().context("ticket dependency must be numeric")?;
        return Ok((TicketDepKind::Ticket, rest.to_owned()));
    }
    if let Some(rest) = raw.strip_prefix("run:") {
        ensure!(!rest.trim().is_empty(), "empty run dependency id");
        return Ok((TicketDepKind::Run, rest.to_owned()));
    }
    if raw.parse::<i64>().is_ok() {
        Ok((TicketDepKind::Ticket, raw.to_owned()))
    } else {
        ensure!(!raw.trim().is_empty(), "empty dependency id");
        Ok((TicketDepKind::Run, raw.to_owned()))
    }
}

pub fn submit(req: SubmitTicketRequest) -> Result<TicketSubmitResponse> {
    let project = git::project(&req.project)?;
    let (_, mut store) = open_store(&project.root)?;
    let meta = store.meta()?;

    // Refresh existing non-terminal runs so Active Frontier has fresh status & observed paths.
    for run in store.list_runs(false)? {
        let _ = super::sync_run_record_if_present(&mut store, &run.db_path);
    }

    let title = req
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| qiao_core::view::request_summary(&req.request));

    let explicit_deps = req
        .depends_on
        .iter()
        .map(|s| parse_dep_spec(s))
        .collect::<Result<Vec<_>>>()?;

    let capsule_files: Vec<String> = req
        .capsule_json
        .as_deref()
        .and_then(|raw| serde_json::from_str::<qiao_core::capsule::ContextCapsule>(raw).ok())
        .map(|c| c.referenced_files)
        .unwrap_or_default();

    let wake_stage = req.wake_on.unwrap_or(meta.default_ticket_wake_stage);
    let triage_mode = req.triage_mode.unwrap_or(meta.default_triage_mode);

    let triage_input = triage::TriageInput {
        title: &title,
        request: &req.request,
        explicit_expected_paths: &req.expected_paths,
        allowed_paths: &req.allowed_paths,
        exclusive_resources: &req.exclusive_resources,
        capsule_files: &capsule_files,
        explicit_depends_on: &explicit_deps,
        explicit_dep_reason: req.dep_reason,
        wake_stage,
        priority: req.priority,
        triage_mode,
    };
    let tier1 = triage::evaluate_tier1(&store, &triage_input)?;
    let outcome = triage_ai::refine_with_tier2(&project.root, &store, &triage_input, tier1)?;

    if req.dry_run {
        return Ok(TicketSubmitResponse {
            dry_run: true,
            decision: outcome.decision,
            triage_tier: outcome.tier,
            evidence: outcome.evidence,
            ticket: None,
            dispatched_run_uuid: None,
            dispatched_db_path: None,
        });
    }

    let mut ticket = store.create_ticket(&NewTicketInput {
        title,
        request: req.request,
        target_ref: project.branch.clone(),
        pipeline_json: req.pipeline_json,
        dispatch_json: req.dispatch_json,
        checks: req.checks,
        capsule_json: req.capsule_json,
        source_agent: req.source_agent,
        source_session_id: req.source_session_id,
        explicit_expected_paths: req.expected_paths,
        predicted_expected_paths: outcome.predicted_paths,
        allowed_paths: req.allowed_paths,
        exclusive_resources: req.exclusive_resources,
        priority: req.priority,
        triage_mode,
        triage_tier: outcome.tier,
        triage_decision: outcome.decision,
        triage_evidence: outcome.evidence.clone(),
        state: outcome.initial_state,
        deps: outcome.deps,
    })?;

    // If any Run dependency with `wake_on = candidate_ready` already has a verified candidate,
    // satisfy it immediately so the ticket wakes and stacks on that candidate_oid.
    let mut satisfied_any = false;
    for dep in &ticket.deps {
        if dep.depends_on_kind == TicketDepKind::Run
            && dep.trigger_stage == TicketWakeStage::CandidateReady
            && dep.state == TicketDepState::Pending
            && let Some(parent) = store.get_run(&dep.depends_on_id)?
            && let Some(oid) = &parent.candidate_oid
        {
            let _ = store.on_run_candidate_ready(&parent.run_uuid, oid);
            satisfied_any = true;
        }
    }
    if satisfied_any
        && let Some(refreshed) = store.get_ticket(ticket.ticket_id)?
    {
        ticket = refreshed;
    }

    // Attempt immediate dispatch if capacity allows and ticket is ready (`queued_capacity`).
    let mut dispatched_run_uuid = None;
    let mut dispatched_db_path = None;
    if ticket.state == TicketState::QueuedCapacity {
        if let Some((run_uuid, db_path)) =
            try_dispatch_ticket(&project.root, ticket.ticket_id, req.library.as_deref(), req.no_start)?
        {
            dispatched_run_uuid = Some(run_uuid);
            dispatched_db_path = Some(db_path);
        }
    } else {
        // Ensure background coordinator is watching to wake waiting tickets when predecessors land.
        if !req.no_start {
            let _ = daemon::ensure(&project.root);
        }
    }

    let latest = store.get_ticket(ticket.ticket_id)?;
    Ok(TicketSubmitResponse {
        dry_run: false,
        decision: outcome.decision,
        triage_tier: outcome.tier,
        evidence: outcome.evidence,
        ticket: latest,
        dispatched_run_uuid,
        dispatched_db_path,
    })
}

pub fn list(project_root: &Path, include_terminal: bool) -> Result<Vec<CoordTicketRecord>> {
    let root = git::project_root(project_root)?;
    let Some(store) = open_store_read_only(&root)? else {
        return Ok(Vec::new());
    };
    store.list_tickets(include_terminal)
}

pub fn show(project_root: &Path, ticket_id: i64) -> Result<CoordTicketRecord> {
    let root = git::project_root(project_root)?;
    let store = open_store_read_only(&root)?.context("no coordination database for this project")?;
    store
        .get_ticket(ticket_id)?
        .with_context(|| format!("ticket #{ticket_id} not found"))
}

pub fn cancel(project_root: &Path, ticket_id: i64) -> Result<CoordTicketRecord> {
    let root = git::project_root(project_root)?;
    let (_, mut store) = open_store(&root)?;
    store.cancel_ticket(ticket_id)
}

pub fn resolve(
    project_root: &Path,
    ticket_id: i64,
    action: TicketResolveAction,
    after: Option<&str>,
    dep_reason: TicketDepReason,
    wake_stage: TicketWakeStage,
    into: Option<i64>,
    no_start: bool,
) -> Result<CoordTicketRecord> {
    let root = git::project_root(project_root)?;
    let (_, mut store) = open_store(&root)?;
    let parsed_after = after.map(parse_dep_spec).transpose()?;
    let updated = store.resolve_ticket(
        ticket_id,
        action,
        parsed_after,
        dep_reason,
        wake_stage,
        into,
    )?;
    if updated.state == TicketState::QueuedCapacity {
        let _ = dispatch_ready_tickets(&root, None, no_start)?;
    }
    store
        .get_ticket(ticket_id)?
        .context("resolved ticket missing")
}

/// Dispatch ready tickets (from `queued_capacity` / satisfied `queued_waiting`) up to `max_concurrent_runs`.
/// Returns list of `(ticket_id, run_uuid, db_path)` dispatched in this tick.
pub fn dispatch_ready_tickets(
    project_root: &Path,
    library: Option<&Path>,
    no_start: bool,
) -> Result<Vec<(i64, String, PathBuf)>> {
    let root = git::project_root(project_root)?;
    let mut dispatched = Vec::new();
    loop {
        let (_, mut store) = open_store(&root)?;
        let Some(ticket) = store.claim_next_dispatchable_ticket()? else {
            break;
        };
        match materialise_claimed_ticket(&root, &ticket, library, no_start) {
            Ok((run_uuid, db_path)) => dispatched.push((ticket.ticket_id, run_uuid, db_path)),
            Err(err) => {
                let _ = store.rollback_dispatching_ticket(ticket.ticket_id);
                return Err(err);
            }
        }
    }
    Ok(dispatched)
}

fn try_dispatch_ticket(
    project_root: &Path,
    ticket_id: i64,
    library: Option<&Path>,
    no_start: bool,
) -> Result<Option<(String, PathBuf)>> {
    let (_, mut store) = open_store(project_root)?;
    let meta = store.meta()?;
    let active = store.active_run_count()?;
    if active >= meta.max_concurrent_runs {
        return Ok(None);
    }
    let ticket = store.mark_ticket_dispatching(ticket_id)?;
    match materialise_claimed_ticket(project_root, &ticket, library, no_start) {
        Ok(res) => Ok(Some(res)),
        Err(err) => {
            let _ = store.rollback_dispatching_ticket(ticket_id);
            Err(err)
        }
    }
}

/// Wake-up Re-grounding (RFC 4.6): create a fresh run pinned to the latest HEAD,
/// inject Predecessor Landing Summary + Concurrent Work Summary, register with `source_ticket_id`,
/// bind `bound_run_uuid`, and optionally start the background driver.
fn materialise_claimed_ticket(
    project_root: &Path,
    ticket: &CoordTicketRecord,
    library: Option<&Path>,
    no_start: bool,
) -> Result<(String, PathBuf)> {
    let (_, _, state_dir) = project_identity(project_root)?;
    let runs_dir = match library {
        Some(dir) => dir.to_path_buf(),
        None => state_dir.join("runs"),
    };
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&runs_dir)?;
    let run_dir = runs_dir.join(format!("ticket-{}-{}", ticket.ticket_id, &new_uuid_v4()?[..8]));
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&run_dir)?;
    let db_path = run_dir.join("run.sqlite");
    let work_dir = run_dir.join("work");

    // Build pipeline (custom or default auto dispatch).
    let mut pipeline: Pipeline = if let Some(raw) = &ticket.pipeline_json {
        serde_json::from_str(raw).context("parse ticket pipeline_json")?
    } else {
        let mut p = templates::auto(true)?;
        if let Some(dispatch_raw) = &ticket.dispatch_json {
            let dispatch = serde_json::from_str(dispatch_raw).context("parse ticket dispatch_json")?;
            if let Some(slot) = p.nodes.iter_mut().find_map(|n| n.dispatch.as_mut()) {
                *slot = dispatch;
            }
        }
        p
    };

    if let Some(cap_raw) = &ticket.capsule_json {
        let capsule = serde_json::from_str(cap_raw).context("parse ticket capsule_json")?;
        pipeline.set_handoff(Some(capsule), false)?;
    }

    // Gather Predecessor Landing Summary + Concurrent Work Summary (RFC 4.6 / C16).
    let predecessor_runs: Vec<String> = ticket
        .deps
        .iter()
        .filter(|d| {
            d.depends_on_kind == TicketDepKind::Run && d.state == TicketDepState::Satisfied
        })
        .map(|d| d.depends_on_id.clone())
        .collect();
    pipeline.coordination_context =
        brief::planner_coordination_context(project_root, None, &predecessor_runs)?;

    // Submit pipeline (pinned to latest project HEAD, or stacked on an undelivered parent
    // candidate when woken via `--wake-on candidate_ready`!) without setting `qiao_coord_opt_out`;
    // we register explicitly below with `source_ticket_id` and ticket scopes.
    let mut pinned_now = git::project(project_root)?;
    let (_, mut store) = open_store(project_root)?;
    let mut stacked_parents: Vec<(String, String)> = Vec::new();
    for dep in &ticket.deps {
        if dep.depends_on_kind == TicketDepKind::Run
            && matches!(dep.state, TicketDepState::Satisfied | TicketDepState::Pending)
            && dep.trigger_stage == TicketWakeStage::CandidateReady
            && let Some(parent) = store.get_run(&dep.depends_on_id)?
            && parent.run_status != "delivered"
            && let Some(oid) = dep
                .resolved_oid
                .as_deref()
                .or(parent.candidate_oid.as_deref())
            && git::validate_commit(&pinned_now, oid).is_ok()
        {
            stacked_parents.push((parent.run_uuid, oid.to_owned()));
        }
    }
    let relation_mode = if let Some((_, first_oid)) = stacked_parents.first() {
        pinned_now.base = first_oid.clone();
        RunRelationMode::Dependent
    } else {
        RunRelationMode::Independent
    };

    config::Config::load(Some(&pinned_now.root))?.apply_to(&mut pipeline);
    let _ids = crate::playbook::submit(&db_path, pipeline, &ticket.request, Some(&pinned_now))?;

    if relation_mode == RunRelationMode::Dependent {
        let rw_inbox = Inbox::open(&db_path)?;
        rw_inbox.set_coord_relation(RunRelationMode::Dependent, None)?;
        if let Some((parent_uuid, oid)) = stacked_parents.first() {
            rw_inbox.set_coord_parent_dep(parent_uuid, "candidate_sha", Some(oid))?;
        }
    }

    let inbox = Inbox::open_read_only(&db_path)?;
    let run_uuid = inbox
        .run_uuid()?
        .context("submitted run missing run_uuid")?;
    let pinned = inbox.project()?.context("submitted run missing project")?;
    let (status, _) = inbox.task_counts()?;

    let mut expected = ticket.explicit_expected_paths.clone();
    for p in &ticket.predicted_expected_paths {
        if !expected.contains(p) {
            expected.push(p.clone());
        }
    }
    store.upsert_run(&RegisterRunInput {
        run_uuid: run_uuid.clone(),
        source_ticket_id: Some(ticket.ticket_id),
        db_path: db_path.canonicalize()?,
        project_root: pinned.root.clone(),
        base_oid: pinned.base.clone(),
        target_ref: pinned.branch.clone(),
        request_summary: ticket.title.clone(),
        relation_mode,
        alternative_group: None,
        run_status: status.to_owned(),
        candidate_task_id: None,
        candidate_oid: None,
        candidate_revision: None,
    })?;
    let (project_id, _, _) = project_identity(project_root)?;
    for (parent_uuid, oid) in &stacked_parents {
        store.add_run_dep(&run_uuid, parent_uuid, "candidate_sha", Some(oid))?;
        super::pin_dep_ref(&pinned.root, &project_id, &run_uuid, parent_uuid, oid);
    }
    if !expected.is_empty() || !ticket.allowed_paths.is_empty() {
        store.upsert_scope(&run_uuid, 0, 1, "ticket", &expected, &ticket.allowed_paths)?;
    }
    store.complete_ticket_dispatch(ticket.ticket_id, &run_uuid)?;

    if !no_start {
        let mut opts = RunOptions {
            visual: Default::default(),
            project: Some(pinned.root.clone()),
            work_dir: Some(work_dir),
            check: ticket.checks.clone(),
            checks: None,
            worktree_setup: None,
            concurrency: None,
            check_idle_timeout_secs: None,
            check_wall_timeout_secs: None,
            check_mode: None,
            no_coord: false,
        };
        opts.apply_config(config::Config::load(Some(&pinned.root))?, &db_path);
        // Only start if check command is available or pipeline has no integrator needing checks.
        if backend::start(&db_path, &opts).is_ok() {
            let _ = register_run_from_db(&db_path, false);
        }
        let _ = daemon::ensure(project_root);
    }

    Ok((run_uuid, db_path))
}
