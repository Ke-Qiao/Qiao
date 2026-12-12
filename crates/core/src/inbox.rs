//! A durable inbox shared by hosts bound to the same project/run database.
//! Claiming is atomic. A host must retain its receipt across restarts. A lost
//! receipt leaves a task claimed so an ambiguous attempt is never reissued.
//! The private database and its parent path must be controlled by the user.

use crate::contracts::TaskRole;
use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, OpenFlags, OptionalExtension, Row, TransactionBehavior, params};
use serde::Serialize;
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::ErrorKind;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize, Serialize)]
pub struct RemoteAttemptInfo {
    pub worker_node_id: String,
    pub worker_name: String,
    pub worker_os: String,
    pub worker_arch: String,
    pub hub_job_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_receipt: Option<qiao_protocol::hub::CheckReceipt>,
}

#[derive(Serialize)]
pub struct Task {
    pub id: i64,
    pub agent: String,
    pub instruction: String,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    pub result: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<TaskRole>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conflict: Option<crate::retry::MergeConflict>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_after_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_error_class: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_retries_used: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_retries_max: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_worker: Option<RemoteAttemptInfo>,
}

enum Failure<'a> {
    Check(&'a str),
    Transient(
        &'a crate::pipeline::RetryPolicy,
        crate::pipeline::TransientClass,
    ),
    Merge(
        &'a crate::retry::MergeConflict,
        Option<&'a str>,
        Option<&'a crate::pipeline::ConflictResolver>,
        Option<&'a str>,
    ),
}

pub struct Inbox {
    pub(crate) conn: Connection,
}

#[derive(Serialize)]
pub struct ReadyTask {
    pub id: i64,
    pub key: Option<String>,
    pub attempt: u32,
    pub summary: String,
    pub claim_tool: &'static str,
}

const APP_ID: i32 = i32::from_be_bytes(*b"QIAO");
const SCHEMA_VERSION: i32 = 5;
pub(crate) const DEPENDENCIES_READY: &str = "NOT EXISTS (
    SELECT 1 FROM qiao_deps d JOIN inbox_tasks p ON p.id=d.parent_id
    WHERE d.child_id=t.id AND p.status<>'completed'
)";
pub const DEFAULT_CONCURRENCY: u32 = 2;

fn local_service_predicate(conn: &Connection) -> Result<&'static str> {
    Ok(if has_task_contracts(conn)? {
        "COALESCE((SELECT json_extract(adapter_json,'$.transport') IN ('native_cli','desktop_app','builtin')
                   FROM qiao_run_services WHERE service_id=t.agent), t.agent IN ('codex','claude','integrator'))"
    } else {
        "t.agent IN ('codex','claude','integrator')"
    })
}

fn concurrency_limit(conn: &Connection) -> Result<u32> {
    Ok(if has_table(conn, "qiao_scheduler")? {
        conn.query_row(
            "SELECT concurrency FROM qiao_scheduler WHERE id=1",
            [],
            |r| r.get(0),
        )?
    } else {
        DEFAULT_CONCURRENCY
    })
}

fn available_slots(conn: &Connection, local: &str) -> Result<u32> {
    let not_remote = if has_table(conn, "qiao_remote_attempts")? {
        "AND NOT EXISTS(SELECT 1 FROM qiao_remote_attempts r WHERE r.task_id=t.id AND r.attempt=(SELECT COUNT(*)+1 FROM qiao_attempts WHERE task_id=t.id))"
    } else {
        ""
    };
    Ok(concurrency_limit(conn)?.saturating_sub(conn.query_row(
        &format!("SELECT COUNT(*) FROM inbox_tasks t WHERE t.status='claimed' AND {local} {not_remote}"),
        [],
        |r| r.get(0),
    )?))
}

pub(crate) fn local_offers(conn: &Connection) -> Result<Vec<(i64, String, u32)>> {
    // A detached helper checks the same ordered window again inside its claim transaction.
    let local = local_service_predicate(conn)?;
    let slots = available_slots(conn, local)?;
    let placement = crate::node_placement::local_filter(conn)?;
    let model_ready = model_ready_predicate(conn)?;
    let attempt = current_attempt_expr(conn)?;
    let due = retry_due_predicate(conn)?;
    Ok(conn
        .prepare(&format!(
            "SELECT t.id,t.agent,{attempt} FROM inbox_tasks t WHERE t.status='queued'
         AND {local} AND {placement} AND {DEPENDENCIES_READY} AND {model_ready} AND {due} ORDER BY t.id LIMIT ?1"
        ))?
        .query_map([slots], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?)
}

pub(crate) fn model_ready_predicate(conn: &Connection) -> Result<&'static str> {
    Ok(if crate::models::has_choices(conn)? {
        "NOT EXISTS(SELECT 1 FROM qiao_awaiting_model WHERE task_id=t.id)"
    } else {
        "1"
    })
}

pub(crate) fn current_attempt_expr(conn: &Connection) -> Result<&'static str> {
    Ok(if has_table(conn, "qiao_attempts")? {
        "(SELECT COUNT(*)+1 FROM qiao_attempts WHERE task_id=t.id)"
    } else {
        "1"
    })
}

fn retry_due_predicate(conn: &Connection) -> Result<String> {
    let deadline = crate::retry::deadline_expr(conn)?;
    Ok(format!(
        "{deadline} <= CAST(unixepoch('subsec')*1000 AS INTEGER)"
    ))
}
pub(crate) fn managed_code_predicate(conn: &Connection) -> Result<String> {
    // Only an explicit operator reassignment can transfer the original local
    // worktree entitlement. Authenticated service takeovers use their own leases.
    let assigned = if has_table(conn, "qiao_operator_takeovers")? {
        "COALESCE((SELECT to_agent FROM qiao_operator_takeovers WHERE task_id=t.id
                   ORDER BY attempt DESC LIMIT 1), c.original_agent)"
    } else {
        "c.original_agent"
    };
    Ok(format!("EXISTS (
         SELECT 1 FROM qiao_task_contracts c JOIN qiao_run_services s ON s.service_id=t.agent
         WHERE c.task_id=t.id AND t.agent={assigned} AND (c.node_slug IS NOT NULL OR c.origin_base_commit_oid IS NOT NULL)
             AND json_extract(s.adapter_json, '$.transport')='mcp_stdio'
             AND c.required_role='code' AND c.required_output='git_candidate'
     )"))
}

pub(crate) fn next_ready(conn: &Connection, agent: &str) -> Result<Option<(i64, u32)>> {
    find_ready(conn, agent, None, None)
}

fn find_ready(
    conn: &Connection,
    agent: &str,
    task_id: Option<i64>,
    managed_code: Option<bool>,
) -> Result<Option<(i64, u32)>> {
    let due = retry_due_predicate(conn)?;
    let contracts = has_task_contracts(conn)?;
    // Unscheduled v5 inbox clients historically claimed directly. Once a driver has
    // configured this run, manual workers share its limit as well.
    if contracts
        && has_table(conn, "qiao_scheduler")?
        && crate::state_machine::service_uses_local_worker(conn, agent)?
        && available_slots(conn, local_service_predicate(conn)?)? == 0
    {
        return Ok(None);
    }
    let managed = if contracts {
        managed_code_predicate(conn)?
    } else {
        "0".into()
    };
    if !contracts && managed_code == Some(true) {
        return Ok(None);
    }
    let model_ready = model_ready_predicate(conn)?;
    let attempt = current_attempt_expr(conn)?;
    let placement = crate::node_placement::local_filter(conn)?;
    let query = format!(
        "SELECT t.id,{attempt}
         FROM inbox_tasks t WHERE t.agent=?1 AND t.status='queued' AND (?2 IS NULL OR t.id=?2)
         AND {model_ready} AND {placement}
         AND (?3 IS NULL OR ?3=({managed})) AND {DEPENDENCIES_READY} AND {due} ORDER BY t.id LIMIT 1"
    );
    Ok(conn
        .query_row(&query, params![agent, task_id, managed_code], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .optional()?)
}

pub(crate) fn has_table(conn: &Connection, table: &str) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?1)",
        [table],
        |r| r.get(0),
    )?)
}

pub(crate) fn json_column<T: serde::de::DeserializeOwned>(
    row: &Row<'_>,
    index: usize,
) -> rusqlite::Result<Option<T>> {
    row.get::<_, Option<String>>(index)?
        .map(|text| {
            serde_json::from_str(&text).map_err(|error| {
                rusqlite::Error::FromSqlConversionFailure(
                    index,
                    rusqlite::types::Type::Text,
                    Box::new(error),
                )
            })
        })
        .transpose()
}

pub(crate) fn has_task_contracts(conn: &Connection) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='qiao_task_contracts')",
        [],
        |r| r.get(0),
    )?)
}

#[derive(Clone, Copy)]
enum DirectClaim {
    Next,
    Offered(i64, u32),
    Remote(i64, u32),
    ManagedCode(i64, u32),
    ConflictResolution(i64, u32),
}

