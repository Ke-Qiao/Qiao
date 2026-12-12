//! SQLite v5 state machine: service credentials, monotonic claim leases,
//! full relational `verify_live_claim`, two-path receipt replay, lock-free
//! snapshot CAS, single-executor two-phase submissions, guidance deliveries,
//! budgeted takeovers and `review_revision`-pinned two-phase approvals.

use crate::contracts::{
    EffectivePermission, HeartbeatOwner, ModelSelectionStatus, OutputFormat, RegisteredService,
    RequiredOutput, RunAuthorization, ServiceCapability, TaskContract, TaskRole, TransportKind,
    builtin_services, infer_role_and_output, resolve_service_or_external_default,
};
use crate::crypto::{
    constant_time_eq, new_uuid_v4, new_v5_claim_token, random_hex, sha256_hex,
};
use crate::inbox::{Inbox, Task, task_from_row, validate_agent, validate_text};
use crate::frozen_git::{Basis, Prepared};
use crate::export::ExportPolicy;
use crate::retry::{ModelChoice, NativeLineage, ProcessCheck, ReasoningEffortChoice};
use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fs::{self, DirBuilder, File, OpenOptions, TryLockError};
use std::io::{self, ErrorKind, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const DEFAULT_EXPORT_POLICY_TOML: &str = r#"version = 1
deny_globs = [".env", ".env.*", "*.pem", "*.key", "*.p12", "*secret*", "*credentials*", ".npmrc", "id_rsa*"]
redact_patterns = ["private_key_pem", "bearer_token", "api_key_prefix", "qiao_service_token"]
"#;
pub const SCRUBBER_VERSION: i64 = 1;

/// Production clock for the service APIs. Pass this function, not a request timestamp:
/// leases are checked after acquiring the writer, and again after asynchronous materialization.
pub fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

#[derive(Clone, Debug)]
pub struct AuthenticatedCaller {
    pub credential_id: i64,
    pub service_id: String,
    pub service: RegisteredService,
    pub grant_seq: i64,
    pub grant: RunAuthorization,
}

impl AuthenticatedCaller {
    fn require_stage(&self, contract: &TaskContract) -> Result<()> {
        let permission = EffectivePermission {
            service: &self.service,
            grant: &self.grant,
            credential_active: true,
        };
        ensure!(
            permission.can_execute_stage(contract),
            "service {} lacks stage permission for task {}",
            self.service_id,
            contract.task_id
        );
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ClaimedLeaseView {
    pub task_id: i64,
    pub attempt: u32,
    pub claim_seq: i64,
    pub token: String,
    pub snapshot_id: i64,
    pub input_version: i64,
    pub instruction: String,
    pub required_role: TaskRole,
    pub required_output: RequiredOutput,
    pub requested_model: Option<String>,
    pub expires_at_ms: Option<i64>,
    pub deadline_at_ms: Option<i64>,
    pub lease_active: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HeartbeatReply {
    pub claim_seq: i64,
    pub expires_at_ms: Option<i64>,
    pub deadline_at_ms: Option<i64>,
    pub selection_status: ModelSelectionStatus,
    pub pending_guidance: Vec<InFlightGuidanceItem>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct InFlightGuidanceItem {
    pub guidance_id: i64,
    pub content: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuidanceScope {
    Persistent,
    SingleAttempt,
}

impl GuidanceScope {
    fn as_str(self) -> &'static str {
        match self {
            Self::Persistent => "persistent",
            Self::SingleAttempt => "single_attempt",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuidanceEffectMode {
    NextAttempt,
    SupplementInFlight,
    HardConstraint,
}

impl GuidanceEffectMode {
    fn as_str(self) -> &'static str {
        match self {
            Self::NextAttempt => "next_attempt",
            Self::SupplementInFlight => "supplement_in_flight",
            Self::HardConstraint => "hard_constraint",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuidanceDeliveryOutcome {
    QueuedForNextAttempt,
    /// Routed to the current claim. Actual delivery/ACK progress is recorded per claim
    /// by `guidance_delivery_status`; enqueueing alone is not proof of receipt.
    DeliveredInFlight,
    RequiresReviseOrRetry,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GuidanceReceipt {
    pub guidance_id: i64,
    pub task_id: i64,
    pub input_version: i64,
    pub outcome: GuidanceDeliveryOutcome,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TakeoverBaseMode {
    CleanBaseline,
    FromFailedWorktree,
}

impl TakeoverBaseMode {
    fn as_str(self) -> &'static str {
        match self {
            Self::CleanBaseline => "clean_baseline",
            Self::FromFailedWorktree => "from_failed_worktree",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum SubmissionResult {
    Processing {
        submission_seq: i64,
        active_exec_gen: i64,
    },
    Committed {
        submission_seq: i64,
        task_id: i64,
        attempt: u32,
        candidate_commit_oid: Option<String>,
        result: String,
    },
    Rejected {
        submission_seq: i64,
        reason: String,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MarkerRecord {
    pub run_uuid: String,
    pub task_id: i64,
    pub attempt: u32,
    pub claim_seq: i64,
    pub submission_seq: i64,
    pub exec_gen: i64,
    pub snapshot_id: i64,
    pub base_commit_oid: Option<String>,
    pub candidate_commit_oid: Option<String>,
    pub materialized_result: String,
}

/// Inner Err is a deterministic payload rejection; outer anyhow errors mean interrupted work.
pub type Materialization = std::result::Result<MaterializedCandidate, String>;

pub struct MaterializedCandidate {
    pub candidate_commit_oid: Option<String>,
    pub result_text: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewCandidateRecord {
    pub review_revision: i64,
    pub integrator_task_id: i64,
    pub integrator_attempt: u32,
    pub snapshot_id: i64,
    pub commit_oid: String,
    pub active: bool,
}

pub enum ApprovalBeginOutcome {
    AlreadyApproved,
    Proceed {
        was_applying: bool,
        review_revision: i64,
        task_id: i64,
        commit_oid: String,
    },
}

pub(crate) const V5_TABLES_SQL: &str = "
CREATE TABLE IF NOT EXISTS qiao_run_meta (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    run_uuid TEXT NOT NULL,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
);

CREATE TABLE IF NOT EXISTS qiao_export_policies (
    policy_id INTEGER PRIMARY KEY AUTOINCREMENT,
    scrubber_version INTEGER NOT NULL,
    policy_toml TEXT NOT NULL,
    policy_digest TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS qiao_run_services (
    service_id TEXT PRIMARY KEY,
    display_name TEXT NOT NULL,
    builtin INTEGER NOT NULL,
    supports_model_choice INTEGER NOT NULL DEFAULT 0,
    capability_json TEXT NOT NULL,
    adapter_json TEXT NOT NULL,
    ceiling_json TEXT NOT NULL,
    digest TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS qiao_run_grants (
    grant_seq INTEGER PRIMARY KEY AUTOINCREMENT,
    service_id TEXT NOT NULL REFERENCES qiao_run_services(service_id),
    grant_json TEXT NOT NULL,
    source TEXT NOT NULL CHECK (source IN ('submit','runtime_attach','migration')),
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
);
CREATE TRIGGER IF NOT EXISTS qiao_run_grants_no_delete BEFORE DELETE ON qiao_run_grants BEGIN
    SELECT RAISE(ABORT, 'qiao_run_grants is append-only');
END;
CREATE TRIGGER IF NOT EXISTS qiao_run_grants_no_update BEFORE UPDATE ON qiao_run_grants BEGIN
    SELECT RAISE(ABORT, 'qiao_run_grants is immutable');
END;

CREATE TABLE IF NOT EXISTS qiao_service_credentials (
    credential_id INTEGER PRIMARY KEY AUTOINCREMENT,
    service_id TEXT NOT NULL REFERENCES qiao_run_services(service_id),
    token_hash TEXT NOT NULL UNIQUE,
    active INTEGER NOT NULL DEFAULT 1,
    created_at_ms INTEGER NOT NULL,
    revoked_at_ms INTEGER
);

CREATE TABLE IF NOT EXISTS qiao_task_contracts (
    task_id INTEGER PRIMARY KEY REFERENCES inbox_tasks(id),
    node_slug TEXT,
    original_agent TEXT NOT NULL,
    required_role TEXT NOT NULL CHECK (required_role IN ('plan','code','review','report','integrate')),
    required_output TEXT NOT NULL CHECK (required_output IN ('text','dispatch_plan','git_candidate')),
    allow_takeover INTEGER NOT NULL DEFAULT 0,
    origin_base_commit_oid TEXT,
    current_input_version INTEGER NOT NULL DEFAULT 1,
    task_rev INTEGER NOT NULL DEFAULT 1
);

CREATE TABLE IF NOT EXISTS qiao_input_snapshots (
    snapshot_id INTEGER PRIMARY KEY AUTOINCREMENT,
    task_id INTEGER NOT NULL REFERENCES inbox_tasks(id),
    attempt INTEGER NOT NULL,
    input_version INTEGER NOT NULL,
    origin_base_commit_oid TEXT,
    base_commit_oid TEXT,
    tree_oid TEXT,
    upstream_json TEXT NOT NULL,
    redacted_paths_json TEXT NOT NULL,
    omitted_manifest_json TEXT NOT NULL,
    export_policy_id INTEGER NOT NULL REFERENCES qiao_export_policies(policy_id),
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
);

CREATE TABLE IF NOT EXISTS qiao_claim_leases (
    claim_seq INTEGER PRIMARY KEY AUTOINCREMENT,
    task_id INTEGER NOT NULL REFERENCES inbox_tasks(id),
    attempt INTEGER NOT NULL,
    executor_service TEXT NOT NULL,
    snapshot_id INTEGER NOT NULL REFERENCES qiao_input_snapshots(snapshot_id),
    token_hash TEXT NOT NULL,
    heartbeat_owner TEXT NOT NULL CHECK (heartbeat_owner IN ('session_supervisor','browser_bridge','none')),
    host_session_ref TEXT,
    requested_model TEXT,
    selected_model TEXT,
    selection_status TEXT NOT NULL DEFAULT 'unverified'
        CHECK (selection_status IN ('confirmed','host_managed','unavailable','unverified')),
    claimed_at_ms INTEGER NOT NULL,
    heartbeat_at_ms INTEGER NOT NULL,
    expires_at_ms INTEGER,
    deadline_at_ms INTEGER,
    active INTEGER NOT NULL DEFAULT 1
);
CREATE UNIQUE INDEX IF NOT EXISTS qiao_one_active_lease ON qiao_claim_leases(task_id) WHERE active = 1;
CREATE TRIGGER IF NOT EXISTS qiao_claim_leases_no_delete BEFORE DELETE ON qiao_claim_leases BEGIN
    SELECT RAISE(ABORT, 'qiao_claim_leases is append-only');
END;
CREATE TRIGGER IF NOT EXISTS qiao_claim_leases_immutable_id
BEFORE UPDATE OF claim_seq, task_id, attempt, executor_service, snapshot_id, token_hash ON qiao_claim_leases BEGIN
    SELECT RAISE(ABORT, 'claim lease identity fields are immutable');
END;

CREATE TABLE IF NOT EXISTS qiao_idempotency_keys (
    actor_service TEXT NOT NULL,
    request_id TEXT NOT NULL,
    op_kind TEXT NOT NULL,
    payload_digest TEXT NOT NULL,
    claim_seq_ref INTEGER REFERENCES qiao_claim_leases(claim_seq),
    response_json TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL,
    PRIMARY KEY (actor_service, request_id)
);

CREATE TABLE IF NOT EXISTS qiao_submissions (
    submission_seq INTEGER PRIMARY KEY AUTOINCREMENT,
    submission_id TEXT NOT NULL UNIQUE,
    claim_seq INTEGER NOT NULL REFERENCES qiao_claim_leases(claim_seq),
    task_id INTEGER NOT NULL,
    attempt INTEGER NOT NULL,
    payload_digest TEXT NOT NULL,
    payload_relpath TEXT NOT NULL,
    active_exec_gen INTEGER NOT NULL DEFAULT 1,
    candidate_commit_oid TEXT,
    state TEXT NOT NULL CHECK (state IN ('preparing','committed','rejected','orphaned_stale')),
    outcome_json TEXT,
    updated_at_ms INTEGER NOT NULL
);
CREATE TRIGGER IF NOT EXISTS qiao_submissions_no_delete BEFORE DELETE ON qiao_submissions BEGIN
    SELECT RAISE(ABORT, 'qiao_submissions is append-only');
END;
CREATE TRIGGER IF NOT EXISTS qiao_submissions_immutable_seq
BEFORE UPDATE OF submission_seq, submission_id, claim_seq, task_id, attempt, payload_digest ON qiao_submissions BEGIN
    SELECT RAISE(ABORT, 'submission identity fields are immutable');
END;

CREATE TABLE IF NOT EXISTS qiao_guidance (
    guidance_id INTEGER PRIMARY KEY AUTOINCREMENT,
    task_id INTEGER NOT NULL REFERENCES inbox_tasks(id),
    author_service TEXT NOT NULL,
    scope TEXT NOT NULL CHECK (scope IN ('persistent','single_attempt')),
    effect_mode TEXT NOT NULL CHECK (effect_mode IN ('next_attempt','supplement_in_flight','hard_constraint')),
    target_attempt INTEGER,
    supersedes_id INTEGER REFERENCES qiao_guidance(guidance_id),
    content TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS qiao_snapshot_guidance (
    snapshot_id INTEGER NOT NULL REFERENCES qiao_input_snapshots(snapshot_id),
    guidance_id INTEGER NOT NULL REFERENCES qiao_guidance(guidance_id),
    PRIMARY KEY (snapshot_id, guidance_id)
);

CREATE TABLE IF NOT EXISTS qiao_guidance_deliveries (
    guidance_id INTEGER NOT NULL REFERENCES qiao_guidance(guidance_id),
    claim_seq INTEGER NOT NULL REFERENCES qiao_claim_leases(claim_seq),
    status TEXT NOT NULL CHECK (status IN ('pending','delivered','acked')),
    delivered_at_ms INTEGER,
    acked_at_ms INTEGER,
    PRIMARY KEY (guidance_id, claim_seq)
);

CREATE TABLE IF NOT EXISTS qiao_interventions (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    task_id INTEGER NOT NULL REFERENCES inbox_tasks(id),
    attempt INTEGER NOT NULL,
    task_rev_after INTEGER NOT NULL,
    actor_service TEXT NOT NULL,
    grant_seq INTEGER NOT NULL REFERENCES qiao_run_grants(grant_seq),
    kind TEXT NOT NULL CHECK (kind IN ('takeover','revise','retry','select_model')),
    from_agent TEXT,
    to_agent TEXT,
    base_mode TEXT CHECK (base_mode IN ('clean_baseline','from_failed_worktree')),
    claim_seq_issued INTEGER REFERENCES qiao_claim_leases(claim_seq),
    reason TEXT,
    created_at_ms INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS qiao_review_candidates (
    review_revision INTEGER PRIMARY KEY AUTOINCREMENT,
    integrator_task_id INTEGER NOT NULL REFERENCES inbox_tasks(id),
    integrator_attempt INTEGER NOT NULL,
    snapshot_id INTEGER NOT NULL REFERENCES qiao_input_snapshots(snapshot_id),
    commit_oid TEXT NOT NULL,
    active INTEGER NOT NULL DEFAULT 1,
    created_at_ms INTEGER NOT NULL
);
CREATE TRIGGER IF NOT EXISTS qiao_review_candidates_no_delete BEFORE DELETE ON qiao_review_candidates BEGIN
    SELECT RAISE(ABORT, 'qiao_review_candidates is append-only');
END;
CREATE TRIGGER IF NOT EXISTS qiao_review_candidates_immutable_id
BEFORE UPDATE OF review_revision, integrator_task_id, integrator_attempt, snapshot_id, commit_oid ON qiao_review_candidates BEGIN
    SELECT RAISE(ABORT, 'review candidate identity is immutable');
END;

CREATE TABLE IF NOT EXISTS qiao_service_cursors (
    service_id TEXT PRIMARY KEY REFERENCES qiao_run_services(service_id),
    acked_seq INTEGER NOT NULL DEFAULT 0,
    updated_at_ms INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS qiao_follow_ups (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    service_id TEXT NOT NULL REFERENCES qiao_run_services(service_id),
    task_id INTEGER REFERENCES inbox_tasks(id),
    severity TEXT NOT NULL CHECK (severity IN ('info','warning','action_needed')),
    summary TEXT NOT NULL,
    external_ref TEXT,
    created_at_ms INTEGER NOT NULL
);
";

pub(crate) fn migrate_v5(tx: &Transaction<'_>, db_path: Option<&Path>) -> Result<()> {
    if let Some(path) = db_path {
        ensure_offline_for_migration(path)?;
    }
    tx.execute_batch(V5_TABLES_SQL)?;

    // Upgrade qiao_approval to support (state IN ('applying','approved'), review_revision).
    let has_state_col: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('qiao_approval') WHERE name='state')",
        [],
        |r| r.get(0),
    )?;
    if !has_state_col {
        let prior: Option<(i64, String)> = tx
            .query_row(
                "SELECT task_id, commit_oid FROM qiao_approval WHERE singleton=1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        tx.execute_batch(
            "DROP TABLE qiao_approval;
             CREATE TABLE qiao_approval (
                 singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
                 state TEXT NOT NULL CHECK (state IN ('applying','approved')),
                 review_revision INTEGER NOT NULL REFERENCES qiao_review_candidates(review_revision),
                 task_id INTEGER NOT NULL REFERENCES inbox_tasks(id),
                 commit_oid TEXT NOT NULL
             );",
        )?;
        ensure_run_meta_and_default_policy(tx)?;
        backfill_existing_tasks(tx)?;
        if let Some((task_id, commit_oid)) = prior {
            let rev = ensure_migrated_review_candidate(tx, task_id, &commit_oid)?;
            tx.execute(
                "INSERT INTO qiao_approval(singleton,state,review_revision,task_id,commit_oid)
                 VALUES (1,'approved',?1,?2,?3)",
                params![rev, task_id, commit_oid],
            )?;
        }
    } else {
        ensure_run_meta_and_default_policy(tx)?;
        backfill_existing_tasks(tx)?;
    }

    // Update qiao_awaiting_model view to use contract-backed model choice support while
    // keeping full compatibility with legacy ('claude','codex') checks.
    tx.execute_batch(
        "DROP TRIGGER IF EXISTS qiao_model_claim;
         DROP VIEW IF EXISTS qiao_awaiting_model;
         CREATE VIEW qiao_awaiting_model AS
             SELECT t.id AS task_id, t.agent,
                    (SELECT COUNT(*)+1 FROM qiao_attempts a WHERE a.task_id=t.id) AS attempt
             FROM inbox_tasks t
             LEFT JOIN qiao_run_services s ON s.service_id = t.agent
             WHERE COALESCE(s.supports_model_choice, t.agent IN ('claude','codex')) = 1
               AND t.status = 'queued'
               AND EXISTS(SELECT 1 FROM qiao_manual_models)
               AND NOT EXISTS(SELECT 1 FROM qiao_current_models m WHERE m.task_id=t.id);
         CREATE TRIGGER qiao_model_claim BEFORE UPDATE OF status ON inbox_tasks
         WHEN OLD.status='queued' AND NEW.status IN ('claimed','failed') AND (
             EXISTS(SELECT 1 FROM qiao_awaiting_model WHERE task_id=OLD.id)
             OR (substr(NEW.token,1,2) NOT IN ('DB','DC') AND
                 EXISTS(SELECT 1 FROM qiao_current_models WHERE task_id=OLD.id))
         ) BEGIN SELECT RAISE(ABORT,'worker requires a current model choice and model-aware client'); END;",
    )?;
    Ok(())
}

fn ensure_offline_for_migration(db_path: &Path) -> Result<()> {
    let mut dir_name = match db_path.file_name() {
        Some(name) => name.to_owned(),
        None => return Ok(()),
    };
    dir_name.push(".driver");
    let driver_dir = db_path.with_file_name(dir_name);
    if !driver_dir.exists() {
        return Ok(());
    }
    for entry in fs::read_dir(&driver_dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.extension().is_some_and(|ext| ext == "lock") {
            let file = OpenOptions::new().read(true).write(true).open(&path)?;
            match file.try_lock() {
                Ok(()) => drop(file),
                Err(TryLockError::WouldBlock) => {
                    bail!(
                        "offline schema migration required: active worker or driver lock held at {}",
                        path.display()
                    );
                }
                Err(TryLockError::Error(e)) => return Err(e.into()),
            }
        }
    }
    Ok(())
}

pub(crate) fn ensure_run_meta_and_default_policy(tx: &Transaction<'_>) -> Result<i64> {
    let has_meta: bool =
        tx.query_row("SELECT EXISTS(SELECT 1 FROM qiao_run_meta)", [], |r| r.get(0))?;
    if !has_meta {
        tx.execute(
            "INSERT INTO qiao_run_meta(singleton, run_uuid) VALUES (1, ?1)",
            [new_uuid_v4()?],
        )?;
    }
    if let Some(id) = tx
        .query_row(
            "SELECT policy_id FROM qiao_export_policies ORDER BY policy_id DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()?
    {
        return Ok(id);
    }
    let digest = sha256_hex(DEFAULT_EXPORT_POLICY_TOML.as_bytes());
    tx.execute(
        "INSERT INTO qiao_export_policies(scrubber_version, policy_toml, policy_digest)
         VALUES (?1, ?2, ?3)",
        params![SCRUBBER_VERSION, DEFAULT_EXPORT_POLICY_TOML, digest],
    )?;
    Ok(tx.last_insert_rowid())
}

pub(crate) fn register_service_in_tx(
    tx: &Transaction<'_>,
    svc: &RegisteredService,
    grant: &RunAuthorization,
    source: &str,
) -> Result<i64> {
    svc.validate()?;
    grant.enforce_ceiling(&svc.id, &svc.ceiling)?;
    let digest = svc.canonical_digest()?;
    let cap_json = serde_json::to_string(&svc.capability)?;
    let adapter_json = serde_json::to_string(&svc.adapter)?;
    let ceiling_json = serde_json::to_string(&svc.ceiling)?;
    let supports_choice = svc.adapter.supports_model_choice();
    let existing_digest: Option<String> = tx
        .query_row(
            "SELECT digest FROM qiao_run_services WHERE service_id=?1",
            [&svc.id],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(prev) = existing_digest {
        ensure!(
            prev == digest || source == "migration",
            "frozen service snapshot for {} cannot be overwritten in-place",
            svc.id
        );
    } else {
        tx.execute(
            "INSERT INTO qiao_run_services(
                service_id, display_name, builtin, supports_model_choice,
                capability_json, adapter_json, ceiling_json, digest
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                svc.id,
                svc.display_name,
                svc.builtin,
                supports_choice,
                cap_json,
                adapter_json,
                ceiling_json,
                digest,
            ],
        )?;
    }
    tx.execute(
        "INSERT INTO qiao_run_grants(service_id, grant_json, source) VALUES (?1, ?2, ?3)",
        params![svc.id, serde_json::to_string(grant)?, source],
    )?;
    Ok(tx.last_insert_rowid())
}

pub(crate) fn ensure_default_service_and_contract_in_tx(
    tx: &Transaction<'_>,
    task_id: i64,
    node_slug: Option<&str>,
    agent: &str,
    explicit_role: Option<TaskRole>,
    has_dispatch: bool,
    allow_takeover: bool,
    origin_base: Option<&str>,
) -> Result<()> {
    let has_svc: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM qiao_run_services WHERE service_id=?1)",
        [agent],
        |r| r.get(0),
    )?;
    let svc = if has_svc {
        load_registered_service_and_latest_grant(tx, agent)?.0
    } else {
        let svc = resolve_service_or_external_default(agent, &builtin_services())?;
        register_service_in_tx(tx, &svc, &svc.default_grant, "submit")?;
        svc
    };
    let (role, output) = infer_role_and_output(&svc, explicit_role, has_dispatch)?;
    tx.execute(
        "INSERT OR IGNORE INTO qiao_task_contracts(
            task_id, node_slug, original_agent, required_role, required_output,
            allow_takeover, origin_base_commit_oid, current_input_version, task_rev
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 1, 1)",
        params![
            task_id,
            node_slug,
            agent,
            role.as_str(),
            output.as_str(),
            allow_takeover,
            origin_base,
        ],
    )?;
    Ok(())
}

fn backfill_existing_tasks(tx: &Transaction<'_>) -> Result<()> {
    let policy_id = ensure_run_meta_and_default_policy(tx)?;
    let has_project: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='qiao_project')",
        [],
        |r| r.get(0),
    )?;
    let base: Option<String> = if has_project {
        tx.query_row("SELECT base FROM qiao_project LIMIT 1", [], |r| r.get(0))
            .optional()?
    } else {
        None
    };
    let has_dispatch_table: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='qiao_dispatch')",
        [],
        |r| r.get(0),
    )?;
    let tasks: Vec<(i64, String, String, Option<String>, Option<String>, bool)> = {
        let sql = if has_dispatch_table {
            "SELECT t.id, t.agent, t.status, t.token, t.result,
                    EXISTS(SELECT 1 FROM qiao_dispatch d WHERE d.task_id=t.id)
             FROM inbox_tasks t ORDER BY t.id"
        } else {
            "SELECT t.id, t.agent, t.status, t.token, t.result, 0
             FROM inbox_tasks t ORDER BY t.id"
        };
        let mut stmt = tx.prepare(sql)?;
        stmt.query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
            ))
        })?
        .collect::<rusqlite::Result<_>>()?
    };

    let now_ms = now_epoch_ms();
    for (id, agent, status, token, _result, has_dispatch) in &tasks {
        let svc = crate::contracts::legacy_service(agent);
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM qiao_run_services WHERE service_id=?1)",
            [agent],
            |r| r.get(0),
        )?;
        if !exists {
            register_service_in_tx(tx, &svc, &svc.default_grant, "migration")?;
        }
        let (role, output) = infer_role_and_output(&svc, None, *has_dispatch)?;
        tx.execute(
            "INSERT OR IGNORE INTO qiao_task_contracts(
                task_id, node_slug, original_agent, required_role, required_output,
                allow_takeover, origin_base_commit_oid, current_input_version, task_rev
             ) VALUES (?1, NULL, ?2, ?3, ?4, 0, ?5, 1, 1)",
            params![id, agent, role.as_str(), output.as_str(), base],
        )?;
        if status == "claimed"
            && let Some(raw_token) = token
        {
            let has_lease: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM qiao_claim_leases WHERE task_id=?1 AND active=1)",
                [id],
                |r| r.get(0),
            )?;
            if !has_lease {
                let attempt: u32 = tx.query_row(
                    "SELECT COUNT(*)+1 FROM qiao_attempts WHERE task_id=?1",
                    [id],
                    |r| r.get(0),
                )?;
                tx.execute(
                    "INSERT INTO qiao_input_snapshots(
                        task_id, attempt, input_version, origin_base_commit_oid, base_commit_oid,
                        tree_oid, upstream_json, redacted_paths_json, omitted_manifest_json, export_policy_id
                     ) VALUES (?1, ?2, 1, ?3, ?3, NULL, '[]', '[]', '[]', ?4)",
                    params![id, attempt, base, policy_id],
                )?;
                let snapshot_id = tx.last_insert_rowid();
                tx.execute(
                    "INSERT INTO qiao_claim_leases(
                        task_id, attempt, executor_service, snapshot_id, token_hash,
                        heartbeat_owner, requested_model, selected_model, selection_status,
                        claimed_at_ms, heartbeat_at_ms, expires_at_ms, deadline_at_ms, active
                     ) VALUES (?1, ?2, ?3, ?4, ?5, 'none', NULL, NULL, 'unverified', ?6, ?6, NULL, NULL, 1)",
                    params![
                        id,
                        attempt,
                        agent,
                        snapshot_id,
                        sha256_hex(raw_token.as_bytes()),
                        now_ms,
                    ],
                )?;
            }
        }
    }

    // Backfill active review candidate if an integrator node already completed in a finished run.
    let completed_integrators: Vec<(i64, String)> = {
        let mut s = tx.prepare(
            "SELECT id, result FROM inbox_tasks WHERE agent='integrator' AND status='completed' AND result IS NOT NULL ORDER BY id",
        )?;
        s.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?
    };
    for (int_id, raw_result) in completed_integrators {
        if let Ok(val) = serde_json::from_str::<Value>(&raw_result)
            && let Some(commit_oid) = val.get("commit").and_then(Value::as_str)
        {
            let _ = maybe_publish_review_candidate_in_tx(tx, int_id, commit_oid, now_ms, false)?;
        }
    }
    Ok(())
}

fn ensure_migrated_review_candidate(
    tx: &Transaction<'_>,
    integrator_task_id: i64,
    commit_oid: &str,
) -> Result<i64> {
    if let Some(rev) = tx
        .query_row(
            "SELECT review_revision FROM qiao_review_candidates
             WHERE integrator_task_id=?1 AND commit_oid=?2 ORDER BY review_revision DESC LIMIT 1",
            params![integrator_task_id, commit_oid],
            |r| r.get(0),
        )
        .optional()?
    {
        return Ok(rev);
    }
    let policy_id = ensure_run_meta_and_default_policy(tx)?;
    let attempt: u32 = tx.query_row(
        "SELECT COUNT(*)+1 FROM qiao_attempts WHERE task_id=?1",
        [integrator_task_id],
        |r| r.get(0),
    )?;
    tx.execute(
        "INSERT INTO qiao_input_snapshots(
            task_id, attempt, input_version, origin_base_commit_oid, base_commit_oid,
            tree_oid, upstream_json, redacted_paths_json, omitted_manifest_json, export_policy_id
         ) VALUES (?1, ?2, 1, NULL, NULL, NULL, '[]', '[]', '[]', ?3)",
        params![integrator_task_id, attempt, policy_id],
    )?;
    let snap = tx.last_insert_rowid();
    tx.execute(
        "INSERT INTO qiao_review_candidates(
            integrator_task_id, integrator_attempt, snapshot_id, commit_oid, active, created_at_ms
         ) VALUES (?1, ?2, ?3, ?4, 1, ?5)",
        params![integrator_task_id, attempt, snap, commit_oid, now_epoch_ms()],
    )?;
    Ok(tx.last_insert_rowid())
}

/// Keep the direct CLI and untimed stdio workers compatible. A bridge or a timed
/// external service cannot obtain a less restricted receipt by choosing the legacy API.
pub(crate) fn require_direct_transport(tx: &Transaction<'_>, agent: &str) -> Result<()> {
    let raw: String = tx.query_row(
        "SELECT adapter_json FROM qiao_run_services WHERE service_id=?1",
        [agent],
        |r| r.get(0),
    )?;
    let adapter: crate::contracts::AdapterBinding = serde_json::from_str(&raw)?;
    let direct = match adapter.transport {
        TransportKind::NativeCli | TransportKind::DesktopApp | TransportKind::Builtin => true,
        TransportKind::McpStdio => {
            adapter.lease_ttl_secs.is_none() && adapter.max_wall_time_secs.is_none()
        }
        TransportKind::LoopbackHttp | TransportKind::McpStreamableHttp => false,
    };
    ensure!(
        direct,
        "service {agent} requires an authenticated service claim"
    );
    Ok(())
}

pub(crate) fn service_uses_local_worker(conn: &Connection, agent: &str) -> Result<bool> {
    let legacy = matches!(agent, "claude" | "codex" | "integrator");
    if !crate::inbox::has_table(conn, "qiao_run_services")? {
        return Ok(legacy);
    }
    Ok(conn.query_row(
        "SELECT COALESCE((SELECT json_extract(adapter_json,'$.transport') IN ('native_cli','desktop_app','builtin')
         FROM qiao_run_services WHERE service_id=?1), ?2)",
        params![agent, legacy],
        |r| r.get(0),
    )?)
}

