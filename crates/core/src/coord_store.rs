//! Project-level coordination SQLite store (`coordination.sqlite`).
//! All state changes use `TransactionBehavior::Immediate` with owner-private permissions
//! (`0700` dir / `0600` file / `SQLITE_OPEN_NOFOLLOW`). No Git or subprocess runs inside SQLite write transactions.
use crate::{
    Inbox,
    inbox::has_table,
    state_machine::now_epoch_ms,
};
use anyhow::{Context, Result, bail, ensure};
use qiao_protocol::coordination::*;
use rusqlite::{Connection, OpenFlags, OptionalExtension, Transaction, TransactionBehavior, params};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fs, io,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::Duration,
};

pub const COORD_FILENAME: &str = "coordination.sqlite";
const COORD_SCHEMA_VERSION: u32 = 1;

const SCHEMA: &str = "
PRAGMA foreign_keys = ON;

CREATE TABLE IF NOT EXISTS qiao_coord_meta (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    project_id TEXT NOT NULL,
    common_dir TEXT NOT NULL,
    default_approval_policy TEXT NOT NULL DEFAULT 'auto_on_clean_replay'
        CHECK (default_approval_policy IN ('manual_reapprove', 'auto_on_clean_replay')),
    max_concurrent_runs INTEGER NOT NULL DEFAULT 2 CHECK (max_concurrent_runs >= 1),
    default_ticket_wake_stage TEXT NOT NULL DEFAULT 'delivered'
        CHECK (default_ticket_wake_stage IN ('delivered', 'candidate_ready')),
    default_triage_mode TEXT NOT NULL DEFAULT 'auto'
        CHECK (default_triage_mode IN ('auto', 'rules', 'ai')),
    created_at_ms INTEGER NOT NULL
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS qiao_coord_runs (
    run_uuid TEXT PRIMARY KEY,
    source_ticket_id INTEGER UNIQUE,
    db_path TEXT NOT NULL UNIQUE,
    project_root TEXT NOT NULL,
    base_oid TEXT NOT NULL,
    target_ref TEXT,
    request_summary TEXT NOT NULL,
    relation_mode TEXT NOT NULL DEFAULT 'independent'
        CHECK (relation_mode IN ('independent', 'dependent', 'alternative')),
    alternative_group TEXT,
    run_status TEXT NOT NULL,
    candidate_task_id INTEGER,
    candidate_oid TEXT,
    candidate_revision INTEGER,
    last_observed_ms INTEGER NOT NULL,
    created_at_ms INTEGER NOT NULL
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS qiao_coord_run_deps (
    child_run_uuid TEXT NOT NULL REFERENCES qiao_coord_runs(run_uuid) ON DELETE CASCADE,
    parent_run_uuid TEXT NOT NULL REFERENCES qiao_coord_runs(run_uuid) ON DELETE CASCADE,
    dep_mode TEXT NOT NULL CHECK (dep_mode IN ('after_delivery', 'candidate_sha')),
    pinned_parent_oid TEXT,
    stale INTEGER NOT NULL DEFAULT 0,
    created_at_ms INTEGER NOT NULL,
    PRIMARY KEY (child_run_uuid, parent_run_uuid),
    CHECK (child_run_uuid != parent_run_uuid)
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS qiao_coord_scopes (
    run_uuid TEXT NOT NULL REFERENCES qiao_coord_runs(run_uuid) ON DELETE CASCADE,
    task_id INTEGER NOT NULL,
    attempt INTEGER NOT NULL,
    agent TEXT NOT NULL,
    expected_paths_json TEXT NOT NULL DEFAULT '[]',
    allowed_paths_json TEXT NOT NULL DEFAULT '[]',
    expanded_paths_json TEXT NOT NULL DEFAULT '[]',
    violation_paths_json TEXT,
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (run_uuid, task_id, attempt)
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS qiao_coord_observed_changes (
    run_uuid TEXT NOT NULL REFERENCES qiao_coord_runs(run_uuid) ON DELETE CASCADE,
    task_id INTEGER NOT NULL,
    attempt INTEGER NOT NULL,
    base_oid TEXT NOT NULL,
    snapshot_tree_oid TEXT,
    is_final INTEGER NOT NULL DEFAULT 0,
    files_json TEXT NOT NULL,
    observed_at_ms INTEGER NOT NULL,
    PRIMARY KEY (run_uuid, task_id, attempt)
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS qiao_coord_leases (
    resource_key TEXT PRIMARY KEY,
    holder_run_uuid TEXT REFERENCES qiao_coord_runs(run_uuid) ON DELETE SET NULL,
    holder_task_id INTEGER,
    holder_attempt INTEGER,
    fence_token INTEGER NOT NULL DEFAULT 1,
    state TEXT NOT NULL CHECK (state IN ('active', 'released_unlanded', 'free')),
    expires_at_ms INTEGER,
    associated_globs_json TEXT NOT NULL DEFAULT '[]',
    updated_at_ms INTEGER NOT NULL
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS qiao_coord_collisions (
    collision_id TEXT PRIMARY KEY,
    scope TEXT NOT NULL CHECK (scope IN ('intra_run', 'cross_run')),
    detection_level TEXT NOT NULL CHECK (detection_level IN ('l1_path', 'l2_hunk', 'l3_symbol', 'l4_merge_tree', 'l4_verify')),
    severity TEXT NOT NULL CHECK (severity IN ('info', 'low', 'medium', 'high', 'critical')),
    state TEXT NOT NULL CHECK (state IN ('open', 'monitoring', 'coordinating', 'resolving', 'resolved', 'intentional', 'blocked')),
    path TEXT NOT NULL,
    symbol TEXT,
    participants_json TEXT NOT NULL,
    merge_tree_conflict INTEGER NOT NULL DEFAULT 0,
    first_seen_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS qiao_coord_requests (
    request_id TEXT PRIMARY KEY,
    collision_id TEXT NOT NULL REFERENCES qiao_coord_collisions(collision_id) ON DELETE CASCADE,
    target_run_uuid TEXT NOT NULL REFERENCES qiao_coord_runs(run_uuid) ON DELETE CASCADE,
    target_task_id INTEGER NOT NULL,
    target_attempt INTEGER NOT NULL,
    delivery_mode TEXT NOT NULL CHECK (delivery_mode IN ('sidecar_advisory', 'mcp_structured', 'boundary_handoff')),
    request_kind TEXT NOT NULL CHECK (request_kind IN ('avoid_path', 'avoid_symbol', 'defer_task', 'rebase_required')),
    payload_json TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('pending', 'delivered', 'accepted', 'cannot_avoid', 'timed_out', 'superseded')),
    response_json TEXT,
    created_at_ms INTEGER NOT NULL,
    expires_at_ms INTEGER,
    updated_at_ms INTEGER NOT NULL
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS qiao_coord_previews (
    preview_key TEXT PRIMARY KEY,
    kind TEXT NOT NULL CHECK (kind IN ('pairwise', 'queue_prefix')),
    target_ref TEXT,
    target_tip_oid TEXT NOT NULL,
    inputs_json TEXT NOT NULL,
    merge_status TEXT NOT NULL CHECK (merge_status IN ('clean', 'conflicted', 'error')),
    merged_tree_oid TEXT,
    conflicted_paths_json TEXT NOT NULL DEFAULT '[]',
    verify_status TEXT CHECK (verify_status IN ('skipped', 'running', 'passed', 'failed')),
    verify_log_path TEXT,
    created_at_ms INTEGER NOT NULL
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS qiao_coord_delivery_queue (
    entry_id INTEGER PRIMARY KEY AUTOINCREMENT,
    target_ref TEXT NOT NULL,
    position INTEGER NOT NULL,
    run_uuid TEXT NOT NULL UNIQUE REFERENCES qiao_coord_runs(run_uuid) ON DELETE CASCADE,
    source_task_id INTEGER NOT NULL,
    source_commit_oid TEXT NOT NULL,
    source_review_revision INTEGER NOT NULL,
    delivery_mode TEXT NOT NULL DEFAULT 'ff-only' CHECK (delivery_mode IN ('ff-only', 'squash')),
    squash_message TEXT,
    approval_policy TEXT NOT NULL CHECK (approval_policy IN ('manual_reapprove', 'auto_on_clean_replay')),
    approved_to_queue_at_ms INTEGER,
    state TEXT NOT NULL CHECK (state IN (
        'queued', 'rebasing', 'conflicted', 'mediating',
        'verifying', 'needs_reapproval', 'ready_to_land',
        'applying', 'delivered', 'failed', 'cancelled'
    )),
    active_attempt INTEGER NOT NULL DEFAULT 0,
    paused INTEGER NOT NULL DEFAULT 0,
    last_error TEXT,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_delivery_queue_order
    ON qiao_coord_delivery_queue(target_ref, position)
    WHERE state NOT IN ('delivered', 'cancelled');

CREATE TABLE IF NOT EXISTS qiao_coord_delivery_attempts (
    entry_id INTEGER NOT NULL REFERENCES qiao_coord_delivery_queue(entry_id) ON DELETE CASCADE,
    attempt INTEGER NOT NULL,
    expected_target_oid TEXT NOT NULL,
    worktree_path TEXT,
    pinned_ref TEXT,
    replay_kind TEXT NOT NULL CHECK (replay_kind IN ('fast_forward', 'clean_replay', 'ai_mediated', 'manual_mediated')),
    candidate_oid TEXT,
    resolver_agent TEXT,
    conflicted_paths_json TEXT NOT NULL DEFAULT '[]',
    remerge_diff_excerpt TEXT,
    remerge_diff_truncated INTEGER NOT NULL DEFAULT 0,
    check_status TEXT NOT NULL DEFAULT 'pending' CHECK (check_status IN ('pending', 'running', 'passed', 'failed')),
    check_log_path TEXT,
    reapproved_at_ms INTEGER,
    started_at_ms INTEGER NOT NULL,
    ended_at_ms INTEGER,
    PRIMARY KEY (entry_id, attempt)
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS qiao_coord_events (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    kind TEXT NOT NULL,
    run_uuid TEXT,
    ref_id TEXT,
    payload_json TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS qiao_coord_tickets (
    ticket_id INTEGER PRIMARY KEY AUTOINCREMENT,
    title TEXT NOT NULL,
    request TEXT NOT NULL,
    target_ref TEXT,
    pipeline_json TEXT,
    dispatch_json TEXT,
    checks_json TEXT NOT NULL DEFAULT '[]',
    capsule_json TEXT,
    source_agent TEXT,
    source_session_id TEXT,
    explicit_expected_paths_json TEXT NOT NULL DEFAULT '[]',
    predicted_expected_paths_json TEXT NOT NULL DEFAULT '[]',
    allowed_paths_json TEXT NOT NULL DEFAULT '[]',
    exclusive_resources_json TEXT NOT NULL DEFAULT '[]',
    priority TEXT NOT NULL DEFAULT 'normal' CHECK (priority IN ('normal', 'urgent')),
    triage_mode TEXT NOT NULL DEFAULT 'auto' CHECK (triage_mode IN ('auto', 'rules', 'ai')),
    triage_tier TEXT CHECK (triage_tier IN ('rules', 'ai', 'manual')),
    triage_decision TEXT CHECK (triage_decision IN (
        'parallel_now', 'defer_after', 'stack_on_candidate', 'amend_or_merge', 'hold_for_triage'
    )),
    triage_evidence_json TEXT,
    state TEXT NOT NULL CHECK (state IN (
        'draft', 'triaging', 'needs_triage', 'queued_waiting', 'queued_capacity',
        'blocked_dep_failed', 'dispatching', 'dispatched', 'merged', 'cancelled'
    )),
    bound_run_uuid TEXT REFERENCES qiao_coord_runs(run_uuid) ON DELETE SET NULL,
    merged_into_ticket_id INTEGER REFERENCES qiao_coord_tickets(ticket_id) ON DELETE SET NULL,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_coord_tickets_active
    ON qiao_coord_tickets(state, priority, created_at_ms)
    WHERE state NOT IN ('dispatched', 'merged', 'cancelled');

CREATE TABLE IF NOT EXISTS qiao_coord_ticket_deps (
    ticket_id INTEGER NOT NULL REFERENCES qiao_coord_tickets(ticket_id) ON DELETE CASCADE,
    depends_on_kind TEXT NOT NULL CHECK (depends_on_kind IN ('run', 'ticket')),
    depends_on_id TEXT NOT NULL,
    dep_reason TEXT NOT NULL CHECK (dep_reason IN ('conflict_wait', 'functional_dep')),
    trigger_stage TEXT NOT NULL DEFAULT 'delivered'
        CHECK (trigger_stage IN ('delivered', 'candidate_ready')),
    state TEXT NOT NULL DEFAULT 'pending'
        CHECK (state IN ('pending', 'satisfied', 'released_on_abort', 'failed_blocking')),
    resolved_oid TEXT,
    created_at_ms INTEGER NOT NULL,
    resolved_at_ms INTEGER,
    PRIMARY KEY (ticket_id, depends_on_kind, depends_on_id)
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS qiao_coord_landed_contracts (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    target_ref TEXT NOT NULL,
    source_run_uuid TEXT NOT NULL REFERENCES qiao_coord_runs(run_uuid) ON DELETE CASCADE,
    delivered_commit_oid TEXT NOT NULL,
    patterns_json TEXT NOT NULL DEFAULT '[]',
    literal_paths_json TEXT NOT NULL DEFAULT '[]',
    active INTEGER NOT NULL DEFAULT 1,
    landed_at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_coord_landed_contracts_active
    ON qiao_coord_landed_contracts(target_ref, active)
    WHERE active = 1;
";

pub struct CoordStore {
    conn: Connection,
}

#[derive(Clone, Debug)]
pub struct RegisterRunInput {
    pub run_uuid: String,
    pub source_ticket_id: Option<i64>,
    pub db_path: PathBuf,
    pub project_root: PathBuf,
    pub base_oid: String,
    pub target_ref: Option<String>,
    pub request_summary: String,
    pub relation_mode: RunRelationMode,
    pub alternative_group: Option<String>,
    pub run_status: String,
    pub candidate_task_id: Option<i64>,
    pub candidate_oid: Option<String>,
    pub candidate_revision: Option<i64>,
}

#[derive(Clone, Debug)]
pub struct NewTicketInput {
    pub title: String,
    pub request: String,
    pub target_ref: Option<String>,
    pub pipeline_json: Option<String>,
    pub dispatch_json: Option<String>,
    pub checks: Vec<String>,
    pub capsule_json: Option<String>,
    pub source_agent: Option<String>,
    pub source_session_id: Option<String>,
    pub explicit_expected_paths: Vec<String>,
    pub predicted_expected_paths: Vec<String>,
    pub allowed_paths: Vec<String>,
    pub exclusive_resources: Vec<String>,
    pub priority: TicketPriority,
    pub triage_mode: TriageMode,
    pub triage_tier: TriageTier,
    pub triage_decision: TriageDecision,
    pub triage_evidence: Value,
    pub state: TicketState,
    pub deps: Vec<NewTicketDep>,
}

#[derive(Clone, Debug)]
pub struct NewTicketDep {
    pub depends_on_kind: TicketDepKind,
    pub depends_on_id: String,
    pub dep_reason: TicketDepReason,
    pub trigger_stage: TicketWakeStage,
}

#[derive(Clone, Debug)]
pub struct EnqueueDeliveryInput {
    pub target_ref: String,
    pub run_uuid: String,
    pub source_task_id: i64,
    pub source_commit_oid: String,
    pub source_review_revision: i64,
    pub delivery_mode: String,
    pub squash_message: Option<String>,
    pub approval_policy: ApprovalPolicy,
    pub approved_to_queue: bool,
}

#[derive(Clone, Debug)]
pub struct GcProtection {
    pub protected_run_uuids: BTreeSet<String>,
    pub protected_db_paths: BTreeSet<PathBuf>,
    pub protected_worktrees: BTreeSet<PathBuf>,
    pub protected_refs: BTreeSet<String>,
}

impl CoordStore {
    pub fn open(dir: &Path, project_id: &str, common_dir: &str) -> Result<Self> {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
        let dir = dir.canonicalize()?;
        ensure!(
            dir.metadata()?.permissions().mode() & 0o077 == 0,
            "coordination state directory must be owner-private"
        );
        let db_path = dir.join(COORD_FILENAME);
        match fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&db_path)
        {
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
        let mut store = Self::connect(&dir, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        store.conn.pragma_update(None, "journal_mode", "WAL")?;
        store.conn.pragma_update(None, "foreign_keys", "ON")?;
        store.conn.execute_batch(SCHEMA)?;
        let version: u32 =
            store
                .conn
                .query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if version == 0 {
            store
                .conn
                .pragma_update(None, "user_version", COORD_SCHEMA_VERSION)?;
        }
        let tx = store
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM qiao_coord_meta WHERE singleton=1)",
            [],
            |r| r.get(0),
        )?;
        if !exists {
            tx.execute(
                "INSERT INTO qiao_coord_meta(singleton, project_id, common_dir, created_at_ms)
                 VALUES(1, ?1, ?2, ?3)",
                params![project_id, common_dir, now_epoch_ms()],
            )?;
        }
        tx.commit()?;
        Ok(store)
    }

    pub fn open_existing(dir: &Path) -> Result<Option<Self>> {
        let store = match Self::connect(dir, OpenFlags::SQLITE_OPEN_READ_WRITE) {
            Ok(s) => s,
            Err(e)
                if e.downcast_ref::<io::Error>()
                    .is_some_and(|io| io.kind() == io::ErrorKind::NotFound) =>
            {
                return Ok(None);
            }
            Err(e) => return Err(e),
        };
        store.conn.pragma_update(None, "foreign_keys", "ON")?;
        if !has_table(&store.conn, "qiao_coord_meta")? {
            return Ok(None);
        }
        Ok(Some(store))
    }

    pub fn open_read_only(dir: &Path) -> Result<Option<Self>> {
        let store = match Self::connect(dir, OpenFlags::SQLITE_OPEN_READ_ONLY) {
            Ok(s) => s,
            Err(e)
                if e.downcast_ref::<io::Error>()
                    .is_some_and(|io| io.kind() == io::ErrorKind::NotFound) =>
            {
                return Ok(None);
            }
            Err(e) => return Err(e),
        };
        if !has_table(&store.conn, "qiao_coord_meta")? {
            return Ok(None);
        }
        Ok(Some(store))
    }

    fn connect(dir: &Path, access: OpenFlags) -> Result<Self> {
        let dir = dir.canonicalize()?;
        let path = dir.join(COORD_FILENAME);
        let meta = fs::symlink_metadata(&path)?;
        ensure!(meta.is_file(), "coordination database must be a regular file");
        ensure!(
            meta.permissions().mode() & 0o7777 == 0o600,
            "coordination database requires owner-only permissions (0600)"
        );
        let conn = Connection::open_with_flags(path, access | OpenFlags::SQLITE_OPEN_NOFOLLOW)?;
        conn.busy_timeout(Duration::from_secs(5))?;
        Ok(Self { conn })
    }

    pub fn meta(&self) -> Result<CoordProjectMeta> {
        self.conn.query_row(
            "SELECT project_id, common_dir, default_approval_policy, max_concurrent_runs,
                    default_ticket_wake_stage, default_triage_mode, created_at_ms
             FROM qiao_coord_meta WHERE singleton=1",
            [],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, u32>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, i64>(6)?,
                ))
            },
        ).map_err(anyhow::Error::from).and_then(
            |(project_id, common_dir, policy, max_runs, wake, triage, created_at_ms)| {
                Ok(CoordProjectMeta {
                    project_id,
                    common_dir,
                    default_approval_policy: ApprovalPolicy::parse(&policy)?,
                    max_concurrent_runs: max_runs,
                    default_ticket_wake_stage: TicketWakeStage::parse(&wake)?,
                    default_triage_mode: TriageMode::parse(&triage)?,
                    created_at_ms,
                })
            },
        )
    }

    pub fn update_config(
        &mut self,
        default_approval_policy: Option<ApprovalPolicy>,
        max_concurrent_runs: Option<u32>,
        default_ticket_wake_stage: Option<TicketWakeStage>,
        default_triage_mode: Option<TriageMode>,
    ) -> Result<CoordProjectMeta> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(policy) = default_approval_policy {
            tx.execute(
                "UPDATE qiao_coord_meta SET default_approval_policy=?1 WHERE singleton=1",
                [policy.as_str()],
            )?;
        }
        if let Some(max) = max_concurrent_runs {
            ensure!(max >= 1, "max_concurrent_runs must be >= 1");
            tx.execute(
                "UPDATE qiao_coord_meta SET max_concurrent_runs=?1 WHERE singleton=1",
                [max],
            )?;
        }
        if let Some(wake) = default_ticket_wake_stage {
            tx.execute(
                "UPDATE qiao_coord_meta SET default_ticket_wake_stage=?1 WHERE singleton=1",
                [wake.as_str()],
            )?;
        }
        if let Some(mode) = default_triage_mode {
            tx.execute(
                "UPDATE qiao_coord_meta SET default_triage_mode=?1 WHERE singleton=1",
                [mode.as_str()],
            )?;
        }
        tx.commit()?;
        self.meta()
    }

    pub fn upsert_run(&mut self, input: &RegisterRunInput) -> Result<CoordRunRecord> {
        let now = now_epoch_ms();
        let db_str = input
            .db_path
            .to_str()
            .context("non-UTF8 run database path")?;
        let root_str = input
            .project_root
            .to_str()
            .context("non-UTF8 project root path")?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO qiao_coord_runs(
                run_uuid, source_ticket_id, db_path, project_root, base_oid, target_ref,
                request_summary, relation_mode, alternative_group, run_status,
                candidate_task_id, candidate_oid, candidate_revision, last_observed_ms, created_at_ms
             ) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?14)
             ON CONFLICT(run_uuid) DO UPDATE SET
                source_ticket_id=COALESCE(qiao_coord_runs.source_ticket_id, excluded.source_ticket_id),
                db_path=excluded.db_path,
                project_root=excluded.project_root,
                base_oid=excluded.base_oid,
                target_ref=COALESCE(excluded.target_ref, qiao_coord_runs.target_ref),
                request_summary=excluded.request_summary,
                run_status=CASE
                    WHEN qiao_coord_runs.run_status IN ('delivered', 'superseded') THEN qiao_coord_runs.run_status
                    ELSE excluded.run_status
                END,
                candidate_task_id=COALESCE(excluded.candidate_task_id, qiao_coord_runs.candidate_task_id),
                candidate_oid=COALESCE(excluded.candidate_oid, qiao_coord_runs.candidate_oid),
                candidate_revision=COALESCE(excluded.candidate_revision, qiao_coord_runs.candidate_revision),
                last_observed_ms=excluded.last_observed_ms",
            params![
                input.run_uuid,
                input.source_ticket_id,
                db_str,
                root_str,
                input.base_oid,
                input.target_ref,
                input.request_summary,
                input.relation_mode.as_str(),
                input.alternative_group,
                input.run_status,
                input.candidate_task_id,
                input.candidate_oid,
                input.candidate_revision,
                now,
            ],
        )?;
        append_event_tx(
            &tx,
            "run_synced",
            Some(&input.run_uuid),
            None,
            &json!({"run_status": input.run_status, "candidate_oid": input.candidate_oid}),
            now,
        )?;
        tx.commit()?;
        self.get_run(&input.run_uuid)?
            .context("registered run missing")
    }

    pub fn get_run(&self, run_uuid: &str) -> Result<Option<CoordRunRecord>> {
        self.conn
            .query_row(
                "SELECT run_uuid, source_ticket_id, db_path, project_root, base_oid, target_ref,
                        request_summary, relation_mode, alternative_group, run_status,
                        candidate_task_id, candidate_oid, candidate_revision, last_observed_ms, created_at_ms
                 FROM qiao_coord_runs WHERE run_uuid=?1",
                [run_uuid],
                parse_run_row,
            )
            .optional()?
            .transpose()
    }

    pub fn find_run_by_db(&self, db_path: &Path) -> Result<Option<CoordRunRecord>> {
        let Some(path_str) = db_path.to_str() else {
            return Ok(None);
        };
        self.conn
            .query_row(
                "SELECT run_uuid, source_ticket_id, db_path, project_root, base_oid, target_ref,
                        request_summary, relation_mode, alternative_group, run_status,
                        candidate_task_id, candidate_oid, candidate_revision, last_observed_ms, created_at_ms
                 FROM qiao_coord_runs WHERE db_path=?1",
                [path_str],
                parse_run_row,
            )
            .optional()?
            .transpose()
    }

    pub fn find_run_by_ticket(&self, ticket_id: i64) -> Result<Option<CoordRunRecord>> {
        self.conn
            .query_row(
                "SELECT run_uuid, source_ticket_id, db_path, project_root, base_oid, target_ref,
                        request_summary, relation_mode, alternative_group, run_status,
                        candidate_task_id, candidate_oid, candidate_revision, last_observed_ms, created_at_ms
                 FROM qiao_coord_runs WHERE source_ticket_id=?1",
                [ticket_id],
                parse_run_row,
            )
            .optional()?
            .transpose()
    }

    pub fn list_runs(&self, include_terminal: bool) -> Result<Vec<CoordRunRecord>> {
        let sql = if include_terminal {
            "SELECT run_uuid, source_ticket_id, db_path, project_root, base_oid, target_ref,
                    request_summary, relation_mode, alternative_group, run_status,
                    candidate_task_id, candidate_oid, candidate_revision, last_observed_ms, created_at_ms
             FROM qiao_coord_runs ORDER BY created_at_ms DESC"
        } else {
            "SELECT run_uuid, source_ticket_id, db_path, project_root, base_oid, target_ref,
                    request_summary, relation_mode, alternative_group, run_status,
                    candidate_task_id, candidate_oid, candidate_revision, last_observed_ms, created_at_ms
             FROM qiao_coord_runs
             WHERE run_status NOT IN ('delivered', 'cancelled', 'superseded')
             ORDER BY created_at_ms DESC"
        };
        let mut stmt = self.conn.prepare(sql)?;
        let rows = stmt.query_map([], parse_run_row)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row??);
        }
        Ok(out)
    }

    pub fn active_run_count(&self) -> Result<u32> {
        let count: u32 = self.conn.query_row(
            "SELECT COUNT(*) FROM qiao_coord_runs WHERE run_status IN ('pending', 'running')",
            [],
            |r| r.get(0),
        )?;
        Ok(count)
    }

    pub fn upsert_scope(
        &mut self,
        run_uuid: &str,
        task_id: i64,
        attempt: u32,
        agent: &str,
        expected_paths: &[String],
        allowed_paths: &[String],
    ) -> Result<()> {
        self.upsert_scope_full(
            run_uuid,
            task_id,
            attempt,
            agent,
            expected_paths,
            allowed_paths,
            &[],
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn upsert_scope_full(
        &mut self,
        run_uuid: &str,
        task_id: i64,
        attempt: u32,
        agent: &str,
        expected_paths: &[String],
        allowed_paths: &[String],
        expanded_paths: &[String],
        violation_paths: Option<&[String]>,
    ) -> Result<()> {
        let now = now_epoch_ms();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let violation_json = violation_paths.map(serde_json::to_string).transpose()?;
        tx.execute(
            "INSERT INTO qiao_coord_scopes(
                run_uuid, task_id, attempt, agent, expected_paths_json, allowed_paths_json,
                expanded_paths_json, violation_paths_json, updated_at_ms
             ) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)
             ON CONFLICT(run_uuid, task_id, attempt) DO UPDATE SET
                agent=excluded.agent,
                expected_paths_json=excluded.expected_paths_json,
                allowed_paths_json=excluded.allowed_paths_json,
                expanded_paths_json=excluded.expanded_paths_json,
                violation_paths_json=excluded.violation_paths_json,
                updated_at_ms=excluded.updated_at_ms",
            params![
                run_uuid,
                task_id,
                attempt,
                agent,
                serde_json::to_string(expected_paths)?,
                serde_json::to_string(allowed_paths)?,
                serde_json::to_string(expanded_paths)?,
                violation_json,
                now
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn update_scope_expected_paths(
        &mut self,
        run_uuid: &str,
        task_id: i64,
        attempt: u32,
        expected_paths: &[String],
    ) -> Result<()> {
        let now = now_epoch_ms();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let expected_json = serde_json::to_string(expected_paths)?;
        let changed = tx.execute(
            "UPDATE qiao_coord_scopes SET expected_paths_json=?4, updated_at_ms=?5
             WHERE run_uuid=?1 AND task_id=?2 AND attempt=?3",
            params![run_uuid, task_id, attempt, expected_json, now],
        )?;
        if changed == 0 {
            tx.execute(
                "INSERT INTO qiao_coord_scopes(
                    run_uuid, task_id, attempt, agent, expected_paths_json, allowed_paths_json,
                    expanded_paths_json, violation_paths_json, updated_at_ms
                 ) VALUES(?1,?2,?3,'mcp',?4,'[]','[]',NULL,?5)",
                params![run_uuid, task_id, attempt, expected_json, now],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn expected_paths_for_run(&self, run_uuid: &str) -> Result<Vec<String>> {
        let mut stmt = self
            .conn
            .prepare("SELECT expected_paths_json FROM qiao_coord_scopes WHERE run_uuid=?1")?;
        let mut set = BTreeSet::new();
        for row in stmt.query_map([run_uuid], |r| r.get::<_, String>(0))? {
            let paths: Vec<String> = serde_json::from_str(&row?)?;
            set.extend(paths);
        }
        Ok(set.into_iter().collect())
    }

    pub fn upsert_observed_changes(
        &mut self,
        run_uuid: &str,
        task_id: i64,
        attempt: u32,
        base_oid: &str,
        snapshot_tree_oid: Option<&str>,
        is_final: bool,
        files: &[ObservedFileChange],
    ) -> Result<()> {
        let now = now_epoch_ms();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO qiao_coord_observed_changes(
                run_uuid, task_id, attempt, base_oid, snapshot_tree_oid, is_final, files_json, observed_at_ms
             ) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)
             ON CONFLICT(run_uuid, task_id, attempt) DO UPDATE SET
                base_oid=excluded.base_oid,
                snapshot_tree_oid=excluded.snapshot_tree_oid,
                is_final=excluded.is_final,
                files_json=excluded.files_json,
                observed_at_ms=excluded.observed_at_ms",
            params![
                run_uuid,
                task_id,
                attempt,
                base_oid,
                snapshot_tree_oid,
                i32::from(is_final),
                serde_json::to_string(files)?,
                now
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn observed_paths_for_run(&self, run_uuid: &str) -> Result<Vec<String>> {
        let mut stmt = self
            .conn
            .prepare("SELECT files_json FROM qiao_coord_observed_changes WHERE run_uuid=?1")?;
        let mut set = BTreeSet::new();
        for row in stmt.query_map([run_uuid], |r| r.get::<_, String>(0))? {
            let files: Vec<ObservedFileChange> = serde_json::from_str(&row?)?;
            for f in files {
                set.insert(f.path);
            }
        }
        Ok(set.into_iter().collect())
    }

    pub fn replace_collisions(&mut self, collisions: &[CoordCollisionRecord]) -> Result<()> {
        let now = now_epoch_ms();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        // Preserve intentional markers across rescans.
        let mut existing_intentional = HashSet::new();
        let mut existing_first_seen = HashMap::new();
        {
            let mut stmt = tx.prepare(
                "SELECT collision_id, state, first_seen_ms FROM qiao_coord_collisions",
            )?;
            for row in stmt.query_map([], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?))
            })? {
                let (id, state, first) = row?;
                if state == "intentional" {
                    existing_intentional.insert(id.clone());
                }
                existing_first_seen.insert(id, first);
            }
        }
        let mut live_ids = HashSet::new();
        for c in collisions {
            live_ids.insert(c.collision_id.clone());
            let effective_state = if existing_intentional.contains(&c.collision_id) {
                CollisionState::Intentional
            } else {
                c.state
            };
            let effective_severity = if effective_state == CollisionState::Intentional {
                CoordSeverity::Info
            } else {
                c.severity
            };
            let first_seen = existing_first_seen
                .get(&c.collision_id)
                .copied()
                .unwrap_or(c.first_seen_ms);
            tx.execute(
                "INSERT INTO qiao_coord_collisions(
                    collision_id, scope, detection_level, severity, state, path, symbol,
                    participants_json, merge_tree_conflict, first_seen_ms, updated_at_ms
                 ) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)
                 ON CONFLICT(collision_id) DO UPDATE SET
                    scope=excluded.scope,
                    detection_level=excluded.detection_level,
                    severity=excluded.severity,
                    state=excluded.state,
                    path=excluded.path,
                    symbol=excluded.symbol,
                    participants_json=excluded.participants_json,
                    merge_tree_conflict=excluded.merge_tree_conflict,
                    updated_at_ms=excluded.updated_at_ms",
                params![
                    c.collision_id,
                    c.scope.as_str(),
                    c.detection_level.as_str(),
                    effective_severity.as_str(),
                    effective_state.as_str(),
                    c.path,
                    c.symbol,
                    serde_json::to_string(&c.participants)?,
                    i32::from(c.merge_tree_conflict),
                    first_seen,
                    now
                ],
            )?;
        }
        // Mark disappeared non-intentional non-L4-verify collisions as resolved.
        let mut to_resolve = Vec::new();
        {
            let mut stmt = tx.prepare(
                "SELECT collision_id FROM qiao_coord_collisions
                 WHERE state NOT IN ('resolved', 'intentional')
                   AND detection_level != 'l4_verify'",
            )?;
            for row in stmt.query_map([], |r| r.get::<_, String>(0))? {
                let id = row?;
                if !live_ids.contains(&id) {
                    to_resolve.push(id);
                }
            }
        }
        for id in to_resolve {
            tx.execute(
                "UPDATE qiao_coord_collisions SET state='resolved', updated_at_ms=?2 WHERE collision_id=?1",
                params![id, now],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn list_collisions(
        &self,
        run_uuid: Option<&str>,
        include_resolved: bool,
    ) -> Result<Vec<CoordCollisionRecord>> {
        let sql = if include_resolved {
            "SELECT collision_id, scope, detection_level, severity, state, path, symbol,
                    participants_json, merge_tree_conflict, first_seen_ms, updated_at_ms
             FROM qiao_coord_collisions ORDER BY updated_at_ms DESC"
        } else {
            "SELECT collision_id, scope, detection_level, severity, state, path, symbol,
                    participants_json, merge_tree_conflict, first_seen_ms, updated_at_ms
             FROM qiao_coord_collisions WHERE state != 'resolved' ORDER BY updated_at_ms DESC"
        };
        let mut stmt = self.conn.prepare(sql)?;
        let mut out = Vec::new();
        for row in stmt.query_map([], parse_collision_row)? {
            let record = row??;
            if let Some(filter) = run_uuid
                && !record.participants.iter().any(|p| p.run_uuid == filter)
            {
                continue;
            }
            out.push(record);
        }
        out.sort_by(|a, b| b.severity.cmp(&a.severity).then_with(|| a.path.cmp(&b.path)));
        Ok(out)
    }

    pub fn mark_collision_intentional(
        &mut self,
        collision_id: &str,
        intentional: bool,
    ) -> Result<CoordCollisionRecord> {
        let now = now_epoch_ms();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let new_state = if intentional { "intentional" } else { "open" };
        let changed = tx.execute(
            "UPDATE qiao_coord_collisions SET state=?2, updated_at_ms=?3 WHERE collision_id=?1",
            params![collision_id, new_state, now],
        )?;
        ensure!(changed == 1, "unknown collision_id {collision_id}");
        append_event_tx(
            &tx,
            "collision_marked",
            None,
            Some(collision_id),
            &json!({"intentional": intentional}),
            now,
        )?;
        tx.commit()?;
        self.conn
            .query_row(
                "SELECT collision_id, scope, detection_level, severity, state, path, symbol,
                        participants_json, merge_tree_conflict, first_seen_ms, updated_at_ms
                 FROM qiao_coord_collisions WHERE collision_id=?1",
                [collision_id],
                parse_collision_row,
            )?
    }

    pub fn upsert_collision(&mut self, c: &CoordCollisionRecord) -> Result<()> {
        let now = now_epoch_ms();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO qiao_coord_collisions(
                collision_id, scope, detection_level, severity, state, path, symbol,
                participants_json, merge_tree_conflict, first_seen_ms, updated_at_ms
             ) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)
             ON CONFLICT(collision_id) DO UPDATE SET
                scope=excluded.scope,
                detection_level=excluded.detection_level,
                severity=excluded.severity,
                state=excluded.state,
                path=excluded.path,
                symbol=excluded.symbol,
                participants_json=excluded.participants_json,
                merge_tree_conflict=excluded.merge_tree_conflict,
                updated_at_ms=excluded.updated_at_ms",
            params![
                c.collision_id,
                c.scope.as_str(),
                c.detection_level.as_str(),
                c.severity.as_str(),
                c.state.as_str(),
                c.path,
                c.symbol,
                serde_json::to_string(&c.participants)?,
                i32::from(c.merge_tree_conflict),
                c.first_seen_ms,
                now
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn resolve_collision_by_id(&mut self, collision_id: &str) -> Result<()> {
        let now = now_epoch_ms();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "UPDATE qiao_coord_collisions SET state='resolved', updated_at_ms=?2 WHERE collision_id=?1",
            params![collision_id, now],
        )?;
        tx.commit()?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn save_preview(
        &mut self,
        preview_key: &str,
        kind: PreviewKind,
        target_ref: Option<&str>,
        target_tip_oid: &str,
        inputs: &[PreviewInputItem],
        merge_status: PreviewMergeStatus,
        merged_tree_oid: Option<&str>,
        conflicted_paths: &[String],
    ) -> Result<()> {
        self.save_preview_with_verify(
            preview_key,
            kind,
            target_ref,
            target_tip_oid,
            inputs,
            merge_status,
            merged_tree_oid,
            conflicted_paths,
            "skipped",
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn save_preview_with_verify(
        &mut self,
        preview_key: &str,
        kind: PreviewKind,
        target_ref: Option<&str>,
        target_tip_oid: &str,
        inputs: &[PreviewInputItem],
        merge_status: PreviewMergeStatus,
        merged_tree_oid: Option<&str>,
        conflicted_paths: &[String],
        verify_status: &str,
        verify_log_path: Option<&Path>,
    ) -> Result<()> {
        let now = now_epoch_ms();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO qiao_coord_previews(
                preview_key, kind, target_ref, target_tip_oid, inputs_json,
                merge_status, merged_tree_oid, conflicted_paths_json, verify_status, verify_log_path, created_at_ms
             ) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)
             ON CONFLICT(preview_key) DO UPDATE SET
                merge_status=excluded.merge_status,
                merged_tree_oid=excluded.merged_tree_oid,
                conflicted_paths_json=excluded.conflicted_paths_json,
                verify_status=excluded.verify_status,
                verify_log_path=COALESCE(excluded.verify_log_path, qiao_coord_previews.verify_log_path),
                created_at_ms=excluded.created_at_ms",
            params![
                preview_key,
                kind.as_str(),
                target_ref,
                target_tip_oid,
                serde_json::to_string(inputs)?,
                merge_status.as_str(),
                merged_tree_oid,
                serde_json::to_string(conflicted_paths)?,
                verify_status,
                verify_log_path.map(|p| p.to_string_lossy().into_owned()),
                now
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Look up cached L4-B verification outcome `(verify_status, verify_log_path)` by `preview_key`.
    pub fn cached_preview_verify(&self, preview_key: &str) -> Result<Option<(String, Option<PathBuf>)>> {
        let row: Option<(Option<String>, Option<String>)> = self
            .conn
            .query_row(
                "SELECT verify_status, verify_log_path FROM qiao_coord_previews WHERE preview_key=?1",
                [preview_key],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        Ok(match row {
            Some((Some(status), log)) if matches!(status.as_str(), "passed" | "failed") => {
                Some((status, log.map(PathBuf::from)))
            }
            _ => None,
        })
    }

    // ==================== Cross-Run Dependencies (Phase 3 Stacking) ====================

    pub fn add_run_dep(
        &mut self,
        child_run_uuid: &str,
        parent_run_uuid: &str,
        dep_mode: &str,
        pinned_parent_oid: Option<&str>,
    ) -> Result<CoordRunDep> {
        ensure!(
            child_run_uuid != parent_run_uuid,
            "run cannot depend on itself"
        );
        ensure!(
            matches!(dep_mode, "after_delivery" | "candidate_sha"),
            "invalid run dep_mode {dep_mode:?}"
        );
        if dep_mode == "candidate_sha" {
            ensure!(
                pinned_parent_oid.is_some_and(|s| !s.is_empty()),
                "candidate_sha dependency requires pinned_parent_oid"
            );
        }
        let now = now_epoch_ms();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        // Reject cycles: ensure `child_run_uuid` is not already an ancestor of `parent_run_uuid`.
        let reaches_child: bool = tx.query_row(
            "WITH RECURSIVE anc(id) AS (
                SELECT parent_run_uuid FROM qiao_coord_run_deps WHERE child_run_uuid=?1
                UNION
                SELECT d.parent_run_uuid FROM qiao_coord_run_deps d JOIN anc a ON d.child_run_uuid=a.id
             )
             SELECT EXISTS(SELECT 1 FROM anc WHERE id=?2)",
            params![parent_run_uuid, child_run_uuid],
            |r| r.get(0),
        )?;
        ensure!(!reaches_child, "cross-run dependency would create a cycle");
        tx.execute(
            "INSERT INTO qiao_coord_run_deps(
                child_run_uuid, parent_run_uuid, dep_mode, pinned_parent_oid, stale, created_at_ms
             ) VALUES(?1,?2,?3,?4,0,?5)
             ON CONFLICT(child_run_uuid, parent_run_uuid) DO UPDATE SET
                dep_mode=excluded.dep_mode,
                pinned_parent_oid=excluded.pinned_parent_oid,
                stale=0",
            params![child_run_uuid, parent_run_uuid, dep_mode, pinned_parent_oid, now],
        )?;
        append_event_tx(
            &tx,
            "run_dep_added",
            Some(child_run_uuid),
            Some(parent_run_uuid),
            &json!({"dep_mode": dep_mode, "pinned_parent_oid": pinned_parent_oid}),
            now,
        )?;
        tx.commit()?;
        Ok(CoordRunDep {
            child_run_uuid: child_run_uuid.to_owned(),
            parent_run_uuid: parent_run_uuid.to_owned(),
            dep_mode: dep_mode.to_owned(),
            pinned_parent_oid: pinned_parent_oid.map(str::to_owned),
            stale: false,
            created_at_ms: now,
        })
    }

    pub fn list_run_deps(&self, child_run_uuid: Option<&str>) -> Result<Vec<CoordRunDep>> {
        fn parse_run_dep(r: &rusqlite::Row<'_>) -> rusqlite::Result<CoordRunDep> {
            Ok(CoordRunDep {
                child_run_uuid: r.get(0)?,
                parent_run_uuid: r.get(1)?,
                dep_mode: r.get(2)?,
                pinned_parent_oid: r.get(3)?,
                stale: r.get::<_, i32>(4)? != 0,
                created_at_ms: r.get(5)?,
            })
        }
        let mut out = Vec::new();
        let sql = if child_run_uuid.is_some() {
            "SELECT child_run_uuid, parent_run_uuid, dep_mode, pinned_parent_oid, stale, created_at_ms
             FROM qiao_coord_run_deps WHERE child_run_uuid=?1 ORDER BY created_at_ms ASC"
        } else {
            "SELECT child_run_uuid, parent_run_uuid, dep_mode, pinned_parent_oid, stale, created_at_ms
             FROM qiao_coord_run_deps ORDER BY created_at_ms ASC"
        };
        let mut stmt = self.conn.prepare(sql)?;
        if let Some(child) = child_run_uuid {
            for row in stmt.query_map([child], parse_run_dep)? {
                out.push(row?);
            }
        } else {
            for row in stmt.query_map([], parse_run_dep)? {
                out.push(row?);
            }
        }
        Ok(out)
    }

    pub fn refresh_run_dep_pin(
        &mut self,
        child_run_uuid: &str,
        parent_run_uuid: &str,
        new_pinned_oid: &str,
    ) -> Result<()> {
        let now = now_epoch_ms();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = tx.execute(
            "UPDATE qiao_coord_run_deps
             SET pinned_parent_oid=?3, stale=0
             WHERE child_run_uuid=?1 AND parent_run_uuid=?2",
            params![child_run_uuid, parent_run_uuid, new_pinned_oid],
        )?;
        ensure!(
            changed == 1,
            "run dependency ({child_run_uuid} -> {parent_run_uuid}) not found"
        );
        append_event_tx(
            &tx,
            "run_dep_refreshed",
            Some(child_run_uuid),
            Some(parent_run_uuid),
            &json!({"pinned_parent_oid": new_pinned_oid}),
            now,
        )?;
        tx.commit()?;
        Ok(())
    }

    // ==================== Structured Coordination Requests (Phase 3 Negotiator) ====================

    #[allow(clippy::too_many_arguments)]
    pub fn create_coord_request(
        &mut self,
        request_id: &str,
        collision_id: &str,
        target_run_uuid: &str,
        target_task_id: i64,
        target_attempt: u32,
        delivery_mode: CoordRequestDeliveryMode,
        request_kind: CoordRequestKind,
        payload: &Value,
        status: CoordRequestStatus,
        expires_at_ms: Option<i64>,
    ) -> Result<CoordRequestRecord> {
        let now = now_epoch_ms();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO qiao_coord_requests(
                request_id, collision_id, target_run_uuid, target_task_id, target_attempt,
                delivery_mode, request_kind, payload_json, status, response_json,
                created_at_ms, expires_at_ms, updated_at_ms
             ) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,NULL,?10,?11,?10)",
            params![
                request_id,
                collision_id,
                target_run_uuid,
                target_task_id,
                target_attempt,
                delivery_mode.as_str(),
                request_kind.as_str(),
                serde_json::to_string(payload)?,
                status.as_str(),
                now,
                expires_at_ms,
            ],
        )?;
        append_event_tx(
            &tx,
            "coord_request_created",
            Some(target_run_uuid),
            Some(request_id),
            &json!({
                "collision_id": collision_id,
                "task_id": target_task_id,
                "delivery_mode": delivery_mode.as_str(),
                "request_kind": request_kind.as_str(),
                "status": status.as_str(),
            }),
            now,
        )?;
        tx.commit()?;
        self.get_coord_request(request_id)?
            .context("created coord request missing")
    }

    pub fn get_coord_request(&self, request_id: &str) -> Result<Option<CoordRequestRecord>> {
        self.conn
            .query_row(
                "SELECT request_id, collision_id, target_run_uuid, target_task_id, target_attempt,
                        delivery_mode, request_kind, payload_json, status, response_json,
                        created_at_ms, expires_at_ms, updated_at_ms
                 FROM qiao_coord_requests WHERE request_id=?1",
                [request_id],
                parse_coord_request_row,
            )
            .optional()?
            .transpose()
    }

    pub fn has_active_coord_request(
        &self,
        collision_id: &str,
        target_run_uuid: &str,
        target_task_id: i64,
        target_attempt: u32,
    ) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM qiao_coord_requests
                WHERE collision_id=?1 AND target_run_uuid=?2
                  AND target_task_id=?3 AND target_attempt=?4
                  AND status IN ('pending', 'delivered', 'accepted')
             )",
            params![collision_id, target_run_uuid, target_task_id, target_attempt],
            |r| r.get(0),
        )?)
    }

    pub fn list_coord_requests(
        &self,
        run_uuid: Option<&str>,
        active_only: bool,
    ) -> Result<Vec<CoordRequestRecord>> {
        let mut out = Vec::new();
        let sql = match (run_uuid.is_some(), active_only) {
            (true, true) => {
                "SELECT request_id, collision_id, target_run_uuid, target_task_id, target_attempt,
                        delivery_mode, request_kind, payload_json, status, response_json,
                        created_at_ms, expires_at_ms, updated_at_ms
                 FROM qiao_coord_requests
                 WHERE target_run_uuid=?1 AND status IN ('pending', 'delivered')
                 ORDER BY created_at_ms DESC"
            }
            (true, false) => {
                "SELECT request_id, collision_id, target_run_uuid, target_task_id, target_attempt,
                        delivery_mode, request_kind, payload_json, status, response_json,
                        created_at_ms, expires_at_ms, updated_at_ms
                 FROM qiao_coord_requests
                 WHERE target_run_uuid=?1
                 ORDER BY created_at_ms DESC"
            }
            (false, true) => {
                "SELECT request_id, collision_id, target_run_uuid, target_task_id, target_attempt,
                        delivery_mode, request_kind, payload_json, status, response_json,
                        created_at_ms, expires_at_ms, updated_at_ms
                 FROM qiao_coord_requests
                 WHERE status IN ('pending', 'delivered')
                 ORDER BY created_at_ms DESC"
            }
            (false, false) => {
                "SELECT request_id, collision_id, target_run_uuid, target_task_id, target_attempt,
                        delivery_mode, request_kind, payload_json, status, response_json,
                        created_at_ms, expires_at_ms, updated_at_ms
                 FROM qiao_coord_requests
                 ORDER BY created_at_ms DESC"
            }
        };
        let mut stmt = self.conn.prepare(sql)?;
        if let Some(u) = run_uuid {
            for row in stmt.query_map([u], parse_coord_request_row)? {
                out.push(row??);
            }
        } else {
            for row in stmt.query_map([], parse_coord_request_row)? {
                out.push(row??);
            }
        }
        Ok(out)
    }

    pub fn list_pending_requests_for_task(
        &self,
        run_uuid: &str,
        task_id: i64,
        attempt: u32,
    ) -> Result<Vec<CoordRequestRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT request_id, collision_id, target_run_uuid, target_task_id, target_attempt,
                    delivery_mode, request_kind, payload_json, status, response_json,
                    created_at_ms, expires_at_ms, updated_at_ms
             FROM qiao_coord_requests
             WHERE target_run_uuid=?1 AND target_task_id=?2 AND target_attempt=?3
               AND status IN ('pending', 'delivered')
             ORDER BY created_at_ms ASC",
        )?;
        let mut out = Vec::new();
        for row in stmt.query_map(params![run_uuid, task_id, attempt], parse_coord_request_row)? {
            out.push(row??);
        }
        Ok(out)
    }

    pub fn respond_coord_request(
        &mut self,
        request_id: &str,
        new_status: CoordRequestStatus,
        response: &Value,
    ) -> Result<CoordRequestRecord> {
        let now = now_epoch_ms();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let target_run: Option<String> = tx
            .query_row(
                "SELECT target_run_uuid FROM qiao_coord_requests WHERE request_id=?1",
                [request_id],
                |r| r.get(0),
            )
            .optional()?;
        let target_run = target_run.with_context(|| format!("unknown request_id {request_id}"))?;
        tx.execute(
            "UPDATE qiao_coord_requests
             SET status=?2, response_json=?3, updated_at_ms=?4
             WHERE request_id=?1",
            params![request_id, new_status.as_str(), serde_json::to_string(response)?, now],
        )?;
        append_event_tx(
            &tx,
            "coord_request_responded",
            Some(&target_run),
            Some(request_id),
            &json!({"status": new_status.as_str(), "response": response}),
            now,
        )?;
        tx.commit()?;
        self.get_coord_request(request_id)?
            .context("updated coord request missing")
    }

    pub fn expire_timed_out_requests(&mut self) -> Result<usize> {
        let now = now_epoch_ms();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let count = tx.execute(
            "UPDATE qiao_coord_requests
             SET status='timed_out', updated_at_ms=?1
             WHERE status='pending' AND expires_at_ms IS NOT NULL AND expires_at_ms <= ?1",
            [now],
        )?;
        tx.commit()?;
        Ok(count)
    }

    // ==================== Exclusive Resource Fenced Leases (Phase 4) ====================

    #[allow(clippy::too_many_arguments)]
    pub fn acquire_lease(
        &mut self,
        resource_key: &str,
        holder_run_uuid: &str,
        holder_task_id: Option<i64>,
        holder_attempt: Option<u32>,
        ttl_ms: i64,
        associated_globs: &[String],
    ) -> Result<CoordLeaseRecord> {
        let key = resource_key.trim();
        ensure!(
            !key.is_empty()
                && key.len() <= 128
                && key
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._:/-".contains(&b)),
            "invalid exclusive resource key {resource_key:?}"
        );
        ensure!(ttl_ms > 0, "lease ttl_ms must be positive");
        let now = now_epoch_ms();
        let expires_at = now.saturating_add(ttl_ms);
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existing: Option<(Option<String>, Option<i64>, Option<u32>, i64, String, Option<i64>)> =
            tx.query_row(
                "SELECT holder_run_uuid, holder_task_id, holder_attempt, fence_token, state, expires_at_ms
                 FROM qiao_coord_leases WHERE resource_key=?1",
                [key],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                    ))
                },
            )
            .optional()?;

        let next_fence = match existing {
            None => 1,
            Some((ref cur_run, cur_task, cur_attempt, cur_fence, ref state, exp)) => {
                let expired = state == "active" && exp.is_some_and(|e| e <= now);
                let same_holder = cur_run.as_deref() == Some(holder_run_uuid)
                    && cur_task == holder_task_id
                    && cur_attempt == holder_attempt;
                if state == "free" || expired || same_holder {
                    cur_fence + 1
                } else {
                    bail!(
                        "lease_conflict: resource {key:?} is held by run {} (state={state}, fence={cur_fence})",
                        cur_run.as_deref().unwrap_or("unknown")
                    );
                }
            }
        };

        tx.execute(
            "INSERT INTO qiao_coord_leases(
                resource_key, holder_run_uuid, holder_task_id, holder_attempt,
                fence_token, state, expires_at_ms, associated_globs_json, updated_at_ms
             ) VALUES(?1,?2,?3,?4,?5,'active',?6,?7,?8)
             ON CONFLICT(resource_key) DO UPDATE SET
                holder_run_uuid=excluded.holder_run_uuid,
                holder_task_id=excluded.holder_task_id,
                holder_attempt=excluded.holder_attempt,
                fence_token=excluded.fence_token,
                state='active',
                expires_at_ms=excluded.expires_at_ms,
                associated_globs_json=excluded.associated_globs_json,
                updated_at_ms=excluded.updated_at_ms",
            params![
                key,
                holder_run_uuid,
                holder_task_id,
                holder_attempt,
                next_fence,
                expires_at,
                serde_json::to_string(associated_globs)?,
                now
            ],
        )?;
        append_event_tx(
            &tx,
            "lease_acquired",
            Some(holder_run_uuid),
            Some(key),
            &json!({
                "resource_key": key,
                "fence_token": next_fence,
                "task_id": holder_task_id,
                "expires_at_ms": expires_at,
            }),
            now,
        )?;
        tx.commit()?;
        self.get_lease(key)?.context("acquired lease missing")
    }

    pub fn renew_lease(
        &mut self,
        resource_key: &str,
        holder_run_uuid: &str,
        fence_token: i64,
        ttl_ms: i64,
    ) -> Result<CoordLeaseRecord> {
        ensure!(ttl_ms > 0, "lease ttl_ms must be positive");
        let now = now_epoch_ms();
        let expires_at = now.saturating_add(ttl_ms);
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row: Option<(Option<String>, i64, String, Option<i64>)> = tx
            .query_row(
                "SELECT holder_run_uuid, fence_token, state, expires_at_ms
                 FROM qiao_coord_leases WHERE resource_key=?1",
                [resource_key],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let (cur_run, cur_fence, state, exp) =
            row.with_context(|| format!("unknown lease {resource_key:?}"))?;
        ensure!(
            state == "active" && exp.is_none_or(|e| e > now),
            "stale_fence_token: lease {resource_key:?} is no longer active (state={state})"
        );
        ensure!(
            cur_run.as_deref() == Some(holder_run_uuid) && cur_fence == fence_token,
            "stale_fence_token: expected holder {holder_run_uuid} fence {fence_token}, current holder {:?} fence {cur_fence}",
            cur_run
        );
        tx.execute(
            "UPDATE qiao_coord_leases SET expires_at_ms=?2, updated_at_ms=?3 WHERE resource_key=?1",
            params![resource_key, expires_at, now],
        )?;
        tx.commit()?;
        self.get_lease(resource_key)?.context("renewed lease missing")
    }

    pub fn release_lease(
        &mut self,
        resource_key: &str,
        holder_run_uuid: Option<&str>,
        expected_fence_token: Option<i64>,
        unlanded: bool,
    ) -> Result<CoordLeaseRecord> {
        let now = now_epoch_ms();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row: Option<(Option<String>, i64, String)> = tx
            .query_row(
                "SELECT holder_run_uuid, fence_token, state FROM qiao_coord_leases WHERE resource_key=?1",
                [resource_key],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let (cur_run, cur_fence, _state) =
            row.with_context(|| format!("unknown lease {resource_key:?}"))?;
        if let Some(expected_run) = holder_run_uuid {
            ensure!(
                cur_run.as_deref() == Some(expected_run),
                "stale_fence_token: lease {resource_key:?} is held by {:?}, not {expected_run}",
                cur_run
            );
        }
        if let Some(expected_fence) = expected_fence_token {
            ensure!(
                cur_fence == expected_fence,
                "stale_fence_token: lease {resource_key:?} has fence {cur_fence}, not {expected_fence}"
            );
        }
        let next_state = if unlanded { "released_unlanded" } else { "free" };
        if unlanded {
            tx.execute(
                "UPDATE qiao_coord_leases
                 SET state='released_unlanded', expires_at_ms=NULL, updated_at_ms=?2
                 WHERE resource_key=?1",
                params![resource_key, now],
            )?;
        } else {
            tx.execute(
                "UPDATE qiao_coord_leases
                 SET state='free', holder_run_uuid=NULL, holder_task_id=NULL,
                     holder_attempt=NULL, expires_at_ms=NULL, updated_at_ms=?2
                 WHERE resource_key=?1",
                params![resource_key, now],
            )?;
        }
        append_event_tx(
            &tx,
            "lease_released",
            cur_run.as_deref(),
            Some(resource_key),
            &json!({"resource_key": resource_key, "state": next_state, "fence_token": cur_fence}),
            now,
        )?;
        tx.commit()?;
        self.get_lease(resource_key)?.context("released lease missing")
    }

    pub fn verify_lease_fence(
        &self,
        resource_key: &str,
        holder_run_uuid: &str,
        fence_token: i64,
    ) -> Result<()> {
        let now = now_epoch_ms();
        let row: Option<(Option<String>, i64, String, Option<i64>)> = self
            .conn
            .query_row(
                "SELECT holder_run_uuid, fence_token, state, expires_at_ms
                 FROM qiao_coord_leases WHERE resource_key=?1",
                [resource_key],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let (cur_run, cur_fence, state, exp) =
            row.with_context(|| format!("stale_fence_token: lease {resource_key:?} not found"))?;
        let active_ok = state == "active" && exp.is_none_or(|e| e > now);
        ensure!(
            active_ok && cur_run.as_deref() == Some(holder_run_uuid) && cur_fence == fence_token,
            "stale_fence_token: lease {resource_key:?} fencing check failed (state={state}, holder={:?}, fence={cur_fence}, expected_fence={fence_token})",
            cur_run
        );
        Ok(())
    }

    pub fn get_lease(&self, resource_key: &str) -> Result<Option<CoordLeaseRecord>> {
        self.conn
            .query_row(
                "SELECT resource_key, holder_run_uuid, holder_task_id, holder_attempt,
                        fence_token, state, expires_at_ms, associated_globs_json, updated_at_ms
                 FROM qiao_coord_leases WHERE resource_key=?1",
                [resource_key],
                parse_lease_row,
            )
            .optional()?
            .transpose()
    }

    pub fn list_leases(&self, include_free: bool) -> Result<Vec<CoordLeaseRecord>> {
        let now = now_epoch_ms();
        let sql = if include_free {
            "SELECT resource_key, holder_run_uuid, holder_task_id, holder_attempt,
                    fence_token, state, expires_at_ms, associated_globs_json, updated_at_ms
             FROM qiao_coord_leases ORDER BY resource_key ASC"
        } else {
            "SELECT resource_key, holder_run_uuid, holder_task_id, holder_attempt,
                    fence_token, state, expires_at_ms, associated_globs_json, updated_at_ms
             FROM qiao_coord_leases
             WHERE state='released_unlanded'
                OR (state='active' AND (expires_at_ms IS NULL OR expires_at_ms > ?1))
             ORDER BY resource_key ASC"
        };
        let mut stmt = self.conn.prepare(sql)?;
        let mut out = Vec::new();
        if include_free {
            for row in stmt.query_map([], parse_lease_row)? {
                out.push(row??);
            }
        } else {
            for row in stmt.query_map([now], parse_lease_row)? {
                out.push(row??);
            }
        }
        Ok(out)
    }

    pub fn expire_stale_leases(&mut self) -> Result<usize> {
        let now = now_epoch_ms();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let expired: Vec<(String, Option<String>, i64)> = {
            let mut stmt = tx.prepare(
                "SELECT resource_key, holder_run_uuid, fence_token
                 FROM qiao_coord_leases
                 WHERE state='active' AND expires_at_ms IS NOT NULL AND expires_at_ms <= ?1",
            )?;
            stmt.query_map([now], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<rusqlite::Result<_>>()?
        };
        for (key, holder, fence) in &expired {
            tx.execute(
                "UPDATE qiao_coord_leases
                 SET state='free', holder_run_uuid=NULL, holder_task_id=NULL,
                     holder_attempt=NULL, expires_at_ms=NULL, updated_at_ms=?2
                 WHERE resource_key=?1",
                params![key, now],
            )?;
            append_event_tx(
                &tx,
                "lease_expired",
                holder.as_deref(),
                Some(key),
                &json!({"resource_key": key, "expired_fence_token": fence}),
                now,
            )?;
        }
        tx.commit()?;
        Ok(expired.len())
    }

    // ==================== Tickets & Dependencies ====================

    pub fn create_ticket(&mut self, input: &NewTicketInput) -> Result<CoordTicketRecord> {
        let now = now_epoch_ms();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO qiao_coord_tickets(
                title, request, target_ref, pipeline_json, dispatch_json, checks_json, capsule_json,
                source_agent, source_session_id, explicit_expected_paths_json, predicted_expected_paths_json,
                allowed_paths_json, exclusive_resources_json, priority, triage_mode, triage_tier,
                triage_decision, triage_evidence_json, state, created_at_ms, updated_at_ms
             ) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?20)",
            params![
                input.title,
                input.request,
                input.target_ref,
                input.pipeline_json,
                input.dispatch_json,
                serde_json::to_string(&input.checks)?,
                input.capsule_json,
                input.source_agent,
                input.source_session_id,
                serde_json::to_string(&input.explicit_expected_paths)?,
                serde_json::to_string(&input.predicted_expected_paths)?,
                serde_json::to_string(&input.allowed_paths)?,
                serde_json::to_string(&input.exclusive_resources)?,
                input.priority.as_str(),
                input.triage_mode.as_str(),
                input.triage_tier.as_str(),
                input.triage_decision.as_str(),
                serde_json::to_string(&input.triage_evidence)?,
                input.state.as_str(),
                now
            ],
        )?;
        let ticket_id = tx.last_insert_rowid();
        for dep in &input.deps {
            if dep.depends_on_kind == TicketDepKind::Ticket {
                let target_id: i64 = dep
                    .depends_on_id
                    .parse()
                    .context("ticket dependency must be a numeric ticket_id")?;
                ensure!(target_id != ticket_id, "ticket cannot depend on itself");
            }
            tx.execute(
                "INSERT OR IGNORE INTO qiao_coord_ticket_deps(
                    ticket_id, depends_on_kind, depends_on_id, dep_reason, trigger_stage, state, created_at_ms
                 ) VALUES(?1,?2,?3,?4,?5,'pending',?6)",
                params![
                    ticket_id,
                    dep.depends_on_kind.as_str(),
                    dep.depends_on_id,
                    dep.dep_reason.as_str(),
                    dep.trigger_stage.as_str(),
                    now
                ],
            )?;
        }
        append_event_tx(
            &tx,
            "ticket_created",
            None,
            Some(&ticket_id.to_string()),
            &json!({
                "ticket_id": ticket_id,
                "decision": input.triage_decision,
                "state": input.state,
            }),
            now,
        )?;
        tx.commit()?;
        self.get_ticket(ticket_id)?.context("created ticket missing")
    }

    pub fn get_ticket(&self, ticket_id: i64) -> Result<Option<CoordTicketRecord>> {
        let Some(mut ticket) = self
            .conn
            .query_row(
                "SELECT ticket_id, title, request, target_ref, pipeline_json, dispatch_json, checks_json,
                        capsule_json, source_agent, source_session_id, explicit_expected_paths_json,
                        predicted_expected_paths_json, allowed_paths_json, exclusive_resources_json,
                        priority, triage_mode, triage_tier, triage_decision, triage_evidence_json,
                        state, bound_run_uuid, merged_into_ticket_id, created_at_ms, updated_at_ms
                 FROM qiao_coord_tickets WHERE ticket_id=?1",
                [ticket_id],
                parse_ticket_row,
            )
            .optional()?
            .transpose()?
        else {
            return Ok(None);
        };
        ticket.deps = load_ticket_deps(&self.conn, ticket_id)?;
        Ok(Some(ticket))
    }

    pub fn list_tickets(&self, include_terminal: bool) -> Result<Vec<CoordTicketRecord>> {
        let sql = if include_terminal {
            "SELECT ticket_id, title, request, target_ref, pipeline_json, dispatch_json, checks_json,
                    capsule_json, source_agent, source_session_id, explicit_expected_paths_json,
                    predicted_expected_paths_json, allowed_paths_json, exclusive_resources_json,
                    priority, triage_mode, triage_tier, triage_decision, triage_evidence_json,
                    state, bound_run_uuid, merged_into_ticket_id, created_at_ms, updated_at_ms
             FROM qiao_coord_tickets
             ORDER BY CASE priority WHEN 'urgent' THEN 0 ELSE 1 END, created_at_ms ASC"
        } else {
            "SELECT ticket_id, title, request, target_ref, pipeline_json, dispatch_json, checks_json,
                    capsule_json, source_agent, source_session_id, explicit_expected_paths_json,
                    predicted_expected_paths_json, allowed_paths_json, exclusive_resources_json,
                    priority, triage_mode, triage_tier, triage_decision, triage_evidence_json,
                    state, bound_run_uuid, merged_into_ticket_id, created_at_ms, updated_at_ms
             FROM qiao_coord_tickets
             WHERE state NOT IN ('dispatched', 'merged', 'cancelled')
             ORDER BY CASE priority WHEN 'urgent' THEN 0 ELSE 1 END, created_at_ms ASC"
        };
        let mut stmt = self.conn.prepare(sql)?;
        let mut out = Vec::new();
        for row in stmt.query_map([], parse_ticket_row)? {
            let mut t = row??;
            t.deps = load_ticket_deps(&self.conn, t.ticket_id)?;
            out.push(t);
        }
        Ok(out)
    }

    /// Atomically claim the next ready ticket (`queued_capacity` or satisfied `queued_waiting`)
    /// into `dispatching`, enforcing `max_concurrent_runs`.
    pub fn claim_next_dispatchable_ticket(&mut self) -> Result<Option<CoordTicketRecord>> {
        let now = now_epoch_ms();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let max_runs: u32 = tx.query_row(
            "SELECT max_concurrent_runs FROM qiao_coord_meta WHERE singleton=1",
            [],
            |r| r.get(0),
        )?;
        let active: u32 = tx.query_row(
            "SELECT COUNT(*) FROM qiao_coord_runs WHERE run_status IN ('pending', 'running')",
            [],
            |r| r.get(0),
        )?;
        let dispatching: u32 = tx.query_row(
            "SELECT COUNT(*) FROM qiao_coord_tickets WHERE state='dispatching'",
            [],
            |r| r.get(0),
        )?;
        if active + dispatching >= max_runs {
            // Still promote any queued_waiting tickets whose deps are all satisfied into queued_capacity.
            promote_satisfied_waiting_tx(&tx, now)?;
            tx.commit()?;
            return Ok(None);
        }
        promote_satisfied_waiting_tx(&tx, now)?;
        let next_id: Option<i64> = tx
            .query_row(
                "SELECT ticket_id FROM qiao_coord_tickets
                 WHERE state='queued_capacity'
                 ORDER BY CASE priority WHEN 'urgent' THEN 0 ELSE 1 END, created_at_ms ASC, ticket_id ASC
                 LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()?;
        let Some(ticket_id) = next_id else {
            tx.commit()?;
            return Ok(None);
        };
        tx.execute(
            "UPDATE qiao_coord_tickets SET state='dispatching', updated_at_ms=?2 WHERE ticket_id=?1",
            params![ticket_id, now],
        )?;
        tx.commit()?;
        self.get_ticket(ticket_id)
    }

    pub fn mark_ticket_dispatching(&mut self, ticket_id: i64) -> Result<CoordTicketRecord> {
        let now = now_epoch_ms();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = tx.execute(
            "UPDATE qiao_coord_tickets SET state='dispatching', updated_at_ms=?2
             WHERE ticket_id=?1 AND state IN ('queued_capacity', 'queued_waiting', 'needs_triage', 'blocked_dep_failed')",
            params![ticket_id, now],
        )?;
        ensure!(changed == 1, "ticket {ticket_id} is not dispatchable");
        tx.commit()?;
        self.get_ticket(ticket_id)?.context("ticket missing")
    }

    pub fn rollback_dispatching_ticket(&mut self, ticket_id: i64) -> Result<()> {
        let now = now_epoch_ms();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "UPDATE qiao_coord_tickets SET state='queued_capacity', updated_at_ms=?2
             WHERE ticket_id=?1 AND state='dispatching'",
            params![ticket_id, now],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Complete ticket dispatch: bind `bound_run_uuid`, transition to `dispatched`,
    /// and rebind downstream ticket dependencies pointing to `('ticket', ticket_id)` to `('run', run_uuid)`.
    pub fn complete_ticket_dispatch(
        &mut self,
        ticket_id: i64,
        run_uuid: &str,
    ) -> Result<CoordTicketRecord> {
        let now = now_epoch_ms();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "UPDATE qiao_coord_tickets
             SET state='dispatched', bound_run_uuid=?2, updated_at_ms=?3
             WHERE ticket_id=?1",
            params![ticket_id, run_uuid, now],
        )?;
        // Rebind downstream deps from ('ticket', ticket_id) -> ('run', run_uuid)
        let tid_str = ticket_id.to_string();
        let mut downstream = Vec::new();
        {
            let mut stmt = tx.prepare(
                "SELECT ticket_id, dep_reason, trigger_stage, state, created_at_ms
                 FROM qiao_coord_ticket_deps
                 WHERE depends_on_kind='ticket' AND depends_on_id=?1 AND state='pending'",
            )?;
            for row in stmt.query_map([&tid_str], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, i64>(4)?,
                ))
            })? {
                downstream.push(row?);
            }
        }
        for (child_id, dep_reason, trigger_stage, state, created_at) in downstream {
            tx.execute(
                "DELETE FROM qiao_coord_ticket_deps
                 WHERE ticket_id=?1 AND depends_on_kind='ticket' AND depends_on_id=?2",
                params![child_id, tid_str],
            )?;
            tx.execute(
                "INSERT OR IGNORE INTO qiao_coord_ticket_deps(
                    ticket_id, depends_on_kind, depends_on_id, dep_reason, trigger_stage, state, created_at_ms
                 ) VALUES(?1, 'run', ?2, ?3, ?4, ?5, ?6)",
                params![child_id, run_uuid, dep_reason, trigger_stage, state, created_at],
            )?;
        }
        append_event_tx(
            &tx,
            "ticket_dispatched",
            Some(run_uuid),
            Some(&tid_str),
            &json!({"ticket_id": ticket_id, "run_uuid": run_uuid}),
            now,
        )?;
        tx.commit()?;
        self.get_ticket(ticket_id)?.context("ticket missing")
    }

    /// Crash recovery for RFC 4.6 / C19: reconcile any `dispatching` tickets against `qiao_coord_runs.source_ticket_id`.
    /// Returns list of `(ticket_id, Option<bound_run_db_path>)` that were recovered into `dispatched` (caller ensures driver running).
    pub fn recover_dispatching_tickets(&mut self) -> Result<Vec<(i64, Option<PathBuf>)>> {
        let now = now_epoch_ms();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let stuck: Vec<i64> = {
            let mut stmt =
                tx.prepare("SELECT ticket_id FROM qiao_coord_tickets WHERE state='dispatching'")?;
            stmt.query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?
        };
        let mut recovered = Vec::new();
        for ticket_id in stuck {
            let existing: Option<(String, String)> = tx
                .query_row(
                    "SELECT run_uuid, db_path FROM qiao_coord_runs WHERE source_ticket_id=?1",
                    [ticket_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            if let Some((run_uuid, db_path)) = existing {
                tx.execute(
                    "UPDATE qiao_coord_tickets
                     SET state='dispatched', bound_run_uuid=?2, updated_at_ms=?3
                     WHERE ticket_id=?1",
                    params![ticket_id, run_uuid, now],
                )?;
                let tid_str = ticket_id.to_string();
                let mut downstream = Vec::new();
                {
                    let mut stmt = tx.prepare(
                        "SELECT ticket_id, dep_reason, trigger_stage, state, created_at_ms
                         FROM qiao_coord_ticket_deps
                         WHERE depends_on_kind='ticket' AND depends_on_id=?1 AND state='pending'",
                    )?;
                    for row in stmt.query_map([&tid_str], |r| {
                        Ok((
                            r.get::<_, i64>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, String>(3)?,
                            r.get::<_, i64>(4)?,
                        ))
                    })? {
                        downstream.push(row?);
                    }
                }
                for (child_id, dep_reason, trigger_stage, state, created_at) in downstream {
                    tx.execute(
                        "DELETE FROM qiao_coord_ticket_deps
                         WHERE ticket_id=?1 AND depends_on_kind='ticket' AND depends_on_id=?2",
                        params![child_id, tid_str],
                    )?;
                    tx.execute(
                        "INSERT OR IGNORE INTO qiao_coord_ticket_deps(
                            ticket_id, depends_on_kind, depends_on_id, dep_reason, trigger_stage, state, created_at_ms
                         ) VALUES(?1, 'run', ?2, ?3, ?4, ?5, ?6)",
                        params![child_id, run_uuid, dep_reason, trigger_stage, state, created_at],
                    )?;
                }
                recovered.push((ticket_id, Some(PathBuf::from(db_path))));
            } else {
                tx.execute(
                    "UPDATE qiao_coord_tickets SET state='queued_capacity', updated_at_ms=?2
                     WHERE ticket_id=?1",
                    params![ticket_id, now],
                )?;
                recovered.push((ticket_id, None));
            }
        }
        tx.commit()?;
        Ok(recovered)
    }

    pub fn on_run_candidate_ready(&mut self, run_uuid: &str, candidate_oid: &str) -> Result<()> {
        let now = now_epoch_ms();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "UPDATE qiao_coord_ticket_deps
             SET state='satisfied', resolved_oid=?2, resolved_at_ms=?3
             WHERE depends_on_kind='run' AND depends_on_id=?1
               AND trigger_stage='candidate_ready' AND state='pending'",
            params![run_uuid, candidate_oid, now],
        )?;
        // Mark stacked child runs whose pinned `candidate_sha` no longer matches the parent's latest candidate.
        let mut stale_children = Vec::new();
        {
            let mut stmt = tx.prepare(
                "SELECT child_run_uuid, pinned_parent_oid FROM qiao_coord_run_deps
                 WHERE parent_run_uuid=?1 AND dep_mode='candidate_sha'
                   AND pinned_parent_oid IS NOT NULL AND pinned_parent_oid != ?2
                   AND stale=0",
            )?;
            for row in stmt.query_map(params![run_uuid, candidate_oid], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })? {
                stale_children.push(row?);
            }
        }
        for (child_uuid, old_oid) in stale_children {
            tx.execute(
                "UPDATE qiao_coord_run_deps SET stale=1
                 WHERE child_run_uuid=?1 AND parent_run_uuid=?2",
                params![child_uuid, run_uuid],
            )?;
            append_event_tx(
                &tx,
                "run_dep_stale",
                Some(&child_uuid),
                Some(run_uuid),
                &json!({"old_parent_oid": old_oid, "new_parent_oid": candidate_oid}),
                now,
            )?;
        }
        promote_satisfied_waiting_tx(&tx, now)?;
        tx.commit()?;
        Ok(())
    }

    /// Record that a run has landed on `target_ref` at `delivered_oid`,
    /// persist any active contract locks into `qiao_coord_landed_contracts`,
    /// and wake waiting tickets.
    pub fn on_run_delivered(
        &mut self,
        run_uuid: &str,
        target_ref: &str,
        delivered_oid: &str,
        contract_patterns: &[String],
        contract_literals: &[String],
    ) -> Result<()> {
        let now = now_epoch_ms();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "UPDATE qiao_coord_runs
             SET run_status='delivered', candidate_oid=?2, last_observed_ms=?3
             WHERE run_uuid=?1",
            params![run_uuid, delivered_oid, now],
        )?;
        if !contract_patterns.is_empty() || !contract_literals.is_empty() {
            tx.execute(
                "INSERT INTO qiao_coord_landed_contracts(
                    target_ref, source_run_uuid, delivered_commit_oid,
                    patterns_json, literal_paths_json, active, landed_at_ms
                 ) VALUES(?1,?2,?3,?4,?5,1,?6)",
                params![
                    target_ref,
                    run_uuid,
                    delivered_oid,
                    serde_json::to_string(contract_patterns)?,
                    serde_json::to_string(contract_literals)?,
                    now
                ],
            )?;
        }
        // Release any leases held by this run.
        tx.execute(
            "UPDATE qiao_coord_leases
             SET state='free', holder_run_uuid=NULL, holder_task_id=NULL,
                 holder_attempt=NULL, expires_at_ms=NULL, updated_at_ms=?2
             WHERE holder_run_uuid=?1",
            params![run_uuid, now],
        )?;
        // Satisfy ticket dependencies waiting on this run.
        tx.execute(
            "UPDATE qiao_coord_ticket_deps
             SET state='satisfied', resolved_oid=?2, resolved_at_ms=?3
             WHERE depends_on_kind='run' AND depends_on_id=?1 AND state='pending'",
            params![run_uuid, delivered_oid, now],
        )?;
        // Mark alternative siblings in the same group as superseded.
        let alt_group: Option<String> = tx
            .query_row(
                "SELECT alternative_group FROM qiao_coord_runs WHERE run_uuid=?1",
                [run_uuid],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        if let Some(group) = alt_group {
            tx.execute(
                "UPDATE qiao_coord_runs SET run_status='superseded', last_observed_ms=?3
                 WHERE alternative_group=?1 AND run_uuid!=?2
                   AND run_status NOT IN ('delivered', 'cancelled', 'superseded')",
                params![group, run_uuid, now],
            )?;
        }
        promote_satisfied_waiting_tx(&tx, now)?;
        append_event_tx(
            &tx,
            "run_delivered",
            Some(run_uuid),
            Some(target_ref),
            &json!({"delivered_oid": delivered_oid}),
            now,
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Handle a run ending without delivery (`failed` or `cancelled`):
    /// releases `conflict_wait` ticket deps and blocks `functional_dep` ticket deps (C17).
    pub fn on_run_aborted(&mut self, run_uuid: &str, final_status: &str) -> Result<()> {
        let now = now_epoch_ms();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "UPDATE qiao_coord_runs SET run_status=?2, last_observed_ms=?3
             WHERE run_uuid=?1 AND run_status NOT IN ('delivered', 'superseded')",
            params![run_uuid, final_status, now],
        )?;
        // Release any leases held by this aborted run.
        tx.execute(
            "UPDATE qiao_coord_leases
             SET state='free', holder_run_uuid=NULL, holder_task_id=NULL,
                 holder_attempt=NULL, expires_at_ms=NULL, updated_at_ms=?2
             WHERE holder_run_uuid=?1",
            params![run_uuid, now],
        )?;
        // Release conflict_wait deps
        tx.execute(
            "UPDATE qiao_coord_ticket_deps
             SET state='released_on_abort', resolved_at_ms=?2
             WHERE depends_on_kind='run' AND depends_on_id=?1
               AND dep_reason='conflict_wait' AND state='pending'",
            params![run_uuid, now],
        )?;
        // Block functional_dep deps
        let blocked_tickets: Vec<i64> = {
            let mut stmt = tx.prepare(
                "SELECT DISTINCT ticket_id FROM qiao_coord_ticket_deps
                 WHERE depends_on_kind='run' AND depends_on_id=?1
                   AND dep_reason='functional_dep' AND state='pending'",
            )?;
            stmt.query_map([run_uuid], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?
        };
        tx.execute(
            "UPDATE qiao_coord_ticket_deps
             SET state='failed_blocking', resolved_at_ms=?2
             WHERE depends_on_kind='run' AND depends_on_id=?1
               AND dep_reason='functional_dep' AND state='pending'",
            params![run_uuid, now],
        )?;
        for tid in blocked_tickets {
            tx.execute(
                "UPDATE qiao_coord_tickets SET state='blocked_dep_failed', updated_at_ms=?2
                 WHERE ticket_id=?1 AND state='queued_waiting'",
                params![tid, now],
            )?;
            append_event_tx(
                &tx,
                "ticket_blocked_dep_failed",
                Some(run_uuid),
                Some(&tid.to_string()),
                &json!({"ticket_id": tid, "failed_run_uuid": run_uuid, "status": final_status}),
                now,
            )?;
        }
        promote_satisfied_waiting_tx(&tx, now)?;
        tx.commit()?;
        Ok(())
    }

    pub fn cancel_ticket(&mut self, ticket_id: i64) -> Result<CoordTicketRecord> {
        let now = now_epoch_ms();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = tx.execute(
            "UPDATE qiao_coord_tickets SET state='cancelled', updated_at_ms=?2
             WHERE ticket_id=?1 AND state NOT IN ('dispatched', 'merged', 'cancelled')",
            params![ticket_id, now],
        )?;
        ensure!(changed == 1, "ticket {ticket_id} cannot be cancelled");
        let tid_str = ticket_id.to_string();
        tx.execute(
            "UPDATE qiao_coord_ticket_deps
             SET state='released_on_abort', resolved_at_ms=?2
             WHERE depends_on_kind='ticket' AND depends_on_id=?1
               AND dep_reason='conflict_wait' AND state='pending'",
            params![tid_str, now],
        )?;
        let blocked: Vec<i64> = {
            let mut stmt = tx.prepare(
                "SELECT DISTINCT ticket_id FROM qiao_coord_ticket_deps
                 WHERE depends_on_kind='ticket' AND depends_on_id=?1
                   AND dep_reason='functional_dep' AND state='pending'",
            )?;
            stmt.query_map([&tid_str], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?
        };
        tx.execute(
            "UPDATE qiao_coord_ticket_deps
             SET state='failed_blocking', resolved_at_ms=?2
             WHERE depends_on_kind='ticket' AND depends_on_id=?1
               AND dep_reason='functional_dep' AND state='pending'",
            params![tid_str, now],
        )?;
        for child_id in blocked {
            tx.execute(
                "UPDATE qiao_coord_tickets SET state='blocked_dep_failed', updated_at_ms=?2
                 WHERE ticket_id=?1 AND state='queued_waiting'",
                params![child_id, now],
            )?;
        }
        promote_satisfied_waiting_tx(&tx, now)?;
        append_event_tx(
            &tx,
            "ticket_cancelled",
            None,
            Some(&tid_str),
            &json!({"ticket_id": ticket_id}),
            now,
        )?;
        tx.commit()?;
        self.get_ticket(ticket_id)?.context("ticket missing")
    }

    pub fn resolve_ticket(
        &mut self,
        ticket_id: i64,
        action: TicketResolveAction,
        after: Option<(TicketDepKind, String)>,
        dep_reason: TicketDepReason,
        wake_stage: TicketWakeStage,
        merge_into: Option<i64>,
    ) -> Result<CoordTicketRecord> {
        if action == TicketResolveAction::Cancel {
            return self.cancel_ticket(ticket_id);
        }
        let now = now_epoch_ms();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current_state: String = tx
            .query_row(
                "SELECT state FROM qiao_coord_tickets WHERE ticket_id=?1",
                [ticket_id],
                |r| r.get(0),
            )
            .optional()?
            .with_context(|| format!("unknown ticket {ticket_id}"))?;
        ensure!(
            !matches!(current_state.as_str(), "dispatched" | "merged" | "cancelled"),
            "ticket {ticket_id} is already terminal ({current_state})"
        );
        match action {
            TicketResolveAction::Parallel | TicketResolveAction::Alternative => {
                // Drop blocking/pending deps and move to queued_capacity for immediate dispatch.
                tx.execute(
                    "UPDATE qiao_coord_ticket_deps SET state='released_on_abort', resolved_at_ms=?2
                     WHERE ticket_id=?1 AND state IN ('pending', 'failed_blocking')",
                    params![ticket_id, now],
                )?;
                tx.execute(
                    "UPDATE qiao_coord_tickets
                     SET state='queued_capacity', triage_tier='manual', triage_decision='parallel_now', updated_at_ms=?2
                     WHERE ticket_id=?1",
                    params![ticket_id, now],
                )?;
            }
            TicketResolveAction::Wait | TicketResolveAction::Stack => {
                let (kind, target) =
                    after.context("--after is required for wait or stack resolution")?;
                if kind == TicketDepKind::Ticket {
                    let dep_tid: i64 = target.parse().context("invalid ticket dependency id")?;
                    ensure!(dep_tid != ticket_id, "ticket cannot depend on itself");
                    ensure_no_ticket_cycle(&tx, ticket_id, dep_tid)?;
                }
                let effective_stage = if action == TicketResolveAction::Stack {
                    TicketWakeStage::CandidateReady
                } else {
                    wake_stage
                };
                tx.execute(
                    "DELETE FROM qiao_coord_ticket_deps
                     WHERE ticket_id=?1 AND state IN ('failed_blocking')",
                    [ticket_id],
                )?;
                tx.execute(
                    "INSERT INTO qiao_coord_ticket_deps(
                        ticket_id, depends_on_kind, depends_on_id, dep_reason, trigger_stage, state, created_at_ms
                     ) VALUES(?1,?2,?3,?4,?5,'pending',?6)
                     ON CONFLICT(ticket_id, depends_on_kind, depends_on_id) DO UPDATE SET
                        dep_reason=excluded.dep_reason,
                        trigger_stage=excluded.trigger_stage,
                        state='pending',
                        resolved_at_ms=NULL",
                    params![
                        ticket_id,
                        kind.as_str(),
                        target,
                        dep_reason.as_str(),
                        effective_stage.as_str(),
                        now
                    ],
                )?;
                let decision = if action == TicketResolveAction::Stack {
                    "stack_on_candidate"
                } else {
                    "defer_after"
                };
                tx.execute(
                    "UPDATE qiao_coord_tickets
                     SET state='queued_waiting', triage_tier='manual', triage_decision=?2, updated_at_ms=?3
                     WHERE ticket_id=?1",
                    params![ticket_id, decision, now],
                )?;
            }
            TicketResolveAction::Merge => {
                let into_id = merge_into.context("--into <ticket_id> is required for merge")?;
                ensure!(into_id != ticket_id, "cannot merge a ticket into itself");
                let (src_req, src_paths): (String, String) = tx.query_row(
                    "SELECT request, explicit_expected_paths_json FROM qiao_coord_tickets WHERE ticket_id=?1",
                    [ticket_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?;
                let (dst_req, dst_paths, dst_state): (String, String, String) = tx
                    .query_row(
                        "SELECT request, explicit_expected_paths_json, state FROM qiao_coord_tickets WHERE ticket_id=?1",
                        [into_id],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )
                    .optional()?
                    .with_context(|| format!("target ticket {into_id} not found"))?;
                ensure!(
                    !matches!(dst_state.as_str(), "dispatched" | "merged" | "cancelled"),
                    "target ticket {into_id} is already terminal ({dst_state})"
                );
                let mut combined_paths: BTreeSet<String> = serde_json::from_str(&dst_paths)?;
                let extra: Vec<String> = serde_json::from_str(&src_paths)?;
                combined_paths.extend(extra);
                let combined_req = format!("{dst_req}\n\n[Merged from ticket #{ticket_id}]\n{src_req}");
                tx.execute(
                    "UPDATE qiao_coord_tickets
                     SET request=?2, explicit_expected_paths_json=?3, updated_at_ms=?4
                     WHERE ticket_id=?1",
                    params![
                        into_id,
                        combined_req,
                        serde_json::to_string(&combined_paths.into_iter().collect::<Vec<_>>())?,
                        now
                    ],
                )?;
                tx.execute(
                    "UPDATE qiao_coord_tickets
                     SET state='merged', merged_into_ticket_id=?2, triage_tier='manual', triage_decision='amend_or_merge', updated_at_ms=?3
                     WHERE ticket_id=?1",
                    params![ticket_id, into_id, now],
                )?;
            }
            TicketResolveAction::Split => {
                bail!("split resolution creates child tickets via CLI/IPC handler");
            }
            TicketResolveAction::Cancel => unreachable!(),
        }
        append_event_tx(
            &tx,
            "ticket_resolved",
            None,
            Some(&ticket_id.to_string()),
            &json!({"ticket_id": ticket_id, "action": action}),
            now,
        )?;
        tx.commit()?;
        self.get_ticket(ticket_id)?.context("ticket missing")
    }

    // ==================== Delivery Queue ====================

    pub fn enqueue_delivery(&mut self, input: &EnqueueDeliveryInput) -> Result<CoordDeliveryEntry> {
        let now = now_epoch_ms();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        // Check alternative_group exclusion
        let alt_group: Option<String> = tx
            .query_row(
                "SELECT alternative_group FROM qiao_coord_runs WHERE run_uuid=?1",
                [&input.run_uuid],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        if let Some(group) = alt_group {
            let sibling_queued: Option<String> = tx
                .query_row(
                    "SELECT q.run_uuid FROM qiao_coord_delivery_queue q
                     JOIN qiao_coord_runs r ON r.run_uuid=q.run_uuid
                     WHERE r.alternative_group=?1 AND q.run_uuid!=?2 AND q.state!='cancelled'
                     LIMIT 1",
                    params![group, input.run_uuid],
                    |r| r.get(0),
                )
                .optional()?;
            ensure!(
                sibling_queued.is_none(),
                "another alternative run in group {group:?} is already queued or delivered"
            );
        }
        // Check if this run already has a queue entry.
        let existing: Option<(i64, String)> = tx
            .query_row(
                "SELECT entry_id, state FROM qiao_coord_delivery_queue WHERE run_uuid=?1",
                [&input.run_uuid],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let entry_id = if let Some((id, state)) = existing {
            ensure!(
                matches!(state.as_str(), "failed" | "cancelled"),
                "run {} is already in the delivery queue (entry #{id}, state {state})",
                input.run_uuid
            );
            let next_pos: i64 = tx.query_row(
                "SELECT COALESCE(MAX(position), 0) + 1 FROM qiao_coord_delivery_queue
                 WHERE target_ref=?1 AND state NOT IN ('delivered', 'cancelled')",
                [&input.target_ref],
                |r| r.get(0),
            )?;
            tx.execute(
                "UPDATE qiao_coord_delivery_queue
                 SET target_ref=?2, position=?3, source_task_id=?4, source_commit_oid=?5,
                     source_review_revision=?6, delivery_mode=?7, squash_message=?8,
                     approval_policy=?9, approved_to_queue_at_ms=?10, state='queued',
                     paused=0, last_error=NULL, updated_at_ms=?11
                 WHERE entry_id=?1",
                params![
                    id,
                    input.target_ref,
                    next_pos,
                    input.source_task_id,
                    input.source_commit_oid,
                    input.source_review_revision,
                    input.delivery_mode,
                    input.squash_message,
                    input.approval_policy.as_str(),
                    input.approved_to_queue.then_some(now),
                    now
                ],
            )?;
            id
        } else {
            let next_pos: i64 = tx.query_row(
                "SELECT COALESCE(MAX(position), 0) + 1 FROM qiao_coord_delivery_queue
                 WHERE target_ref=?1 AND state NOT IN ('delivered', 'cancelled')",
                [&input.target_ref],
                |r| r.get(0),
            )?;
            tx.execute(
                "INSERT INTO qiao_coord_delivery_queue(
                    target_ref, position, run_uuid, source_task_id, source_commit_oid,
                    source_review_revision, delivery_mode, squash_message, approval_policy,
                    approved_to_queue_at_ms, state, active_attempt, paused, created_at_ms, updated_at_ms
                 ) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,'queued',0,0,?11,?11)",
                params![
                    input.target_ref,
                    next_pos,
                    input.run_uuid,
                    input.source_task_id,
                    input.source_commit_oid,
                    input.source_review_revision,
                    input.delivery_mode,
                    input.squash_message,
                    input.approval_policy.as_str(),
                    input.approved_to_queue.then_some(now),
                    now
                ],
            )?;
            tx.last_insert_rowid()
        };
        append_event_tx(
            &tx,
            "delivery_enqueued",
            Some(&input.run_uuid),
            Some(&entry_id.to_string()),
            &json!({"entry_id": entry_id, "target_ref": input.target_ref, "policy": input.approval_policy}),
            now,
        )?;
        tx.commit()?;
        self.get_delivery_entry(entry_id)?
            .context("enqueued delivery entry missing")
    }

    pub fn get_delivery_entry(&self, entry_id: i64) -> Result<Option<CoordDeliveryEntry>> {
        let Some(mut entry) = self
            .conn
            .query_row(
                "SELECT entry_id, target_ref, position, run_uuid, source_task_id, source_commit_oid,
                        source_review_revision, delivery_mode, squash_message, approval_policy,
                        approved_to_queue_at_ms, state, active_attempt, paused, last_error,
                        created_at_ms, updated_at_ms
                 FROM qiao_coord_delivery_queue WHERE entry_id=?1",
                [entry_id],
                parse_delivery_entry_row,
            )
            .optional()?
            .transpose()?
        else {
            return Ok(None);
        };
        entry.attempts = load_delivery_attempts(&self.conn, entry_id)?;
        Ok(Some(entry))
    }

    pub fn list_delivery_queue(
        &self,
        target_ref: Option<&str>,
        include_terminal: bool,
    ) -> Result<Vec<CoordDeliveryEntry>> {
        let mut sql = String::from(
            "SELECT entry_id, target_ref, position, run_uuid, source_task_id, source_commit_oid,
                    source_review_revision, delivery_mode, squash_message, approval_policy,
                    approved_to_queue_at_ms, state, active_attempt, paused, last_error,
                    created_at_ms, updated_at_ms
             FROM qiao_coord_delivery_queue WHERE 1=1",
        );
        if target_ref.is_some() {
            sql.push_str(" AND target_ref=?1");
        }
        if !include_terminal {
            sql.push_str(" AND state NOT IN ('delivered', 'cancelled')");
        }
        sql.push_str(" ORDER BY target_ref ASC, position ASC, entry_id ASC");
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = if let Some(r) = target_ref {
            stmt.query_map([r], parse_delivery_entry_row)?
                .collect::<rusqlite::Result<Vec<_>>>()?
        } else {
            stmt.query_map([], parse_delivery_entry_row)?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        let mut out = Vec::new();
        for row in rows {
            let mut entry = row?;
            entry.attempts = load_delivery_attempts(&self.conn, entry.entry_id)?;
            out.push(entry);
        }
        Ok(out)
    }

    pub fn reorder_delivery_queue(
        &mut self,
        target_ref: &str,
        order: &[i64],
    ) -> Result<Vec<CoordDeliveryEntry>> {
        let now = now_epoch_ms();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let active: Vec<(i64, String)> = {
            let mut stmt = tx.prepare(
                "SELECT entry_id, state FROM qiao_coord_delivery_queue
                 WHERE target_ref=?1 AND state NOT IN ('delivered', 'cancelled')
                 ORDER BY position ASC",
            )?;
            stmt.query_map([target_ref], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?
        };
        let active_set: BTreeSet<i64> = active.iter().map(|(id, _)| *id).collect();
        let order_set: BTreeSet<i64> = order.iter().copied().collect();
        ensure!(
            active.len() == order.len() && active_set == order_set,
            "reorder list must contain every active entry for {target_ref} exactly once"
        );
        for (id, state) in &active {
            ensure!(
                !matches!(state.as_str(), "rebasing" | "verifying" | "applying"),
                "entry #{id} is actively running ({state}); wait or pause before reordering"
            );
        }
        // Shift positions to negative temporary space to avoid unique index collisions.
        for (idx, id) in order.iter().enumerate() {
            let tmp_pos = -((idx as i64) + 1);
            tx.execute(
                "UPDATE qiao_coord_delivery_queue SET position=?2 WHERE entry_id=?1",
                params![id, tmp_pos],
            )?;
        }
        for (idx, id) in order.iter().enumerate() {
            let pos = (idx as i64) + 1;
            tx.execute(
                "UPDATE qiao_coord_delivery_queue
                 SET position=?2,
                     state=CASE WHEN state IN ('ready_to_land', 'needs_reapproval') THEN 'queued' ELSE state END,
                     updated_at_ms=?3
                 WHERE entry_id=?1",
                params![id, pos, now],
            )?;
        }
        tx.execute(
            "DELETE FROM qiao_coord_previews WHERE kind='queue_prefix' AND target_ref=?1",
            [target_ref],
        )?;
        append_event_tx(
            &tx,
            "delivery_reordered",
            None,
            Some(target_ref),
            &json!({"order": order}),
            now,
        )?;
        tx.commit()?;
        self.list_delivery_queue(Some(target_ref), false)
    }

    pub fn begin_delivery_attempt(
        &mut self,
        entry_id: i64,
        expected_target_oid: &str,
        replay_kind: ReplayKind,
    ) -> Result<u32> {
        let now = now_epoch_ms();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (target_ref, current_attempt): (String, u32) = tx.query_row(
            "SELECT target_ref, active_attempt FROM qiao_coord_delivery_queue WHERE entry_id=?1",
            [entry_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        // Enforce single active head per target_ref
        let busy: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM qiao_coord_delivery_queue
             WHERE target_ref=?1 AND entry_id!=?2 AND state IN ('rebasing', 'verifying', 'applying'))",
            params![target_ref, entry_id],
            |r| r.get(0),
        )?;
        ensure!(!busy, "another delivery entry is active on {target_ref}");
        let attempt = current_attempt + 1;
        tx.execute(
            "UPDATE qiao_coord_delivery_queue
             SET state='rebasing', active_attempt=?2, last_error=NULL, updated_at_ms=?3
             WHERE entry_id=?1",
            params![entry_id, attempt, now],
        )?;
        tx.execute(
            "INSERT INTO qiao_coord_delivery_attempts(
                entry_id, attempt, expected_target_oid, replay_kind, check_status, started_at_ms
             ) VALUES(?1,?2,?3,?4,'pending',?5)",
            params![entry_id, attempt, expected_target_oid, replay_kind.as_str(), now],
        )?;
        tx.commit()?;
        Ok(attempt)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update_delivery_attempt(
        &mut self,
        entry_id: i64,
        attempt: u32,
        worktree_path: Option<&Path>,
        pinned_ref: Option<&str>,
        replay_kind: Option<ReplayKind>,
        candidate_oid: Option<&str>,
        resolver_agent: Option<&str>,
        conflicted_paths: Option<&[String]>,
        remerge_diff: Option<(&str, bool)>,
        check_status: Option<CheckStatus>,
        check_log_path: Option<&Path>,
        ended: bool,
    ) -> Result<()> {
        let now = now_epoch_ms();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(wt) = worktree_path {
            tx.execute(
                "UPDATE qiao_coord_delivery_attempts SET worktree_path=?3 WHERE entry_id=?1 AND attempt=?2",
                params![entry_id, attempt, wt.to_str().context("non-UTF8 worktree path")?],
            )?;
        }
        if let Some(r) = pinned_ref {
            tx.execute(
                "UPDATE qiao_coord_delivery_attempts SET pinned_ref=?3 WHERE entry_id=?1 AND attempt=?2",
                params![entry_id, attempt, r],
            )?;
        }
        if let Some(kind) = replay_kind {
            tx.execute(
                "UPDATE qiao_coord_delivery_attempts SET replay_kind=?3 WHERE entry_id=?1 AND attempt=?2",
                params![entry_id, attempt, kind.as_str()],
            )?;
        }
        if let Some(oid) = candidate_oid {
            tx.execute(
                "UPDATE qiao_coord_delivery_attempts SET candidate_oid=?3 WHERE entry_id=?1 AND attempt=?2",
                params![entry_id, attempt, oid],
            )?;
        }
        if let Some(agent) = resolver_agent {
            tx.execute(
                "UPDATE qiao_coord_delivery_attempts SET resolver_agent=?3 WHERE entry_id=?1 AND attempt=?2",
                params![entry_id, attempt, agent],
            )?;
        }
        if let Some(paths) = conflicted_paths {
            tx.execute(
                "UPDATE qiao_coord_delivery_attempts SET conflicted_paths_json=?3 WHERE entry_id=?1 AND attempt=?2",
                params![entry_id, attempt, serde_json::to_string(paths)?],
            )?;
        }
        if let Some((diff, trunc)) = remerge_diff {
            tx.execute(
                "UPDATE qiao_coord_delivery_attempts
                 SET remerge_diff_excerpt=?3, remerge_diff_truncated=?4
                 WHERE entry_id=?1 AND attempt=?2",
                params![entry_id, attempt, diff, i32::from(trunc)],
            )?;
        }
        if let Some(status) = check_status {
            tx.execute(
                "UPDATE qiao_coord_delivery_attempts SET check_status=?3 WHERE entry_id=?1 AND attempt=?2",
                params![entry_id, attempt, status.as_str()],
            )?;
        }
        if let Some(log) = check_log_path {
            tx.execute(
                "UPDATE qiao_coord_delivery_attempts SET check_log_path=?3 WHERE entry_id=?1 AND attempt=?2",
                params![entry_id, attempt, log.to_str().context("non-UTF8 log path")?],
            )?;
        }
        if ended {
            tx.execute(
                "UPDATE qiao_coord_delivery_attempts SET ended_at_ms=?3 WHERE entry_id=?1 AND attempt=?2",
                params![entry_id, attempt, now],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn set_delivery_state(
        &mut self,
        entry_id: i64,
        state: DeliveryQueueState,
        last_error: Option<&str>,
    ) -> Result<()> {
        let now = now_epoch_ms();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let run_uuid: String = tx.query_row(
            "SELECT run_uuid FROM qiao_coord_delivery_queue WHERE entry_id=?1",
            [entry_id],
            |r| r.get(0),
        )?;
        tx.execute(
            "UPDATE qiao_coord_delivery_queue SET state=?2, last_error=?3, updated_at_ms=?4 WHERE entry_id=?1",
            params![entry_id, state.as_str(), last_error, now],
        )?;
        append_event_tx(
            &tx,
            "delivery_state_changed",
            Some(&run_uuid),
            Some(&entry_id.to_string()),
            &json!({"entry_id": entry_id, "state": state, "error": last_error}),
            now,
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn reapprove_delivery(
        &mut self,
        entry_id: i64,
        attempt: u32,
        expected_commit: &str,
    ) -> Result<CoordDeliveryEntry> {
        let now = now_epoch_ms();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (state, active_attempt, run_uuid): (String, u32, String) = tx.query_row(
            "SELECT state, active_attempt, run_uuid FROM qiao_coord_delivery_queue WHERE entry_id=?1",
            [entry_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        ensure!(
            state == "needs_reapproval",
            "delivery entry #{entry_id} is not awaiting re-approval (state={state})"
        );
        ensure!(
            active_attempt == attempt,
            "stale attempt {attempt}; active attempt is {active_attempt}"
        );
        let (cand, check_status): (Option<String>, String) = tx.query_row(
            "SELECT candidate_oid, check_status FROM qiao_coord_delivery_attempts
             WHERE entry_id=?1 AND attempt=?2",
            params![entry_id, attempt],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        ensure!(
            cand.as_deref() == Some(expected_commit),
            "expected commit mismatch for entry #{entry_id} attempt {attempt}"
        );
        ensure!(
            check_status == "passed",
            "cannot approve attempt whose checks have not passed"
        );
        tx.execute(
            "UPDATE qiao_coord_delivery_attempts SET reapproved_at_ms=?3
             WHERE entry_id=?1 AND attempt=?2",
            params![entry_id, attempt, now],
        )?;
        tx.execute(
            "UPDATE qiao_coord_delivery_queue SET state='ready_to_land', last_error=NULL, updated_at_ms=?2
             WHERE entry_id=?1",
            params![entry_id, now],
        )?;
        append_event_tx(
            &tx,
            "delivery_reapproved",
            Some(&run_uuid),
            Some(&entry_id.to_string()),
            &json!({"entry_id": entry_id, "attempt": attempt, "commit": expected_commit}),
            now,
        )?;
        tx.commit()?;
        self.get_delivery_entry(entry_id)?
            .context("delivery entry missing")
    }

    pub fn set_delivery_paused(&mut self, entry_id: i64, paused: bool) -> Result<CoordDeliveryEntry> {
        let now = now_epoch_ms();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = tx.execute(
            "UPDATE qiao_coord_delivery_queue SET paused=?2, updated_at_ms=?3 WHERE entry_id=?1",
            params![entry_id, i32::from(paused), now],
        )?;
        ensure!(changed == 1, "unknown delivery entry #{entry_id}");
        tx.commit()?;
        self.get_delivery_entry(entry_id)?
            .context("delivery entry missing")
    }

    pub fn cancel_delivery(&mut self, entry_id: i64) -> Result<CoordDeliveryEntry> {
        let now = now_epoch_ms();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = tx.execute(
            "UPDATE qiao_coord_delivery_queue SET state='cancelled', updated_at_ms=?2
             WHERE entry_id=?1 AND state NOT IN ('delivered', 'cancelled', 'applying')",
            params![entry_id, now],
        )?;
        ensure!(changed == 1, "delivery entry #{entry_id} cannot be cancelled");
        tx.commit()?;
        self.get_delivery_entry(entry_id)?
            .context("delivery entry missing")
    }

    // ==================== Landed Contracts & GC Protection ====================

    pub fn active_landed_contracts(&self, target_ref: Option<&str>) -> Result<Vec<CoordLandedContract>> {
        let sql = if target_ref.is_some() {
            "SELECT id, target_ref, source_run_uuid, delivered_commit_oid,
                    patterns_json, literal_paths_json, active, landed_at_ms
             FROM qiao_coord_landed_contracts WHERE active=1 AND target_ref=?1 ORDER BY id ASC"
        } else {
            "SELECT id, target_ref, source_run_uuid, delivered_commit_oid,
                    patterns_json, literal_paths_json, active, landed_at_ms
             FROM qiao_coord_landed_contracts WHERE active=1 ORDER BY id ASC"
        };
        let mut stmt = self.conn.prepare(sql)?;
        let rows = if let Some(r) = target_ref {
            stmt.query_map([r], parse_landed_contract_row)?
                .collect::<rusqlite::Result<Vec<_>>>()?
        } else {
            stmt.query_map([], parse_landed_contract_row)?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        rows.into_iter().collect()
    }

    pub fn retire_landed_contracts(&mut self, ids: &[i64]) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        for id in ids {
            tx.execute(
                "UPDATE qiao_coord_landed_contracts SET active=0 WHERE id=?1",
                [id],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Query every run, worktree and ref currently protected from `qiao gc` (RFC 4.5 / C10).
    pub fn gc_protection(&self) -> Result<GcProtection> {
        let mut out = GcProtection {
            protected_run_uuids: BTreeSet::new(),
            protected_db_paths: BTreeSet::new(),
            protected_worktrees: BTreeSet::new(),
            protected_refs: BTreeSet::new(),
        };
        // 1. Runs in non-terminal delivery queue entries
        {
            let mut stmt = self.conn.prepare(
                "SELECT q.run_uuid, r.db_path
                 FROM qiao_coord_delivery_queue q
                 JOIN qiao_coord_runs r ON r.run_uuid=q.run_uuid
                 WHERE q.state NOT IN ('delivered', 'cancelled')",
            )?;
            for row in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
                let (uuid, db) = row?;
                out.protected_run_uuids.insert(uuid);
                out.protected_db_paths.insert(PathBuf::from(db));
            }
        }
        // 2. Runs referenced by pending ticket deps
        {
            let mut stmt = self.conn.prepare(
                "SELECT d.depends_on_id, r.db_path
                 FROM qiao_coord_ticket_deps d
                 JOIN qiao_coord_tickets t ON t.ticket_id=d.ticket_id
                 JOIN qiao_coord_runs r ON r.run_uuid=d.depends_on_id
                 WHERE d.depends_on_kind='run' AND d.state='pending'
                   AND t.state NOT IN ('dispatched', 'merged', 'cancelled')",
            )?;
            for row in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
                let (uuid, db) = row?;
                out.protected_run_uuids.insert(uuid);
                out.protected_db_paths.insert(PathBuf::from(db));
            }
        }
        // 3. Parent runs referenced by active child runs
        {
            let mut stmt = self.conn.prepare(
                "SELECT d.parent_run_uuid, p.db_path
                 FROM qiao_coord_run_deps d
                 JOIN qiao_coord_runs c ON c.run_uuid=d.child_run_uuid
                 JOIN qiao_coord_runs p ON p.run_uuid=d.parent_run_uuid
                 WHERE c.run_status NOT IN ('delivered', 'cancelled', 'superseded')",
            )?;
            for row in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
                let (uuid, db) = row?;
                out.protected_run_uuids.insert(uuid);
                out.protected_db_paths.insert(PathBuf::from(db));
            }
        }
        // 4. Retained worktrees and pinned refs on active/conflicted delivery attempts
        {
            let mut stmt = self.conn.prepare(
                "SELECT a.worktree_path, a.pinned_ref
                 FROM qiao_coord_delivery_attempts a
                 JOIN qiao_coord_delivery_queue q ON q.entry_id=a.entry_id
                 WHERE q.state NOT IN ('delivered', 'cancelled')",
            )?;
            for row in stmt.query_map([], |r| {
                Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<String>>(1)?))
            })? {
                let (wt, pref) = row?;
                if let Some(wt) = wt {
                    out.protected_worktrees.insert(PathBuf::from(wt));
                }
                if let Some(pref) = pref {
                    out.protected_refs.insert(pref);
                }
            }
        }
        Ok(out)
    }

    // ==================== Events ====================

    pub fn events(&self, after_seq: i64, limit: usize) -> Result<Vec<CoordEvent>> {
        let cap = limit.clamp(1, 500) as i64;
        let mut stmt = self.conn.prepare(
            "SELECT seq, kind, run_uuid, ref_id, payload_json, created_at_ms
             FROM qiao_coord_events WHERE seq > ?1 ORDER BY seq ASC LIMIT ?2",
        )?;
        let mut out = Vec::new();
        for row in stmt.query_map(params![after_seq, cap], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, i64>(5)?,
            ))
        })? {
            let (seq, kind, run_uuid, ref_id, raw, created_at_ms) = row?;
            out.push(CoordEvent {
                seq,
                kind,
                run_uuid,
                ref_id,
                payload: serde_json::from_str(&raw).unwrap_or(Value::Null),
                created_at_ms,
            });
        }
        Ok(out)
    }
}

// ==================== Helpers ====================

fn append_event_tx(
    tx: &Transaction<'_>,
    kind: &str,
    run_uuid: Option<&str>,
    ref_id: Option<&str>,
    payload: &Value,
    now: i64,
) -> Result<()> {
    tx.execute(
        "INSERT INTO qiao_coord_events(kind, run_uuid, ref_id, payload_json, created_at_ms)
         VALUES(?1,?2,?3,?4,?5)",
        params![kind, run_uuid, ref_id, serde_json::to_string(payload)?, now],
    )?;
    Ok(())
}

fn promote_satisfied_waiting_tx(tx: &Transaction<'_>, now: i64) -> Result<()> {
    tx.execute(
        "UPDATE qiao_coord_tickets
         SET state='queued_capacity', updated_at_ms=?1
         WHERE state='queued_waiting'
           AND NOT EXISTS (
               SELECT 1 FROM qiao_coord_ticket_deps d
               WHERE d.ticket_id=qiao_coord_tickets.ticket_id
                 AND d.state IN ('pending', 'failed_blocking')
           )",
        [now],
    )?;
    Ok(())
}

fn ensure_no_ticket_cycle(tx: &Transaction<'_>, child: i64, new_parent: i64) -> Result<()> {
    let mut edges: BTreeMap<i64, Vec<i64>> = BTreeMap::new();
    {
        let mut stmt = tx.prepare(
            "SELECT ticket_id, depends_on_id FROM qiao_coord_ticket_deps
             WHERE depends_on_kind='ticket' AND state='pending'",
        )?;
        for row in stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))? {
            let (c, p) = row?;
            if let Ok(pid) = p.parse::<i64>() {
                edges.entry(c).or_default().push(pid);
            }
        }
    }
    edges.entry(child).or_default().push(new_parent);
    let mut stack = vec![new_parent];
    let mut seen = HashSet::new();
    while let Some(node) = stack.pop() {
        if node == child {
            bail!("ticket dependency would introduce a cycle");
        }
        if seen.insert(node)
            && let Some(parents) = edges.get(&node)
        {
            stack.extend(parents.iter().copied());
        }
    }
    Ok(())
}

fn parse_run_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Result<CoordRunRecord>> {
    let relation_raw: String = r.get(7)?;
    let run_uuid: String = r.get(0)?;
    let source_ticket_id: Option<i64> = r.get(1)?;
    let db_path: String = r.get(2)?;
    let project_root: String = r.get(3)?;
    let base_oid: String = r.get(4)?;
    let target_ref: Option<String> = r.get(5)?;
    let request_summary: String = r.get(6)?;
    let alternative_group: Option<String> = r.get(8)?;
    let run_status: String = r.get(9)?;
    let candidate_task_id: Option<i64> = r.get(10)?;
    let candidate_oid: Option<String> = r.get(11)?;
    let candidate_revision: Option<i64> = r.get(12)?;
    let last_observed_ms: i64 = r.get(13)?;
    let created_at_ms: i64 = r.get(14)?;
    Ok((|| {
        Ok(CoordRunRecord {
            run_uuid,
            source_ticket_id,
            db_path: PathBuf::from(db_path),
            project_root: PathBuf::from(project_root),
            base_oid,
            target_ref,
            request_summary,
            relation_mode: RunRelationMode::parse(&relation_raw)?,
            alternative_group,
            run_status,
            candidate_task_id,
            candidate_oid,
            candidate_revision,
            last_observed_ms,
            created_at_ms,
        })
    })())
}

fn parse_collision_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Result<CoordCollisionRecord>> {
    let collision_id: String = r.get(0)?;
    let scope: String = r.get(1)?;
    let level: String = r.get(2)?;
    let severity: String = r.get(3)?;
    let state: String = r.get(4)?;
    let path: String = r.get(5)?;
    let symbol: Option<String> = r.get(6)?;
    let participants_raw: String = r.get(7)?;
    let merge_tree_conflict: i32 = r.get(8)?;
    let first_seen_ms: i64 = r.get(9)?;
    let updated_at_ms: i64 = r.get(10)?;
    Ok((|| {
        Ok(CoordCollisionRecord {
            collision_id,
            scope: CollisionScope::parse(&scope)?,
            detection_level: DetectionLevel::parse(&level)?,
            severity: CoordSeverity::parse(&severity)?,
            state: CollisionState::parse(&state)?,
            path,
            symbol,
            participants: serde_json::from_str(&participants_raw)?,
            merge_tree_conflict: merge_tree_conflict != 0,
            first_seen_ms,
            updated_at_ms,
        })
    })())
}

fn parse_ticket_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Result<CoordTicketRecord>> {
    let ticket_id: i64 = r.get(0)?;
    let title: String = r.get(1)?;
    let request: String = r.get(2)?;
    let target_ref: Option<String> = r.get(3)?;
    let pipeline_json: Option<String> = r.get(4)?;
    let dispatch_json: Option<String> = r.get(5)?;
    let checks_raw: String = r.get(6)?;
    let capsule_json: Option<String> = r.get(7)?;
    let source_agent: Option<String> = r.get(8)?;
    let source_session_id: Option<String> = r.get(9)?;
    let explicit_raw: String = r.get(10)?;
    let predicted_raw: String = r.get(11)?;
    let allowed_raw: String = r.get(12)?;
    let resources_raw: String = r.get(13)?;
    let priority: String = r.get(14)?;
    let triage_mode: String = r.get(15)?;
    let triage_tier: Option<String> = r.get(16)?;
    let triage_decision: Option<String> = r.get(17)?;
    let evidence_raw: Option<String> = r.get(18)?;
    let state: String = r.get(19)?;
    let bound_run_uuid: Option<String> = r.get(20)?;
    let merged_into_ticket_id: Option<i64> = r.get(21)?;
    let created_at_ms: i64 = r.get(22)?;
    let updated_at_ms: i64 = r.get(23)?;
    Ok((|| {
        Ok(CoordTicketRecord {
            ticket_id,
            title,
            request,
            target_ref,
            pipeline_json,
            dispatch_json,
            checks: serde_json::from_str(&checks_raw)?,
            capsule_json,
            source_agent,
            source_session_id,
            explicit_expected_paths: serde_json::from_str(&explicit_raw)?,
            predicted_expected_paths: serde_json::from_str(&predicted_raw)?,
            allowed_paths: serde_json::from_str(&allowed_raw)?,
            exclusive_resources: serde_json::from_str(&resources_raw)?,
            priority: TicketPriority::parse(&priority)?,
            triage_mode: TriageMode::parse(&triage_mode)?,
            triage_tier: triage_tier.as_deref().map(TriageTier::parse).transpose()?,
            triage_decision: triage_decision
                .as_deref()
                .map(TriageDecision::parse)
                .transpose()?,
            triage_evidence: evidence_raw
                .as_deref()
                .map(serde_json::from_str)
                .transpose()?,
            state: TicketState::parse(&state)?,
            bound_run_uuid,
            merged_into_ticket_id,
            deps: Vec::new(),
            created_at_ms,
            updated_at_ms,
        })
    })())
}

fn load_ticket_deps(conn: &Connection, ticket_id: i64) -> Result<Vec<CoordTicketDep>> {
    let mut stmt = conn.prepare(
        "SELECT ticket_id, depends_on_kind, depends_on_id, dep_reason, trigger_stage,
                state, resolved_oid, created_at_ms, resolved_at_ms
         FROM qiao_coord_ticket_deps WHERE ticket_id=?1 ORDER BY created_at_ms ASC",
    )?;
    let mut out = Vec::new();
    for row in stmt.query_map([ticket_id], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, String>(5)?,
            r.get::<_, Option<String>>(6)?,
            r.get::<_, i64>(7)?,
            r.get::<_, Option<i64>>(8)?,
        ))
    })? {
        let (tid, kind, id, reason, stage, state, resolved_oid, created_at_ms, resolved_at_ms) =
            row?;
        out.push(CoordTicketDep {
            ticket_id: tid,
            depends_on_kind: TicketDepKind::parse(&kind)?,
            depends_on_id: id,
            dep_reason: TicketDepReason::parse(&reason)?,
            trigger_stage: TicketWakeStage::parse(&stage)?,
            state: TicketDepState::parse(&state)?,
            resolved_oid,
            created_at_ms,
            resolved_at_ms,
        });
    }
    Ok(out)
}

fn parse_delivery_entry_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Result<CoordDeliveryEntry>> {
    let entry_id: i64 = r.get(0)?;
    let target_ref: String = r.get(1)?;
    let position: i64 = r.get(2)?;
    let run_uuid: String = r.get(3)?;
    let source_task_id: i64 = r.get(4)?;
    let source_commit_oid: String = r.get(5)?;
    let source_review_revision: i64 = r.get(6)?;
    let delivery_mode: String = r.get(7)?;
    let squash_message: Option<String> = r.get(8)?;
    let approval_policy: String = r.get(9)?;
    let approved_to_queue_at_ms: Option<i64> = r.get(10)?;
    let state: String = r.get(11)?;
    let active_attempt: u32 = r.get(12)?;
    let paused: i32 = r.get(13)?;
    let last_error: Option<String> = r.get(14)?;
    let created_at_ms: i64 = r.get(15)?;
    let updated_at_ms: i64 = r.get(16)?;
    Ok((|| {
        Ok(CoordDeliveryEntry {
            entry_id,
            target_ref,
            position,
            run_uuid,
            source_task_id,
            source_commit_oid,
            source_review_revision,
            delivery_mode,
            squash_message,
            approval_policy: ApprovalPolicy::parse(&approval_policy)?,
            approved_to_queue_at_ms,
            state: DeliveryQueueState::parse(&state)?,
            active_attempt,
            paused: paused != 0,
            last_error,
            attempts: Vec::new(),
            created_at_ms,
            updated_at_ms,
        })
    })())
}

fn load_delivery_attempts(conn: &Connection, entry_id: i64) -> Result<Vec<CoordDeliveryAttempt>> {
    let mut stmt = conn.prepare(
        "SELECT entry_id, attempt, expected_target_oid, worktree_path, pinned_ref,
                replay_kind, candidate_oid, resolver_agent, conflicted_paths_json,
                remerge_diff_excerpt, remerge_diff_truncated, check_status, check_log_path,
                reapproved_at_ms, started_at_ms, ended_at_ms
         FROM qiao_coord_delivery_attempts WHERE entry_id=?1 ORDER BY attempt ASC",
    )?;
    let mut out = Vec::new();
    for row in stmt.query_map([entry_id], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, u32>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, Option<String>>(3)?,
            r.get::<_, Option<String>>(4)?,
            r.get::<_, String>(5)?,
            r.get::<_, Option<String>>(6)?,
            r.get::<_, Option<String>>(7)?,
            r.get::<_, String>(8)?,
            r.get::<_, Option<String>>(9)?,
            r.get::<_, i32>(10)?,
            r.get::<_, String>(11)?,
            r.get::<_, Option<String>>(12)?,
            r.get::<_, Option<i64>>(13)?,
            r.get::<_, i64>(14)?,
            r.get::<_, Option<i64>>(15)?,
        ))
    })? {
        let (
            eid,
            attempt,
            expected_target_oid,
            worktree_path,
            pinned_ref,
            replay_kind,
            candidate_oid,
            resolver_agent,
            conflicted_raw,
            remerge_diff_excerpt,
            remerge_diff_truncated,
            check_status,
            check_log_path,
            reapproved_at_ms,
            started_at_ms,
            ended_at_ms,
        ) = row?;
        out.push(CoordDeliveryAttempt {
            entry_id: eid,
            attempt,
            expected_target_oid,
            worktree_path: worktree_path.map(PathBuf::from),
            pinned_ref,
            replay_kind: ReplayKind::parse(&replay_kind)?,
            candidate_oid,
            resolver_agent,
            conflicted_paths: serde_json::from_str(&conflicted_raw)?,
            remerge_diff_excerpt,
            remerge_diff_truncated: remerge_diff_truncated != 0,
            check_status: CheckStatus::parse(&check_status)?,
            check_log_path: check_log_path.map(PathBuf::from),
            reapproved_at_ms,
            started_at_ms,
            ended_at_ms,
        });
    }
    Ok(out)
}