fn remote_ready_check(conn: &Connection, agent: &str, id: i64, attempt: u32) -> Result<bool> {
    if !qiao_protocol::NATIVE_AGENT_IDS.contains(&agent) {
        return Ok(false);
    }
    let local = local_service_predicate(conn)?;
    let model_ready = model_ready_predicate(conn)?;
    let attempt_expr = current_attempt_expr(conn)?;
    let due = retry_due_predicate(conn)?;
    let found: Option<i64> = conn
        .query_row(
            &format!(
                "SELECT t.id FROM inbox_tasks t
                 WHERE t.id=?1 AND t.agent=?2 AND t.status='queued'
                   AND {local} AND t.agent<>'integrator'
                   AND {DEPENDENCIES_READY} AND {model_ready} AND {due}
                   AND ({attempt_expr})=?3"
            ),
            params![id, agent, attempt],
            |r| r.get(0),
        )
        .optional()?;
    Ok(found.is_some())
}

impl DirectClaim {
    fn ready(self, conn: &Connection, agent: &str) -> Result<Option<(i64, u32)>> {
        match self {
            Self::Next => find_ready(conn, agent, None, Some(false)),
            Self::Offered(id, attempt) => {
                if crate::state_machine::service_uses_local_worker(conn, agent)? {
                    return Ok(local_offers(conn)?
                        .into_iter()
                        .find(|(i, a, n)| *i == id && a == agent && *n == attempt)
                        .map(|(i, _, n)| (i, n)));
                }
                Ok(find_ready(conn, agent, None, Some(false))?.filter(|&p| p == (id, attempt)))
            }
            Self::Remote(id, attempt) => {
                Ok(remote_ready_check(conn, agent, id, attempt)?.then_some((id, attempt)))
            }
            Self::ManagedCode(id, attempt) => {
                Ok(find_ready(conn, agent, Some(id), Some(true))?.filter(|&p| p == (id, attempt)))
            }
            Self::ConflictResolution(id, attempt) => {
                // An operator selected this task. Its dependencies and the run's
                // concurrency limit still apply when other ready tasks precede it.
                Ok(find_ready(conn, agent, Some(id), Some(false))?.filter(|&p| p == (id, attempt)))
            }
        }
    }
}

pub(crate) fn read_task(conn: &Connection, id: i64) -> Result<Task> {
    conn.query_row(
        "SELECT id,agent,instruction,status,NULL,result FROM inbox_tasks WHERE id=?1",
        [id],
        task_from_row,
    )
    .optional()?
    .context("unknown task id")
}