pub(crate) fn record_direct_claim_lease_in_tx(
    tx: &Transaction<'_>,
    basis: &Basis,
    prepared: &Prepared,
    agent: &str,
    raw_token: &str,
    now_ms: i64,
) -> Result<(i64, i64)> {
    let (task_id, attempt) = (basis.task_id, basis.attempt);
    let snapshot_id = prepared.insert(tx, basis)?;
    bind_active_guidance_to_snapshot(tx, task_id, attempt, snapshot_id)?;

    let (heartbeat_owner, lease_ttl, max_wall, requested_model) =
        load_service_lease_params(tx, agent, task_id)?;
    let expires_at_ms = lease_ttl.map(|s| now_ms + i64::from(s) * 1000);
    let deadline_at_ms = max_wall.map(|s| now_ms + i64::from(s) * 1000);
    let expires_at_ms = match (expires_at_ms, deadline_at_ms) {
        (Some(e), Some(d)) => Some(e.min(d)),
        (e, _) => e,
    };

    tx.execute(
        "UPDATE qiao_claim_leases SET active=0 WHERE task_id=?1 AND active=1",
        [task_id],
    )?;
    tx.execute(
        "INSERT INTO qiao_claim_leases(
            task_id, attempt, executor_service, snapshot_id, token_hash,
            heartbeat_owner, host_session_ref, requested_model, selected_model, selection_status,
            claimed_at_ms, heartbeat_at_ms, expires_at_ms, deadline_at_ms, active
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, ?7, NULL, 'unverified', ?8, ?8, ?9, ?10, 1)",
        params![
            task_id,
            attempt,
            agent,
            snapshot_id,
            sha256_hex(raw_token.as_bytes()),
            heartbeat_owner.as_str(),
            requested_model,
            now_ms,
            expires_at_ms,
            deadline_at_ms,
        ],
    )?;
    let claim_seq = tx.last_insert_rowid();
    record_snapshot_delivery(tx, snapshot_id, claim_seq, now_ms)?;
    Ok((claim_seq, snapshot_id))
}