fn parse_landed_contract_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Result<CoordLandedContract>> {
    let id: i64 = r.get(0)?;
    let target_ref: String = r.get(1)?;
    let source_run_uuid: String = r.get(2)?;
    let delivered_commit_oid: String = r.get(3)?;
    let patterns_raw: String = r.get(4)?;
    let literals_raw: String = r.get(5)?;
    let active: i32 = r.get(6)?;
    let landed_at_ms: i64 = r.get(7)?;
    Ok((|| {
        Ok(CoordLandedContract {
            id,
            target_ref,
            source_run_uuid,
            delivered_commit_oid,
            patterns: serde_json::from_str(&patterns_raw)?,
            literal_paths: serde_json::from_str(&literals_raw)?,
            active: active != 0,
            landed_at_ms,
        })
    })())
}

fn parse_lease_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Result<CoordLeaseRecord>> {
    let resource_key: String = r.get(0)?;
    let holder_run_uuid: Option<String> = r.get(1)?;
    let holder_task_id: Option<i64> = r.get(2)?;
    let holder_attempt: Option<u32> = r.get(3)?;
    let fence_token: i64 = r.get(4)?;
    let state: String = r.get(5)?;
    let expires_at_ms: Option<i64> = r.get(6)?;
    let globs_raw: String = r.get(7)?;
    let updated_at_ms: i64 = r.get(8)?;
    Ok((|| {
        Ok(CoordLeaseRecord {
            resource_key,
            holder_run_uuid,
            holder_task_id,
            holder_attempt,
            fence_token,
            state: CoordLeaseState::parse(&state)?,
            expires_at_ms,
            associated_globs: serde_json::from_str(&globs_raw)?,
            updated_at_ms,
        })
    })())
}