fn external_code_base(
    conn: &Connection,
    id: i64,
    attempt: u32,
    token: &str,
    allow_completed: bool,
) -> Result<String> {
    let managed = managed_code_predicate(conn)?;
    conn.query_row(
        &format!("SELECT s.base_commit_oid
         FROM inbox_tasks t JOIN qiao_claim_leases l ON l.task_id=t.id
         JOIN qiao_input_snapshots s ON s.snapshot_id=l.snapshot_id
         WHERE t.id=?1 AND l.attempt=?2 AND t.token=?3 AND l.token_hash=?4
           AND l.executor_service=t.agent AND {managed}
           AND NOT EXISTS(SELECT 1 FROM qiao_idempotency_keys k WHERE k.claim_seq_ref=l.claim_seq AND k.op_kind IN ('claim','takeover'))
           AND ((t.status='claimed' AND l.active=1 AND s.input_version=(SELECT current_input_version FROM qiao_task_contracts WHERE task_id=t.id)) OR (?5 AND t.status='completed'))"),
        params![id, attempt, token, crate::crypto::sha256_hex(token.as_bytes()), allow_completed],
        |r| r.get::<_, Option<String>>(0),
    )
    .optional()?
    .flatten()
    .context("MCP code task, attempt or receipt has no matching frozen Git baseline")
}

fn schema_version(db: &Connection) -> Result<(i32, i32)> {
    Ok(db.query_row(
        "SELECT application_id,user_version FROM pragma_application_id,pragma_user_version",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?)
}

fn sqlite_path(path: &Path) -> Result<PathBuf> {
    // SQLite's NOFOLLOW also rejects symlinked parents, including /var on macOS.
    // Resolve only the parent so SQLite can still reject a symlink at the filename.
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    Ok(dir
        .canonicalize()?
        .join(path.file_name().context("expected a database file")?))
}

impl Inbox {
    /// Opens a private SQLite file and creates missing parent directories.
    pub fn open(path: &Path) -> Result<Self> {
        let filename = path.file_name().context("expected an inbox file path")?;
        let dir = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
        // macOS system temp directories can have a symlinked prefix.
        let path = dir.canonicalize()?.join(filename);
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
        {
            Ok(_) => {}
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e).context("create private inbox file"),
        }
        Self::open_existing(&path)
    }

    /// Open or migrate an existing run. A run removed after discovery stays removed.
    pub fn open_existing(path: &Path) -> Result<Self> {
        let metadata = fs::symlink_metadata(path)?;
        ensure!(metadata.is_file(), "inbox must be a regular file");
        ensure!(
            metadata.permissions().mode() & 0o7777 == 0o600,
            "inbox requires owner-only read/write permissions (0600)"
        );
        let path = sqlite_path(path)?;
        let mut db = Connection::open_with_flags(
            &path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        db.busy_timeout(Duration::from_secs(5))?;
        db.pragma_update(None, "foreign_keys", true)?;
        // Reopening a current database does not acquire a migration write lock.
        if schema_version(&db)? == (APP_ID, SCHEMA_VERSION)
            && has_table(&db, "qiao_attempt_details")?
            && has_table(&db, "qiao_task_questions")?
            && has_table(&db, "qiao_task_question_owners")?
        {
            crate::questions::reconcile_on_open(&db)?;
            return Ok(Self { conn: db });
        }
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (app_id, version) = schema_version(&tx)?;
        if (app_id, version) == (APP_ID, SCHEMA_VERSION) {
            crate::retry::install_attempt_tracking(&tx)?;
            crate::questions::migrate(&tx)?;
            tx.commit()?;
            return Ok(Self { conn: db });
        }
        if (1..SCHEMA_VERSION).contains(&version) && app_id == APP_ID {
            if version == 1 {
                crate::review::migrate(&tx)?;
            }
            if version < 3 {
                crate::dispatch::migrate(&tx)?;
            }
            if version < 4 {
                crate::models::migrate(&tx)?;
            }
            crate::state_machine::migrate_v5(&tx, Some(&path))?;
            crate::retry::install_attempt_tracking(&tx)?;
            crate::questions::migrate(&tx)?;
            tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
            tx.commit()?;
            return Ok(Self { conn: db });
        }
        ensure!(version == 0, "unsupported inbox schema version {version}");
        if app_id == 0 {
            let (existing, known): (i64,i64) = tx.query_row(
                "SELECT count(*), count(CASE WHEN name IN ('inbox_tasks','qiao_deps') AND type='table' THEN 1 END)
                 FROM sqlite_schema WHERE name NOT GLOB 'sqlite_*'", [], |r| Ok((r.get(0)?,r.get(1)?))
            )?;
            ensure!(
                existing == 0 || known == 2,
                "existing database is not a Qiao inbox"
            );
            tx.pragma_update(None, "application_id", APP_ID)?;
        } else {
            ensure!(
                app_id == APP_ID,
                "existing database belongs to another application"
            );
        }
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS inbox_tasks (
                id INTEGER PRIMARY KEY,
                agent TEXT NOT NULL,
                instruction TEXT NOT NULL,
                status TEXT NOT NULL DEFAULT 'queued' CHECK (status IN ('queued','claimed','completed','failed','blocked')),
                token TEXT, result TEXT
             );
             CREATE INDEX IF NOT EXISTS inbox_queue ON inbox_tasks(agent, status, id);
             CREATE TABLE IF NOT EXISTS qiao_deps (
                 child_id INTEGER NOT NULL REFERENCES inbox_tasks(id),
                 parent_id INTEGER NOT NULL REFERENCES inbox_tasks(id),
                 PRIMARY KEY (child_id, parent_id),
                 CHECK (child_id <> parent_id)
             );
             CREATE TABLE IF NOT EXISTS qiao_attempts (
                 task_id INTEGER NOT NULL REFERENCES inbox_tasks(id),
                 number INTEGER NOT NULL CHECK (number > 0),
                 status TEXT NOT NULL, result TEXT,
                 PRIMARY KEY (task_id, number)
             );",
        )?;
        crate::events::migrate(&tx)?;
        crate::review::migrate(&tx)?;
        crate::dispatch::migrate(&tx)?;
        crate::models::migrate(&tx)?;
        crate::state_machine::migrate_v5(&tx, Some(&path))?;
        crate::retry::install_attempt_tracking(&tx)?;
        crate::questions::migrate(&tx)?;
        tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        tx.commit()?;
        Ok(Self { conn: db })
    }

    pub fn enqueue(&self, agent: &str, instruction: &str) -> Result<Task> {
        validate_agent(agent)?;
        validate_text(instruction, "instruction")?;
        let tx = self.conn.unchecked_transaction()?;
        let task = tx.query_row(
            "INSERT INTO inbox_tasks (agent,instruction)
             SELECT ?1,?2 WHERE NOT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='qiao_project' AND type='table')
             AND NOT EXISTS(SELECT 1 FROM qiao_deps)
             RETURNING id,agent,instruction,status,NULL,result",
            params![agent, instruction],
            task_from_row,
        ).optional()?.context("cannot append a standalone task to a submitted pipeline")?;
        let has_v5: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='qiao_task_contracts')",
            [],
            |r| r.get(0),
        )?;
        if has_v5 {
            crate::state_machine::ensure_run_meta_and_default_policy(&tx)?;
            let standalone_agy = agent == "agy-cli" && self.service_adapter(agent)?
                .is_none_or(|adapter| adapter.transport == crate::contracts::TransportKind::NativeCli);
            let desktop = qiao_protocol::DESKTOP_AGENT_IDS.contains(&agent)
                && self.service_adapter(agent)?.is_none_or(|a| a.transport == crate::contracts::TransportKind::DesktopApp);
            let role = (standalone_agy || desktop).then_some(crate::contracts::TaskRole::Report);
            crate::state_machine::ensure_default_service_and_contract_in_tx(
                &tx, task.id, None, agent, role, false, false, None,
            )?;
        }
        tx.commit()?;
        Ok(task)
    }

    /// Check readiness without claiming a task or changing its attempt.
    pub fn has_ready_task(&self, agent: &str) -> Result<bool> {
        Ok(self.ready_direct_attempt(agent)?.is_some())
    }

    /// Manual one-task workers can select a role while sharing the driver's occupied slots.
    pub fn ready_direct_attempt(&self, agent: &str) -> Result<Option<(i64, u32)>> {
        validate_agent(agent)?;
        DirectClaim::Next.ready(&self.conn, agent)
    }

    // Both discovery and unfiltered inbox claims read the same readiness view, including old schemas.
    fn mcp_ready_query(&self, agent: &str) -> Result<Option<String>> {
        if self.is_cancelled()?
            || self.service_adapter(agent)?.is_some_and(|adapter| {
                adapter.transport != crate::contracts::TransportKind::McpStdio
                    || adapter.lease_ttl_secs.is_some()
                    || adapter.max_wall_time_secs.is_some()
            })
        {
            return Ok(None);
        }
        let (key, managed) = if has_task_contracts(&self.conn)? {
            (
                "(SELECT node_slug FROM qiao_task_contracts WHERE task_id=t.id)",
                managed_code_predicate(&self.conn)?,
            )
        } else {
            ("NULL", "0".into())
        };
        let attempt = current_attempt_expr(&self.conn)?;
        let model_ready = model_ready_predicate(&self.conn)?;
        let placement = crate::node_placement::local_filter(&self.conn)?;
        let due = retry_due_predicate(&self.conn)?;
        Ok(Some(format!(
            "SELECT t.id, {key}, {attempt}, t.instruction, {managed} AS managed_code
            FROM inbox_tasks t WHERE t.agent=?1 AND t.status='queued'
            AND {DEPENDENCIES_READY} AND {model_ready} AND {placement} AND {due}"
        )))
    }

    /// Check a run before opening it for writing, without loading any task instructions.
    pub fn has_ready_mcp_inbox(&self, agent: &str) -> Result<bool> {
        let tx = self.conn.unchecked_transaction()?;
        let Some(query) = self.mcp_ready_query(agent)? else {
            return Ok(false);
        };
        let ready = tx.query_row(
            &format!("SELECT EXISTS(SELECT 1 FROM ({query}) WHERE NOT managed_code)"),
            [agent],
            |r| r.get(0),
        )?;
        tx.commit()?;
        Ok(ready)
    }

    /// Discover this stdio role's available work without reading receipts or preparing snapshots.
    pub fn ready_mcp_tasks(&self, agent: &str) -> Result<Vec<ReadyTask>> {
        let tx = self.conn.unchecked_transaction()?;
        let Some(query) = self.mcp_ready_query(agent)? else {
            return Ok(Vec::new());
        };
        let tasks = tx
            .prepare(&format!("{query} ORDER BY t.id"))?
            .query_map([agent], |row| {
                let instruction: String = row.get(3)?;
                let text = instruction
                    .split("\n\nUser request\n")
                    .next()
                    .unwrap_or(&instruction);
                let text = text
                    .strip_prefix("Task [")
                    .and_then(|s| s.split_once("]\n"))
                    .map_or(text, |(_, body)| body);
                Ok(ReadyTask {
                    id: row.get(0)?,
                    key: row.get(1)?,
                    attempt: row.get(2)?,
                    summary: crate::view::request_summary(text),
                    claim_tool: if row.get(4)? {
                        "claim_code"
                    } else {
                        "claim_task"
                    },
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        tx.commit()?;
        Ok(tasks)
    }

    /// Match a receipt when a library client omits the run on a subsequent call.
    pub fn owns_receipt(&self, agent: &str, id: i64, token: &str) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM inbox_tasks
            WHERE agent=?1 AND id=?2 AND token=?3)",
            params![agent, id, token],
            |r| r.get(0),
        )?)
    }

    /// An independent external branch may still release local work after a sibling fails.
    pub fn cancelled_branch_has_external_work(&self) -> Result<bool> {
        if !has_table(&self.conn, "qiao_task_cancellations")? {
            return Ok(false);
        }
        Ok(self.conn.query_row(
            &format!(
                "SELECT NOT EXISTS(SELECT 1 FROM inbox_tasks f WHERE f.status='failed'
                AND NOT EXISTS(SELECT 1 FROM qiao_task_cancellations c WHERE c.task_id=f.id
                    AND c.attempt=(SELECT COUNT(*)+1 FROM qiao_attempts WHERE task_id=f.id)))
                AND EXISTS(SELECT 1 FROM inbox_tasks t
                JOIN qiao_run_services s ON s.service_id=t.agent
                WHERE json_extract(s.adapter_json,'$.transport') NOT IN ('builtin','native_cli','desktop_app')
                AND (t.status='claimed' OR (t.status='queued' AND {DEPENDENCIES_READY}
                AND NOT EXISTS(SELECT 1 FROM qiao_awaiting_model WHERE task_id=t.id))))"
            ),
            [],
            |r| r.get(0),
        )?)
    }

    /// All ready MCP attempts, including services that use authenticated leased claims.
    pub fn external_ready_attempts(&self) -> Result<Vec<(i64, String, u32)>> {
        let due = retry_due_predicate(&self.conn)?;
        let mut stmt = self.conn.prepare(&format!(
            "SELECT t.id,t.agent,
            (SELECT COUNT(*)+1 FROM qiao_attempts WHERE task_id=t.id) FROM inbox_tasks t
            JOIN qiao_run_services s ON s.service_id=t.agent
            WHERE json_extract(s.adapter_json,'$.transport')='mcp_stdio' AND t.status='queued'
            AND NOT EXISTS(SELECT 1 FROM qiao_awaiting_model WHERE task_id=t.id)
            AND {DEPENDENCIES_READY} AND {due} ORDER BY t.id"
        ))?;
        Ok(stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Identifies one dispatchable attempt without passing a prompt or receipt to the scheduler.
    pub fn ready_attempt(&self, agent: &str) -> Result<Option<(i64, u32)>> {
        validate_agent(agent)?;
        if crate::state_machine::service_uses_local_worker(&self.conn, agent)? {
            return Ok(self
                .ready_local_attempts()?
                .into_iter()
                .find(|(_, a, _)| a == agent)
                .map(|(id, _, attempt)| (id, attempt)));
        }
        find_ready(&self.conn, agent, None, Some(false))
    }

    pub fn ready_local_attempts(&self) -> Result<Vec<(i64, String, u32)>> {
        let tx = self.conn.unchecked_transaction()?;
        let offers = local_offers(&tx)?;
        tx.commit()?;
        Ok(offers)
    }

    /// Return all ready native-agent attempts regardless of local placement filters so the
    /// scheduler can route remote-placed or `worker_pool=auto` tasks to paired Hub workers.
    pub fn ready_remote_eligible_attempts(&self) -> Result<Vec<(i64, String, u32)>> {
        let tx = self.conn.unchecked_transaction()?;
        let local = local_service_predicate(&tx)?;
        let model_ready = model_ready_predicate(&tx)?;
        let attempt = current_attempt_expr(&tx)?;
        let due = retry_due_predicate(&tx)?;
        let rows = tx
            .prepare(&format!(
                "SELECT t.id, t.agent, {attempt}
                 FROM inbox_tasks t
                 WHERE t.status='queued' AND {local} AND t.agent IN ('codex','claude','agy-cli')
                   AND {DEPENDENCIES_READY} AND {model_ready} AND {due}
                 ORDER BY t.id"
            ))?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        tx.commit()?;
        Ok(rows)
    }

    /// Claim a ready attempt on behalf of an authenticated remote Hub Worker node without
    /// consuming a local concurrency slot, recording the remote node assignment durably.
    pub fn claim_remote_attempt(
        &mut self,
        agent: &str,
        id: i64,
        attempt: u32,
        node: &qiao_protocol::hub::HubNode,
        job_id: &str,
    ) -> Result<Option<Task>> {
        ensure!(id > 0 && attempt > 0, "task and attempt must be positive");
        let Some((mut task, ())) =
            self.claim_ready(agent, DirectClaim::Remote(id, attempt), |_| Ok(()))?
        else {
            return Ok(None);
        };
        self.conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS qiao_remote_attempts(
                task_id INTEGER NOT NULL,
                attempt INTEGER NOT NULL,
                worker_node_id TEXT NOT NULL,
                worker_name TEXT NOT NULL,
                worker_os TEXT NOT NULL,
                worker_arch TEXT NOT NULL,
                hub_job_id TEXT NOT NULL,
                check_receipt_json TEXT,
                check_log TEXT,
                PRIMARY KEY(task_id, attempt)
             )",
        )?;
        self.conn.execute(
            "INSERT OR REPLACE INTO qiao_remote_attempts(
                task_id, attempt, worker_node_id, worker_name, worker_os, worker_arch, hub_job_id
             ) VALUES(?1,?2,?3,?4,?5,?6,?7)",
            params![
                id,
                attempt,
                node.node_id,
                node.name,
                node.capabilities.os.as_str(),
                node.capabilities.arch.as_str(),
                job_id,
            ],
        )?;
        task.remote_worker = Some(RemoteAttemptInfo {
            worker_node_id: node.node_id.clone(),
            worker_name: node.name.clone(),
            worker_os: node.capabilities.os.as_str().to_owned(),
            worker_arch: node.capabilities.arch.as_str().to_owned(),
            hub_job_id: job_id.to_owned(),
            check_receipt: None,
        });
        Ok(Some(task))
    }

    /// Persist a verified merged-candidate `CheckReceipt` and log for a remote attempt.
    pub fn record_remote_check_receipt(
        &mut self,
        task_id: i64,
        attempt: u32,
        receipt: &qiao_protocol::hub::CheckReceipt,
        check_log: Option<&str>,
    ) -> Result<()> {
        if !has_table(&self.conn, "qiao_remote_attempts")? {
            return Ok(());
        }
        self.conn.execute(
            "UPDATE qiao_remote_attempts SET check_receipt_json=?3, check_log=?4
             WHERE task_id=?1 AND attempt=?2",
            params![
                task_id,
                attempt,
                serde_json::to_string(receipt)?,
                check_log
            ],
        )?;
        Ok(())
    }

    /// Read the latest remote worker metadata recorded for `task_id` (if any).
    pub(crate) fn latest_remote_attempt_in(
        conn: &Connection,
        task_id: i64,
    ) -> Result<Option<RemoteAttemptInfo>> {
        if !has_table(conn, "qiao_remote_attempts")? {
            return Ok(None);
        }
        let row: Option<(String, String, String, String, String, Option<String>)> = conn
            .query_row(
                "SELECT worker_node_id, worker_name, worker_os, worker_arch, hub_job_id, check_receipt_json
                 FROM qiao_remote_attempts
                 WHERE task_id=?1
                 ORDER BY attempt DESC LIMIT 1",
                [task_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
            )
            .optional()?;
        let Some((node_id, name, os, arch, job_id, receipt_raw)) = row else {
            return Ok(None);
        };
        Ok(Some(RemoteAttemptInfo {
            worker_node_id: node_id,
            worker_name: name,
            worker_os: os,
            worker_arch: arch,
            hub_job_id: job_id,
            check_receipt: receipt_raw
                .as_deref()
                .map(serde_json::from_str)
                .transpose()?,
        }))
    }

    pub fn local_slot_usage(&self) -> Result<(u32, u32)> {
        let tx = self.conn.unchecked_transaction()?;
        let max = concurrency_limit(&tx)?;
        let free = available_slots(&tx, local_service_predicate(&tx)?)?;
        Ok((max - free, max))
    }

    pub fn set_concurrency(&mut self, limit: u32) -> Result<()> {
        ensure!(limit > 0, "concurrency must be positive");
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS qiao_scheduler (
            id INTEGER PRIMARY KEY CHECK(id=1), concurrency INTEGER NOT NULL CHECK(concurrency>0))",
        )?;
        tx.execute(
            "INSERT OR REPLACE INTO qiao_scheduler VALUES(1,?1)",
            [limit],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// A delayed helper may claim only its offered task and attempt while a slot is available.
    pub fn claim_attempt(&mut self, agent: &str, id: i64, attempt: u32) -> Result<Option<Task>> {
        ensure!(id > 0 && attempt > 0, "task and attempt must be positive");
        Ok(self
            .claim_ready(agent, DirectClaim::Offered(id, attempt), |_| Ok(()))?
            .map(|(task, ())| task))
    }

    pub fn claim_conflict_resolution(&mut self, id: i64, attempt: u32) -> Result<Option<Task>> {
        ensure!(
            self.pending_resolution(id, attempt)?.is_some(),
            "no scheduled conflict resolution"
        );
        Ok(self
            .claim_ready(
                "integrator",
                DirectClaim::ConflictResolution(id, attempt),
                |_| Ok(()),
            )?
            .map(|(task, ())| task))
    }

    /// The original AGY-only readiness API.
    pub fn ready_external_code_attempt(&self, id: i64) -> Result<Option<u32>> {
        self.ready_external_code_attempt_for("agy", id)
    }

    /// Checks a specific MCP coding node without claiming it or sharing its receipt.
    pub fn ready_external_code_attempt_for(&self, agent: &str, id: i64) -> Result<Option<u32>> {
        ensure!(id > 0, "task id must be positive");
        if self.is_cancelled()? {
            return Ok(None);
        }
        Ok(find_ready(&self.conn, agent, Some(id), Some(true))?.map(|(_, n)| n))
    }

    /// The original AGY-only claim API.
    pub fn claim_external_code(&mut self, id: i64, attempt: u32) -> Result<Option<Task>> {
        self.claim_external_code_for("agy", id, attempt)
    }

    /// Claims only the specified MCP coding attempt, even if another ready task sorts first.
    pub fn claim_external_code_for(
        &mut self,
        agent: &str,
        id: i64,
        attempt: u32,
    ) -> Result<Option<Task>> {
        ensure!(id > 0 && attempt > 0, "task and attempt must be positive");
        Ok(self
            .claim_ready(agent, DirectClaim::ManagedCode(id, attempt), |_| Ok(()))?
            .map(|(task, ())| task))
    }

    /// Takes the oldest queued task for this agent and returns its receipt once.
    pub fn claim(&mut self, agent: &str) -> Result<Option<Task>> {
        Ok(self
            .claim_with_guard(agent, |_| Ok(()))?
            .map(|(task, ())| task))
    }

    /// Acquire a nonblocking owner guard before publishing a direct worker's claim.
    pub fn claim_with_guard<G>(
        &mut self,
        agent: &str,
        guard: impl FnMut(i64) -> Result<G>,
    ) -> Result<Option<(Task, G)>> {
        self.claim_ready(agent, DirectClaim::Next, guard)
    }

    fn claim_ready<G>(
        &mut self,
        agent: &str,
        selection: DirectClaim,
        mut guard: impl FnMut(i64) -> Result<G>,
    ) -> Result<Option<(Task, G)>> {
        validate_agent(agent)?;
        loop {
            let (basis, policy) = {
                let read = self.conn.unchecked_transaction()?;
                let Some((id, attempt)) = selection.ready(&read, agent)? else {
                    read.commit()?;
                    return Ok(None);
                };
                crate::state_machine::require_direct_transport(&read, agent)?;
                let basis = crate::frozen_git::Basis::read(&read, id, attempt, agent)?;
                let policy = crate::export::ExportPolicy::load(&read, basis.policy_id)?;
                read.commit()?;
                (basis, policy)
            };
            let prepared = crate::frozen_git::Prepared::build(
                &self.conn,
                &basis,
                &policy,
                matches!(selection, DirectClaim::ManagedCode(..)),
            );
            let _ref_guard = match &prepared {
                Ok(data) => data.reserve(&self.conn, &basis)?,
                Err(_) => None,
            };
            let tx = self
                .conn
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            let (id, attempt) = (basis.task_id, basis.attempt);
            if selection.ready(&tx, agent)? != Some((id, attempt))
                || crate::frozen_git::Basis::read(&tx, id, attempt, agent)? != basis
            {
                tx.commit()?;
                continue;
            }
            crate::state_machine::require_direct_transport(&tx, agent)?;
            let token = crate::crypto::new_v5_claim_token()?;
            let prepared = match prepared {
                Ok(data) => data,
                Err(error) if error.is::<crate::pipeline::InputTooLarge>() => {
                    tx.execute(
                        "UPDATE inbox_tasks SET status='failed',result=?2,token=?3 WHERE id=?1",
                        params![id, error.to_string(), token],
                    )?;
                    block_descendants(&tx, id)?;
                    tx.commit()?;
                    continue;
                }
                Err(error) => return Err(error),
            };
            let mut task = read_task(&tx, id)?;
            let owner = guard(id)?;
            tx.execute(
                "UPDATE inbox_tasks SET status='claimed',token=?2 WHERE id=?1",
                params![id, token],
            )?;
            crate::state_machine::record_direct_claim_lease_in_tx(
                &tx,
                &basis,
                &prepared,
                agent,
                &token,
                crate::state_machine::now_epoch_ms(),
            )?;
            tx.commit()?;
            task.instruction = prepared.instruction;
            task.status = "claimed".into();
            task.token = Some(token);
            return Ok(Some((task, owner)));
        }
    }

    pub fn claim_should_stop(&self, id: i64, token: &str) -> Result<bool> {
        let tx = self.conn.unchecked_transaction()?;
        let pending = if has_table(&tx, "qiao_task_cancellations")? {
            "AND NOT EXISTS(SELECT 1 FROM qiao_task_cancellations c WHERE c.task_id=t.id AND
             c.attempt=(SELECT COUNT(*)+1 FROM qiao_attempts WHERE task_id=t.id))"
        } else {
            ""
        };
        let stop = tx.query_row(
            &format!(
                "SELECT NOT EXISTS(SELECT 1 FROM inbox_tasks t
            WHERE t.id=?1 AND t.token=?2 AND t.status='claimed' {pending})"
            ),
            params![id, token],
            |r| r.get(0),
        )?;
        let stop = stop || crate::operator_steering::invalidated_claim(&tx, id, token)?;
        tx.commit()?;
        Ok(stop)
    }

    /// The supervisor keeps its claim until it has stopped its child and reaped the process group.
    pub fn request_task_cancellation(&mut self, id: i64, attempt: u32) -> Result<()> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        ensure!(
            !crate::state_machine::has_approval_or_applying(&tx)?,
            "run is approved or applying"
        );
        let claimed: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM inbox_tasks WHERE id=?1 AND status='claimed'
            AND ?2=(SELECT COUNT(*)+1 FROM qiao_attempts WHERE task_id=?1))",
            params![id, attempt],
            |r| r.get(0),
        )?;
        ensure!(claimed, "cancel-task requires the current claimed attempt");
        tx.execute_batch("CREATE TABLE IF NOT EXISTS qiao_task_cancellations(
            task_id INTEGER NOT NULL REFERENCES inbox_tasks(id), attempt INTEGER NOT NULL, PRIMARY KEY(task_id,attempt))")?;
        tx.execute(
            "INSERT OR IGNORE INTO qiao_task_cancellations VALUES(?1,?2)",
            params![id, attempt],
        )?;
        crate::questions::cancel_for_attempt(&tx, id, attempt)?;
        tx.commit()?;
        Ok(())
    }

    /// Called by the task guard owner after process cleanup, or for an external receipt.
    pub fn complete_task_cancellation(&mut self, id: i64, attempt: u32) -> Result<Task> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current = tx.query_row(
            "SELECT COUNT(*)+1 FROM qiao_attempts WHERE task_id=?1",
            [id],
            |r| r.get::<_, u32>(0),
        )?;
        ensure!(current == attempt, "cancellation refers to a stale attempt");
        ensure!(
            cancellation_requested(&tx, id)?,
            "task cancellation was not requested"
        );
        let task = cancel_claim(&tx, id)?;
        tx.commit()?;
        Ok(task)
    }

    /// A receipt authorizes exactly one result. Identical retries are accepted.
    pub fn finish(&mut self, id: i64, token: &str, result: &str) -> Result<Task> {
        self.resolve(id, token, "completed", result, None, None, None)
    }

    /// Publish the local integrator result and its evidence in one receipt-checked transaction.
    pub fn finish_verified(
        &mut self,
        id: i64,
        token: &str,
        result: &str,
        evidence: &crate::review_evidence::Verification,
    ) -> Result<Task> {
        self.finish_local_result(id, token, result, Some(evidence))
    }

    pub(crate) fn finish_local_result(
        &mut self,
        id: i64,
        token: &str,
        result: &str,
        evidence: Option<&crate::review_evidence::Verification>,
    ) -> Result<Task> {
        match self.resolve(id, token, "completed", result, None, None, evidence) {
            Err(_) if crate::operator_steering::invalidated_claim(&self.conn, id, token)? => self
                .fail(
                    id,
                    token,
                    "operator invalidated this attempt before completion",
                ),
            outcome => outcome,
        }
    }

    /// Records a failed attempt, keeping its dependents from becoming runnable.
    pub fn fail(&mut self, id: i64, token: &str, error: &str) -> Result<Task> {
        self.resolve(id, token, "failed", error, None, None, None)
    }

    pub fn fail_check(
        &mut self,
        id: i64,
        token: &str,
        error: &str,
        feedback: &str,
    ) -> Result<Task> {
        self.resolve(
            id,
            token,
            "failed",
            error,
            None,
            Some(Failure::Check(feedback)),
            None,
        )
    }

    pub fn fail_merge_conflict(
        &mut self,
        id: i64,
        token: &str,
        error: &str,
        conflict: &crate::retry::MergeConflict,
        checks: Option<&str>,
        automatic: Option<&crate::pipeline::ConflictResolver>,
    ) -> Result<Task> {
        self.fail_merge_with_check(id, token, error, conflict, checks, automatic, None)
    }

    /// A failed Green check can retain the resolved merge and queue a bounded coding revision.
    pub fn fail_merge_with_check(
        &mut self,
        id: i64,
        token: &str,
        error: &str,
        conflict: &crate::retry::MergeConflict,
        checks: Option<&str>,
        automatic: Option<&crate::pipeline::ConflictResolver>,
        feedback: Option<&str>,
    ) -> Result<Task> {
        self.resolve(
            id,
            token,
            "failed",
            error,
            None,
            Some(Failure::Merge(conflict, checks, automatic, feedback)),
            None,
        )
    }

    /// Reads the exact frozen Git baseline bound to this live MCP worktree receipt.
    pub fn claimed_external_code_base(&self, id: i64, attempt: u32, token: &str) -> Result<String> {
        external_code_base(&self.conn, id, attempt, token, false)
    }

    /// A reclaimed attempt reuses the original immutable host binding. Its receipt remains distinct.
    pub fn external_binding_key(
        &self,
        id: i64,
        attempt: u32,
        token: &str,
    ) -> Result<(u32, String)> {
        let hash = crate::crypto::sha256_hex(token.as_bytes());
        if has_table(&self.conn, "qiao_worktree_reclaims")?
            && let Some(key) = self
                .conn
                .query_row(
                    "SELECT binding_attempt,binding_hash FROM qiao_worktree_reclaims
                WHERE task_id=?1 AND attempt=?2 AND receipt_hash=?3",
                    params![id, attempt, hash],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?
        {
            return Ok(key);
        }
        Ok((attempt, hash))
    }

    /// Trusted local operator entry. Verify the private Git binding before rotating the receipt.
    pub fn reclaim_external_code(
        &mut self,
        id: i64,
        expected_attempt: Option<u32>,
        verify_tree: impl FnOnce(&str, u32, &str, &Path, &str) -> Result<()>,
    ) -> Result<(Task, u32, PathBuf)> {
        use crate::frozen_git::{Basis, Prepared};
        use crate::retry::{ModelChoice, ReasoningEffortChoice};
        let read = self.conn.transaction()?;
        let (agent, old_token, attempt, path): (String, String, u32, String) = read.query_row(
            "SELECT t.agent,t.token,d.attempt,d.worktree FROM inbox_tasks t JOIN qiao_attempt_details d ON d.task_id=t.id
             WHERE t.id=?1 AND t.status='claimed' AND d.worktree IS NOT NULL
             AND d.attempt=(SELECT COUNT(*)+1 FROM qiao_attempts WHERE task_id=t.id)",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        ).optional()?.context("reclaim requires a claimed external coding worktree")?;
        ensure!(
            expected_attempt.is_none_or(|n| n == attempt),
            "reclaim refers to a stale attempt"
        );
        let base = external_code_base(&read, id, attempt, &old_token, false)?;
        let next = attempt + 1;
        let basis = Basis::read(&read, id, next, &agent)?;
        let policy = crate::export::ExportPolicy::load(&read, basis.policy_id)?;
        read.commit()?;
        let (binding_attempt, binding_hash) = self.external_binding_key(id, attempt, &old_token)?;
        verify_tree(
            &agent,
            binding_attempt,
            &binding_hash,
            Path::new(&path),
            &base,
        )?;
        let prepared = Prepared::build(&self.conn, &basis, &policy, true)?;
        ensure!(
            prepared.base.as_ref() == Some(&base),
            "retained worktree no longer matches the frozen Git baseline"
        );
        let _ref_guard = prepared.reserve(&self.conn, &basis)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        ensure!(
            !crate::state_machine::has_approval_or_applying(&tx)?
                && !cancellation_requested(&tx, id)?,
            "task is being cancelled or approved"
        );
        external_code_base(&tx, id, attempt, &old_token, false)?;
        ensure!(
            Basis::read(&tx, id, next, &agent)? == basis,
            "task inputs changed during reclaim"
        );
        let token = crate::crypto::new_v5_claim_token()?;
        crate::retry::requeue(
            &tx,
            id,
            attempt,
            "abandoned",
            ModelChoice::Inherit,
            ReasoningEffortChoice::Inherit,
        )?;
        tx.execute(
            "UPDATE inbox_tasks SET status='claimed',token=?2 WHERE id=?1",
            params![id, token],
        )?;
        crate::state_machine::record_direct_claim_lease_in_tx(
            &tx,
            &basis,
            &prepared,
            &agent,
            &token,
            crate::state_machine::now_epoch_ms(),
        )?;
        tx.execute(
            "UPDATE qiao_attempt_details SET worktree=?3 WHERE task_id=?1 AND attempt=?2",
            params![id, next, path],
        )?;
        tx.execute_batch("CREATE TABLE IF NOT EXISTS qiao_worktree_reclaims (
            task_id INTEGER NOT NULL REFERENCES inbox_tasks(id), attempt INTEGER NOT NULL,
            receipt_hash TEXT NOT NULL, binding_attempt INTEGER NOT NULL, binding_hash TEXT NOT NULL,
            PRIMARY KEY(task_id,attempt))")?;
        tx.execute(
            "INSERT INTO qiao_worktree_reclaims VALUES(?1,?2,?3,?4,?5)",
            params![
                id,
                next,
                crate::crypto::sha256_hex(token.as_bytes()),
                binding_attempt,
                binding_hash
            ],
        )?;
        let mut task = read_task(&tx, id)?;
        task.token = Some(token);
        task.instruction = prepared.instruction;
        tx.commit()?;
        Ok((task, next, PathBuf::from(path)))
    }

    pub fn database_path(&self) -> Result<&Path> {
        Ok(Path::new(
            self.conn.path().context("expected a file-backed run")?,
        ))
    }

    pub fn record_local_worktree(&self, id: i64, token: &str, path: &Path) -> Result<()> {
        ensure!(path.is_absolute(), "expected an absolute worktree");
        let changed = self.conn.execute(
            "UPDATE qiao_attempt_details SET worktree=?3 WHERE task_id=?1 AND (worktree IS NULL OR worktree=?3)
             AND attempt=(SELECT COUNT(*)+1 FROM qiao_attempts WHERE task_id=?1)
             AND EXISTS(SELECT 1 FROM inbox_tasks WHERE id=?1 AND status='claimed' AND token=?2)",
            params![id,token,path.to_str().context("non-UTF8 worktree")?],
        )?;
        ensure!(changed == 1, "task no longer owns this worktree");
        Ok(())
    }

    /// Record the managed tree only while the external coding receipt still owns this attempt.
    pub fn record_external_worktree(
        &mut self,
        id: i64,
        attempt: u32,
        token: &str,
        path: &Path,
    ) -> Result<()> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        external_code_base(&tx, id, attempt, token, false)?;
        ensure!(path.is_absolute(), "expected an absolute managed worktree");
        let path = path.to_str().context("non-UTF8 worktree path")?;
        let changed = tx.execute(
            "UPDATE qiao_attempt_details SET worktree=?3 WHERE task_id=?1 AND attempt=?2
             AND (worktree IS NULL OR worktree=?3)",
            params![id, attempt, path],
        )?;
        ensure!(
            changed == 1,
            "coding attempt already bound to another worktree"
        );
        tx.commit()?;
        Ok(())
    }

    /// Only the worktree-owning host may publish its verified Git change record here.
    pub fn finish_external_code(
        &mut self,
        id: i64,
        attempt: u32,
        token: &str,
        result: &str,
    ) -> Result<Task> {
        self.resolve(id, token, "completed", result, Some(attempt), None, None)
    }

    pub fn fail_transient(
        &mut self,
        id: i64,
        token: &str,
        error: &str,
        class: crate::pipeline::TransientClass,
    ) -> Result<Task> {
        let agent = self.get(id)?.agent;
        ensure!(
            crate::contracts::NATIVE_AGENT_IDS.contains(&agent.as_str())
                && crate::state_machine::service_uses_local_worker(&self.conn, &agent)?,
            "automatic retries require a native agent"
        );
        let policy = self.effective_retry_policy(id)?;
        self.resolve(
            id,
            token,
            "failed",
            error,
            None,
            Some(Failure::Transient(&policy, class)),
            None,
        )
    }

    fn resolve(
        &mut self,
        id: i64,
        token: &str,
        status: &str,
        result: &str,
        external_code_attempt: Option<u32>,
        failure: Option<Failure<'_>>,
        evidence: Option<&crate::review_evidence::Verification>,
    ) -> Result<Task> {
        ensure!(id > 0, "task id must be positive");
        ensure!(
            token.len() == 64 && token.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid claim receipt"
        );
        validate_text(result, "result")?;
        let gated = status == "completed" && self.contract_gate(id)?.is_some();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let has_leases: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='qiao_claim_leases')",
            [],
            |r| r.get(0),
        )?;
        if has_leases {
            // Direct worker receipts still work. A service-issued receipt must not bypass
            // credential, lease and submission checks by using the legacy finish/fail API.
            let service_issued: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM qiao_claim_leases l
                 JOIN qiao_idempotency_keys k ON k.claim_seq_ref=l.claim_seq
                 WHERE l.task_id=?1 AND l.token_hash=?2 AND k.op_kind IN ('claim','takeover'))",
                params![id, crate::crypto::sha256_hex(token.as_bytes())],
                |r| r.get(0),
            )?;
            ensure!(
                !service_issued,
                "service claim requires an authenticated submission"
            );
        }
        if cancellation_requested(&tx,id)? && tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM inbox_tasks WHERE id=?1 AND status='claimed' AND token=?2)",
            params![id,token], |r| r.get::<_,bool>(0))? {
            let task = cancel_claim(&tx,id)?;
            tx.commit()?;
            return Ok(task);
        }
        let canonical;
        let mut result = result;
        if status == "completed" {
            ensure!(
                !crate::operator_steering::invalidated_claim(&tx, id, token)?,
                "operator invalidated this attempt; retry or take over the task"
            );
            if has_leases
                && crate::state_machine::load_task_contract(&tx, id)?.required_role
                    == TaskRole::Review
            {
                let verdict = crate::review_loop::ReviewVerdict::parse(result)?;
                canonical = serde_json::to_string(&verdict)?;
                result = &canonical;
                crate::review_loop::record_verdict(&tx, id, &verdict)?;
            }
            if let Some(attempt) = external_code_attempt {
                external_code_base(&tx, id, attempt, token, true)?;
            } else if has_leases {
                let managed = managed_code_predicate(&tx)?;
                let external_code: bool = tx.query_row(
                    &format!(
                        "SELECT EXISTS(SELECT 1 FROM inbox_tasks t
                             WHERE t.id=?1 AND t.token=?2 AND {managed})"
                    ),
                    params![id, token],
                    |r| r.get(0),
                )?;
                ensure!(
                    !external_code,
                    "MCP code requires a verified worktree result"
                );
            }
            crate::dispatch::expand(&tx, id, token, result)?;
        }
        let mut task = tx
            .query_row(
                "UPDATE inbox_tasks SET status=?4,result=?3
             WHERE id=?1 AND token=?2 AND (status='claimed' OR (status=?4 AND result=?3))
             RETURNING id,agent,instruction,status,NULL,result",
                params![id, token, result, status],
                task_from_row,
            )
            .optional()?
            .context(
                "task or claim receipt does not match, or task already has a different result",
            )?;
        if has_leases {
            tx.execute(
                "UPDATE qiao_claim_leases SET active=0 WHERE task_id=?1 AND active=1",
                [id],
            )?;
        }
        if status == "failed" {
            if let Some(Failure::Check(feedback) | Failure::Merge(_, _, _, Some(feedback))) =
                failure
            {
                ensure!(
                    task.agent == "integrator",
                    "only an integrator can report a check failure"
                );
                crate::review_loop::queue_check_failure(&tx, id, feedback)?;
            }
            if let Some(Failure::Merge(conflict, checks, automatic, _)) = failure {
                let attempt = tx.query_row(
                    "SELECT COUNT(*)+1 FROM qiao_attempts WHERE task_id=?1",
                    [id],
                    |r| r.get(0),
                )?;
                crate::retry::record_conflict(&tx, id, attempt, conflict, checks)?;
                if let Some(resolver) = automatic {
                    ensure!(
                        task.agent == "integrator" && checks.is_some(),
                        "missing integration checks"
                    );
                    crate::retry::schedule_resolution(
                        &tx,
                        id,
                        attempt,
                        &crate::retry::ConflictResolution::Agent(resolver.clone()),
                    )?;
                    let queued = read_task(&tx, id)?;
                    tx.commit()?;
                    return Ok(queued);
                }
                task.conflict = Some(conflict.clone());
            }
            if let Some(Failure::Transient(policy, class)) = failure
                && crate::retry::schedule_transient(&tx, id, &task.agent, policy, class, result)?
            {
                let queued = read_task(&tx, id)?;
                tx.commit()?;
                return Ok(queued);
            }
            block_descendants(&tx, id)?;
        } else if status == "completed" {
            if gated {
                let change: serde_json::Value = serde_json::from_str(result)?;
                let commit = change["commit"]
                    .as_str()
                    .context("missing contract candidate commit")?;
                crate::contract_gate::publish(&tx, id, commit, None)?;
            }
            if let Some(evidence) = evidence {
                evidence.record_completion(&tx, &task)?;
            }
            crate::state_machine::maybe_publish_review_candidate_in_tx(
                &tx,
                id,
                result,
                crate::state_machine::now_epoch_ms(),
                true,
            )?;
        }
        tx.commit()?;
        Ok(task)
    }

    /// Public status never includes the claim receipt.
    pub fn get(&self, id: i64) -> Result<Task> {
        ensure!(id > 0, "task id must be positive");
        self.status_tasks(Some(id))?
            .pop()
            .context("unknown task id")
    }

    /// Use a persisted node key, not text attributed to a worker or stored in the prompt.
    pub fn task_id_for_key(&self, key: &str) -> Result<i64> {
        validate_agent(key).context("node key")?;
        ensure!(
            has_task_contracts(&self.conn)?,
            "this run has no persisted node keys; use the numeric task ID"
        );
        let mut stmt = self.conn.prepare(
            "SELECT task_id FROM qiao_task_contracts WHERE node_slug=?1 ORDER BY task_id LIMIT 2",
        )?;
        let mut matches = stmt.query([key])?;
        let id = matches
            .next()?
            .context("unknown node key; use the numeric task ID for legacy runs")?
            .get(0)?;
        ensure!(
            matches.next()?.is_none(),
            "node key is ambiguous; use the numeric task ID"
        );
        Ok(id)
    }

    /// Exclude writers during filesystem cleanup without migrating or updating the run.
    pub fn with_cleanup_reservation<T>(
        &self,
        run: impl FnOnce() -> Result<T>,
    ) -> Result<Option<T>> {
        let mut conn = Connection::open_with_flags(
            sqlite_path(self.database_path()?)?,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        conn.busy_timeout(Duration::ZERO)?;
        let _tx = match conn.transaction_with_behavior(TransactionBehavior::Immediate) {
            Ok(tx) => tx,
            Err(e)
                if matches!(
                    e.sqlite_error_code(),
                    Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
                ) =>
            {
                return Ok(None);
            }
            Err(e) => return Err(e.into()),
        };
        run().map(Some)
    }

    /// Opens an existing Qiao run for viewing, without creating or migrating it.
    pub fn open_read_only(path: &Path) -> Result<Self> {
        Self::open_read_only_with_timeout(path, Duration::from_secs(5))
    }

    /// Portfolio scans can skip a busy database without delaying inspection of the others.
    pub fn open_read_only_with_timeout(path: &Path, busy_timeout: Duration) -> Result<Self> {
        let meta = fs::symlink_metadata(path).context("run database does not exist")?;
        ensure!(meta.is_file(), "run database must be a regular file");
        ensure!(
            meta.permissions().mode() & 0o077 == 0,
            "inbox requires owner-only permissions"
        );
        let conn = Connection::open_with_flags(
            sqlite_path(path)?,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        conn.busy_timeout(busy_timeout)?;
        let (app_id, version) = schema_version(&conn)?;
        ensure!(
            (app_id == 0 || app_id == APP_ID) && (0..=SCHEMA_VERSION).contains(&version),
            "unsupported Qiao run database"
        );
        let tables: u32 = conn.query_row(
            "SELECT COUNT(*) FROM sqlite_schema WHERE type='table' AND name IN ('inbox_tasks','qiao_deps')",
            [], |r| r.get(0),
        ).context("invalid SQLite database")?;
        ensure!(tables == 2, "this file is not a Qiao run database");
        Ok(Self { conn })
    }

    /// Lists tasks in insertion order for the operator, without any receipts.
    pub fn list(&self) -> Result<Vec<Task>> {
        self.status_tasks(None)
    }
}

pub(crate) fn cancellation_requested(conn: &Connection, id: i64) -> Result<bool> {
    Ok(has_table(conn, "qiao_task_cancellations")?
        && conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM qiao_task_cancellations WHERE task_id=?1 AND
         attempt=(SELECT COUNT(*)+1 FROM qiao_attempts WHERE task_id=?1))",
            [id],
            |r| r.get::<_, bool>(0),
        )?)
}