fn load_service_lease_params(
    tx: &Connection,
    agent: &str,
    task_id: i64,
) -> Result<(HeartbeatOwner, Option<u32>, Option<u32>, Option<String>)> {
    let adapter_raw: Option<String> = tx
        .query_row(
            "SELECT adapter_json FROM qiao_run_services WHERE service_id=?1",
            [agent],
            |r| r.get(0),
        )
        .optional()?;
    let (hb, ttl, wall, default_model) = if let Some(json_str) = adapter_raw {
        let adapter: crate::contracts::AdapterBinding = serde_json::from_str(&json_str)?;
        let dm = adapter.default_requested_model().map(str::to_owned);
        (
            adapter.heartbeat_owner,
            adapter.lease_ttl_secs,
            adapter.max_wall_time_secs,
            dm,
        )
    } else {
        (HeartbeatOwner::None, None, None, None)
    };
    let explicit_model: Option<Option<String>> = tx
        .query_row(
            "SELECT model FROM qiao_current_models WHERE task_id=?1",
            [task_id],
            |r| r.get(0),
        )
        .optional()?;
    let requested = match explicit_model {
        Some(choice) => choice,
        None => default_model,
    };
    Ok((hb, ttl, wall, requested))
}

pub(crate) fn collect_upstream_summary_json(conn: &Connection, task_id: i64) -> Result<String> {
    let mut stmt = conn.prepare(
        "SELECT p.id, p.agent,
                (SELECT COUNT(*)+1 FROM qiao_attempts a WHERE a.task_id=p.id) AS attempt,
                COALESCE(plan.summary, p.result)
         FROM qiao_deps d
         JOIN inbox_tasks p ON p.id=d.parent_id
         LEFT JOIN qiao_dispatch plan ON plan.task_id=p.id
         WHERE d.child_id=?1 ORDER BY p.id",
    )?;
    let items: Vec<Value> = stmt
        .query_map([task_id], |r| {
            Ok(json!({
                "task_id": r.get::<_, i64>(0)?,
                "agent": r.get::<_, String>(1)?,
                "attempt": r.get::<_, u32>(2)?,
                "result": r.get::<_, Option<String>>(3)?,
            }))
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(serde_json::to_string(&items)?)
}

pub(crate) fn active_guidance_for_attempt(
    conn: &Connection,
    task_id: i64,
    attempt: u32,
) -> Result<Vec<(i64, String)>> {
    let has_table: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='qiao_guidance')",
        [],
        |r| r.get(0),
    )?;
    if !has_table {
        return Ok(Vec::new());
    }
    let mut stmt = conn.prepare(
        "SELECT g.guidance_id, g.content FROM qiao_guidance g
         WHERE g.task_id=?1
           AND NOT EXISTS(SELECT 1 FROM qiao_guidance newer
                          WHERE newer.task_id = g.task_id AND newer.supersedes_id = g.guidance_id)
           AND (g.scope = 'persistent' OR (g.scope = 'single_attempt' AND g.target_attempt = ?2))
         ORDER BY g.guidance_id",
    )?;
    Ok(stmt
        .query_map(params![task_id, attempt], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?)
}

fn bind_active_guidance_to_snapshot(
    tx: &Transaction<'_>,
    task_id: i64,
    attempt: u32,
    snapshot_id: i64,
) -> Result<()> {
    for (gid, _) in active_guidance_for_attempt(tx, task_id, attempt)? {
        tx.execute(
            "INSERT OR IGNORE INTO qiao_snapshot_guidance(snapshot_id, guidance_id) VALUES (?1, ?2)",
            params![snapshot_id, gid],
        )?;
    }
    Ok(())
}

// Inclusion in a returned snapshot is delivery, not acknowledgement. A later claim
// gets its own row even if an older executor already acknowledged the same guidance.
fn record_snapshot_delivery(
    tx: &Transaction<'_>,
    snapshot: i64,
    claim: i64,
    now_ms: i64,
) -> Result<()> {
    tx.execute(
        "INSERT INTO qiao_guidance_deliveries(guidance_id, claim_seq, status, delivered_at_ms)
         SELECT guidance_id, ?2, 'delivered', ?3 FROM qiao_snapshot_guidance WHERE snapshot_id=?1",
        params![snapshot, claim, now_ms],
    )?;
    Ok(())
}

pub(crate) fn maybe_publish_review_candidate_in_tx(
    tx: &Transaction<'_>,
    completed_task_id: i64,
    completed_result: &str,
    now_ms: i64,
    emit_event: bool,
) -> Result<Option<i64>> {
    let has_table: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='qiao_review_candidates')",
        [],
        |r| r.get(0),
    )?;
    if !has_table {
        return Ok(None);
    }
    let has_project_table: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='qiao_project')",
        [],
        |r| r.get(0),
    )?;
    if !has_project_table {
        return Ok(None);
    }
    let has_git_project: bool =
        tx.query_row("SELECT EXISTS(SELECT 1 FROM qiao_project)", [], |r| r.get(0))?;
    if !has_git_project {
        return Ok(None);
    }
    let all_done: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM inbox_tasks WHERE agent='integrator')
            AND NOT EXISTS(SELECT 1 FROM inbox_tasks WHERE status<>'completed')
            AND NOT EXISTS(SELECT 1 FROM qiao_events WHERE kind='run_cancelled')",
        [],
        |r| r.get(0),
    )?;
    if !all_done || !crate::review_loop::review_gate_passed(tx)? {
        return Ok(None);
    }
    // Locate the completed integrator task (either `completed_task_id` itself or the run's integrator).
    let (int_id, int_result): (i64, String) = tx.query_row(
        "SELECT id, result FROM inbox_tasks
         WHERE agent='integrator' AND status='completed'
         ORDER BY CASE WHEN id=?1 THEN 0 ELSE 1 END, id DESC LIMIT 1",
        [completed_task_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let raw_json = if int_id == completed_task_id {
        completed_result
    } else {
        int_result.as_str()
    };
    let Some(commit_oid) = serde_json::from_str::<Value>(raw_json)
        .ok()
        .and_then(|v| v.get("commit").and_then(Value::as_str).map(str::to_owned))
    else {
        return Ok(None);
    };
    let int_attempt: u32 = tx.query_row(
        "SELECT COUNT(*)+1 FROM qiao_attempts WHERE task_id=?1",
        [int_id],
        |r| r.get(0),
    )?;
    // If an active candidate already matches this exact integrator task & attempt, keep it idempotent.
    if let Some(existing_rev) = tx
        .query_row(
            "SELECT review_revision FROM qiao_review_candidates
             WHERE active=1 AND integrator_task_id=?1 AND integrator_attempt=?2 AND commit_oid=?3",
            params![int_id, int_attempt, commit_oid],
            |r| r.get(0),
        )
        .optional()?
    {
        return Ok(Some(existing_rev));
    }
    let snapshot_id: i64 = match tx
        .query_row(
            "SELECT snapshot_id FROM qiao_input_snapshots
             WHERE task_id=?1 AND attempt=?2 ORDER BY snapshot_id DESC LIMIT 1",
            params![int_id, int_attempt],
            |r| r.get(0),
        )
        .optional()?
    {
        Some(s) => s,
        None => {
            let policy_id = ensure_run_meta_and_default_policy(tx)?;
            let upstream = collect_upstream_summary_json(tx, int_id)?;
            tx.execute(
                "INSERT INTO qiao_input_snapshots(
                    task_id, attempt, input_version, origin_base_commit_oid, base_commit_oid,
                    tree_oid, upstream_json, redacted_paths_json, omitted_manifest_json, export_policy_id
                 ) VALUES (?1, ?2, 1, NULL, NULL, NULL, ?3, '[]', '[]', ?4)",
                params![int_id, int_attempt, upstream, policy_id],
            )?;
            tx.last_insert_rowid()
        }
    };
    tx.execute("UPDATE qiao_review_candidates SET active=0 WHERE active=1", [])?;
    tx.execute(
        "INSERT INTO qiao_review_candidates(
            integrator_task_id, integrator_attempt, snapshot_id, commit_oid, active, created_at_ms
         ) VALUES (?1, ?2, ?3, ?4, 1, ?5)",
        params![int_id, int_attempt, snapshot_id, commit_oid, now_ms],
    )?;
    let rev = tx.last_insert_rowid();
    if emit_event {
        tx.execute(
            "INSERT INTO qiao_events(task_id, kind, status) VALUES (?1, 'review_ready', ?2)",
            params![int_id, format!("r{rev}")],
        )?;
    }
    Ok(Some(rev))
}

pub(crate) fn invalidate_review_candidates_in_tx(tx: &Transaction<'_>, cause_task: i64) -> Result<()> {
    let changed = tx.execute("UPDATE qiao_review_candidates SET active=0 WHERE active=1", [])?;
    if changed > 0 {
        tx.execute(
            "INSERT INTO qiao_events(task_id, kind, status) VALUES (?1, 'candidate_invalidated', 'queued')",
            [cause_task],
        )?;
    }
    Ok(())
}

pub(crate) fn has_approval_or_applying(conn: &Connection) -> Result<bool> {
    let exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='qiao_approval')",
        [],
        |r| r.get(0),
    )?;
    if !exists {
        return Ok(false);
    }
    Ok(conn.query_row("SELECT EXISTS(SELECT 1 FROM qiao_approval)", [], |r| r.get(0))?)
}

pub(crate) fn load_registered_service_and_latest_grant(
    conn: &Connection,
    service_id: &str,
) -> Result<(RegisteredService, i64, RunAuthorization)> {
    let (display_name, builtin, cap_json, adapter_json, ceiling_json): (
        String,
        bool,
        String,
        String,
        String,
    ) = conn
        .query_row(
            "SELECT display_name, builtin, capability_json, adapter_json, ceiling_json
             FROM qiao_run_services WHERE service_id=?1",
            [service_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?
        .with_context(|| format!("service {service_id} is not registered in this run"))?;
    let capability: ServiceCapability = serde_json::from_str(&cap_json)?;
    let adapter: crate::contracts::AdapterBinding = serde_json::from_str(&adapter_json)?;
    let ceiling: crate::contracts::OperatorCeiling = serde_json::from_str(&ceiling_json)?;
    let (grant_seq, grant_json): (i64, String) = conn.query_row(
        "SELECT grant_seq, grant_json FROM qiao_run_grants
         WHERE service_id=?1 ORDER BY grant_seq DESC LIMIT 1",
        [service_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let grant: RunAuthorization = serde_json::from_str(&grant_json)?;
    let svc = RegisteredService {
        id: service_id.to_owned(),
        display_name,
        builtin,
        capability,
        adapter,
        ceiling,
        default_grant: grant.clone(),
    };
    Ok((svc, grant_seq, grant))
}

pub(crate) fn load_task_contract(conn: &Connection, task_id: i64) -> Result<TaskContract> {
    let has_contracts: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='qiao_task_contracts')",
        [],
        |r| r.get(0),
    )?;
    if !has_contracts {
        let agent: String = conn
            .query_row("SELECT agent FROM inbox_tasks WHERE id=?1", [task_id], |r| {
                r.get(0)
            })
            .optional()?
            .context("unknown task id")?;
        let svc = crate::contracts::legacy_service(&agent);
        let (role, output) = infer_role_and_output(&svc, None, false)?;
        return Ok(TaskContract {
            task_id,
            node_slug: None,
            original_agent: agent,
            required_role: role,
            required_output: output,
            allow_takeover: false,
            origin_base_commit_oid: None,
            current_input_version: 1,
            task_rev: 1,
        });
    }
    conn.query_row(
        "SELECT task_id, node_slug, original_agent, required_role, required_output,
                allow_takeover, origin_base_commit_oid, current_input_version, task_rev
         FROM qiao_task_contracts WHERE task_id=?1",
        [task_id],
        |r| {
            let role_str: String = r.get(3)?;
            let out_str: String = r.get(4)?;
            Ok(TaskContract {
                task_id: r.get(0)?,
                node_slug: r.get(1)?,
                original_agent: r.get(2)?,
                required_role: TaskRole::from_db(&role_str).unwrap_or(TaskRole::Report),
                required_output: RequiredOutput::from_db(&out_str).unwrap_or(RequiredOutput::Text),
                allow_takeover: r.get(5)?,
                origin_base_commit_oid: r.get(6)?,
                current_input_version: r.get(7)?,
                task_rev: r.get(8)?,
            })
        },
    )
    .optional()?
    .context("unknown task id")
}

pub(crate) fn authenticate_caller_in_conn(conn: &Connection, service_token: &str) -> Result<AuthenticatedCaller> {
    ensure!(
        service_token.len() >= 32,
        "invalid service authentication token"
    );
    let presented_hash = sha256_hex(service_token.as_bytes());
    let row: Option<(i64, String, String, bool)> = conn
        .query_row(
            "SELECT credential_id, service_id, token_hash, active
             FROM qiao_service_credentials WHERE token_hash=?1",
            [&presented_hash],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((credential_id, service_id, stored_hash, active)) = row else {
        bail!("unauthenticated service credential");
    };
    ensure!(
        constant_time_eq(stored_hash.as_bytes(), presented_hash.as_bytes()),
        "unauthenticated service credential"
    );
    ensure!(active, "service credential has been revoked");
    let (service, grant_seq, grant) = load_registered_service_and_latest_grant(conn, &service_id)?;
    Ok(AuthenticatedCaller {
        credential_id,
        service_id,
        service,
        grant_seq,
        grant,
    })
}

pub(crate) struct VerifiedLiveClaim {
    pub attempt: u32,
    pub snapshot_id: i64,
    pub deadline_at_ms: Option<i64>,
    pub contract: TaskContract,
}

/// Authoritative live-claim predicate for lease mutations/publication and Phase 2
/// executor snapshot reads. Never use it for fresh claims, takeover, or terminal receipt replay.
/// Enforces full relational join identity across caller, task, attempt, lease and snapshot.
pub(crate) fn verify_live_claim(
    tx: &Transaction<'_>,
    now_ms: i64,
    caller_token: &str,
    task_id: i64,
    expected_claim_seq: i64,
    raw_claim_token: &str,
) -> Result<(AuthenticatedCaller, VerifiedLiveClaim)> {
    let caller = authenticate_caller_in_conn(tx, caller_token)?;
    let cancelled: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM qiao_events WHERE kind='run_cancelled')",
        [],
        |r| r.get(0),
    )?;
    ensure!(!cancelled, "run is cancelled");
    ensure!(
        !has_approval_or_applying(tx)?,
        "run is already entering or has completed approval"
    );

    let contract = load_task_contract(tx, task_id)?;
    let perm = EffectivePermission {
        service: &caller.service,
        grant: &caller.grant,
        credential_active: true,
    };
    // Execution is valid if granted stage execution OR active takeover execution on this task.
    ensure!(
        perm.can_execute_stage(&contract) || perm.can_takeover(&contract),
        "service {} is no longer authorized to publish for task {}",
        caller.service_id,
        task_id
    );

    let current_attempt: u32 = tx.query_row(
        "SELECT COUNT(*)+1 FROM qiao_attempts WHERE task_id=?1",
        [task_id],
        |r| r.get(0),
    )?;
    let (task_status, task_agent): (String, String) = tx
        .query_row(
            "SELECT status, agent FROM inbox_tasks WHERE id=?1",
            [task_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .context("unknown task id")?;
    ensure!(
        task_status == "claimed" && task_agent == caller.service_id,
        "task {} is not currently claimed by {}",
        task_id,
        caller.service_id
    );

    let row: Option<(i64, u32, String, i64, String, Option<i64>, Option<i64>, bool)> = tx
        .query_row(
            "SELECT task_id, attempt, executor_service, snapshot_id, token_hash,
                    expires_at_ms, deadline_at_ms, active
             FROM qiao_claim_leases WHERE claim_seq=?1",
            [expected_claim_seq],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                ))
            },
        )
        .optional()?;
    let Some((
        lease_task_id,
        lease_attempt,
        executor_service,
        snapshot_id,
        stored_token_hash,
        expires_at_ms,
        deadline_at_ms,
        active,
    )) = row
    else {
        bail!("unknown claim_seq {expected_claim_seq}");
    };

    ensure!(
        active
            && lease_task_id == task_id
            && lease_attempt == current_attempt
            && executor_service == caller.service_id,
        "stale or mismatched claim lease"
    );
    let presented_claim_hash = sha256_hex(raw_claim_token.as_bytes());
    ensure!(
        constant_time_eq(
            stored_token_hash.as_bytes(),
            presented_claim_hash.as_bytes()
        ),
        "claim token does not match lease"
    );

    // Verify full snapshot <-> task <-> attempt <-> input_version chain.
    let (snap_task_id, snap_attempt, snap_input_version): (i64, u32, i64) = tx.query_row(
        "SELECT task_id, attempt, input_version FROM qiao_input_snapshots WHERE snapshot_id=?1",
        [snapshot_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    ensure!(
        snap_task_id == task_id && snap_attempt == current_attempt,
        "snapshot lineage does not match task and attempt"
    );
    ensure!(
        snap_input_version == contract.current_input_version,
        "stale input_version: task input was superseded"
    );

    // Instant time-bound checks independent of any background sweeper or takeover.
    if let Some(exp) = expires_at_ms {
        ensure!(exp > now_ms, "claim lease has expired");
    }
    if let Some(dl) = deadline_at_ms {
        ensure!(dl > now_ms, "claim wall-time deadline exceeded");
    }

    Ok((
        caller,
        VerifiedLiveClaim {
            attempt: current_attempt,
            snapshot_id,
            deadline_at_ms,
            contract,
        },
    ))
}

// Successful claims and takeovers cache a lease view, never its future liveness.
fn replay_lease_receipt(
    tx: &Transaction<'_>,
    service: &str,
    request: &str,
    digest: &str,
    now_ms: i64,
) -> Result<Option<ClaimedLeaseView>> {
    let stored: Option<(String, Option<i64>, String)> = tx
        .query_row(
            "SELECT payload_digest, claim_seq_ref, response_json FROM qiao_idempotency_keys
             WHERE actor_service=?1 AND request_id=?2",
            params![service, request],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let Some((stored_digest, claim_seq, response)) = stored else {
        return Ok(None);
    };
    ensure!(
        stored_digest == digest,
        "idempotency_conflict: request_id reused with different parameters"
    );
    let seq = claim_seq.context("lease receipt has no claim reference")?;
    let mut view: ClaimedLeaseView = serde_json::from_str(&response)?;
    view.lease_active = compute_lease_currently_active(tx, seq, now_ms)?;
    Ok(Some(view))
}

pub(crate) fn compute_lease_currently_active(conn: &Connection, claim_seq: i64, now_ms: i64) -> Result<bool> {
    let cancelled: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM qiao_events WHERE kind='run_cancelled')",
        [],
        |r| r.get(0),
    )?;
    if cancelled || has_approval_or_applying(conn)? {
        return Ok(false);
    }
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM qiao_claim_leases l
         JOIN inbox_tasks t ON t.id=l.task_id AND t.agent=l.executor_service
         JOIN qiao_task_contracts c ON c.task_id=t.id
         JOIN qiao_input_snapshots s ON s.snapshot_id=l.snapshot_id AND s.task_id=t.id
            AND s.attempt=l.attempt AND s.input_version=c.current_input_version
         WHERE l.claim_seq=?1 AND l.active=1 AND t.status='claimed'
           AND l.attempt=(SELECT COUNT(*)+1 FROM qiao_attempts a WHERE a.task_id=t.id)
           AND (l.expires_at_ms IS NULL OR l.expires_at_ms>?2)
           AND (l.deadline_at_ms IS NULL OR l.deadline_at_ms>?2))",
        params![claim_seq, now_ms],
        |r| r.get(0),
    )?)
}