fn parse_coord_request_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Result<CoordRequestRecord>> {
    let request_id: String = r.get(0)?;
    let collision_id: String = r.get(1)?;
    let target_run_uuid: String = r.get(2)?;
    let target_task_id: i64 = r.get(3)?;
    let target_attempt: u32 = r.get(4)?;
    let delivery_mode: String = r.get(5)?;
    let request_kind: String = r.get(6)?;
    let payload_raw: String = r.get(7)?;
    let status: String = r.get(8)?;
    let response_raw: Option<String> = r.get(9)?;
    let created_at_ms: i64 = r.get(10)?;
    let expires_at_ms: Option<i64> = r.get(11)?;
    let updated_at_ms: i64 = r.get(12)?;
    Ok((|| {
        Ok(CoordRequestRecord {
            request_id,
            collision_id,
            target_run_uuid,
            target_task_id,
            target_attempt,
            delivery_mode: CoordRequestDeliveryMode::parse(&delivery_mode)?,
            request_kind: CoordRequestKind::parse(&request_kind)?,
            payload: serde_json::from_str(&payload_raw)?,
            status: CoordRequestStatus::parse(&status)?,
            response: response_raw
                .as_deref()
                .map(serde_json::from_str)
                .transpose()?,
            created_at_ms,
            expires_at_ms,
            updated_at_ms,
        })
    })())
}