fn cancel_claim(tx: &rusqlite::Transaction, id: i64) -> Result<Task> {
    let changed = tx.execute(
        "UPDATE inbox_tasks SET status='failed',token=NULL,result='task cancelled by operator'
        WHERE id=?1 AND status='claimed'",
        [id],
    )?;
    if changed > 0 {
        tx.execute(
            "UPDATE qiao_claim_leases SET active=0 WHERE task_id=?1 AND active=1",
            [id],
        )?;
        tx.execute(
            "UPDATE qiao_task_contracts SET task_rev=task_rev+1 WHERE task_id=?1",
            [id],
        )?;
        block_descendants(tx, id)?;
        tx.execute(
            "INSERT INTO qiao_events(task_id,kind,status) VALUES(?1,'task_cancelled','failed')",
            [id],
        )?;
    }
    let task = read_task(tx, id)?;
    ensure!(
        task.status == "failed" && task.result.as_deref() == Some("task cancelled by operator"),
        "attempt already ended"
    );
    Ok(task)
}

pub(crate) fn block_descendants_pub(tx: &rusqlite::Transaction<'_>, id: i64) -> Result<()> {
    block_descendants(tx, id)
}

fn block_descendants(tx: &rusqlite::Transaction<'_>, id: i64) -> Result<()> {
    tx.execute(
        "WITH RECURSIVE descendants(id) AS (
             SELECT child_id FROM qiao_deps WHERE parent_id=?1
             UNION
             SELECT d.child_id FROM qiao_deps d JOIN descendants ON descendants.id=d.parent_id
         ) UPDATE inbox_tasks SET status='blocked',result=?2
         WHERE status='queued' AND id IN (SELECT id FROM descendants)",
        params![id, format!("upstream task {id} failed")],
    )?;
    Ok(())
}