#[cfg(test)]
mod f5_tests;

// --- Control-plane private file & lock helpers (`<db>.driver/submissions/`) ---

pub fn control_dir(db: &Path) -> Result<PathBuf> {
    let meta = fs::symlink_metadata(db).context("open run database")?;
    ensure!(
        meta.is_file() && meta.nlink() == 1 && meta.mode() & 0o077 == 0,
        "expected an owner-private unaliased run database"
    );
    let mut name = db.file_name().context("expected database filename")?.to_owned();
    name.push(".driver");
    let dir = db.canonicalize()?.with_file_name(name);
    ensure_private_dir(&dir)?;
    Ok(dir)
}

fn ensure_private_dir(dir: &Path) -> Result<()> {
    match DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e.into()),
    }
    let meta = fs::symlink_metadata(dir)?;
    ensure!(
        meta.is_dir() && meta.mode() & 0o077 == 0,
        "control directory must be owner-private: {}",
        dir.display()
    );
    Ok(())
}

// Darwin and Linux UAPI (asm/fcntl.h): NOFOLLOW differs even between Linux ARM64 and x86.
// NONBLOCK prevents a substituted FIFO from hanging the process before fstat rejects it.
#[cfg(target_os="macos")]
const PRIVATE_OPEN_FLAGS:i32 = 0x0100 | 0x0004;
#[cfg(target_os="linux")]
const PRIVATE_OPEN_FLAGS:i32 = {
    let nofollow=if cfg!(any(target_arch="arm",target_arch="aarch64",target_arch="powerpc",target_arch="powerpc64",target_arch="m68k")) {0x8000} else {0x20000};
    let nonblock=if cfg!(any(target_arch="mips",target_arch="mips64",target_arch="mips32r6",target_arch="mips64r6")) {0x80} else if cfg!(any(target_arch="sparc",target_arch="sparc64")) {0x4000} else {0x800};
    nofollow|nonblock
};
#[cfg(not(any(target_os="linux",target_os="macos")))] const PRIVATE_OPEN_FLAGS:i32=0;

pub(crate) fn open_private_regular(path: &Path, options: &mut OpenOptions) -> io::Result<File> {
    if PRIVATE_OPEN_FLAGS==0 {return Err(io::Error::new(ErrorKind::Unsupported,"unsupported private-file platform"));}
    if let Ok(sym) = fs::symlink_metadata(path)
        && sym.file_type().is_symlink()
    {
        return Err(io::Error::other("refusing symlinked control-plane file"));
    }
    let file = options
        .mode(0o600)
        .custom_flags(PRIVATE_OPEN_FLAGS)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.mode() & 0o077 != 0 || meta.nlink() != 1 {
        return Err(io::Error::other(
            "control-plane file must be an owner-private regular file",
        ));
    }
    Ok(file)
}

pub(crate) fn acquire_snapshot_lock(db: &Path) -> Result<File> {
    // A manual/MCP claim is not a background run. Do not create the driver's directory.
    let meta = fs::symlink_metadata(db)?;
    ensure!(
        meta.is_file() && meta.nlink() == 1 && meta.mode() & 0o077 == 0,
        "expected an owner-private unaliased run database"
    );
    let mut name = db
        .file_name()
        .context("expected database filename")?
        .to_owned();
    name.push(".snapshots.lock");
    let file = open_private_regular(
        &db.canonicalize()?.with_file_name(name),
        OpenOptions::new().read(true).write(true).create(true),
    )?;
    file.lock()?;
    Ok(file)
}

pub fn acquire_approve_lock(db: &Path) -> Result<File> {
    let dir = control_dir(db)?;
    let file = open_private_regular(
        &dir.join("approve.lock"),
        OpenOptions::new().read(true).write(true).create(true),
    )?;
    file.lock()?;
    Ok(file)
}

fn submissions_dir(db: &Path) -> Result<PathBuf> {
    let sub = control_dir(db)?.join("submissions");
    ensure_private_dir(&sub)?;
    Ok(sub)
}

pub fn try_submission_exec_lock(db: &Path, submission_seq: i64, exec_gen: i64) -> Result<Option<File>> {
    let dir = submissions_dir(db)?;
    let lock_path = dir.join(format!("sub-s{submission_seq}-g{exec_gen}.lock"));
    let file = open_private_regular(
        &lock_path,
        OpenOptions::new().read(true).write(true).create(true),
    )?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(e.into()),
    }
}

fn try_submission_recover_lock(db: &Path, submission_seq: i64) -> Result<Option<File>> {
    let dir = submissions_dir(db)?;
    let lock_path = dir.join(format!("recover-s{submission_seq}.lock"));
    let file = open_private_regular(
        &lock_path,
        OpenOptions::new().read(true).write(true).create(true),
    )?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(e.into()),
    }
}

/// Erratum 3: Persist raw payload outside SQLite lock using a server-generated unique filename
/// BEFORE Phase A allocates `submission_seq`.
fn persist_raw_payload_outside_tx(db: &Path, payload: &[u8]) -> Result<(String, String)> {
    ensure!(
        !payload.is_empty() && payload.len() <= 1024 * 1024,
        "submission payload must be 1B..=1MiB"
    );
    let sub_dir = submissions_dir(db)?;
    let filename = format!("p-{}.payload", random_hex(16)?);
    let relpath = format!("submissions/{filename}");
    let full = sub_dir.join(&filename);
    let mut file = open_private_regular(
        &full,
        OpenOptions::new().write(true).create_new(true),
    )?;
    file.write_all(payload)?;
    file.sync_all()?;
    let dir_fd = File::open(&sub_dir)?;
    dir_fd.sync_all()?;
    Ok((relpath, sha256_hex(payload)))
}

pub fn write_atomic_marker(db: &Path, marker: &MarkerRecord) -> Result<PathBuf> {
    let sub_dir = submissions_dir(db)?;
    let next_name = format!(
        "s{}-g{}.marker.next",
        marker.submission_seq, marker.exec_gen
    );
    let final_name = format!(
        "s{}-g{}.marker.json",
        marker.submission_seq, marker.exec_gen
    );
    let next_path = sub_dir.join(next_name);
    let final_path = sub_dir.join(final_name);
    let mut file = open_private_regular(
        &next_path,
        OpenOptions::new().write(true).create(true).truncate(true),
    )?;
    serde_json::to_writer(&mut file, marker)?;
    file.sync_all()?;
    fs::rename(&next_path, &final_path)?;
    File::open(&sub_dir)?.sync_all()?;
    Ok(final_path)
}

fn read_marker_if_present(db: &Path, submission_seq: i64, exec_gen: i64) -> Result<Option<MarkerRecord>> {
    let final_path = submissions_dir(db)?.join(format!("s{submission_seq}-g{exec_gen}.marker.json"));
    let file = match open_private_regular(&final_path, OpenOptions::new().read(true)) {
        Ok(f) => f,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    Ok(Some(serde_json::from_reader(file)?))
}

// The receipt identity outlives its lease. Replay need not re-authorize an already published
// result against current task state, but still belongs to the original service and claim token.
fn verify_claim_owner(
    conn: &Connection,
    task_id: i64,
    claim_seq: i64,
    caller: &AuthenticatedCaller,
    claim_token: &str,
) -> Result<()> {
    let (owner_task, service, token_hash): (i64, String, String) = conn.query_row(
        "SELECT task_id, executor_service, token_hash FROM qiao_claim_leases WHERE claim_seq=?1",
        [claim_seq],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    ensure!(
        owner_task == task_id
            && service == caller.service_id
            && constant_time_eq(
                token_hash.as_bytes(),
                sha256_hex(claim_token.as_bytes()).as_bytes()
            ),
        "receipt belongs to a different claim or service"
    );
    Ok(())
}

fn submission_progress(conn: &Connection, seq: i64) -> Result<SubmissionResult> {
    let (state, active_exec_gen, outcome): (String, i64, Option<String>) = conn.query_row(
        "SELECT state, active_exec_gen, outcome_json FROM qiao_submissions WHERE submission_seq=?1",
        [seq],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    match state.as_str() {
        "preparing" => Ok(SubmissionResult::Processing {
            submission_seq: seq,
            active_exec_gen,
        }),
        "committed" | "rejected" => Ok(serde_json::from_str(
            &outcome.context("missing terminal submission outcome")?,
        )?),
        "orphaned_stale" => {
            bail!("stale_claim: submission was orphaned after claim expired or was superseded")
        }
        other => bail!("unexpected submission state {other}"),
    }
}

// Git/content verification belongs to the materializer. The state machine, not that callback,
// binds the marker to the exact run, submission, generation and immutable claim/snapshot.
fn marker_matches_submission(
    conn: &Connection,
    seq: i64,
    gen_id: i64,
    marker: &MarkerRecord,
) -> Result<bool> {
    if marker.submission_seq != seq || marker.exec_gen != gen_id {
        return Ok(false);
    }
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM qiao_submissions s
         JOIN qiao_claim_leases l ON l.claim_seq=s.claim_seq
         JOIN qiao_input_snapshots i ON i.snapshot_id=l.snapshot_id
         JOIN qiao_run_meta r ON r.singleton=1
         WHERE s.submission_seq=?1 AND s.task_id=?2 AND s.attempt=?3 AND s.claim_seq=?4
           AND i.snapshot_id=?5 AND i.base_commit_oid IS ?6 AND r.run_uuid=?7)",
        params![
            seq,
            marker.task_id,
            marker.attempt,
            marker.claim_seq,
            marker.snapshot_id,
            marker.base_commit_oid,
            marker.run_uuid
        ],
        |r| r.get(0),
    )?)
}

// --- Public Inbox Methods for Multi-Host State Machine ---