// ==================== Run-level Opt-Out Marker (keeps run.sqlite user_version = 5) ====================

impl Inbox {
    /// Persist explicit `--no-coord` opt-out inside the run DB lazily (never mutating v5 schema unless requested).
    pub fn set_coord_opt_out(&self) -> Result<()> {
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS qiao_coord_opt_out(singleton INTEGER PRIMARY KEY CHECK(singleton=1)) WITHOUT ROWID;
             INSERT OR IGNORE INTO qiao_coord_opt_out(singleton) VALUES(1);",
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn is_coord_opted_out(&self) -> Result<bool> {
        if !has_table(&self.conn, "qiao_coord_opt_out")? {
            return Ok(false);
        }
        Ok(self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM qiao_coord_opt_out WHERE singleton=1)",
            [],
            |r| r.get(0),
        )?)
    }

    /// Persist run-level coordination relation (`independent` / `dependent` / `alternative`)
    /// lazily inside `run.sqlite` without altering v5 schema on legacy runs.
    pub fn set_coord_relation(
        &self,
        relation_mode: RunRelationMode,
        alternative_group: Option<&str>,
    ) -> Result<()> {
        if relation_mode == RunRelationMode::Alternative {
            ensure!(
                alternative_group.is_some_and(|g| !g.trim().is_empty()),
                "alternative relation requires a non-empty alternative_group"
            );
        }
        let clean_group = alternative_group
            .map(str::trim)
            .filter(|g| !g.is_empty())
            .map(str::to_owned);
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS qiao_coord_run_meta(
                singleton INTEGER PRIMARY KEY CHECK(singleton=1),
                relation_mode TEXT NOT NULL DEFAULT 'independent',
                alternative_group TEXT
            ) WITHOUT ROWID;",
        )?;
        tx.execute(
            "INSERT INTO qiao_coord_run_meta(singleton, relation_mode, alternative_group)
             VALUES(1, ?1, ?2)
             ON CONFLICT(singleton) DO UPDATE SET
                relation_mode=excluded.relation_mode,
                alternative_group=excluded.alternative_group",
            params![relation_mode.as_str(), clean_group],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn coord_relation(&self) -> Result<(RunRelationMode, Option<String>)> {
        if !has_table(&self.conn, "qiao_coord_run_meta")? {
            return Ok((RunRelationMode::Independent, None));
        }
        let row: Option<(String, Option<String>)> = self
            .conn
            .query_row(
                "SELECT relation_mode, alternative_group FROM qiao_coord_run_meta WHERE singleton=1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        match row {
            Some((mode, group)) => Ok((RunRelationMode::parse(&mode)?, group)),
            None => Ok((RunRelationMode::Independent, None)),
        }
    }

    /// Persist a cross-run parent dependency lazily inside `run.sqlite` without touching v5 schema.
    pub fn set_coord_parent_dep(
        &self,
        parent_run_uuid: &str,
        dep_mode: &str,
        pinned_parent_oid: Option<&str>,
    ) -> Result<()> {
        ensure!(
            !parent_run_uuid.trim().is_empty(),
            "parent_run_uuid must not be empty"
        );
        ensure!(
            matches!(dep_mode, "after_delivery" | "candidate_sha"),
            "invalid dep_mode {dep_mode:?}"
        );
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS qiao_coord_run_parent_dep(
                singleton INTEGER PRIMARY KEY CHECK(singleton=1),
                parent_run_uuid TEXT NOT NULL,
                dep_mode TEXT NOT NULL,
                pinned_parent_oid TEXT
            ) WITHOUT ROWID;",
        )?;
        tx.execute(
            "INSERT INTO qiao_coord_run_parent_dep(singleton, parent_run_uuid, dep_mode, pinned_parent_oid)
             VALUES(1, ?1, ?2, ?3)
             ON CONFLICT(singleton) DO UPDATE SET
                parent_run_uuid=excluded.parent_run_uuid,
                dep_mode=excluded.dep_mode,
                pinned_parent_oid=excluded.pinned_parent_oid",
            params![parent_run_uuid.trim(), dep_mode, pinned_parent_oid],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn coord_parent_dep(&self) -> Result<Option<(String, String, Option<String>)>> {
        if !has_table(&self.conn, "qiao_coord_run_parent_dep")? {
            return Ok(None);
        }
        Ok(self
            .conn
            .query_row(
                "SELECT parent_run_uuid, dep_mode, pinned_parent_oid FROM qiao_coord_run_parent_dep WHERE singleton=1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coord_store_defaults_and_ticket_recovery() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path().join("coord");
        let mut store = CoordStore::open(&dir, "proj123", "/tmp/repo/.git")?;
        let meta = store.meta()?;
        assert_eq!(meta.default_approval_policy, ApprovalPolicy::AutoOnCleanReplay);
        assert_eq!(meta.max_concurrent_runs, 2);
        assert_eq!(meta.default_ticket_wake_stage, TicketWakeStage::Delivered);
        assert_eq!(meta.default_triage_mode, TriageMode::Auto);

        let ticket = store.create_ticket(&NewTicketInput {
            title: "t1".into(),
            request: "do work".into(),
            target_ref: Some("refs/heads/main".into()),
            pipeline_json: None,
            dispatch_json: None,
            checks: vec![],
            capsule_json: None,
            source_agent: Some("codex".into()),
            source_session_id: None,
            explicit_expected_paths: vec!["a.rs".into()],
            predicted_expected_paths: vec![],
            allowed_paths: vec![],
            exclusive_resources: vec![],
            priority: TicketPriority::Normal,
            triage_mode: TriageMode::Auto,
            triage_tier: TriageTier::Rules,
            triage_decision: TriageDecision::ParallelNow,
            triage_evidence: json!({}),
            state: TicketState::QueuedCapacity,
            deps: vec![],
        })?;
        let claimed = store.claim_next_dispatchable_ticket()?.unwrap();
        assert_eq!(claimed.ticket_id, ticket.ticket_id);
        assert_eq!(claimed.state, TicketState::Dispatching);

        // Simulate crash before run creation -> rolls back to queued_capacity
        let rec = store.recover_dispatching_tickets()?;
        assert_eq!(rec, vec![(ticket.ticket_id, None)]);
        assert_eq!(
            store.get_ticket(ticket.ticket_id)?.unwrap().state,
            TicketState::QueuedCapacity
        );

        // Claim again, create run with source_ticket_id, then simulate crash -> idempotently settles to dispatched
        let _ = store.claim_next_dispatchable_ticket()?.unwrap();
        store.upsert_run(&RegisterRunInput {
            run_uuid: "run-1".into(),
            source_ticket_id: Some(ticket.ticket_id),
            db_path: tmp.path().join("r1.sqlite"),
            project_root: tmp.path().to_path_buf(),
            base_oid: "1".repeat(40),
            target_ref: Some("refs/heads/main".into()),
            request_summary: "do work".into(),
            relation_mode: RunRelationMode::Independent,
            alternative_group: None,
            run_status: "running".into(),
            candidate_task_id: None,
            candidate_oid: None,
            candidate_revision: None,
        })?;
        let rec2 = store.recover_dispatching_tickets()?;
        assert_eq!(
            rec2,
            vec![(ticket.ticket_id, Some(tmp.path().join("r1.sqlite")))]
        );
        let settled = store.get_ticket(ticket.ticket_id)?.unwrap();
        assert_eq!(settled.state, TicketState::Dispatched);
        assert_eq!(settled.bound_run_uuid.as_deref(), Some("run-1"));
        Ok(())
    }
}