pub(crate) fn task_from_row(row: &Row<'_>) -> rusqlite::Result<Task> {
    Ok(Task {
        id: row.get(0)?,
        agent: row.get(1)?,
        instruction: row.get(2)?,
        status: row.get(3)?,
        token: row.get(4)?,
        result: row.get(5)?,
        role: None,
        node_key: None,
        conflict: None,
        retry_after_ms: None,
        retry_error_class: None,
        retry_reason: None,
        auto_retries_used: None,
        auto_retries_max: None,
        remote_worker: None,
    })
}

/// Agent IDs are fixed host identities and can be validated before serving.
pub fn validate_agent(agent: &str) -> Result<()> {
    ensure!(
        !agent.is_empty()
            && agent.len() <= 128
            && agent
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')),
        "agent id must be 1–128 ASCII letters, digits, hyphens, underscores or dots"
    );
    Ok(())
}

pub(crate) fn validate_text(value: &str, field: &str) -> Result<()> {
    if value.trim().is_empty() || value.len() > 1024 * 1024 {
        bail!("{field} must contain text and fit within 1 MiB");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Barrier};
    use std::thread;

    #[test]
    fn discovery_reads_legacy_ready_rows_without_migrating_or_returning_receipts() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let db = temp.path().join("run.sqlite");
        assert!(Inbox::open_existing(&db).is_err());
        assert!(!db.exists());
        let conn = Connection::open(&db)?;
        fs::set_permissions(&db, fs::Permissions::from_mode(0o600))?;
        conn.execute_batch("CREATE TABLE inbox_tasks(id INTEGER PRIMARY KEY, agent TEXT, instruction TEXT, status TEXT, token TEXT, result TEXT);
            CREATE TABLE qiao_deps(child_id INTEGER, parent_id INTEGER);
            INSERT INTO inbox_tasks VALUES(1,'review','check results','queued',NULL,NULL),
                (2,'review','active','claimed','private-receipt',NULL),
                (3,'review','wait for parent','queued',NULL,NULL),
                (4,'other','private other assignment','queued',NULL,NULL);
            INSERT INTO qiao_deps VALUES(3,2);")?;
        drop(conn);
        let before = fs::read(&db)?;
        let inbox = Inbox::open_read_only(&db)?;
        assert_eq!(inbox.ready_attempt("review")?, Some((1, 1)));
        assert!(
            inbox
                .ready_external_code_attempt_for("review", 1)?
                .is_none()
        );
        let ready = serde_json::to_value(inbox.ready_mcp_tasks("review")?)?;
        assert_eq!(
            ready,
            serde_json::json!([{"id":1,"key":null,"attempt":1,
            "claim_tool":"claim_task","summary":"check results"}])
        );
        assert_eq!(fs::read(db)?, before);
        Ok(())
    }

    #[test]
    fn read_only_open_never_initializes_or_writes_a_database() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("existing.sqlite");
        assert!(Inbox::open_read_only(&path).is_err());
        assert!(!path.exists());
        fs::write(&path, [])?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
        Connection::open(&path)?.execute_batch("CREATE TABLE other(id INTEGER)")?;
        let before = fs::read(&path)?;
        assert!(Inbox::open_read_only(&path).is_err());
        assert_eq!(fs::read(&path)?, before);
        let path = temp.path().join("run.sqlite");
        Inbox::open(&path)?.enqueue("codex", "review")?;
        let view = Inbox::open_read_only(&path)?;
        assert_eq!(view.list()?.len(), 1);
        assert!(view.enqueue("codex", "write").is_err());
        Ok(())
    }

    #[test]
    fn standalone_desktop_reports_run_locally_but_legacy_aliases_remain_manual() -> Result<()> {
        use crate::contracts::{TaskRole, default_custom_mcp_service};
        let tmp = tempfile::tempdir()?;
        let fresh = Inbox::open(&tmp.path().join("fresh"))?;
        let id = fresh.enqueue("agy-app", "summary")?.id;
        assert_eq!(fresh.task_contract(id)?.required_role, TaskRole::Report);
        assert!(fresh.has_ready_task("agy-app")?);
        let mut legacy = Inbox::open(&tmp.path().join("legacy"))?;
        let custom = default_custom_mcp_service("agy-app");
        legacy.register_run_service(&custom, &custom.default_grant)?;
        let id = legacy.enqueue("agy-app", "older inbox")?.id;
        assert!(legacy.ready_local_attempts()?.is_empty());
        assert_eq!(legacy.external_ready_attempts()?, vec![(id, "agy-app".into(), 1)]);
        Ok(())
    }

    #[test]
    fn standalone_agy_is_text_and_preserves_preexisting_custom_recipients() -> Result<()> {
        use crate::contracts::{RequiredOutput, TaskRole, default_custom_mcp_service};

        let tmp = tempfile::tempdir()?;
        let fresh = Inbox::open(&tmp.path().join("fresh"))?;
        let id = fresh.enqueue("agy-cli", "write a summary")?.id;
        let contract = fresh.task_contract(id)?;
        assert_eq!(contract.required_role, TaskRole::Report);
        assert_eq!(contract.required_output, RequiredOutput::Text);
        let mut legacy = Inbox::open(&tmp.path().join("legacy"))?;
        let custom = default_custom_mcp_service("agy-cli");
        legacy.register_run_service(&custom, &custom.default_grant)?;
        let id = legacy.enqueue("agy-cli", "previous custom inbox")?.id;
        assert_eq!(legacy.task_contract(id)?.required_role, TaskRole::Plan);
        assert!(legacy.usage()?.agents.is_empty());
        assert!(legacy.claim("agy-cli")?.is_some());
        Ok(())
    }

    #[test]
    fn receipts_survive_reopen_and_only_allow_identical_replays() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("run/inbox.sqlite");
        let mut inbox = Inbox::open(&path)?;
        assert!(inbox.enqueue("agy", "  ").is_err());
        let task = inbox.enqueue("agy", "Plan the interface")?;
        assert!(task.token.is_none());
        assert!(inbox.claim("cc")?.is_none());
        let receipt = inbox.claim("agy")?.unwrap().token.unwrap();
        drop(inbox);
        let mut inbox = Inbox::open(&path)?;
        assert_eq!(inbox.get(task.id)?.status, "claimed");
        assert!(inbox.get(task.id)?.token.is_none());
        assert!(inbox.list()?[0].token.is_none());
        assert!(inbox.claim("agy")?.is_none());
        assert!(inbox.finish(task.id, &"a".repeat(64), "proposal").is_err());
        let done = inbox.finish(task.id, &receipt, "proposal")?;
        assert_eq!(done.status, "completed");
        assert!(done.token.is_none());
        assert_eq!(
            inbox
                .finish(task.id, &receipt, "proposal")?
                .result
                .as_deref(),
            Some("proposal")
        );
        assert!(inbox.finish(task.id, &receipt, "different").is_err());
        assert_eq!(inbox.get(task.id)?.result.as_deref(), Some("proposal"));
        Ok(())
    }

    #[test]
    fn failure_blocks_only_queued_descendants() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let mut inbox = Inbox::open(&temp.path().join("inbox.sqlite"))?;
        let root = inbox.enqueue("one", "root")?.id;
        let child = inbox.enqueue("two", "child")?.id;
        let leaf = inbox.enqueue("two", "leaf")?.id;
        let independent = inbox.enqueue("two", "independent")?.id;
        inbox.conn.execute(
            "INSERT INTO qiao_deps (parent_id,child_id) VALUES (?1,?2),(?2,?3)",
            params![root, child, leaf],
        )?;
        let token = inbox.claim("one")?.unwrap().token.unwrap();
        assert_eq!(inbox.fail(root, &token, "build failed")?.status, "failed");
        assert_eq!(inbox.fail(root, &token, "build failed")?.status, "failed");
        assert!(inbox.finish(root, &token, "done").is_err());
        assert_eq!(inbox.get(child)?.status, "blocked");
        assert_eq!(inbox.get(leaf)?.status, "blocked");
        assert_eq!(inbox.claim("two")?.unwrap().id, independent);
        assert!(inbox.claim("two")?.is_none());
        Ok(())
    }

    #[test]
    fn inbox_requires_a_private_file_and_rejects_leaf_symlinks() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("private/inbox.sqlite");
        let inbox = Inbox::open(&path)?;
        drop(inbox);
        assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o077, 0);
        assert_eq!(
            fs::metadata(path.parent().unwrap())?.permissions().mode() & 0o077,
            0
        );
        let link = temp.path().join("link.sqlite");
        std::os::unix::fs::symlink(&path, &link)?;
        assert!(Inbox::open(&link).is_err());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644))?;
        assert!(Inbox::open(&path).is_err());
        Ok(())
    }

    #[test]
    fn open_existing_accepts_a_symlinked_parent_but_requires_a_regular_0600_file() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let db = temp.path().join("runs/run.sqlite");
        Inbox::open(&db)?;
        let alias = temp.path().join("alias");
        std::os::unix::fs::symlink("runs", &alias)?;

        let path = alias.join("run.sqlite");
        let task = Inbox::open_existing(&path)?.enqueue("codex", "review")?;
        assert_eq!(
            Inbox::open_read_only(&db)?.get(task.id)?.instruction,
            "review"
        );

        let link = alias.join("link.sqlite");
        std::os::unix::fs::symlink("run.sqlite", &link)?;
        assert!(Inbox::open_existing(&link).is_err());
        fs::set_permissions(&db, fs::Permissions::from_mode(0o700))?;
        assert!(Inbox::open_existing(&path).is_err());
        Ok(())
    }

    #[test]
    fn unrelated_private_database_is_left_untouched() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("notes.sqlite");
        let other = Connection::open(&path)?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
        other.execute("CREATE TABLE notes(body TEXT)", [])?;
        assert!(Inbox::open(&path).is_err());
        let tables: i64 = other.query_row(
            "SELECT COUNT(*) FROM sqlite_schema WHERE type='table'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(tables, 1);
        let app_id: i64 = other.pragma_query_value(None, "application_id", |r| r.get(0))?;
        assert_eq!(app_id, 0);
        Ok(())
    }

    #[test]
    fn oversized_handoff_does_not_starve_independent_work() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let mut inbox = Inbox::open(&temp.path().join("db"))?;
        let large = inbox.enqueue("one", "parent")?.id;
        let child = inbox.enqueue("two", "consume parent output")?.id;
        let independent = inbox.enqueue("two", "independent")?.id;
        inbox.conn.execute(
            "INSERT INTO qiao_deps(parent_id,child_id) VALUES (?1,?2)",
            [large, child],
        )?;
        let receipt = inbox.claim("one")?.unwrap().token.unwrap();
        inbox.finish(large, &receipt, &"a".repeat(1024 * 1024))?;
        assert_eq!(inbox.claim("two")?.unwrap().id, independent);
        assert_eq!(inbox.get(child)?.status, "failed");
        Ok(())
    }

    #[test]
    fn local_slots_are_shared_and_external_receipts_do_not_consume_them() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("db");
        let mut db = Inbox::open(&path)?;
        let ext = db.enqueue("agy", "plan")?.id;
        let first = db.enqueue("codex", "one")?.id;
        let second = db.enqueue("codex", "two")?.id;
        let third = db.enqueue("claude", "three")?.id;
        db.claim("agy")?.unwrap();
        let ready = |inbox: &Inbox| -> Result<Vec<i64>> {
            Ok(inbox
                .readiness()?
                .tasks
                .into_iter()
                .filter(|t| t.next_for_role)
                .map(|t| t.id)
                .collect())
        };
        assert_eq!(ready(&db)?, [first, second]);
        db.set_concurrency(2)?;
        assert!(db.claim_attempt("claude", third, 1)?.is_none());
        let two = db.claim_attempt("codex", second, 1)?.unwrap();
        assert_eq!(ready(&db)?, [first]);
        assert!(db.claim_attempt("codex", first, 1)?.is_some());
        assert!(ready(&db)?.is_empty());
        assert!(db.claim("claude")?.is_none());
        db.finish(second, two.token.as_deref().unwrap(), "done")?;
        assert_eq!(ready(&db)?, [third]);
        db.set_concurrency(1)?;
        assert!(
            Inbox::open_read_only(&path)?
                .ready_local_attempts()?
                .is_empty()
        );
        db.set_concurrency(3)?;
        assert_eq!(ready(&db)?, [third]);
        assert_eq!(db.get(ext)?.status, "claimed");
        assert!(db.set_concurrency(0).is_err());
        Ok(())
    }

    #[test]
    fn stale_worker_cannot_take_a_sibling_or_a_later_attempt() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("run.sqlite");
        let mut db = Inbox::open(&path)?;
        let first = db.enqueue("codex", "first")?.id;
        let second = db.enqueue("codex", "second")?.id;
        db.set_concurrency(1)?;
        let mut delayed = Inbox::open(&path)?;
        assert_eq!(delayed.ready_attempt("codex")?, Some((first, 1)));
        assert!(delayed.claim_attempt("codex", second, 1)?.is_none());
        let claim = db.claim_attempt("codex", first, 1)?.unwrap();
        assert!(delayed.ready_attempt("codex")?.is_none());
        assert!(delayed.claim_attempt("codex", first, 1)?.is_none());
        assert!(delayed.claim_attempt("codex", second, 1)?.is_none());
        db.fail(first, claim.token.as_deref().unwrap(), "failed")?;
        db.retry(first, false)?;
        let cursor = db.latest_event_seq()?;
        assert!(delayed.claim_attempt("codex", first, 1)?.is_none());
        assert_eq!(db.latest_event_seq()?, cursor);
        let claim = db.claim_attempt("codex", first, 2)?.unwrap();
        db.finish(first, claim.token.as_deref().unwrap(), "done")?;
        assert!(delayed.claim_attempt("codex", first, 2)?.is_none());
        assert_eq!(delayed.ready_attempt("codex")?, Some((second, 1)));
        Ok(())
    }

    #[test]
    fn concurrent_clients_claim_each_task_once() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("inbox.sqlite");
        let inbox = Inbox::open(&path)?;
        inbox.enqueue("agy", "one")?;
        let barrier = Arc::new(Barrier::new(2));
        let workers = (0..2)
            .map(|_| {
                let mut client = Inbox::open(&path)?;
                let barrier = barrier.clone();
                Ok(thread::spawn(move || {
                    barrier.wait();
                    client.claim("agy")
                }))
            })
            .collect::<Result<Vec<_>>>()?;
        let mut claimed = 0;
        for worker in workers {
            if worker.join().unwrap()?.is_some() {
                claimed += 1;
            }
        }
        assert_eq!(claimed, 1);
        Ok(())
    }
}