impl Inbox {
    /// Register or attach an external service for this run, bounded by its operator ceiling.
    pub fn register_run_service(
        &mut self,
        svc: &RegisteredService,
        grant: &RunAuthorization,
    ) -> Result<i64> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        ensure!(
            !tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM qiao_events WHERE kind='run_cancelled')",
                [],
                |r| r.get::<_, bool>(0),
            )?,
            "run is cancelled"
        );
        ensure!(
            !has_approval_or_applying(&tx)?,
            "run is already entering or has completed approval"
        );
        let grant_seq = register_service_in_tx(&tx, svc, grant, "runtime_attach")?;
        tx.commit()?;
        Ok(grant_seq)
    }

    /// Issue a scoped Bearer token for one service registered in this run.
    pub fn issue_service_credential(&mut self, service_id: &str, now_ms: i64) -> Result<(i64, String)> {
        validate_agent(service_id)?;
        let raw_token = format!("qsvc_{}", random_hex(32)?);
        let token_hash = sha256_hex(raw_token.as_bytes());
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM qiao_run_services WHERE service_id=?1)",
            [service_id],
            |r| r.get(0),
        )?;
        ensure!(exists, "service {service_id} is not registered in this run");
        tx.execute(
            "INSERT INTO qiao_service_credentials(service_id, token_hash, active, created_at_ms)
             VALUES (?1, ?2, 1, ?3)",
            params![service_id, token_hash, now_ms],
        )?;
        let id = tx.last_insert_rowid();
        tx.commit()?;
        Ok((id, raw_token))
    }

    pub fn revoke_service_credential(&mut self, credential_id: i64, now_ms: i64) -> Result<bool> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = tx.execute(
            "UPDATE qiao_service_credentials SET active=0, revoked_at_ms=?2
             WHERE credential_id=?1 AND active=1",
            params![credential_id, now_ms],
        )?;
        tx.commit()?;
        Ok(changed > 0)
    }

    pub fn task_contract(&self, task_id: i64) -> Result<TaskContract> {
        load_task_contract(&self.conn, task_id)
    }

    pub fn service_adapter(
        &self,
        service_id: &str,
    ) -> Result<Option<crate::contracts::AdapterBinding>> {
        let has_table: bool = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='qiao_run_services')",
            [],
            |r| r.get(0),
        )?;
        if !has_table {
            return Ok(None);
        }
        let raw: Option<String> = self
            .conn
            .query_row(
                "SELECT adapter_json FROM qiao_run_services WHERE service_id=?1",
                [service_id],
                |r| r.get(0),
            )
            .optional()?;
        raw.map(|json| Ok(serde_json::from_str(&json)?)).transpose()
    }

    pub fn active_review_candidate(&self) -> Result<Option<ReviewCandidateRecord>> {
        let has_table: bool = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='qiao_review_candidates')",
            [],
            |r| r.get(0),
        )?;
        if !has_table {
            return Ok(None);
        }
        Ok(self
            .conn
            .query_row(
                "SELECT review_revision, integrator_task_id, integrator_attempt, snapshot_id, commit_oid, active
                 FROM qiao_review_candidates WHERE active=1 ORDER BY review_revision DESC LIMIT 1",
                [],
                |r| {
                    Ok(ReviewCandidateRecord {
                        review_revision: r.get(0)?,
                        integrator_task_id: r.get(1)?,
                        integrator_attempt: r.get(2)?,
                        snapshot_id: r.get(3)?,
                        commit_oid: r.get(4)?,
                        active: r.get(5)?,
                    })
                },
            )
            .optional()?)
    }

    /// Lock-free snapshot preparation + CAS binding + request-id idempotent replay (F1, F8, Erratum 1).
    pub fn claim_service_task_at(
        &mut self,
        service_token: &str,
        request_id: &str,
        host_session_ref: Option<&str>,
        clock: impl Fn() -> i64,
        mut on_before_cas_bind: impl FnMut() -> Result<()>,
    ) -> Result<Option<ClaimedLeaseView>> {
        validate_text(request_id, "request_id")?;
        let req_digest = sha256_hex(
            serde_json::to_vec(&json!({"op":"claim","session":host_session_ref}))?.as_slice(),
        );

        // Receipt lookup and ready selection must see the same snapshot (including on CAS retry).
        for _ in 0..3 {
            let (basis, policy) = {
                let rtx = self.conn.unchecked_transaction()?;
                let caller = authenticate_caller_in_conn(&rtx, service_token)?;
                if let Some(view) = replay_lease_receipt(
                    &rtx,
                    &caller.service_id,
                    request_id,
                    &req_digest,
                    clock(),
                )? {
                    rtx.commit()?;
                    return Ok(Some(view));
                }
                let ready = crate::inbox::next_ready(&rtx, &caller.service_id)?;
                let Some((task_id, attempt)) = ready else {
                    rtx.commit()?;
                    return Ok(None);
                };
                let basis = Basis::read(&rtx, task_id, attempt, &caller.service_id)?;
                caller.require_stage(&basis.contract)?;
                let policy = ExportPolicy::load(&rtx, basis.policy_id)?;
                rtx.commit()?;
                (basis, policy)
            };
            let task_id = basis.task_id;
            let prepared = Prepared::build(&self.conn, &basis, &policy, false)?;
            on_before_cas_bind()?;
            let _ref_guard = prepared.reserve(&self.conn, &basis)?;

            // A concurrent copy of this request can win during snapshot construction.
            let tx = self
                .conn
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            let now_ms = clock();
            let caller = authenticate_caller_in_conn(&tx, service_token)?;
            if let Some(view) =
                replay_lease_receipt(&tx, &caller.service_id, request_id, &req_digest, now_ms)?
            {
                tx.commit()?;
                return Ok(Some(view));
            }
            let cancelled: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM qiao_events WHERE kind='run_cancelled')",
                [],
                |r| r.get(0),
            )?;
            ensure!(!cancelled, "run is cancelled");
            ensure!(
                !has_approval_or_applying(&tx)?,
                "run is approved or applying"
            );

            let Some((ready_id, current_attempt)) =
                crate::inbox::next_ready(&tx, &caller.service_id)?
            else {
                tx.commit()?;
                continue;
            };
            if ready_id != task_id
                || current_attempt != basis.attempt
                || Basis::read(&tx, task_id, current_attempt, &caller.service_id)? != basis
            {
                tx.commit()?;
                continue;
            }
            let contract_now = &basis.contract;
            caller.require_stage(contract_now)?;
            let snapshot_id = prepared.insert(&tx, &basis)?;
            bind_active_guidance_to_snapshot(&tx, task_id, current_attempt, snapshot_id)?;

            let raw_claim_token = new_v5_claim_token()?;
            let (_, lease_ttl, max_wall, requested_model) =
                load_service_lease_params(&tx, &caller.service_id, task_id)?;
            let expires_at_ms = lease_ttl.map(|s| now_ms + i64::from(s) * 1000);
            let deadline_at_ms = max_wall.map(|s| now_ms + i64::from(s) * 1000);
            let expires_at_ms = match (expires_at_ms, deadline_at_ms) {
                (Some(e), Some(d)) => Some(e.min(d)),
                (e, _) => e,
            };

            tx.execute(
                "UPDATE qiao_claim_leases SET active=0 WHERE task_id=?1 AND active=1",
                [task_id],
            )?;
            tx.execute(
                "INSERT INTO qiao_claim_leases(
                    task_id, attempt, executor_service, snapshot_id, token_hash,
                    heartbeat_owner, host_session_ref, requested_model, selected_model, selection_status,
                    claimed_at_ms, heartbeat_at_ms, expires_at_ms, deadline_at_ms, active
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, NULL, 'unverified', ?9, ?9, ?10, ?11, 1)",
                params![
                    task_id,
                    current_attempt,
                    caller.service_id,
                    snapshot_id,
                    sha256_hex(raw_claim_token.as_bytes()),
                    caller.service.adapter.heartbeat_owner.as_str(),
                    host_session_ref,
                    requested_model,
                    now_ms,
                    expires_at_ms,
                    deadline_at_ms,
                ],
            )?;
            let claim_seq = tx.last_insert_rowid();
            record_snapshot_delivery(&tx, snapshot_id, claim_seq, now_ms)?;
            tx.execute(
                "UPDATE inbox_tasks SET status='claimed', token=?2 WHERE id=?1",
                params![task_id, raw_claim_token],
            )?;

            let view = ClaimedLeaseView {
                task_id,
                attempt: current_attempt,
                claim_seq,
                token: raw_claim_token,
                snapshot_id,
                input_version: contract_now.current_input_version,
                instruction: prepared.instruction,
                required_role: contract_now.required_role,
                required_output: contract_now.required_output,
                requested_model,
                expires_at_ms,
                deadline_at_ms,
                lease_active: true,
            };
            tx.execute(
                "INSERT INTO qiao_idempotency_keys(
                    actor_service, request_id, op_kind, payload_digest, claim_seq_ref, response_json, created_at_ms
                 ) VALUES (?1, ?2, 'claim', ?3, ?4, ?5, ?6)",
                params![
                    caller.service_id,
                    request_id,
                    req_digest,
                    claim_seq,
                    serde_json::to_string(&Some(&view))?,
                    now_ms,
                ],
            )?;
            tx.commit()?;
            return Ok(Some(view));
        }

        bail!("claim_cas_conflict: task input concurrently changed repeatedly; retry claim")
    }

    /// Renew lease via `verify_live_claim`, clamping `expires_at_ms <= deadline_at_ms`.
    pub fn heartbeat_claim_at(
        &mut self,
        service_token: &str,
        task_id: i64,
        claim_seq: i64,
        claim_token: &str,
        selected_model: Option<&str>,
        selection_status: Option<ModelSelectionStatus>,
        clock: impl Fn() -> i64,
    ) -> Result<HeartbeatReply> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now_ms = clock();
        let (caller, live) = verify_live_claim(
            &tx,
            now_ms,
            service_token,
            task_id,
            claim_seq,
            claim_token,
        )?;
        if selection_status == Some(ModelSelectionStatus::Unavailable) {
            // Adapter explicitly reported requested tier/model is unavailable: fail rather than silently downgrade.
            tx.execute(
                "UPDATE qiao_claim_leases SET active=0, selected_model=?2, selection_status='unavailable'
                 WHERE claim_seq=?1",
                params![claim_seq, selected_model],
            )?;
            tx.execute(
                "UPDATE inbox_tasks SET status='failed', result='requested model or UI tier is unavailable on host'
                 WHERE id=?1",
                [task_id],
            )?;
            crate::inbox::block_descendants_pub(&tx, task_id)?;
            tx.commit()?;
            bail!("requested model or UI tier is unavailable on host");
        }

        let new_expires = match (caller.service.adapter.lease_ttl_secs, live.deadline_at_ms) {
            (Some(ttl), Some(dl)) => Some((now_ms + i64::from(ttl) * 1000).min(dl)),
            (Some(ttl), None) => Some(now_ms + i64::from(ttl) * 1000),
            (None, _) => None,
        };
        let eff_status = selection_status.unwrap_or(match caller.service.adapter.model_control {
            crate::contracts::ModelControl::HostManaged => ModelSelectionStatus::HostManaged,
            _ if selected_model.is_some() => ModelSelectionStatus::Confirmed,
            _ => ModelSelectionStatus::Unverified,
        });
        tx.execute(
            "UPDATE qiao_claim_leases
             SET heartbeat_at_ms=?2,
                 expires_at_ms=?3,
                 selected_model=COALESCE(?4, selected_model),
                 selection_status=?5
             WHERE claim_seq=?1",
            params![
                claim_seq,
                now_ms,
                new_expires,
                selected_model,
                eff_status.as_str(),
            ],
        )?;

        let pending_guidance: Vec<InFlightGuidanceItem> = {
            let mut stmt = tx.prepare(
                "SELECT g.guidance_id, g.content
                 FROM qiao_guidance_deliveries d
                 JOIN qiao_guidance g ON g.guidance_id = d.guidance_id
                 WHERE d.claim_seq=?1 AND d.status IN ('pending','delivered')
                 ORDER BY g.guidance_id",
            )?;
            stmt.query_map([claim_seq], |r| {
                Ok(InFlightGuidanceItem {
                    guidance_id: r.get(0)?,
                    content: r.get(1)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?
        };
        for item in &pending_guidance {
            tx.execute(
                "UPDATE qiao_guidance_deliveries SET status='delivered', delivered_at_ms=?3
                 WHERE guidance_id=?1 AND claim_seq=?2 AND status='pending'",
                params![item.guidance_id, claim_seq, now_ms],
            )?;
        }
        tx.commit()?;
        Ok(HeartbeatReply {
            claim_seq,
            expires_at_ms: new_expires,
            deadline_at_ms: live.deadline_at_ms,
            selection_status: eff_status,
            pending_guidance,
        })
    }

    /// Controlled cross-service takeover with `task_rev` CAS, atomic budget deduction and `NativeLineage` check.
    #[allow(clippy::too_many_arguments)]
    pub fn takeover_task_at(
        &mut self,
        service_token: &str,
        request_id: &str,
        task_id: i64,
        expected_attempt: u32,
        expected_task_rev: i64,
        base_mode: TakeoverBaseMode,
        reason: &str,
        clock: impl Fn() -> i64,
        native_check: impl FnOnce(&NativeLineage) -> Result<ProcessCheck>,
    ) -> Result<ClaimedLeaseView> {
        validate_text(request_id, "request_id")?;
        validate_text(reason, "takeover reason")?;
        let req_digest = sha256_hex(
            serde_json::to_vec(&json!({
                "op": "takeover",
                "task_id": task_id,
                "expected_attempt": expected_attempt,
                "expected_task_rev": expected_task_rev,
                "base_mode": base_mode,
                "reason": reason,
            }))?
            .as_slice(),
        );

        // Authorize before examining this task's Git inputs. Repeat auth, eligibility and the
        // entire input CAS under the writer; the expensive scan/merge is between transactions.
        let (basis, policy) = {
            let read = self.conn.unchecked_transaction()?;
            let caller = authenticate_caller_in_conn(&read, service_token)?;
            if let Some(view) =
                replay_lease_receipt(&read, &caller.service_id, request_id, &req_digest, clock())?
            {
                read.commit()?;
                return Ok(view);
            }
            let contract = load_task_contract(&read, task_id)?;
            ensure!(
                !crate::node_placement::locally_excluded(&read)?.contains(&task_id),
                "task placement excludes local takeover"
            );
            let perm = EffectivePermission {
                service: &caller.service,
                grant: &caller.grant,
                credential_active: true,
            };
            ensure!(
                perm.can_takeover(&contract),
                "service {} is not permitted to take over task {}",
                caller.service_id,
                task_id
            );
            let (status, current): (String, u32) = read.query_row(
                "SELECT status,(SELECT COUNT(*)+1 FROM qiao_attempts WHERE task_id=?1) FROM inbox_tasks WHERE id=?1",
                [task_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
            ensure!(
                contract.task_rev == expected_task_rev && current == expected_attempt,
                "cas_conflict: stale takeover expectation"
            );
            let cancelled: bool = read.query_row(
                "SELECT EXISTS(SELECT 1 FROM qiao_events WHERE kind='run_cancelled')",
                [],
                |r| r.get(0),
            )?;
            ensure!(
                !cancelled && !has_approval_or_applying(&read)?,
                "run cannot be taken over"
            );
            enforce_and_check_budget_in_tx(
                &read,
                &caller.service_id,
                "takeover",
                caller.grant.intervention_budget.max_takeovers,
                caller.grant.intervention_budget.cooldown_secs,
                clock(),
            )?;
            let target_attempt = match status.as_str() {
                "queued" => {
                    let unmet: bool = read.query_row("SELECT EXISTS(SELECT 1 FROM qiao_deps d JOIN inbox_tasks p ON p.id=d.parent_id WHERE d.child_id=?1 AND p.status<>'completed')",[task_id],|r|r.get(0))?;
                    ensure!(
                        !unmet,
                        "cannot take over queued task whose dependencies are incomplete"
                    );
                    current
                }
                "claimed" => {
                    let adapter_raw: String = read.query_row(
                        "SELECT s.adapter_json FROM inbox_tasks t JOIN qiao_run_services s ON s.service_id=t.agent WHERE t.id=?1",
                        [task_id], |r| r.get(0),
                    )?;
                    let adapter: crate::contracts::AdapterBinding =
                        serde_json::from_str(&adapter_raw)?;
                    if !matches!(
                        adapter.transport,
                        TransportKind::NativeCli | TransportKind::DesktopApp | TransportKind::Builtin
                    ) {
                        let expired: bool = read.query_row(
                            "SELECT EXISTS(SELECT 1 FROM qiao_claim_leases WHERE task_id=?1 AND active=1
                             AND (expires_at_ms<=?2 OR deadline_at_ms<=?2))", params![task_id, clock()], |r| r.get(0),
                        )?;
                        ensure!(
                            expired,
                            "cannot take over an active external claim whose lease has not expired"
                        );
                    }
                    current.checked_add(1).context("attempt overflow")?
                }
                "failed" => current.checked_add(1).context("attempt overflow")?,
                other => bail!("task in status {other} cannot be taken over"),
            };
            let basis = Basis::read(&read, task_id, target_attempt, &caller.service_id)?;
            let policy = ExportPolicy::load(&read, basis.policy_id)?;
            read.commit()?;
            (basis, policy)
        };
        let prepared = Prepared::build(&self.conn, &basis, &policy, false)?;
        ensure!(
            prepared.tree.is_none() || base_mode != TakeoverBaseMode::FromFailedWorktree,
            "snapshot takeover requires a pinned Git commit, not a mutable failed worktree"
        );
        let _ref_guard = prepared.reserve(&self.conn, &basis)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now_ms = clock();
        let caller = authenticate_caller_in_conn(&tx, service_token)?;
        if let Some(view) =
            replay_lease_receipt(&tx, &caller.service_id, request_id, &req_digest, now_ms)?
        {
            tx.commit()?;
            return Ok(view);
        }
        let cancelled: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM qiao_events WHERE kind='run_cancelled')",
            [],
            |r| r.get(0),
        )?;
        ensure!(!cancelled, "run is cancelled");
        ensure!(
            !has_approval_or_applying(&tx)?,
            "run is approved or applying"
        );

        let contract = load_task_contract(&tx, task_id)?;
        ensure!(
            !crate::node_placement::locally_excluded(&tx)?.contains(&task_id),
            "task placement excludes local takeover"
        );
        let perm = EffectivePermission {
            service: &caller.service,
            grant: &caller.grant,
            credential_active: true,
        };
        ensure!(
            perm.can_takeover(&contract),
            "service {} is not permitted to take over task {}",
            caller.service_id,
            task_id
        );

        let (status, prev_agent, cur_attempt): (String, String, u32) = tx.query_row(
            "SELECT status, agent, (SELECT COUNT(*)+1 FROM qiao_attempts WHERE task_id=?1)
             FROM inbox_tasks WHERE id=?1",
            [task_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        ensure!(
            cur_attempt == expected_attempt && contract.task_rev == expected_task_rev,
            "cas_conflict: expected (attempt={}, task_rev={}), actual (attempt={}, task_rev={})",
            expected_attempt,
            expected_task_rev,
            cur_attempt,
            contract.task_rev
        );

        ensure!(
            Basis::read(&tx, task_id, basis.attempt, &caller.service_id)? == basis,
            "cas_conflict: takeover snapshot inputs changed"
        );
        // Enforce intervention budget & cooldown atomically inside the same IMMEDIATE tx.
        enforce_and_check_budget_in_tx(
            &tx,
            &caller.service_id,
            "takeover",
            caller.grant.intervention_budget.max_takeovers,
            caller.grant.intervention_budget.cooldown_secs,
            now_ms,
        )?;

        // Check eligibility of current state & archive prior attempt if needed.
        let new_attempt = match status.as_str() {
            "queued" => {
                // Dependencies must already be met to claim immediately on takeover.
                let unmet: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM qiao_deps d JOIN inbox_tasks p ON p.id=d.parent_id
                                   WHERE d.child_id=?1 AND p.status<>'completed')",
                    [task_id],
                    |r| r.get(0),
                )?;
                ensure!(
                    !unmet,
                    "cannot take over queued task whose dependencies are incomplete"
                );
                cur_attempt
            }
            "failed" => {
                tx.execute(
                    "INSERT INTO qiao_attempts(task_id, number, status, result)
                     SELECT id, ?2, 'failed', result FROM inbox_tasks WHERE id=?1",
                    params![task_id, cur_attempt],
                )?;
                cur_attempt + 1
            }
            "claimed" => {
                let archive_status = if service_uses_local_worker(&tx, &prev_agent)? {
                    verify_and_clear_native_guard_in_tx(&tx, task_id, cur_attempt, native_check)?;
                    "abandoned"
                } else {
                    let lease_times: Option<(Option<i64>, Option<i64>)> = tx
                        .query_row(
                            "SELECT expires_at_ms, deadline_at_ms FROM qiao_claim_leases
                             WHERE task_id=?1 AND active=1",
                            [task_id],
                            |r| Ok((r.get(0)?, r.get(1)?)),
                        )
                        .optional()?;
                    let expired = lease_times.is_some_and(|(exp, dl)| {
                        exp.is_some_and(|e| e <= now_ms) || dl.is_some_and(|d| d <= now_ms)
                    });
                    ensure!(
                        expired,
                        "cannot take over an active external claim whose lease has not expired"
                    );
                    "lease_expired"
                };
                tx.execute(
                    "UPDATE qiao_claim_leases SET active=0 WHERE task_id=?1 AND active=1",
                    [task_id],
                )?;
                tx.execute(
                    "INSERT INTO qiao_attempts(task_id, number, status, result)
                     SELECT id, ?2, ?3, result FROM inbox_tasks WHERE id=?1",
                    params![task_id, cur_attempt, archive_status],
                )?;
                cur_attempt + 1
            }
            other => bail!("task in status {other} cannot be taken over"),
        };

        let new_task_rev = contract.task_rev + 1;
        tx.execute(
            "UPDATE qiao_task_contracts SET task_rev=?2 WHERE task_id=?1",
            params![task_id, new_task_rev],
        )?;

        ensure!(
            new_attempt == basis.attempt,
            "cas_conflict: takeover attempt changed"
        );
        let snapshot_id = prepared.insert(&tx, &basis)?;
        bind_active_guidance_to_snapshot(&tx, task_id, new_attempt, snapshot_id)?;

        let raw_claim_token = new_v5_claim_token()?;
        let (_, lease_ttl, max_wall, requested_model) =
            load_service_lease_params(&tx, &caller.service_id, task_id)?;
        let expires_at_ms = lease_ttl.map(|s| now_ms + i64::from(s) * 1000);
        let deadline_at_ms = max_wall.map(|s| now_ms + i64::from(s) * 1000);
        let expires_at_ms = match (expires_at_ms, deadline_at_ms) {
            (Some(e), Some(d)) => Some(e.min(d)),
            (e, _) => e,
        };

        tx.execute(
            "INSERT INTO qiao_claim_leases(
                task_id, attempt, executor_service, snapshot_id, token_hash,
                heartbeat_owner, host_session_ref, requested_model, selected_model, selection_status,
                claimed_at_ms, heartbeat_at_ms, expires_at_ms, deadline_at_ms, active
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, ?7, NULL, 'unverified', ?8, ?8, ?9, ?10, 1)",
            params![
                task_id,
                new_attempt,
                caller.service_id,
                snapshot_id,
                sha256_hex(raw_claim_token.as_bytes()),
                caller.service.adapter.heartbeat_owner.as_str(),
                requested_model,
                now_ms,
                expires_at_ms,
                deadline_at_ms,
            ],
        )?;
        let claim_seq = tx.last_insert_rowid();
        record_snapshot_delivery(&tx, snapshot_id, claim_seq, now_ms)?;

        tx.execute(
            "UPDATE inbox_tasks SET agent=?2, status='claimed', token=?3, result=NULL WHERE id=?1",
            params![task_id, caller.service_id, raw_claim_token],
        )?;
        // Refresh blocked descendants back to queued; NEXT_READY_TASK still requires p.status='completed',
        // so downstream tasks cannot be claimed until this taken-over task reaches 'completed' (F7).
        crate::retry::refresh_blocked(&tx, task_id)?;

        tx.execute(
            "INSERT INTO qiao_interventions(
                task_id, attempt, task_rev_after, actor_service, grant_seq, kind,
                from_agent, to_agent, base_mode, claim_seq_issued, reason, created_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, 'takeover', ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                task_id,
                new_attempt,
                new_task_rev,
                caller.service_id,
                caller.grant_seq,
                prev_agent,
                caller.service_id,
                base_mode.as_str(),
                claim_seq,
                reason,
                now_ms,
            ],
        )?;
        tx.execute(
            "INSERT INTO qiao_events(task_id, kind, status) VALUES (?1, 'task_taken_over', 'claimed')",
            [task_id],
        )?;

        let view = ClaimedLeaseView {
            task_id,
            attempt: new_attempt,
            claim_seq,
            token: raw_claim_token,
            snapshot_id,
            input_version: contract.current_input_version,
            instruction: prepared.instruction,
            required_role: contract.required_role,
            required_output: contract.required_output,
            requested_model,
            expires_at_ms,
            deadline_at_ms,
            lease_active: true,
        };
        tx.execute(
            "INSERT INTO qiao_idempotency_keys(
                actor_service, request_id, op_kind, payload_digest, claim_seq_ref, response_json, created_at_ms
             ) VALUES (?1, ?2, 'takeover', ?3, ?4, ?5, ?6)",
            params![
                caller.service_id,
                request_id,
                req_digest,
                claim_seq,
                serde_json::to_string(&view)?,
                now_ms,
            ],
        )?;
        tx.commit()?;
        Ok(view)
    }

    /// Two-phase submission with pre-Phase-A payload persistence, single-executor lock,
    /// terminal receipt replay and atomic `active_exec_gen` Phase C verification (Errata 1, 2, 3).
    #[allow(clippy::too_many_arguments)]
    pub fn submit_with_recovery(
        &mut self,
        db_path: &Path,
        service_token: &str,
        task_id: i64,
        claim_seq: i64,
        claim_token: &str,
        submission_id: &str,
        output_format: OutputFormat,
        raw_payload: &[u8],
        clock: impl Fn() -> i64,
        materialize_phase_b: impl FnOnce(i64, i64, &[u8]) -> Result<Materialization>,
    ) -> Result<SubmissionResult> {
        validate_text(submission_id, "submission_id")?;
        let presented_digest = sha256_hex(raw_payload);

        // Authenticate first, including for terminal receipts whose lease is no longer live.
        let replay = |conn: &Connection| -> Result<Option<SubmissionResult>> {
            let caller = authenticate_caller_in_conn(conn, service_token)?;
            let row: Option<(i64, i64, i64, String)> = conn
                .query_row(
                    "SELECT submission_seq, claim_seq, task_id, payload_digest
                 FROM qiao_submissions WHERE submission_id=?1",
                [submission_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            ).optional()?;
            let Some((seq, stored_claim, stored_task, digest)) = row else { return Ok(None) };
            ensure!(stored_claim == claim_seq && stored_task == task_id,
                "submission_id belongs to a different claim or service");
            verify_claim_owner(conn, task_id, stored_claim, &caller, claim_token)?;
            ensure!(
                digest == presented_digest,
                "idempotency_conflict: submission_id reused with different payload"
            );
            let progress = submission_progress(conn, seq)?;
            if let SubmissionResult::Processing {
                active_exec_gen, ..
            } = progress
                && let Some(_idle_guard) = try_submission_exec_lock(db_path, seq, active_exec_gen)?
            {
                // The executor could have finished or been fenced between the read and the lock.
                let current = submission_progress(conn, seq)?;
                ensure!(
                    current != progress,
                    "submission {submission_id} was interrupted in preparing state; call recover_submission"
                );
                return Ok(Some(current));
            }
            Ok(Some(progress))
        };
        if let Some(receipt) = replay(&self.conn)? {
            return Ok(receipt);
        }

        // --- Entry Branch 2: New submission ---
        // Erratum 3: Write raw payload to `<db>.driver/submissions/p-<nonce>.payload` BEFORE Phase A!
        let (payload_relpath, payload_digest) = persist_raw_payload_outside_tx(db_path, raw_payload)?;

        // Phase A: Short IMMEDIATE transaction to validate live claim and allocate `submission_seq`.
        let (submission_seq, attempt, snapshot_id, run_uuid, base_commit_oid) = {
            let tx = self
                .conn
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            // Another submitter may have won Phase A while this payload was being persisted.
            // Only its nonce is bound; replay outside the transaction rather than running B twice.
            if tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM qiao_submissions WHERE submission_id=?1)",
                [submission_id],
                |r| r.get::<_, bool>(0),
            )? {
                tx.commit()?;
                return replay(&self.conn)?.context("missing submission after Phase A race");
            }
            let now_ms = clock();
            let (caller, live) = verify_live_claim(
                &tx,
                now_ms,
                service_token,
                task_id,
                claim_seq,
                claim_token,
            )?;
            ensure!(
                caller
                    .service
                    .capability
                    .supported_outputs
                    .contains(&output_format),
                "service {} does not support output format {:?}",
                caller.service_id,
                output_format
            );
            match live.contract.required_output {
                RequiredOutput::GitCandidate => ensure!(
                    matches!(output_format, OutputFormat::GitPatch | OutputFormat::GitWorktree),
                    "task requires a Git candidate output"
                ),
                RequiredOutput::DispatchPlan => ensure!(
                    output_format == OutputFormat::DispatchPlan,
                    "task requires a dispatch_plan output"
                ),
                RequiredOutput::Text => ensure!(
                    output_format == OutputFormat::Text,
                    "task requires text output"
                ),
            }
            tx.execute(
                "INSERT INTO qiao_submissions(
                    submission_id, claim_seq, task_id, attempt, payload_digest,
                    payload_relpath, active_exec_gen, state, updated_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 1, 'preparing', ?7)",
                params![
                    submission_id,
                    claim_seq,
                    task_id,
                    live.attempt,
                    payload_digest,
                    payload_relpath,
                    now_ms,
                ],
            )?;
            let sub_seq = tx.last_insert_rowid();
            let run_uuid: String =
                tx.query_row("SELECT run_uuid FROM qiao_run_meta WHERE singleton=1", [], |r| {
                    r.get(0)
                })?;
            let base_oid: Option<String> = tx.query_row(
                "SELECT base_commit_oid FROM qiao_input_snapshots WHERE snapshot_id=?1",
                [live.snapshot_id],
                |r| r.get(0),
            )?;
            tx.commit()?;
            (sub_seq, live.attempt, live.snapshot_id, run_uuid, base_oid)
        };

        let exec_gen = 1_i64;
        let exec_guard = try_submission_exec_lock(db_path, submission_seq, exec_gen)?;
        // A committed before we could acquire the lock. Recovery could already own this
        // generation, have advanced it, or even have finalized; never start stale Phase B.
        let progress = submission_progress(&self.conn, submission_seq)?;
        if exec_guard.is_none()
            || !matches!(progress, SubmissionResult::Processing { active_exec_gen, .. } if active_exec_gen == exec_gen)
        {
            return Ok(progress);
        }

        // Phase B: Materialize/validate outside SQLite write lock.
        let phase_b_outcome = materialize_phase_b(submission_seq, exec_gen, raw_payload)?;
        match phase_b_outcome {
            Ok(candidate) => {
                let marker = MarkerRecord {
                    run_uuid,
                    task_id,
                    attempt,
                    claim_seq,
                    submission_seq,
                    exec_gen,
                    snapshot_id,
                    base_commit_oid,
                    candidate_commit_oid: candidate.candidate_commit_oid.clone(),
                    materialized_result: candidate.result_text.clone(),
                };
                write_atomic_marker(db_path, &marker)?;
                self.finalize_phase_c(
                    service_token,
                    task_id,
                    claim_seq,
                    claim_token,
                    submission_seq,
                    exec_gen,
                    &marker,
                    clock,
                )
            }
            Err(reason) => self.reject_submission(
                service_token,
                task_id,
                claim_seq,
                claim_token,
                submission_seq,
                exec_gen,
                reason,
                false,
                clock,
            ),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn reject_submission(
        &mut self,
        service_token: &str,
        task_id: i64,
        claim_seq: i64,
        claim_token: &str,
        submission_seq: i64,
        exec_gen: i64,
        reason: String,
        fail_task: bool,
        clock: impl Fn() -> i64,
    ) -> Result<SubmissionResult> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now_ms = clock();
        verify_live_claim(&tx, now_ms, service_token, task_id, claim_seq, claim_token)?;
        if fail_task {
            tx.execute(
                "UPDATE inbox_tasks SET status='failed',result=?2 WHERE id=?1",
                params![task_id, reason],
            )?;
            tx.execute(
                "UPDATE qiao_claim_leases SET active=0 WHERE claim_seq=?1",
                [claim_seq],
            )?;
            crate::inbox::block_descendants_pub(&tx, task_id)?;
        }
        let outcome = SubmissionResult::Rejected {
            submission_seq,
            reason,
        };
        let changed = tx.execute(
            "UPDATE qiao_submissions SET state='rejected', outcome_json=?3, updated_at_ms=?4
             WHERE submission_seq=?1 AND state='preparing' AND active_exec_gen=?2
               AND task_id=?5 AND claim_seq=?6",
            params![
                submission_seq,
                exec_gen,
                serde_json::to_string(&outcome)?,
                now_ms,
                task_id,
                claim_seq
            ],
        )?;
        ensure!(
            changed == 1,
            "stale_exec_gen: submission changed before rejection"
        );
        tx.commit()?;
        Ok(outcome)
    }

    /// Erratum 2: Phase C verifies `verify_live_claim(...) AND state == 'preparing' AND active_exec_gen == exec_gen`
    /// in the SAME single short IMMEDIATE transaction that publishes the candidate.
    #[allow(clippy::too_many_arguments)]
    pub fn finalize_phase_c(
        &mut self,
        service_token: &str,
        task_id: i64,
        claim_seq: i64,
        claim_token: &str,
        submission_seq: i64,
        exec_gen: i64,
        marker: &MarkerRecord,
        clock: impl Fn() -> i64,
    ) -> Result<SubmissionResult> {
        // Verify materialized objects against the frozen claim before the publication transaction.
        let contract_capture = if let Some(gate) = self.contract_gate(task_id)? {
            let read = self.conn.unchecked_transaction()?;
            verify_live_claim(
                &read,
                clock(),
                service_token,
                task_id,
                claim_seq,
                claim_token,
            )?;
            ensure!(
                task_id == marker.task_id
                    && claim_seq == marker.claim_seq
                    && marker_matches_submission(&read, submission_seq, exec_gen, marker)?,
                "marker does not match the submission, execution generation or snapshot"
            );
            read.commit()?;
            let base = marker
                .base_commit_oid
                .as_deref()
                .context("missing contract input")?;
            let commit = marker
                .candidate_commit_oid
                .as_deref()
                .context("missing contract candidate")?;
            if !crate::contract_gate::verified_capture(&self.conn, task_id, commit, Some(base))?
                && let Err(error) =
                    gate.verify(self, task_id, claim_token, base, commit, |tree, argv| {
                        crate::contract_gate::service_red_exit(tree, argv, || {
                            self.claim_should_stop(task_id, claim_token)
                        })
                    })
            {
                return self.reject_submission(
                    service_token,
                    task_id,
                    claim_seq,
                    claim_token,
                    submission_seq,
                    exec_gen,
                    format!("{error:#}"),
                    true,
                    clock,
                );
            }
            Some((base, commit))
        } else {
            None
        };
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now_ms = clock();
        let (state, active_gen): (String, i64) = tx.query_row(
            "SELECT state, active_exec_gen FROM qiao_submissions WHERE submission_seq=?1",
            [submission_seq],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        ensure!(
            state == "preparing" && active_gen == exec_gen,
            "stale_exec_gen: expected (preparing, gen={}), actual ({}, gen={})",
            exec_gen,
            state,
            active_gen
        );
        ensure!(
            task_id == marker.task_id
                && claim_seq == marker.claim_seq
                && marker_matches_submission(&tx, submission_seq, exec_gen, marker)?,
            "marker does not match the submission, execution generation or snapshot"
        );

        let live_check = verify_live_claim(
            &tx,
            now_ms,
            service_token,
            task_id,
            claim_seq,
            claim_token,
        );
        let (_, live) = match live_check {
            Ok(ok) => ok,
            Err(stale_err) => {
                // A bad caller/claim token cannot orphan somebody else's preparing receipt.
                let caller = authenticate_caller_in_conn(&tx, service_token)?;
                verify_claim_owner(&tx, task_id, claim_seq, &caller, claim_token)?;
                tx.execute(
                    "UPDATE qiao_submissions SET state='orphaned_stale', updated_at_ms=?2
                     WHERE submission_seq=?1 AND state='preparing' AND active_exec_gen=?3",
                    params![submission_seq, now_ms, exec_gen],
                )?;
                tx.commit()?;
                return Err(stale_err.context("phase_c_rejected_stale_claim"));
            }
        };

        let raw_claim_in_inbox: String = tx.query_row(
            "SELECT token FROM inbox_tasks WHERE id=?1",
            [task_id],
            |r| r.get(0),
        )?;
        let mut result = marker.materialized_result.clone();
        if live.contract.required_role == TaskRole::Review {
            match crate::review_loop::ReviewVerdict::parse(&result) {
                Ok(verdict) if marker.candidate_commit_oid.is_none() => {
                    result = serde_json::to_string(&verdict)?;
                    crate::review_loop::record_verdict(&tx, task_id, &verdict)?;
                }
                invalid => {
                    let reason = invalid.err().map_or_else(
                        || "review cannot deliver code".to_owned(),
                        |e| e.to_string(),
                    );
                    tx.rollback()?;
                    return self.reject_submission(
                        service_token,
                        task_id,
                        claim_seq,
                        claim_token,
                        submission_seq,
                        exec_gen,
                        reason,
                        false,
                        clock,
                    );
                }
            }
        }
        crate::dispatch::expand(&tx, task_id, &raw_claim_in_inbox, &result)?;

        let outcome = SubmissionResult::Committed {
            submission_seq,
            task_id,
            attempt: live.attempt,
            candidate_commit_oid: marker.candidate_commit_oid.clone(),
            result: result.clone(),
        };
        let updated = tx.execute(
            "UPDATE qiao_submissions
             SET state='committed', candidate_commit_oid=?3, outcome_json=?4, updated_at_ms=?5
             WHERE submission_seq=?1 AND state='preparing' AND active_exec_gen=?2",
            params![
                submission_seq,
                exec_gen,
                marker.candidate_commit_oid,
                serde_json::to_string(&outcome)?,
                now_ms,
            ],
        )?;
        ensure!(updated == 1, "concurrent submission state transition");

        tx.execute(
            "UPDATE qiao_claim_leases SET active=0 WHERE claim_seq=?1",
            [claim_seq],
        )?;
        tx.execute(
            "UPDATE inbox_tasks SET status='completed', result=?2 WHERE id=?1 AND status='claimed'",
            params![task_id, result],
        )?;
        if let Some((base, commit)) = contract_capture {
            crate::contract_gate::publish(&tx, task_id, commit, Some(base))?;
        }
        maybe_publish_review_candidate_in_tx(&tx, task_id, &result, now_ms, true)?;
        tx.commit()?;
        Ok(outcome)
    }

    /// Recover an allocated submission (F5 windows 2–4). In window 1 there is no row:
    /// retry submit with a new nonce; never adopt an unbound payload by scanning the directory.
    #[allow(clippy::too_many_arguments)]
    pub fn recover_submission(
        &mut self,
        db_path: &Path,
        service_token: &str,
        submission_id: &str,
        claim_token: &str,
        clock: impl Fn() -> i64,
        verify_existing_marker: impl FnOnce(&MarkerRecord) -> Result<bool>,
        rematerialize_from_payload: impl FnOnce(i64, i64, &[u8]) -> Result<Materialization>,
    ) -> Result<SubmissionResult> {
        let caller = authenticate_caller_in_conn(&self.conn, service_token)?;
        let (sub_seq, claim_seq, task_id, attempt, payload_digest, payload_relpath): (
            i64,
            i64,
            i64,
            u32,
            String,
            String,
        ) = self.conn.query_row(
            "SELECT submission_seq, claim_seq, task_id, attempt, payload_digest, payload_relpath
             FROM qiao_submissions WHERE submission_id=?1",
            [submission_id],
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
        )?;
        verify_claim_owner(&self.conn, task_id, claim_seq, &caller, claim_token)?;
        let initial = submission_progress(&self.conn, sub_seq)?;
        if !matches!(initial, SubmissionResult::Processing { .. }) {
            return Ok(initial);
        }
        let Some(_recover_guard) = try_submission_recover_lock(db_path, sub_seq)? else {
            return Ok(initial);
        };
        let current = submission_progress(&self.conn, sub_seq)?;
        let SubmissionResult::Processing {
            active_exec_gen: gen_now,
            ..
        } = current
        else {
            return Ok(current);
        };
        // Hold, don't just probe, the old lock until C commits or the generation CAS fences it.
        let Some(prior_exec_guard) = try_submission_exec_lock(db_path, sub_seq, gen_now)? else {
            return Ok(current);
        };
        let locked = submission_progress(&self.conn, sub_seq)?;
        if locked != current {
            return Ok(locked); // the original executor finished before we acquired its lock
        }

        // Window 4: after marker rename, before C. A verified current marker needs only C.
        if let Some(marker) = read_marker_if_present(db_path, sub_seq, gen_now)?
            && marker_matches_submission(&self.conn, sub_seq, gen_now, &marker)?
            && verify_existing_marker(&marker)?
        {
            return self.finalize_phase_c(
                service_token,
                task_id,
                claim_seq,
                claim_token,
                sub_seq,
                gen_now,
                &marker,
                clock,
            );
        }

        // Only deterministic submitted payloads enter this recovery protocol. Native workers
        // and the builtin integrator retain their separate NativeLineage semantics.
        ensure!(
            !matches!(
                caller.service.adapter.transport,
                TransportKind::NativeCli | TransportKind::DesktopApp | TransportKind::Builtin
            ),
            "local attempts cannot re-materialize external payloads"
        );
        // Windows 2 and 3: no usable marker. Fence the old generation before rebuilding.
        let new_gen = gen_now
            .checked_add(1)
            .context("submission execution generation overflow")?;
        // Reserve the new lock before making this generation visible to other callers.
        let _exec_guard = try_submission_exec_lock(db_path, sub_seq, new_gen)?
            .context("new generation execution lock contended")?;
        let (run_uuid, snapshot_id, base_oid) = {
            let tx = self
                .conn
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            let now_ms = clock();
            verify_live_claim(&tx, now_ms, service_token, task_id, claim_seq, claim_token)?;
            let changed = tx.execute(
                "UPDATE qiao_submissions SET active_exec_gen=?2, updated_at_ms=?3
                 WHERE submission_seq=?1 AND state='preparing' AND active_exec_gen=?4",
                params![sub_seq, new_gen, now_ms, gen_now],
            )?;
            ensure!(changed == 1, "concurrent generation advance");
            let run_uuid: String =
                tx.query_row("SELECT run_uuid FROM qiao_run_meta WHERE singleton=1", [], |r| {
                    r.get(0)
                })?;
            let snap_id: i64 = tx.query_row(
                "SELECT snapshot_id FROM qiao_claim_leases WHERE claim_seq=?1",
                [claim_seq],
                |r| r.get(0),
            )?;
            let base_oid: Option<String> = tx.query_row(
                "SELECT base_commit_oid FROM qiao_input_snapshots WHERE snapshot_id=?1",
                [snap_id],
                |r| r.get(0),
            )?;
            tx.commit()?;
            (run_uuid, snap_id, base_oid)
        };
        drop(prior_exec_guard); // delayed gen-N executors must now fail their generation check

        let payload_path = control_dir(db_path)?.join(&payload_relpath);
        let mut payload_bytes = Vec::new();
        use std::io::Read;
        open_private_regular(&payload_path, OpenOptions::new().read(true))?
            .read_to_end(&mut payload_bytes)?;
        ensure!(
            sha256_hex(&payload_bytes) == payload_digest,
            "persisted submission payload digest mismatch"
        );

        let rebuilt = match rematerialize_from_payload(sub_seq, new_gen, &payload_bytes)? {
            Ok(candidate) => candidate,
            Err(reason) => {
                return self.reject_submission(
                    service_token,
                    task_id,
                    claim_seq,
                    claim_token,
                    sub_seq,
                    new_gen,
                    reason,
                    false,
                    clock,
                );
            }
        };
        let marker = MarkerRecord {
            run_uuid,
            task_id,
            attempt,
            claim_seq,
            submission_seq: sub_seq,
            exec_gen: new_gen,
            snapshot_id,
            base_commit_oid: base_oid,
            candidate_commit_oid: rebuilt.candidate_commit_oid,
            materialized_result: rebuilt.result_text,
        };
        write_atomic_marker(db_path, &marker)?;
        self.finalize_phase_c(
            service_token,
            task_id,
            claim_seq,
            claim_token,
            sub_seq,
            new_gen,
            &marker,
            clock,
        )
    }

    /// Inject guidance with explicit `GuidanceEffectMode` and per-`(guidance_id, claim_seq)` delivery rows (§3.4, F8).
    #[allow(clippy::too_many_arguments)]
    pub fn inject_guidance_at(
        &mut self,
        service_token: &str,
        request_id: &str,
        task_id: i64,
        scope: GuidanceScope,
        effect_mode: GuidanceEffectMode,
        target_attempt: Option<u32>,
        supersedes_id: Option<i64>,
        invalidate_in_flight: bool,
        content: &str,
        clock: impl Fn() -> i64,
    ) -> Result<GuidanceReceipt> {
        validate_text(request_id, "request_id")?;
        validate_text(content, "guidance content")?;
        let req_digest = sha256_hex(
            serde_json::to_vec(&json!({
                "op": "guidance",
                "task_id": task_id,
                "scope": scope,
                "effect_mode": effect_mode,
                "target_attempt": target_attempt,
                "supersedes_id": supersedes_id,
                "invalidate_in_flight": invalidate_in_flight,
                "content": content,
            }))?
            .as_slice(),
        );

        let caller_ro = authenticate_caller_in_conn(&self.conn, service_token)?;
        if let Some((stored_digest, response_json)) = self
            .conn
            .query_row(
                "SELECT payload_digest, response_json
                 FROM qiao_idempotency_keys WHERE actor_service=?1 AND request_id=?2",
                params![caller_ro.service_id, request_id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?
        {
            ensure!(stored_digest == req_digest, "idempotency_conflict");
            return Ok(serde_json::from_str(&response_json)?);
        }

        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now_ms = clock();
        let caller = authenticate_caller_in_conn(&tx, service_token)?;
        let receipt = Self::write_guidance(
            &tx,
            Some(&caller),
            task_id,
            scope,
            effect_mode,
            target_attempt,
            supersedes_id,
            invalidate_in_flight,
            content,
            now_ms,
        )?;
        tx.execute(
            "INSERT INTO qiao_idempotency_keys(
                actor_service, request_id, op_kind, payload_digest, claim_seq_ref, response_json, created_at_ms
             ) VALUES (?1, ?2, 'guidance', ?3, NULL, ?4, ?5)",
            params![
                caller.service_id,
                request_id,
                req_digest,
                serde_json::to_string(&receipt)?,
                now_ms,
            ],
        )?;
        tx.commit()?;
        Ok(receipt)
    }

    /// Operator IPC is local and bound to this run. Service calls still authenticate and check grants.
    pub fn operator_guidance(&mut self, task_id: i64, content: &str) -> Result<GuidanceReceipt> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let receipt = Self::operator_guidance_in_tx(&tx, task_id, None, content)?;
        tx.commit()?;
        Ok(receipt)
    }

    pub(crate) fn operator_guidance_in_tx(
        tx: &Transaction,
        task_id: i64,
        attempt: Option<u32>,
        content: &str,
    ) -> Result<GuidanceReceipt> {
        validate_text(content, "guidance content")?;
        ensure!(
            !tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM qiao_events WHERE kind='run_cancelled')",
                [],
                |r| r.get::<_, bool>(0)
            )?,
            "run cancelled"
        );
        ensure!(
            !crate::inbox::cancellation_requested(tx, task_id)?,
            "task is cancelled"
        );
        let (scope, mode) = if attempt.is_some() {
            (
                GuidanceScope::SingleAttempt,
                GuidanceEffectMode::NextAttempt,
            )
        } else {
            (
                GuidanceScope::Persistent,
                GuidanceEffectMode::SupplementInFlight,
            )
        };
        Self::write_guidance(
            tx,
            None,
            task_id,
            scope,
            mode,
            attempt,
            None,
            false,
            content,
            now_epoch_ms(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn write_guidance(
        tx: &Transaction,
        caller: Option<&AuthenticatedCaller>,
        task_id: i64,
        scope: GuidanceScope,
        effect_mode: GuidanceEffectMode,
        target_attempt: Option<u32>,
        supersedes_id: Option<i64>,
        invalidate_in_flight: bool,
        content: &str,
        now_ms: i64,
    ) -> Result<GuidanceReceipt> {
        ensure!(
            !has_approval_or_applying(tx)?,
            "run is approved or applying"
        );
        let contract = load_task_contract(tx, task_id)?;
        let author = caller.map_or("operator", |c| c.service_id.as_str());
        let permission = caller.map(|c| EffectivePermission {
            service: &c.service,
            grant: &c.grant,
            credential_active: true,
        });
        ensure!(
            permission
                .as_ref()
                .is_none_or(|p| p.can_inject_context(&contract)),
            "service {author} lacks inject_context permission for task {task_id}"
        );
        let (status, assigned_agent): (String, String) = tx.query_row(
            "SELECT status, agent FROM inbox_tasks WHERE id=?1",
            [task_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;

        if let Some(previous) = supersedes_id {
            let local: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM qiao_guidance WHERE guidance_id=?1 AND task_id=?2)",
                params![previous, task_id],
                |r| r.get(0),
            )?;
            ensure!(local, "superseded guidance must belong to the same task");
        }
        let mut new_input_version = contract.current_input_version;
        let mut delivery_claim = None;
        let outcome = match status.as_str() {
            "queued" => {
                new_input_version += 1;
                tx.execute(
                    "UPDATE qiao_task_contracts SET current_input_version=?2, task_rev=task_rev+1 WHERE task_id=?1",
                    params![task_id, new_input_version],
                )?;
                GuidanceDeliveryOutcome::QueuedForNextAttempt
            }
            "claimed" => match effect_mode {
                GuidanceEffectMode::NextAttempt => GuidanceDeliveryOutcome::QueuedForNextAttempt,
                GuidanceEffectMode::SupplementInFlight => {
                    let assigned_steering = tx
                        .query_row(
                            "SELECT capability_json FROM qiao_run_services WHERE service_id=?1",
                            [&assigned_agent],
                            |r| r.get::<_, String>(0),
                        )
                        .optional()?
                        .and_then(|s| serde_json::from_str::<ServiceCapability>(&s).ok())
                        .map(|c| c.live_steering)
                        .unwrap_or_default();
                    let operator_host = caller.is_none()
                        && scope == GuidanceScope::SingleAttempt
                        && contract.required_role == TaskRole::Code
                        && tx.query_row(
                            "SELECT EXISTS(SELECT 1 FROM qiao_run_services WHERE service_id=?1 AND
                         json_extract(adapter_json,'$.transport') IN ('native_cli','desktop_app','mcp_stdio'))",
                            [&assigned_agent],
                            |r| r.get::<_, bool>(0),
                        )?;
                    if (operator_host || assigned_steering != crate::contracts::LiveSteeringSupport::None)
                        && let Some(seq) = tx.query_row(
                            "SELECT claim_seq FROM qiao_claim_leases WHERE task_id=?1 AND active=1
                             AND (?2='persistent' OR ?3 IS NULL OR attempt=?3)",
                            params![task_id, scope.as_str(), target_attempt], |row| row.get(0),
                        ).optional()?
                        && compute_lease_currently_active(tx, seq, now_ms)?
                    {
                        delivery_claim = Some(seq);
                        GuidanceDeliveryOutcome::DeliveredInFlight
                    } else {
                        GuidanceDeliveryOutcome::QueuedForNextAttempt
                    }
                }
                GuidanceEffectMode::HardConstraint => {
                    if invalidate_in_flight {
                        if let Some(caller) = caller {
                            ensure!(
                                permission
                                    .as_ref()
                                    .is_some_and(|p| p.can_inject_action(&contract)),
                                "invalidating an in-flight attempt requires inject_action permission"
                            );
                            enforce_and_check_budget_in_tx(
                                tx,
                                &caller.service_id,
                                "revise",
                                caller.grant.intervention_budget.max_auto_revises,
                                caller.grant.intervention_budget.cooldown_secs,
                                now_ms,
                            )?;
                            tx.execute(
                                "INSERT INTO qiao_interventions(
                                    task_id, attempt, task_rev_after, actor_service, grant_seq, kind, reason, created_at_ms
                                 ) VALUES (?1, (SELECT COUNT(*)+1 FROM qiao_attempts WHERE task_id=?1), ?2, ?3, ?4, 'revise', 'hard_constraint invalidation', ?5)",
                                params![task_id, contract.task_rev + 1, caller.service_id, caller.grant_seq, now_ms],
                            )?;
                        }
                        new_input_version += 1;
                        tx.execute(
                            "UPDATE qiao_task_contracts SET current_input_version=?2, task_rev=task_rev+1 WHERE task_id=?1",
                            params![task_id, new_input_version],
                        )?;
                        GuidanceDeliveryOutcome::QueuedForNextAttempt
                    } else {
                        GuidanceDeliveryOutcome::RequiresReviseOrRetry
                    }
                }
            },
            _ => GuidanceDeliveryOutcome::QueuedForNextAttempt,
        };

        tx.execute(
            "INSERT INTO qiao_guidance(
                task_id, author_service, scope, effect_mode, target_attempt, supersedes_id, content, created_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                task_id,
                author,
                scope.as_str(),
                effect_mode.as_str(),
                target_attempt,
                supersedes_id,
                content,
                now_ms,
            ],
        )?;
        let guidance_id = tx.last_insert_rowid();

        if let Some(active_claim_seq) = delivery_claim {
            tx.execute(
                "INSERT INTO qiao_guidance_deliveries(guidance_id, claim_seq, status)
                 VALUES (?1, ?2, 'pending')",
                params![guidance_id, active_claim_seq],
            )?;
        }
        if caller.is_none() {
            tx.execute(
                "INSERT INTO qiao_events(task_id,kind,status) VALUES(?1,'guidance_injected',?2)",
                params![task_id, status],
            )?;
        }

        Ok(GuidanceReceipt {
            guidance_id,
            task_id,
            input_version: new_input_version,
            outcome,
        })
    }

    /// Acknowledge in-flight guidance bound strictly to `(guidance_id, claim_seq)` (F8).
    pub fn ack_guidance_delivery_at(
        &mut self,
        service_token: &str,
        task_id: i64,
        claim_seq: i64,
        claim_token: &str,
        guidance_id: i64,
        clock: impl Fn() -> i64,
    ) -> Result<bool> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now_ms = clock();
        let caller = authenticate_caller_in_conn(&tx, service_token)?;
        verify_claim_owner(&tx, task_id, claim_seq, &caller, claim_token)?;
        ensure!(
            compute_lease_currently_active(&tx, claim_seq, now_ms)?,
            "task is not currently claimed under this live lease"
        );
        let contract = load_task_contract(&tx, task_id)?;
        let perm = EffectivePermission {
            service: &caller.service,
            grant: &caller.grant,
            credential_active: true,
        };
        ensure!(
            perm.can_execute_stage(&contract) || perm.can_takeover(&contract),
            "claim has no current execution grant"
        );
        // An unoffered (pending) item is not ackable. Retransmitting a real ACK is a read-only success.
        let changed = tx.execute(
            "UPDATE qiao_guidance_deliveries SET status='acked', acked_at_ms=?3
             WHERE guidance_id=?1 AND claim_seq=?2 AND status='delivered'",
            params![guidance_id, claim_seq, now_ms],
        )?;
        let acked = changed == 1 || tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM qiao_guidance_deliveries WHERE guidance_id=?1 AND claim_seq=?2 AND status='acked')",
            params![guidance_id, claim_seq], |r| r.get::<_, bool>(0),
        )?;
        tx.commit()?;
        Ok(acked)
    }

    pub fn guidance_delivery_status(
        &self,
        guidance_id: i64,
        claim_seq: i64,
    ) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT status FROM qiao_guidance_deliveries WHERE guidance_id=?1 AND claim_seq=?2",
                params![guidance_id, claim_seq],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Select model with optional `expected_task_rev` CAS guard so concurrent callers on the same attempt cannot overwrite each other (F3).
    pub fn select_model_cas(
        &mut self,
        id: i64,
        expected_attempt: u32,
        expected_task_rev: Option<i64>,
        model: Option<&str>,
    ) -> Result<Task> {
        let model_choice = match model {
            Some(m) => ModelChoice::Set(m),
            None => ModelChoice::Default,
        };
        self.select_model_and_effort_cas(
            id,
            expected_attempt,
            expected_task_rev,
            model_choice,
            ReasoningEffortChoice::Inherit,
        )
    }

    /// Select model and/or reasoning effort with optional `expected_task_rev` CAS guard.
    pub fn select_model_and_effort_cas(
        &mut self,
        id: i64,
        expected_attempt: u32,
        expected_task_rev: Option<i64>,
        model: ModelChoice<'_>,
        effort: ReasoningEffortChoice<'_>,
    ) -> Result<Task> {
        ensure!(
            !(matches!(model, ModelChoice::Inherit)
                && matches!(effort, ReasoningEffortChoice::Inherit)),
            "select a model, a reasoning effort, or a default"
        );
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let task = tx
            .query_row(
                "SELECT id,agent,instruction,status,NULL,result FROM inbox_tasks WHERE id=?1",
                [id],
                task_from_row,
            )
            .optional()?
            .context("unknown task id")?;
        let contract = load_task_contract(&tx, id)?;
        if let ReasoningEffortChoice::Set(value) = effort {
            qiao_protocol::validate_agent_reasoning_effort(&task.agent, value)?;
        }
        if let Some(expected_rev) = expected_task_rev {
            ensure!(
                contract.task_rev == expected_rev,
                "cas_conflict: expected task_rev {expected_rev}, actual {}",
                contract.task_rev
            );
        }
        let supports_choice: bool = tx
            .query_row(
                "SELECT COALESCE((SELECT supports_model_choice FROM qiao_run_services WHERE service_id=?1), ?2)",
                params![task.agent, matches!(task.agent.as_str(), "claude" | "codex")],
                |r| r.get(0),
            )?;
        ensure!(
            supports_choice,
            "model or reasoning effort selection requires a task whose service supports model choice"
        );
        ensure!(
            task.status == "queued",
            "model selection requires a queued task"
        );
        let number: u32 = tx.query_row(
            "SELECT COUNT(*)+1 FROM qiao_attempts WHERE task_id=?1",
            [id],
            |r| r.get(0),
        )?;
        ensure!(
            number == expected_attempt,
            "model selection refers to a stale attempt"
        );
        let model_changed = model.apply(&tx, id, number)?;
        let effort_changed = effort.apply(&tx, id, number)?;
        if effort_changed && !model_changed {
            tx.execute(
                "INSERT INTO qiao_events(task_id,kind,status) VALUES (?1,'model_selected','queued')",
                [id],
            )?;
        }
        tx.execute(
            "UPDATE qiao_task_contracts SET task_rev=task_rev+1 WHERE task_id=?1",
            [id],
        )?;
        tx.commit()?;
        Ok(task)
    }

    /// Erratum 4 Phase 1: Validate `review_revision` and record `applying` inside a short SQLite tx
    /// while the caller holds `approve.lock`.
    pub fn begin_approval_in_db(
        &mut self,
        id: i64,
        expect_commit: &str,
        review_revision: i64,
    ) -> Result<ApprovalBeginOutcome> {
        self.begin_delivery_in_db(
            id,
            expect_commit,
            review_revision,
            &Default::default(),
            None,
        )
    }

    pub(crate) fn begin_delivery_in_db(
        &mut self,
        id: i64,
        expect_commit: &str,
        review_revision: i64,
        options: &crate::review::DeliveryOptions,
        delivery: Option<&crate::review::DeliveryReceipt>,
    ) -> Result<ApprovalBeginOutcome> {
        ensure!(
            matches!(expect_commit.len(), 40 | 64)
                && expect_commit
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "expected a full lowercase commit id"
        );
        ensure!(review_revision > 0, "review_revision must be positive");
        let project = self
            .project()?
            .context("approval requires a pinned Git pipeline")?;
        ensure!(
            options.mode != crate::review::DeliveryMode::FfOnly || project.branch.is_some(),
            "ff-only approval requires a pinned branch"
        );
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        if let Some((state, stored_rev, stored_task, stored_commit)) = tx
            .query_row(
                "SELECT state, review_revision, task_id, commit_oid FROM qiao_approval WHERE singleton=1",
                [],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, String>(3)?,
                    ))
                },
            )
            .optional()?
        {
            ensure!(
                stored_task == id && stored_commit == expect_commit && stored_rev == review_revision,
                "approval state already pinned to (task={}, review_revision={}, commit={}); cannot substitute another request",
                stored_task,
                stored_rev,
                stored_commit
            );
            ensure!(crate::review::delivery_options(&tx)? == *options,
                "approval already pinned to different delivery options");
            if state == "approved" {
                tx.commit()?;
                return Ok(ApprovalBeginOutcome::AlreadyApproved);
            }
            // Existing `applying` record: proceed to 3-branch Git recovery under `approve.lock`!
            tx.commit()?;
            return Ok(ApprovalBeginOutcome::Proceed {
                was_applying: true,
                review_revision,
                task_id: id,
                commit_oid: expect_commit.to_owned(),
            });
        }

        Self::validate_delivery_candidate(&tx, id, expect_commit, review_revision, &project)?;
        tx.execute(
            "INSERT INTO qiao_approval(singleton, state, review_revision, task_id, commit_oid)
             VALUES (1, 'applying', ?1, ?2, ?3)",
            params![review_revision, id, expect_commit],
        )?;
        crate::review::pin_delivery_options(&tx, options, delivery)?;
        tx.commit()?;
        Ok(ApprovalBeginOutcome::Proceed {
            was_applying: false,
            review_revision,
            task_id: id,
            commit_oid: expect_commit.to_owned(),
        })
    }

    pub(crate) fn validate_delivery_candidate(
        tx: &Transaction<'_>,
        id: i64,
        expect_commit: &str,
        review_revision: i64,
        project: &crate::pipeline::Project,
    ) -> Result<()> {
        let item = tx.query_row(
            "SELECT id,agent,instruction,status,NULL,result FROM inbox_tasks WHERE id=?1",
            [id],
            task_from_row,
        )?;
        ensure!(
            item.agent == "integrator" && item.status == "completed",
            "choose a completed integration check"
        );
        let cand_commit = crate::review::checked_commit_pub(&item, project)?;
        ensure!(
            cand_commit == expect_commit,
            "expected commit differs from the tested candidate"
        );

        // Verify `review_revision` is the exact currently active candidate!
        let cand_row: Option<(i64, u32, i64, String, bool)> = tx
            .query_row(
                "SELECT integrator_task_id, integrator_attempt, snapshot_id, commit_oid, active
                 FROM qiao_review_candidates WHERE review_revision=?1",
                [review_revision],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?;
        let Some((cand_task, cand_attempt, cand_snap_id, cand_oid, cand_active)) = cand_row else {
            bail!("unknown review_revision {review_revision}");
        };
        let cur_int_attempt: u32 = tx.query_row(
            "SELECT COUNT(*)+1 FROM qiao_attempts WHERE task_id=?1",
            [id],
            |r| r.get(0),
        )?;
        ensure!(
            cand_active
                && cand_task == id
                && cand_attempt == cur_int_attempt
                && cand_oid == expect_commit,
            "stale review_revision {review_revision}: candidate is no longer the active reviewed revision"
        );

        let ready: bool = tx.query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM inbox_tasks WHERE status<>'completed')
                AND NOT EXISTS(SELECT 1 FROM qiao_events WHERE kind='run_cancelled')",
            [],
            |r| r.get(0),
        )?;
        ensure!(ready, "finish the entire run before approving");
        ensure!(
            crate::review_loop::review_gate_passed(&tx)?,
            "model review requires a current approval; inspect review-verdicts"
        );

        let covered: bool = tx.query_row(
            "WITH RECURSIVE upstream(id) AS (
                 SELECT parent_id FROM qiao_deps WHERE child_id=?1
                 UNION SELECT d.parent_id FROM qiao_deps d JOIN upstream u ON d.child_id=u.id
             ) SELECT NOT EXISTS(
                 SELECT 1 FROM inbox_tasks t
                 LEFT JOIN qiao_task_contracts c ON c.task_id=t.id
                 WHERE COALESCE(c.required_role='code', t.agent IN ('codex','claude'))
                   AND t.id NOT IN (SELECT id FROM upstream)
             )",
            [id],
            |r| r.get(0),
        )?;
        ensure!(
            covered,
            "integration candidate does not cover every coding task in this run"
        );

        // First diagnose a missing branch; even a complete graph must still match
        // the upstream attempts recorded when the integrator claimed its input.
        let snap_upstream_raw: String = tx.query_row(
            "SELECT upstream_json FROM qiao_input_snapshots WHERE snapshot_id=?1",
            [cand_snap_id],
            |r| r.get(0),
        )?;
        ensure!(
            snap_upstream_raw == collect_upstream_summary_json(tx, id)?,
            "candidate upstream input lineage changed since integration ran"
        );

        Ok(())
    }

    /// Erratum 4 Phase 2: Stamp `state = 'approved'` inside a short SQLite tx while still holding `approve.lock`.
    pub fn finalize_approval_in_db(
        &mut self,
        id: i64,
        expect_commit: &str,
        review_revision: i64,
    ) -> Result<()> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = tx.execute(
            "UPDATE qiao_approval SET state='approved'
             WHERE singleton=1 AND state='applying' AND review_revision=?1 AND task_id=?2 AND commit_oid=?3",
            params![review_revision, id, expect_commit],
        )?;
        if changed == 1 {
            tx.execute(
                "INSERT INTO qiao_events(task_id, kind, status) VALUES (?1, 'review_approved', 'approved')",
                [id],
            )?;
        } else {
            let already: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM qiao_approval
                               WHERE singleton=1 AND state='approved' AND review_revision=?1 AND task_id=?2 AND commit_oid=?3)",
                params![review_revision, id, expect_commit],
                |r| r.get(0),
            )?;
            ensure!(already, "approval state mismatch while finalizing");
        }
        tx.commit()?;
        Ok(())
    }

    pub fn approval_state(&self) -> Result<Option<(String, i64, i64, String)>> {
        let exists: bool = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='qiao_approval')",
            [],
            |r| r.get(0),
        )?;
        if !exists {
            return Ok(None);
        }
        Ok(self
            .conn
            .query_row(
                "SELECT state, review_revision, task_id, commit_oid FROM qiao_approval WHERE singleton=1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?)
    }

    /// Controlled external `retry` or `revise` via `inject_action`, atomically enforcing budget & `task_rev` CAS.
    #[allow(clippy::too_many_arguments)]
    pub fn service_revise_at(
        &mut self,
        service_token: &str,
        request_id: &str,
        task_id: i64,
        expected_attempt: u32,
        expected_task_rev: i64,
        feedback: &str,
        now_ms: i64,
    ) -> Result<Task> {
        validate_text(request_id, "request_id")?;
        validate_text(feedback, "review feedback")?;
        let req_digest = sha256_hex(
            serde_json::to_vec(&json!({
                "op": "service_revise",
                "task_id": task_id,
                "expected_attempt": expected_attempt,
                "expected_task_rev": expected_task_rev,
                "feedback": feedback,
            }))?
            .as_slice(),
        );
        let caller_ro = authenticate_caller_in_conn(&self.conn, service_token)?;
        if let Some((stored_digest, response_json)) = self
            .conn
            .query_row(
                "SELECT payload_digest, response_json
                 FROM qiao_idempotency_keys WHERE actor_service=?1 AND request_id=?2",
                params![caller_ro.service_id, request_id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?
        {
            ensure!(stored_digest == req_digest, "idempotency_conflict");
            let task_val: Value = serde_json::from_str(&response_json)?;
            return self.get(task_val["id"].as_i64().context("missing task id")?);
        }

        // Check budget, deduct quota, execute revise and write idempotency receipt in ONE IMMEDIATE tx!
        let project = self
            .project()?
            .context("revision requires a pinned Git pipeline")?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let caller = authenticate_caller_in_conn(&tx, service_token)?;
        let contract = load_task_contract(&tx, task_id)?;
        let perm = EffectivePermission {
            service: &caller.service,
            grant: &caller.grant,
            credential_active: true,
        };
        ensure!(
            perm.can_inject_action(&contract),
            "service {} lacks inject_action permission",
            caller.service_id
        );
        ensure!(
            contract.task_rev == expected_task_rev,
            "cas_conflict: expected task_rev {expected_task_rev}, actual {}",
            contract.task_rev
        );
        enforce_and_check_budget_in_tx(
            &tx,
            &caller.service_id,
            "revise",
            caller.grant.intervention_budget.max_auto_revises,
            caller.grant.intervention_budget.cooldown_secs,
            now_ms,
        )?;
        let reopened = crate::review::revise_in_tx(
            &tx,
            &project,
            task_id,
            expected_attempt,
            feedback,
            ModelChoice::Inherit,
            ReasoningEffortChoice::Inherit,
            &mut Default::default(),
            |_, _| Ok(()),
        )?;
        let updated_contract = load_task_contract(&tx, task_id)?;
        tx.execute(
            "INSERT INTO qiao_interventions(
                task_id, attempt, task_rev_after, actor_service, grant_seq, kind, reason, created_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, 'revise', ?6, ?7)",
            params![
                task_id,
                expected_attempt,
                updated_contract.task_rev,
                caller.service_id,
                caller.grant_seq,
                feedback,
                now_ms,
            ],
        )?;
        tx.execute(
            "INSERT INTO qiao_idempotency_keys(
                actor_service, request_id, op_kind, payload_digest, claim_seq_ref, response_json, created_at_ms
             ) VALUES (?1, ?2, 'service_revise', ?3, NULL, ?4, ?5)",
            params![
                caller.service_id,
                request_id,
                req_digest,
                serde_json::to_string(&reopened)?,
                now_ms,
            ],
        )?;
        tx.commit()?;
        Ok(reopened)
    }
}

fn enforce_and_check_budget_in_tx(
    tx: &Transaction<'_>,
    actor_service: &str,
    kind: &str,
    limit: u32,
    cooldown_secs: u32,
    now_ms: i64,
) -> Result<()> {
    ensure!(
        limit > 0,
        "intervention_budget exhausted: max quota for {kind} is 0 for {actor_service}"
    );
    let (used, latest_ms): (u32, Option<i64>) = tx.query_row(
        "SELECT COUNT(*), MAX(created_at_ms) FROM qiao_interventions
         WHERE actor_service=?1 AND kind=?2",
        params![actor_service, kind],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    ensure!(
        used < limit,
        "intervention_budget exhausted: {actor_service} used {used}/{limit} {kind} actions"
    );
    if cooldown_secs > 0
        && let Some(prev_ms) = latest_ms
    {
        let elapsed_ms = now_ms.saturating_sub(prev_ms);
        ensure!(
            elapsed_ms >= i64::from(cooldown_secs) * 1000,
            "intervention_cooldown: wait {}ms before next {kind}",
            i64::from(cooldown_secs) * 1000 - elapsed_ms
        );
    }
    Ok(())
}

fn verify_and_clear_native_guard_in_tx(
    tx: &Transaction<'_>,
    id: i64,
    attempt: u32,
    check: impl FnOnce(&NativeLineage) -> Result<ProcessCheck>,
) -> Result<()> {
    let has_guards: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='qiao_native_guards')",
        [],
        |r| r.get(0),
    )?;
    let json_str: Option<String> = if has_guards {
        tx.query_row(
            "SELECT lineage FROM qiao_native_guards WHERE task_id=?1 AND attempt=?2",
            params![id, attempt],
            |r| r.get(0),
        )
        .optional()?
    } else {
        None
    };
    let mut lineage: NativeLineage = serde_json::from_str(&json_str.context(
        "cannot verify this native attempt: no boot-scoped launch identity is recorded; the claim is retained",
    )?)?;
    let outcome = check(&lineage)?;
    if let Some(reason) = outcome.refusal {
        let before = lineage.descendants.len();
        lineage
            .descendants
            .extend(outcome.observed.into_iter().filter(|p| *p != lineage.root));
        lineage.descendants.sort_unstable();
        lineage.descendants.dedup();
        if lineage.descendants.len() != before {
            tx.execute(
                "UPDATE qiao_native_guards SET lineage=?3 WHERE task_id=?1 AND attempt=?2",
                params![id, attempt, serde_json::to_string(&lineage)?],
            )?;
        }
        bail!("{reason}");
    }
    tx.execute(
        "UPDATE qiao_native_guards SET cleared=1 WHERE task_id=?1 AND attempt=?2",
        params![id, attempt],
    )?;
    Ok(())
}
