use crate::{Inbox, Task};
use anyhow::{Context, Result, ensure};
pub use qiao_protocol::lineage::{
    CleanupStatus, ContainmentLevel, NativeLineage, ProcessCheck, ProcessInstance,
};
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

mod provider_hint;
pub use provider_hint::provider_retry_at_ms;

/// Facts from the unmerged Git index, before anyone edits the retained worktree.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct MergeConflict {
    pub worktree: PathBuf,
    pub conflicted_files: Vec<String>,
    pub parent_commits: [String; 2],
    pub merge_bases: Vec<String>,
    pub summary: String,
}

impl std::fmt::Display for MergeConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "git merge conflict in {} path(s); worktree retained at {}",
            self.conflicted_files.len(),
            self.worktree.display()
        )
    }
}

impl std::error::Error for MergeConflict {}

#[derive(Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum ConflictResolution {
    Agent(crate::pipeline::ConflictResolver),
    Manual { commit: String },
}

#[derive(Serialize)]
pub struct ResolutionRecord {
    pub source_attempt: u32,
    #[serde(flatten)]
    pub action: ConflictResolution,
}

#[derive(Serialize)]
pub struct PendingResolution {
    pub conflict: MergeConflict,
    #[serde(skip)]
    pub checks: String,
    #[serde(flatten)]
    pub record: ResolutionRecord,
}

pub struct FailedConflict {
    pub attempt: u32,
    pub conflict: MergeConflict,
    pub result: String,
}

/// A downstream worker must see the tested merge before it sees the original
/// conflicting parents. Only the current completed resolution is authoritative.
pub(crate) fn resolved_ancestors(conn: &rusqlite::Connection, id: i64) -> Result<Vec<Task>> {
    if !crate::inbox::has_table(conn, "qiao_conflict_resolutions")? {
        return Ok(Vec::new());
    }
    let mut stmt = conn.prepare("WITH RECURSIVE upstream(id) AS (
        SELECT parent_id FROM qiao_deps WHERE child_id=?1
        UNION SELECT d.parent_id FROM qiao_deps d JOIN upstream u ON d.child_id=u.id)
        SELECT t.id,t.agent,t.instruction,t.status,NULL,t.result FROM upstream u
        JOIN inbox_tasks t ON t.id=u.id JOIN qiao_conflict_resolutions r ON r.task_id=t.id
        WHERE t.status='completed' AND r.attempt=(SELECT COUNT(*)+1 FROM qiao_attempts WHERE task_id=t.id)
        ORDER BY t.id DESC")?;
    Ok(stmt
        .query_map([id], crate::inbox::task_from_row)?
        .collect::<rusqlite::Result<_>>()?)
}

pub(crate) fn record_conflict(
    tx: &rusqlite::Transaction<'_>,
    id: i64,
    attempt: u32,
    conflict: &MergeConflict,
    checks: Option<&str>,
) -> Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS qiao_merge_conflicts (
        task_id INTEGER NOT NULL REFERENCES inbox_tasks(id), attempt INTEGER NOT NULL,
        diagnostic TEXT NOT NULL, checks TEXT,
        worktree_path TEXT AS (json_extract(diagnostic,'$.worktree')),
        base_commit TEXT AS (json_extract(diagnostic,'$.merge_bases[0]')),
        ours_commit TEXT AS (json_extract(diagnostic,'$.parent_commits[0]')),
        theirs_commit TEXT AS (json_extract(diagnostic,'$.parent_commits[1]')),
        conflicted_paths_json TEXT AS (json_extract(diagnostic,'$.conflicted_files')),
        resolution_commit TEXT AS (json_extract(diagnostic,'$.mediation.commit')),
        resolution_diff_summary TEXT AS (json_extract(diagnostic,'$.mediation.diff')),
        resolver_agent TEXT AS (json_extract(diagnostic,'$.mediation.agent')),
        status TEXT AS (coalesce(json_extract(diagnostic,'$.mediation.status'),'conflicted')),
        PRIMARY KEY(task_id,attempt)
    ) WITHOUT ROWID",
    )?;
    ensure!(
        tx.execute(
            "INSERT INTO qiao_merge_conflicts(task_id,attempt,diagnostic,checks) VALUES(?1,?2,?3,?4)
        ON CONFLICT(task_id,attempt) DO UPDATE SET checks=excluded.checks
        WHERE json_remove(diagnostic,'$.mediation')=excluded.diagnostic AND checks IS excluded.checks",
            params![id, attempt, serde_json::to_string(conflict)?, checks]
        )? == 1,
        "conflict evidence already differs"
    );
    crate::merge_conflict::record_resolution_failure(tx, id, attempt)
}

pub(crate) fn schedule_resolution(
    tx: &rusqlite::Transaction<'_>,
    id: i64,
    attempt: u32,
    resolution: &ConflictResolution,
) -> Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS qiao_conflict_resolutions (
        task_id INTEGER NOT NULL, attempt INTEGER NOT NULL, source_attempt INTEGER NOT NULL,
        resolution TEXT NOT NULL, PRIMARY KEY(task_id,attempt),
        FOREIGN KEY(task_id,source_attempt) REFERENCES qiao_merge_conflicts(task_id,attempt)
    ) WITHOUT ROWID",
    )?;
    requeue(
        tx,
        id,
        attempt,
        "failed",
        ModelChoice::Inherit,
        ReasoningEffortChoice::Inherit,
    )?;
    tx.execute(
        "INSERT INTO qiao_conflict_resolutions VALUES(?1,?2,?3,?4)",
        params![id, attempt + 1, attempt, serde_json::to_string(resolution)?],
    )?;
    let agent = match resolution {
        ConflictResolution::Agent(r) => Some(r.agent.as_str()),
        ConflictResolution::Manual { .. } => None,
    };
    tx.execute("UPDATE qiao_merge_conflicts SET diagnostic=json_set(diagnostic,
        '$.mediation',json_object('status','resolving','agent',?3)) WHERE task_id=?1 AND attempt=?2",
        params![id, attempt, agent])?;
    Ok(())
}

pub struct CheckLogAttempt {
    pub status: String,
    pub log: Option<CheckLogIdentity>,
    pub legacy_result: Option<String>,
}

impl CheckLogAttempt {
    pub(crate) fn load(db: &rusqlite::Connection, id: i64, attempt: u32) -> Result<Self> {
        ensure!(id > 0 && attempt > 0, "task and attempt must be positive");
        let agent: String = db
            .query_row("SELECT agent FROM inbox_tasks WHERE id=?1", [id], |r| {
                r.get(0)
            })
            .optional()?
            .context("unknown task id")?;
        ensure!(agent == "integrator", "expected an integration task");
        let (history, bindings): (bool, bool) = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='qiao_attempts'),
                    EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='qiao_check_logs')",
            [], |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let log: Option<String> = if bindings {
            db.query_row(
                "SELECT identity FROM qiao_check_logs WHERE task_id=?1 AND attempt=?2",
                params![id, attempt],
                |r| r.get(0),
            )
            .optional()?
        } else {
            None
        };
        let log = if log.is_none() && crate::inbox::has_table(db, "qiao_review_checks")? {
            db.query_row(
                "SELECT log_identity FROM qiao_review_checks WHERE task_id=?1 AND attempt=?2",
                params![id, attempt],
                |r| r.get(0),
            )
            .optional()?
        } else {
            log
        };
        let query = if history {
            "SELECT status,CASE WHEN ?3 AND status='completed' THEN result END FROM qiao_attempts
             WHERE task_id=?1 AND number=?2
             UNION ALL SELECT status,CASE WHEN ?3 AND status='completed' THEN result END FROM inbox_tasks
             WHERE id=?1 AND ?2=(SELECT COUNT(*)+1 FROM qiao_attempts WHERE task_id=?1)"
        } else {
            "SELECT status,CASE WHEN ?3 AND status='completed' THEN result END FROM inbox_tasks WHERE id=?1 AND ?2=1"
        };
        let (status, legacy_result) = db
            .query_row(query, params![id, attempt, log.is_none()], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()?
            .context("unknown integration attempt")?;
        Ok(CheckLogAttempt {
            status,
            log: log.map(|value| serde_json::from_str(&value)).transpose()?,
            legacy_result,
        })
    }
}

/// Identity of the private log opened by the integration worker.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct CheckLogIdentity {
    pub path: PathBuf,
    pub device: u64,
    pub inode: u64,
    pub nonce: u128,
}

#[derive(Serialize)]
pub struct NativeProcess {
    pub cwd: String,
    pub worker_pid: u32,
    pub native_pid: u32,
}

#[derive(Serialize)]
pub struct Attempt {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub takeover: Option<crate::operator_steering::TakeoverHistory>,
    pub number: u32,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conflict: Option<MergeConflict>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolution: Option<ResolutionRecord>,
    pub result: Option<String>,
    pub requested_model: Option<String>,
    pub model_selected: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub requested_reasoning_effort: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reasoning_effort_selected: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native_process: Option<NativeProcess>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<crate::activity::TokenUsage>,
}

/// Lease transitions cover direct workers, services, takeovers, cancellation and recovery.
/// Install atomically on the first writable open of an older v5 inbox.
pub(crate) fn install_attempt_tracking(tx: &rusqlite::Transaction<'_>) -> Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS qiao_attempt_details (
            task_id INTEGER NOT NULL REFERENCES inbox_tasks(id), attempt INTEGER NOT NULL,
            started_at_ms INTEGER NOT NULL, ended_at_ms INTEGER, worktree TEXT,
            PRIMARY KEY(task_id,attempt)
         ) WITHOUT ROWID;
         INSERT OR IGNORE INTO qiao_attempt_details(task_id,attempt,started_at_ms)
            SELECT task_id,attempt,MIN(claimed_at_ms) FROM qiao_claim_leases GROUP BY task_id,attempt;
         CREATE TRIGGER IF NOT EXISTS qiao_attempt_started AFTER INSERT ON qiao_claim_leases BEGIN
            INSERT INTO qiao_attempt_details(task_id,attempt,started_at_ms)
            VALUES(NEW.task_id,NEW.attempt,NEW.claimed_at_ms)
            ON CONFLICT(task_id,attempt) DO UPDATE SET ended_at_ms=NULL;
         END;
         CREATE TRIGGER IF NOT EXISTS qiao_attempt_ended AFTER UPDATE OF active ON qiao_claim_leases
         WHEN OLD.active=1 AND NEW.active=0 BEGIN
            UPDATE qiao_attempt_details
            SET ended_at_ms=MAX(started_at_ms,CAST(unixepoch('subsec')*1000 AS INTEGER))
            WHERE task_id=NEW.task_id AND attempt=NEW.attempt;
         END;"
    )?;
    Ok(())
}

#[derive(Clone, Copy)]
pub enum ModelChoice<'a> {
    Inherit,
    Default,
    Set(&'a str),
}

impl ModelChoice<'_> {
    pub(crate) fn apply(
        self,
        tx: &rusqlite::Transaction<'_>,
        id: i64,
        attempt: u32,
    ) -> Result<bool> {
        match self {
            Self::Inherit => Ok(false),
            Self::Default => crate::models::write_choice(tx, id, attempt, None),
            Self::Set(model) => crate::models::write_choice(tx, id, attempt, Some(model)),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReasoningEffortChoice<'a> {
    Inherit,
    Default,
    Set(&'a str),
}

impl ReasoningEffortChoice<'_> {
    pub(crate) fn apply(
        self,
        tx: &rusqlite::Transaction<'_>,
        id: i64,
        attempt: u32,
    ) -> Result<bool> {
        match self {
            Self::Inherit => Ok(false),
            Self::Default => crate::models::write_reasoning_effort(tx, id, attempt, None),
            Self::Set(effort) => crate::models::write_reasoning_effort(tx, id, attempt, Some(effort)),
        }
    }
}

impl Inbox {
    pub fn failed_conflict(&self, id: i64) -> Result<Option<FailedConflict>> {
        if !crate::inbox::has_table(&self.conn, "qiao_merge_conflicts")? {
            return Ok(None);
        }
        let row: Option<(u32,String,String)> = self.conn.query_row(
            "SELECT c.attempt,c.diagnostic,t.result FROM qiao_merge_conflicts c JOIN inbox_tasks t ON t.id=c.task_id
             WHERE t.id=?1 AND t.status='failed' AND c.attempt=(SELECT COUNT(*)+1 FROM qiao_attempts WHERE task_id=?1)",
            [id], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?;
        row.map(|(attempt, json, result)| {
            Ok(FailedConflict {
                attempt,
                conflict: serde_json::from_str(&json)?,
                result,
            })
        })
        .transpose()
    }

    pub fn queue_conflict_resolution(
        &mut self,
        id: i64,
        attempt: u32,
        resolution: &ConflictResolution,
    ) -> Result<()> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        ensure!(
            !crate::state_machine::has_approval_or_applying(&tx)?
                && !tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM qiao_events WHERE kind='run_cancelled')",
                    [],
                    |r| r.get::<_, bool>(0)
                )?,
            "run is cancelled or entering approval"
        );
        ensure!(crate::inbox::has_table(&tx, "qiao_merge_conflicts")? && tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM inbox_tasks t JOIN qiao_merge_conflicts c ON c.task_id=t.id
             WHERE t.id=?1 AND t.agent='integrator' AND t.status='failed' AND c.checks IS NOT NULL
             AND c.attempt=?2 AND ?2=(SELECT COUNT(*)+1 FROM qiao_attempts WHERE task_id=?1))",
            params![id,attempt], |r| r.get::<_,bool>(0))?, "stale attempt or no failed integration conflict");
        schedule_resolution(&tx, id, attempt, resolution)?;
        tx.commit()?;
        Ok(())
    }

    pub fn pending_resolution(&self, id: i64, attempt: u32) -> Result<Option<PendingResolution>> {
        if !crate::inbox::has_table(&self.conn, "qiao_conflict_resolutions")? {
            return Ok(None);
        }
        let row: Option<(String, String, u32, String)> = self
            .conn
            .query_row(
                "SELECT c.diagnostic,c.checks,r.source_attempt,r.resolution FROM qiao_conflict_resolutions r
             JOIN qiao_merge_conflicts c ON c.task_id=r.task_id AND c.attempt=r.source_attempt
             WHERE r.task_id=?1 AND r.attempt=?2",
                params![id, attempt],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        row.map(|(diagnostic, checks, source_attempt, action)| {
            Ok(PendingResolution {
                conflict: serde_json::from_str(&diagnostic)?,
                checks,
                record: ResolutionRecord {
                    source_attempt,
                    action: serde_json::from_str(&action)?,
                },
            })
        })
        .transpose()
    }

    /// Record a local command's launch facts. PIDs are historical observations.
    pub fn record_native_process(
        &self,
        id: i64,
        token: &str,
        cwd: &Path,
        native_pid: u32,
    ) -> Result<()> {
        self.record_launch(id, token, cwd, native_pid, None, None)
    }

    pub fn record_tracked_launch(
        &self,
        id: i64,
        token: &str,
        cwd: &Path,
        lineage: NativeLineage,
    ) -> Result<()> {
        self.record_tracked_launch_with_log(id, token, cwd, lineage, None)
    }

    pub fn record_tracked_launch_with_log(
        &self,
        id: i64,
        token: &str,
        cwd: &Path,
        lineage: NativeLineage,
        log: Option<&CheckLogIdentity>,
    ) -> Result<()> {
        ensure!(
            !lineage.boot.is_empty()
                && !lineage.host.is_empty()
                && !lineage.observer.is_empty()
                && lineage.root.generation != 0,
            "missing native process identity"
        );
        self.record_launch(id, token, cwd, lineage.root.pid, Some(lineage), log)
    }

    fn record_launch(
        &self,
        id: i64,
        token: &str,
        cwd: &Path,
        native_pid: u32,
        lineage: Option<NativeLineage>,
        log: Option<&CheckLogIdentity>,
    ) -> Result<()> {
        ensure!(
            cwd.is_absolute() && native_pid > 0,
            "invalid native process details"
        );
        let tx = rusqlite::Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        // Optional metadata in v4: runs written by older executors have no launch record.
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS qiao_native_processes (
                task_id INTEGER NOT NULL REFERENCES inbox_tasks(id), attempt INTEGER NOT NULL,
                cwd TEXT NOT NULL, worker_pid INTEGER NOT NULL, native_pid INTEGER NOT NULL,
                PRIMARY KEY (task_id, attempt)
             )",
        )?;
        // Consecutive integration steps share one bound log. Only the supervising
        // worker may replace the reaped step's lineage before releasing the next gate.
        if let Some(log) = log {
            tx.execute_batch(
                "CREATE TABLE IF NOT EXISTS qiao_check_logs (
                task_id INTEGER NOT NULL, attempt INTEGER NOT NULL, identity TEXT NOT NULL,
                PRIMARY KEY(task_id,attempt),
                FOREIGN KEY(task_id,attempt) REFERENCES qiao_native_processes(task_id,attempt)
            )",
            )?;
            // The resolver has exited. Bind the first check's log while the same worker
            // still owns this receipt, directory and resolution attempt.
            if crate::inbox::has_table(&tx, "qiao_conflict_resolutions")? {
                tx.execute("INSERT OR IGNORE INTO qiao_check_logs
                    SELECT p.task_id,p.attempt,?5 FROM qiao_native_processes p
                    JOIN qiao_conflict_resolutions r USING(task_id,attempt) JOIN inbox_tasks t ON t.id=p.task_id
                    WHERE t.id=?1 AND t.token=?2 AND t.status='claimed' AND t.agent='integrator'
                    AND p.attempt=(SELECT COUNT(*)+1 FROM qiao_attempts WHERE task_id=?1)
                    AND p.cwd=?3 AND p.worker_pid=?4 AND json_extract(r.resolution,'$.mode')='agent'",
                    params![id,token,cwd.to_str(),std::process::id(),serde_json::to_string(log)?])?;
            }
        }
        if let (Some(log), Some(lineage)) = (log, &lineage) {
            let changed = tx.execute(
                "UPDATE qiao_native_processes AS p SET native_pid=?4
                 WHERE task_id=?1 AND worker_pid=?5 AND cwd=?3
                 AND attempt=(SELECT COUNT(*)+1 FROM qiao_attempts WHERE task_id=?1)
                 AND EXISTS(SELECT 1 FROM inbox_tasks WHERE id=?1 AND agent='integrator' AND status='claimed' AND token=?2)
                 AND EXISTS(SELECT 1 FROM qiao_check_logs l WHERE l.task_id=p.task_id AND l.attempt=p.attempt AND l.identity=?6)",
                params![id,token,cwd.to_str(),native_pid,std::process::id(),serde_json::to_string(log)?],
            )?;
            if changed == 1 {
                ensure!(tx.execute("UPDATE qiao_native_guards SET lineage=?2 WHERE task_id=?1 AND attempt=(SELECT COUNT(*)+1 FROM qiao_attempts WHERE task_id=?1) AND cleared=0",
                    params![id,serde_json::to_string(lineage)?])? == 1, "integration attempt lost its process guard");
                tx.commit()?;
                return Ok(());
            }
        }
        let recorded = tx.execute(
            "INSERT INTO qiao_native_processes(task_id,attempt,cwd,worker_pid,native_pid)
             SELECT id,(SELECT COUNT(*)+1 FROM qiao_attempts WHERE task_id=?1),?3,?4,?5
             FROM inbox_tasks WHERE id=?1 AND token=?2 AND status='claimed'
             AND agent IN (SELECT service_id FROM qiao_run_services
                 WHERE json_extract(adapter_json,'$.transport') IN ('native_cli','desktop_app','builtin'))
             AND (NOT ?6 OR agent='integrator')",
            params![id, token, cwd.to_str().context("expected a UTF-8 working directory")?, std::process::id(), native_pid, log.is_some()],
        )?;
        ensure!(recorded == 1, "task no longer owns this native attempt");
        if let Some(log) = log {
            tx.execute(
                "INSERT INTO qiao_check_logs(task_id,attempt,identity)
                 VALUES(?1,(SELECT COUNT(*)+1 FROM qiao_attempts WHERE task_id=?1),?2)",
                params![id, serde_json::to_string(log)?],
            )?;
        }
        if let Some(lineage) = lineage {
            tx.execute_batch(
                "CREATE TABLE IF NOT EXISTS qiao_native_guards (
                    task_id INTEGER NOT NULL, attempt INTEGER NOT NULL, lineage TEXT NOT NULL,
                    cleared INTEGER NOT NULL DEFAULT 0,
                    PRIMARY KEY(task_id,attempt),
                    FOREIGN KEY(task_id,attempt) REFERENCES qiao_native_processes(task_id,attempt)
                 );
                 CREATE TRIGGER IF NOT EXISTS qiao_checked_abandon BEFORE INSERT ON qiao_attempts
                 WHEN NEW.status='abandoned' AND EXISTS (
                    SELECT 1 FROM qiao_native_guards WHERE task_id=NEW.task_id AND attempt=NEW.number AND cleared=0
                 ) BEGIN SELECT RAISE(ABORT,'native process check required before abandoning this attempt'); END;"
            )?;
            tx.execute(
                "INSERT INTO qiao_native_guards(task_id,attempt,lineage)
                        VALUES(?1,(SELECT COUNT(*)+1 FROM qiao_attempts WHERE task_id=?1),?2)",
                params![id, serde_json::to_string(&lineage)?],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Read only the requested attempt, including in databases without optional launch evidence.
    pub fn check_log_attempt(&self, id: i64, attempt: u32) -> Result<CheckLogAttempt> {
        let tx = self.conn.unchecked_transaction()?;
        let record = CheckLogAttempt::load(&tx, id, attempt)?;
        tx.commit()?;
        Ok(record)
    }

    pub fn attempt_number(&self, id: i64) -> Result<u32> {
        Ok(self.conn.query_row(
            "SELECT COUNT(a.number)+1 FROM inbox_tasks t LEFT JOIN qiao_attempts a ON a.task_id=t.id
             WHERE t.id=?1 GROUP BY t.id",
            [id], |r| r.get(0),
        )?)
    }

    /// The claim receipt pins the attempt before choosing a worktree path.
    pub fn claimed_attempt_number(&self, id: i64, token: &str) -> Result<u32> {
        Ok(self.conn.query_row(
            "SELECT COUNT(a.number)+1 FROM inbox_tasks t LEFT JOIN qiao_attempts a ON a.task_id=t.id
             WHERE t.id=?1 AND t.status='claimed' AND t.token=?2 GROUP BY t.id",
            params![id,token],|r| r.get(0),
        )?)
    }

    /// Includes the current attempt. Historical records never contain receipts.
    pub fn attempts(&self, id: i64) -> Result<Vec<Attempt>> {
        let tx = self.conn.unchecked_transaction()?;
        let history =
            "WITH history AS (SELECT number,status,result FROM qiao_attempts WHERE task_id=?1
            UNION ALL SELECT (SELECT COUNT(*)+1 FROM qiao_attempts WHERE task_id=?1), status, result
            FROM inbox_tasks WHERE id=?1)";
        let query = if crate::models::has_choices(&tx)? {
            format!("{history} SELECT h.number,h.status,h.result,m.model,m.task_id IS NOT NULL FROM history h
                 LEFT JOIN qiao_model_choices m ON m.task_id=?1 AND m.attempt=h.number")
        } else if tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='qiao_attempts')",
            [],
            |r| r.get::<_, bool>(0),
        )? {
            format!("{history} SELECT number,status,result,NULL,0 FROM history")
        } else {
            "SELECT 1 AS number,status,result,NULL,0 FROM inbox_tasks WHERE id=?1".into()
        };
        let has_processes: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='qiao_native_processes')",
            [], |r| r.get(0),
        )?;
        let query = if has_processes {
            format!("SELECT h.*,p.cwd,p.worker_pid,p.native_pid FROM ({query}) h
                     LEFT JOIN qiao_native_processes p ON p.task_id=?1 AND p.attempt=h.number")
        } else {
            format!("SELECT h.*,NULL,NULL,NULL FROM ({query}) h")
        };
        let has_efforts = crate::models::has_reasoning_efforts(&tx)?;
        let query = if has_efforts {
            format!(
                "SELECT h.*,e.reasoning_effort,e.task_id IS NOT NULL FROM ({query}) h
                 LEFT JOIN qiao_reasoning_efforts e ON e.task_id=?1 AND e.attempt=h.number"
            )
        } else {
            format!("SELECT h.*,NULL,0 FROM ({query}) h")
        };
        let query = if crate::inbox::has_table(&tx, "qiao_attempt_details")? {
            format!("SELECT h.*,d.started_at_ms,d.ended_at_ms,d.worktree FROM ({query}) h
                LEFT JOIN qiao_attempt_details d ON d.task_id=?1 AND d.attempt=h.number ORDER BY h.number")
        } else if crate::inbox::has_table(&tx, "qiao_claim_leases")? {
            format!("SELECT h.*,(SELECT MIN(claimed_at_ms) FROM qiao_claim_leases
                WHERE task_id=?1 AND attempt=h.number),NULL,NULL FROM ({query}) h ORDER BY h.number")
        } else {
            format!("SELECT h.*,NULL,NULL,NULL FROM ({query}) h ORDER BY h.number")
        };
        let mut conflicts = std::collections::BTreeMap::new();
        if crate::inbox::has_table(&tx, "qiao_merge_conflicts")? {
            let mut stmt =
                tx.prepare("SELECT attempt,diagnostic FROM qiao_merge_conflicts WHERE task_id=?1")?;
            for row in
                stmt.query_map([id], |r| Ok((r.get::<_, u32>(0)?, r.get::<_, String>(1)?)))?
            {
                let (n, json) = row?;
                conflicts.insert(n, serde_json::from_str(&json)?);
            }
        }
        let mut resolutions = std::collections::BTreeMap::new();
        if crate::inbox::has_table(&tx, "qiao_conflict_resolutions")? {
            let mut stmt = tx.prepare("SELECT attempt,source_attempt,resolution FROM qiao_conflict_resolutions WHERE task_id=?1")?;
            let mut rows = stmt.query([id])?;
            while let Some(r) = rows.next()? {
                resolutions.insert(
                    r.get::<_, u32>(0)?,
                    ResolutionRecord {
                        source_attempt: r.get(1)?,
                        action: serde_json::from_str(&r.get::<_, String>(2)?)?,
                    },
                );
            }
        }
        let mut takeovers = crate::operator_steering::takeover_history(&tx, id)?;
        let mut usage = crate::activity::task_usage(&tx, id)?;
        let attempts = tx
            .prepare(&query)?
            .query_map([id], |r| {
                let number = r.get(0)?;
                Ok(Attempt {
                    takeover: takeovers.remove(&number),
                    number,
                    conflict: conflicts.remove(&number),
                    resolution: resolutions.remove(&number),
                    started_at_ms: r.get(10)?,
                    ended_at_ms: r.get(11)?,
                    worktree: r.get::<_, Option<String>>(12)?.map(PathBuf::from),
                    status: r.get(1)?,
                    result: r.get(2)?,
                    requested_model: r.get(3)?,
                    model_selected: r.get(4)?,
                    requested_reasoning_effort: r.get(8)?,
                    reasoning_effort_selected: r.get(9)?,
                    native_process: match r.get(5)? {
                        Some(cwd) => Some(NativeProcess {
                            cwd,
                            worker_pid: r.get(6)?,
                            native_pid: r.get(7)?,
                        }),
                        None => None,
                    },
                    usage: usage.remove(&number),
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        ensure!(!attempts.is_empty(), "unknown task id");
        tx.commit()?;
        Ok(attempts)
    }

    /// Requeues a failed task. Abandoning a stranded claim requires an explicit
    /// operator decision because the original host may still be doing work.
    pub fn retry(&mut self, id: i64, abandon_claim: bool) -> Result<Task> {
        self.retry_with_model(id, abandon_claim, None, ModelChoice::Inherit)
    }

    pub fn retry_with_model(
        &mut self,
        id: i64,
        abandon_claim: bool,
        expected_attempt: Option<u32>,
        choice: ModelChoice<'_>,
    ) -> Result<Task> {
        self.retry_with_choices(
            id,
            abandon_claim,
            expected_attempt,
            choice,
            ReasoningEffortChoice::Inherit,
        )
    }

    pub fn retry_with_choices(
        &mut self,
        id: i64,
        abandon_claim: bool,
        expected_attempt: Option<u32>,
        choice: ModelChoice<'_>,
        effort: ReasoningEffortChoice<'_>,
    ) -> Result<Task> {
        self.retry_with_choices_and_process_check(
            id,
            abandon_claim,
            expected_attempt,
            choice,
            effort,
            |_| anyhow::bail!("native process check required; use the local Qiao backend"),
        )
    }

    pub fn retry_with_process_check(
        &mut self,
        id: i64,
        abandon_claim: bool,
        expected_attempt: Option<u32>,
        choice: ModelChoice<'_>,
        check: impl FnOnce(&NativeLineage) -> Result<ProcessCheck>,
    ) -> Result<Task> {
        self.retry_with_choices_and_process_check(
            id,
            abandon_claim,
            expected_attempt,
            choice,
            ReasoningEffortChoice::Inherit,
            check,
        )
    }

    pub fn retry_with_choices_and_process_check(
        &mut self,
        id: i64,
        abandon_claim: bool,
        expected_attempt: Option<u32>,
        choice: ModelChoice<'_>,
        effort: ReasoningEffortChoice<'_>,
        check: impl FnOnce(&NativeLineage) -> Result<ProcessCheck>,
    ) -> Result<Task> {
        self.retry_with_feedback(
            id,
            abandon_claim,
            expected_attempt,
            choice,
            effort,
            None,
            check,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn retry_with_feedback(
        &mut self,
        id: i64,
        abandon_claim: bool,
        expected_attempt: Option<u32>,
        choice: ModelChoice<'_>,
        effort: ReasoningEffortChoice<'_>,
        feedback: Option<&str>,
        check: impl FnOnce(&NativeLineage) -> Result<ProcessCheck>,
    ) -> Result<Task> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (status, agent, attempt): (String, String, u32) = tx.query_row(
            "SELECT status,agent,(SELECT COUNT(*)+1 FROM qiao_attempts WHERE task_id=?1)
             FROM inbox_tasks WHERE id=?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        if let ReasoningEffortChoice::Set(value) = effort {
            qiao_protocol::validate_agent_reasoning_effort(&agent, value)?;
        }
        ensure!(
            expected_attempt.is_none_or(|n| n == attempt),
            "retry refers to a stale attempt"
        );
        if !matches!(choice, ModelChoice::Inherit)
            || !matches!(effort, ReasoningEffortChoice::Inherit)
        {
            ensure!(
                expected_attempt.is_some(),
                "selecting a retry model or reasoning effort requires the expected attempt"
            );
            let supports_choice: bool = tx.query_row(
                "SELECT COALESCE(
                    (SELECT supports_model_choice FROM qiao_run_services WHERE service_id=?1),
                    ?2
                 )",
                params![agent, matches!(agent.as_str(), "claude" | "codex")],
                |r| r.get(0),
            )?;
            ensure!(
                supports_choice,
                "model or reasoning effort selection requires a task whose service supports model choice"
            );
        }
        ensure!(
            status == "failed" || (status == "claimed" && abandon_claim),
            "retry requires a failed task or explicit abandonment of a claimed task"
        );
        ensure!(
            !crate::state_machine::has_approval_or_applying(&tx)?,
            "run is entering or has completed approval"
        );
        if status == "claimed" && crate::state_machine::service_uses_local_worker(&tx, &agent)? {
            let has_guards: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='qiao_native_guards')", [], |r| r.get(0))?;
            let json: Option<String> = if has_guards {
                tx.query_row(
                    "SELECT lineage FROM qiao_native_guards WHERE task_id=?1 AND attempt=?2",
                    params![id, attempt],
                    |r| r.get(0),
                )
                .optional()?
            } else {
                None
            };
            let mut lineage: NativeLineage = serde_json::from_str(&json.context(
                "cannot verify this native attempt: no boot-scoped launch identity is recorded; the claim is retained"
            )?)?;
            let check = check(&lineage)?;
            if let Some(reason) = check.refusal {
                let before = lineage.descendants.len();
                lineage
                    .descendants
                    .extend(check.observed.into_iter().filter(|p| *p != lineage.root));
                lineage.descendants.sort_unstable();
                lineage.descendants.dedup();
                if lineage.descendants.len() != before {
                    tx.execute(
                        "UPDATE qiao_native_guards SET lineage=?3 WHERE task_id=?1 AND attempt=?2",
                        params![id, attempt, serde_json::to_string(&lineage)?],
                    )?;
                }
                tx.commit()?;
                anyhow::bail!("{reason}");
            }
            tx.execute(
                "UPDATE qiao_native_guards SET cleared=1 WHERE task_id=?1 AND attempt=?2",
                params![id, attempt],
            )?;
        }
        let archived_status = if status == "claimed" {
            "abandoned"
        } else {
            "failed"
        };
        requeue(&tx, id, attempt, archived_status, choice, effort)?;
        bypass_current_cooldown(&tx, id, &agent, attempt + 1)?;
        if let Some(text) = feedback {
            Self::operator_guidance_in_tx(&tx, id, Some(attempt + 1), text)?;
        }
        let task = crate::inbox::read_task(&tx, id)?;
        tx.commit()?;
        Ok(task)
    }
}

pub(crate) fn requeue(
    tx: &rusqlite::Transaction,
    id: i64,
    attempt: u32,
    archived: &str,
    choice: ModelChoice<'_>,
    effort: ReasoningEffortChoice<'_>,
) -> Result<()> {
    tx.execute(
        "INSERT INTO qiao_attempts(task_id,number,status,result)
        SELECT id,?2,?3,result FROM inbox_tasks WHERE id=?1",
        params![id, attempt, archived],
    )?;
    tx.execute(
        "UPDATE qiao_claim_leases SET active=0 WHERE task_id=?1 AND active=1",
        [id],
    )?;
    tx.execute(
        "UPDATE qiao_task_contracts SET task_rev=task_rev+1 WHERE task_id=?1",
        [id],
    )?;
    crate::state_machine::invalidate_review_candidates_in_tx(tx, id)?;
    tx.execute(
        "UPDATE inbox_tasks SET status='queued',token=NULL,result=NULL WHERE id=?1",
        [id],
    )?;
    choice.apply(tx, id, attempt + 1)?;
    effort.apply(tx, id, attempt + 1)?;
    refresh_blocked(tx, id)
}

pub(crate) fn schedule_transient(
    tx: &rusqlite::Transaction,
    id: i64,
    agent: &str,
    policy: &crate::pipeline::RetryPolicy,
    class: crate::pipeline::TransientClass,
    error: &str,
) -> Result<bool> {
    if policy.max_retries == 0 || !policy.retry_on.contains(&class) {
        return Ok(false);
    }
    tx.execute_batch("CREATE TABLE IF NOT EXISTS qiao_auto_retries (
        task_id INTEGER NOT NULL REFERENCES inbox_tasks(id), failed_attempt INTEGER NOT NULL,
        error_class TEXT NOT NULL, ready_at_ms INTEGER NOT NULL, PRIMARY KEY(task_id,failed_attempt))")?;
    let used: u32 = tx.query_row(
        "SELECT COUNT(*) FROM qiao_auto_retries WHERE task_id=?1",
        [id],
        |r| r.get(0),
    )?;
    if used >= policy.max_retries {
        return Ok(false);
    }
    let attempt = tx.query_row(
        "SELECT COUNT(*)+1 FROM qiao_attempts WHERE task_id=?1",
        [id],
        |r| r.get(0),
    )?;
    let now = crate::state_machine::now_epoch_ms();
    // SQLite uses the system timezone. Keep timezone lookup out of the pure parser.
    let offset = tx.query_row(
        "SELECT unixepoch(?1,'unixepoch','localtime') - ?1",
        [now.div_euclid(1000)],
        |r| r.get(0),
    )?;
    let cap = std::env::var("QIAO_MAX_AUTO_RETRY_DELAY_SECS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(provider_hint::DEFAULT_MAX_DELAY_SECS);
    let hint = provider_hint::parse_with_cap(error, now, offset, cap);
    let backoff = now.saturating_add(policy.backoff_ms(used));
    let due = hint.map_or(backoff, |at| backoff.max(at));
    tx.execute(
        "INSERT INTO qiao_auto_retries VALUES(?1,?2,?3,?4)",
        params![id, attempt, class.as_str(), due],
    )?;
    let model = policy
        .fallback_models
        .get(used as usize)
        .map_or(ModelChoice::Inherit, |m| ModelChoice::Set(m));
    requeue(
        tx,
        id,
        attempt,
        "failed",
        model,
        ReasoningEffortChoice::Inherit,
    )?;
    if class == crate::pipeline::TransientClass::RateLimit {
        record_agent_cooldown(
            tx,
            agent,
            due,
            now,
            error,
            policy.backoff_secs > 1 || hint.is_some(),
        )?;
    }
    Ok(true)
}

pub(crate) fn short_reason(error: &str) -> String {
    let clean = qiao_protocol::redaction::scrub_diagnostic(error);
    let lines = clean.lines().map(str::trim).filter(|s| !s.is_empty());
    let line = lines
        .clone()
        .rev()
        .find(|line| {
            let lower = line.to_ascii_lowercase();
            [
                "usage limit",
                "your limit",
                "rate limit",
                "rate_limit",
                "try again",
                "resets ",
                "too many requests",
                "retry-after",
                "overloaded",
                "at capacity",
                "timed out",
                "connection reset",
                "disconnected",
            ]
            .iter()
            .any(|phrase| lower.contains(phrase))
        })
        .or_else(|| lines.last())
        .unwrap_or("");
    let line = line
        .strip_prefix("inspect retained worktree ")
        .and_then(|tail| tail.split_once(": "))
        .map_or(line, |(_, reason)| reason);
    let line = line
        .strip_prefix("Codex reported a failed turn: ")
        .unwrap_or(line);
    line.chars().take(240).collect()
}

fn record_agent_cooldown(
    tx: &rusqlite::Transaction,
    agent: &str,
    due: i64,
    now: i64,
    reason: &str,
    stagger: bool,
) -> Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS qiao_agent_cooldowns(
        agent TEXT PRIMARY KEY, ready_at_ms INTEGER NOT NULL, error_class TEXT NOT NULL,
        reason TEXT, updated_at_ms INTEGER NOT NULL);
        CREATE TABLE IF NOT EXISTS qiao_agent_cooldown_order(
        agent TEXT NOT NULL, task_id INTEGER NOT NULL, stagger_ms INTEGER NOT NULL,
        PRIMARY KEY(agent,task_id)) WITHOUT ROWID;
        CREATE TRIGGER IF NOT EXISTS qiao_cooldown_new_sibling AFTER INSERT ON inbox_tasks
        WHEN EXISTS(SELECT 1 FROM qiao_agent_cooldowns c WHERE c.agent=NEW.agent
                    AND c.ready_at_ms+20000 > CAST(unixepoch('subsec')*1000 AS INTEGER))
        BEGIN
          INSERT INTO qiao_agent_cooldown_order(agent,task_id,stagger_ms)
            SELECT agent,NEW.id,MIN(20000,MAX(stagger_ms)+2000) FROM qiao_agent_cooldown_order
            WHERE agent=NEW.agent GROUP BY agent;
        END",
    )?;
    // Keep the diagnostic and stagger attached to the winning (latest) reset.
    let updated = tx.execute(
        "INSERT INTO qiao_agent_cooldowns(agent,ready_at_ms,error_class,reason,updated_at_ms)
        VALUES(?1,?2,'rate_limit',?3,?4) ON CONFLICT(agent) DO UPDATE SET
        ready_at_ms=excluded.ready_at_ms,error_class=excluded.error_class,
        reason=excluded.reason,updated_at_ms=excluded.updated_at_ms
        WHERE excluded.ready_at_ms >= qiao_agent_cooldowns.ready_at_ms",
        params![agent, due, short_reason(reason), now],
    )?;
    if updated != 0 {
        tx.execute(
            "DELETE FROM qiao_agent_cooldown_order WHERE agent=?1",
            [agent],
        )?;
        if stagger {
            // Persist queue order at scheduling time. A sibling's claim or completion
            // cannot move another task's wakeup earlier.
            tx.execute(
                "INSERT INTO qiao_agent_cooldown_order(agent,task_id,stagger_ms)
                SELECT agent,id,MIN(10,ROW_NUMBER() OVER (ORDER BY id)-1)*2000 FROM inbox_tasks
                WHERE agent=?1 AND status IN ('queued','claimed')",
                [agent],
            )?;
        }
    }
    Ok(())
}

fn bypass_current_cooldown(
    tx: &rusqlite::Transaction,
    task: i64,
    agent: &str,
    attempt: u32,
) -> Result<()> {
    if !crate::inbox::has_table(tx, "qiao_agent_cooldowns")? {
        return Ok(());
    }
    tx.execute_batch("CREATE TABLE IF NOT EXISTS qiao_manual_retry_windows(
        task_id INTEGER PRIMARY KEY, attempt INTEGER NOT NULL, agent TEXT NOT NULL, through_ms INTEGER NOT NULL)")?;
    tx.execute(
        "INSERT OR REPLACE INTO qiao_manual_retry_windows(task_id,attempt,agent,through_ms)
        SELECT ?1,?2,agent,ready_at_ms FROM qiao_agent_cooldowns WHERE agent=?3",
        params![task, attempt, agent],
    )?;
    Ok(())
}

/// SQL for a task aliased 't'. Only refer to optional tables present in this run.
pub(crate) fn agent_deadline_expr(conn: &rusqlite::Connection) -> Result<String> {
    if !crate::inbox::has_table(conn, "qiao_agent_cooldowns")? {
        return Ok("0".into());
    }
    let stagger = if crate::inbox::has_table(conn, "qiao_agent_cooldown_order")? {
        " + COALESCE((SELECT o.stagger_ms FROM qiao_agent_cooldown_order o
              WHERE o.agent=t.agent AND o.task_id=t.id),0)"
    } else {
        ""
    };
    let manual = if crate::inbox::has_table(conn, "qiao_manual_retry_windows")? {
        let attempt = crate::inbox::current_attempt_expr(conn)?;
        format!("AND NOT EXISTS(SELECT 1 FROM qiao_manual_retry_windows m
             WHERE m.task_id=t.id AND m.agent=t.agent AND m.attempt={attempt} AND m.through_ms>=c.ready_at_ms)")
    } else {
        String::new()
    };
    Ok(format!(
        "COALESCE((SELECT CAST(c.ready_at_ms{stagger} AS INTEGER) FROM qiao_agent_cooldowns c
               WHERE c.agent=t.agent {manual}),0)"
    ))
}

pub(crate) fn deadline_expr(conn: &rusqlite::Connection) -> Result<String> {
    let agent = agent_deadline_expr(conn)?;
    if !crate::inbox::has_table(conn, "qiao_auto_retries")? {
        return Ok(agent);
    }
    let attempt = crate::inbox::current_attempt_expr(conn)?;
    Ok(format!(
        "MAX({agent}, COALESCE((SELECT r.ready_at_ms FROM qiao_auto_retries r
          WHERE r.task_id=t.id AND r.failed_attempt={attempt}-1),0))"
    ))
}

impl Inbox {
    pub fn native_lineage(&self, id: i64, attempt: u32) -> Result<Option<NativeLineage>> {
        if !crate::inbox::has_table(&self.conn, "qiao_native_guards")? {
            return Ok(None);
        }
        let json: Option<String> = self
            .conn
            .query_row(
                "SELECT lineage FROM qiao_native_guards
            WHERE task_id=?1 AND attempt=?2",
                params![id, attempt],
                |r| r.get(0),
            )
            .optional()?;
        Ok(json.map(|s| serde_json::from_str(&s)).transpose()?)
    }

    pub fn retry_wakeup_ms(&self) -> Result<Option<i64>> {
        let deadline = deadline_expr(&self.conn)?;
        if deadline == "0" {
            return Ok(None);
        }
        let deps = crate::inbox::DEPENDENCIES_READY;
        let model = crate::inbox::model_ready_predicate(&self.conn)?;
        let placement = crate::node_placement::local_filter(&self.conn)?;
        Ok(self.conn.query_row(
            &format!(
                "SELECT MIN(due) FROM (SELECT {deadline} AS due FROM inbox_tasks t
                WHERE t.status='queued' AND {deps} AND {model} AND {placement})
             WHERE due > CAST(unixepoch('subsec')*1000 AS INTEGER)"
            ),
            [],
            |r| r.get(0),
        )?)
    }
}

// A join can have several failed ancestors, including paths through other joins.
pub(crate) fn refresh_blocked(tx: &rusqlite::Transaction<'_>, id: i64) -> Result<()> {
    tx.execute(
        "WITH RECURSIVE descendants(id) AS (
             SELECT child_id FROM qiao_deps WHERE parent_id=?1
             UNION SELECT d.child_id FROM qiao_deps d JOIN descendants p ON d.parent_id=p.id
         ), still_blocked(id,cause) AS (
             SELECT id,id FROM inbox_tasks WHERE status='failed'
             UNION SELECT d.child_id,p.cause FROM qiao_deps d JOIN still_blocked p ON d.parent_id=p.id
         ) UPDATE inbox_tasks SET status=CASE WHEN id IN (SELECT id FROM still_blocked) THEN 'blocked' ELSE 'queued' END,
             result=(SELECT 'upstream task ' || MIN(cause) || ' failed' FROM still_blocked WHERE id=inbox_tasks.id)
         WHERE status='blocked' AND id IN (SELECT id FROM descendants)",
        [id],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exponential_backoff_starts_at_base_and_caps_growth() {
        let mut policy = crate::pipeline::RetryPolicy::default_transient();
        assert_eq!(
            (0..8).map(|n| policy.backoff_ms(n)).collect::<Vec<_>>(),
            [
                5_000, 10_000, 20_000, 40_000, 80_000, 160_000, 300_000, 300_000
            ]
        );
        policy.backoff_secs = 1;
        assert_eq!(policy.backoff_ms(0), 1000);
        assert_eq!(policy.backoff_ms(50), 64_000);
        policy.backoff_secs = 600;
        assert_eq!(policy.backoff_ms(50), 600_000);
    }

    #[test]
    fn shared_reset_survives_parallel_failures_reopen_and_manual_retry() -> Result<()> {
        use crate::pipeline::TransientClass::RateLimit;
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("shared.sqlite");
        let mut db = Inbox::open(&path)?;
        let manual = db.enqueue("codex", "manual")?.id;
        let prior = db.claim("codex")?.unwrap();
        db.fail(manual, &prior.token.unwrap(), "permanent failure")?;
        let first = db.enqueue("codex", "first")?.id;
        let second = db.enqueue("codex", "second")?.id;
        let sibling = db.enqueue("codex", "third")?.id;
        let unrelated = db.enqueue("claude", "unaffected")?.id;
        let one = db.claim("codex")?.unwrap();
        let two = db.claim("codex")?.unwrap();
        let now = crate::state_machine::now_epoch_ms();
        db.fail_transient(first, &one.token.unwrap(),
            "inspect retained worktree /tmp/private:\nCodex reported a failed turn\nYou've hit your usage limit. Try again in 3 minutes.", RateLimit)?;
        db.fail_transient(
            second,
            &two.token.unwrap(),
            "HTTP 429; Retry-After: 30",
            RateLimit,
        )?;
        let late = db.enqueue("codex", "arrives during cooldown")?.id;
        let view = Inbox::open_read_only(&path)?;
        let (reset, reason): (i64, String) = view.conn.query_row(
            "SELECT ready_at_ms,reason FROM qiao_agent_cooldowns WHERE agent='codex'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        assert!((now + 180_000..=crate::state_machine::now_epoch_ms() + 180_000).contains(&reset));
        assert_eq!(
            reason,
            "You've hit your usage limit. Try again in 3 minutes."
        );
        let expr = deadline_expr(&view.conn)?;
        let deadlines = || -> Result<Vec<(i64, i64)>> {
            Ok(view
                .conn
                .prepare(&format!(
                    "SELECT t.id,{expr} FROM inbox_tasks t
                WHERE t.status='queued' AND t.agent='codex' ORDER BY t.id"
                ))?
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?)
        };
        assert_eq!(
            deadlines()?,
            [
                (first, reset),
                (second, reset + 2000),
                (sibling, reset + 4000),
                (late, reset + 6000)
            ]
        );
        assert_eq!(view.retry_wakeup_ms()?, Some(reset));
        for _ in 0..9 {
            db.enqueue("codex", "another late sibling")?;
        }
        assert_eq!(deadlines()?.last().unwrap().1, reset + 20_000);
        assert!(db.claim_attempt("codex", sibling, 1)?.is_none());
        assert!(db.claim("codex")?.is_none());
        assert_eq!(db.claim("claude")?.unwrap().id, unrelated);
        db.retry(manual, false)?;
        assert_eq!(db.claim("codex")?.unwrap().id, manual);
        assert!(!view.has_ready_task("codex")?);

        // Advance the clock in stored deadlines. The first claim can proceed while
        // the driver's next future wakeup remains the second task's stable slot.
        let past = crate::state_machine::now_epoch_ms() - 50;
        db.conn
            .execute("UPDATE qiao_auto_retries SET ready_at_ms=0", [])?;
        db.conn
            .execute("UPDATE qiao_agent_cooldowns SET ready_at_ms=?1", [past])?;
        assert_eq!(db.claim("codex")?.unwrap().id, first);
        assert!(db.claim("codex")?.is_none());
        assert_eq!(view.retry_wakeup_ms()?, Some(past + 2000));
        Ok(())
    }

    #[test]
    fn shared_only_wakeup_requires_a_queued_task_with_ready_dependencies() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("agent_only.sqlite");
        let mut db = Inbox::open(&path)?;
        let parent = db.enqueue("claude", "parent")?.id;
        let child = db.enqueue("codex", "child")?.id;
        db.conn.execute(
            "INSERT INTO qiao_deps(parent_id,child_id) VALUES(?1,?2)",
            params![parent, child],
        )?;
        // A five-column cooldown is independently readable without order or auto-retry tables.
        db.conn.execute_batch("CREATE TABLE qiao_agent_cooldowns(agent TEXT PRIMARY KEY,
            ready_at_ms INTEGER NOT NULL,error_class TEXT NOT NULL,reason TEXT,updated_at_ms INTEGER NOT NULL)")?;
        let now = crate::state_machine::now_epoch_ms();
        db.conn.execute(
            "INSERT INTO qiao_agent_cooldowns VALUES('codex',?1,'rate_limit','wait',?2)",
            params![now + 60_000, now],
        )?;
        let reader = Inbox::open_read_only(&path)?;
        assert_eq!(reader.retry_wakeup_ms()?, None);
        let claim = db.claim("claude")?.unwrap();
        db.finish(parent, &claim.token.unwrap(), "complete")?;
        assert_eq!(reader.retry_wakeup_ms()?, Some(now + 60_000));
        assert!(db.claim("codex")?.is_none());
        assert!(!crate::inbox::has_table(&reader.conn, "qiao_auto_retries")?);
        Ok(())
    }

    #[test]
    fn conflict_history_is_optional_on_v5_and_survives_requeue() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("run.sqlite");
        let mut db = Inbox::open(&path)?;
        let id = db.enqueue("codex", "edit")?.id;
        let view = Inbox::open_read_only(&path)?;
        assert!(!crate::inbox::has_table(
            &view.conn,
            "qiao_merge_conflicts"
        )?);
        assert!(view.get(id)?.conflict.is_none() && view.attempts(id)?[0].conflict.is_none());
        let task = db.claim("codex")?.unwrap();
        let token = task.token.unwrap();
        let conflict = MergeConflict {
            worktree: temp.path().join("tree"),
            parent_commits: ["1".repeat(40), "2".repeat(40)],
            merge_bases: vec!["0".repeat(40)],
            conflicted_files: vec!["file".into()],
            summary: "1 unmerged path".into(),
        };
        for _ in 0..2 {
            db.fail_merge_conflict(id, &token, "cannot merge", &conflict, None, None)?;
        }
        assert_eq!(view.get(id)?.conflict, Some(conflict.clone()));
        db.retry(id, false)?;
        assert!(view.get(id)?.conflict.is_none());
        assert_eq!(view.attempts(id)?[0].conflict, Some(conflict));
        assert_eq!(
            view.conn
                .query_row("PRAGMA user_version", [], |r| r.get::<_, i32>(0))?,
            5
        );
        assert_eq!(
            view.conn
                .query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))?,
            "ok"
        );
        Ok(())
    }

    #[test]
    fn retry_budget_and_due_time_survive_reopen_and_exclude_unmatched_errors() -> Result<()> {
        use crate::pipeline::TransientClass::{Timeout, TransientNetwork};
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("db");
        let mut db = Inbox::open(&path)?;
        let flow = serde_json::from_value(serde_json::json!({
            "retry_policy":{"max_retries":1,"retry_on":["timeout"],"backoff_secs":60},
            "nodes":[{"id":"r","agent":"codex","role":"report","instruction":"test"}]
        }))?;
        let other_path = tmp.path().join("unmatched");
        let mut other = Inbox::open(&other_path)?;
        let other_id = other.submit_pipeline(&flow, "request", None)?["r"];
        let nonmatching = other.claim("codex")?.unwrap();
        other.fail_transient(
            other_id,
            &nonmatching.token.unwrap(),
            "connection reset",
            TransientNetwork,
        )?;
        assert_eq!(other.get(other_id)?.status, "failed");
        assert_eq!(other.attempts(other_id)?.len(), 1);
        let id = db.submit_pipeline(&flow, "request", None)?["r"];
        let claim = db.claim("codex")?.unwrap();
        let token = claim.token.unwrap();
        assert_eq!(
            db.fail_transient(id, &token, "timeout", Timeout)?.status,
            "queued"
        );
        drop(db);
        let mut db = Inbox::open_existing(&path)?;
        assert!(db.retry_wakeup_ms()?.is_some());
        assert!(db.claim_attempt("codex", id, 2)?.is_none());
        assert!(db.claim("codex")?.is_none());
        assert!(db.fail_transient(id, &token, "old", Timeout).is_err());
        assert!(db.readiness()?.tasks.iter().all(|t| !t.next_for_role));
        db.conn
            .execute("UPDATE qiao_auto_retries SET ready_at_ms=0", [])?;
        let claim = db.claim_attempt("codex", id, 2)?.unwrap();
        assert_eq!(
            db.fail_transient(id, &claim.token.unwrap(), "timeout again", Timeout)?
                .status,
            "failed"
        );
        assert_eq!(db.attempts(id)?.len(), 2);
        db.retry_with_feedback(
            id,
            false,
            Some(2),
            ModelChoice::Inherit,
            ReasoningEffortChoice::Inherit,
            Some("only once"),
            |_| unreachable!(),
        )?;
        let third = db.claim("codex")?.unwrap();
        assert!(third.instruction.contains("only once"));
        db.fail_transient(id, &third.token.unwrap(), "reset", TransientNetwork)?;
        db.retry(id, false)?;
        let fourth = db.claim("codex")?.unwrap();
        assert!(!fourth.instruction.contains("only once"));
        assert_eq!(
            db.conn
                .pragma_query_value(None, "user_version", |r| r.get::<_, u32>(0))?,
            5
        );
        Ok(())
    }

    #[test]
    fn default_transient_policy_retries_rate_limit_five_times_and_respects_overrides() -> Result<()>
    {
        use crate::pipeline::{
            DEFAULT_TRANSIENT_MAX_RETRIES,
            TransientClass::{RateLimit, Timeout, TransientNetwork},
        };
        let tmp = tempfile::tempdir()?;
        let mut db = Inbox::open(&tmp.path().join("default.sqlite"))?;
        let flow = serde_json::from_value(serde_json::json!({
            "nodes":[{
                "id":"code",
                "agent":"codex",
                "role":"report",
                "model":"gpt-6.2-astra",
                "reasoning_effort":"ultra",
                "instruction":"implement"
            }]
        }))?;
        let id = db.submit_pipeline(&flow, "request", None)?["code"];
        assert!(db.task_retry_policy(id)?.is_none());
        assert_eq!(
            db.effective_retry_policy(id)?.max_retries,
            DEFAULT_TRANSIENT_MAX_RETRIES
        );
        for attempt in 1..=DEFAULT_TRANSIENT_MAX_RETRIES {
            let claim = db.claim_attempt("codex", id, attempt)?.unwrap();
            let class = if attempt % 2 == 0 {
                TransientNetwork
            } else {
                RateLimit
            };
            let task = db.fail_transient(
                id,
                claim.token.as_deref().unwrap(),
                "You’ve hit your usage limit. Try again later.",
                class,
            )?;
            assert_eq!(task.status, "queued");
            assert!(db.retry_wakeup_ms()?.is_some());
            db.conn.execute_batch(
                "UPDATE qiao_auto_retries SET ready_at_ms=0;
                UPDATE qiao_agent_cooldowns SET ready_at_ms=0",
            )?;
        }
        let final_claim = db
            .claim_attempt("codex", id, DEFAULT_TRANSIENT_MAX_RETRIES + 1)?
            .unwrap();
        let exhausted = db.fail_transient(
            id,
            final_claim.token.as_deref().unwrap(),
            "still at capacity",
            RateLimit,
        )?;
        assert_eq!(exhausted.status, "failed");
        let history = db.attempts(id)?;
        assert_eq!(history.len(), (DEFAULT_TRANSIENT_MAX_RETRIES + 1) as usize);
        for attempt in &history {
            assert_eq!(attempt.requested_model.as_deref(), Some("gpt-6.2-astra"));
            assert_eq!(attempt.requested_reasoning_effort.as_deref(), Some("ultra"));
        }

        // Default policy does not auto-retry wall/idle timeouts.
        let mut timeout_db = Inbox::open(&tmp.path().join("timeout.sqlite"))?;
        let tid = timeout_db.submit_pipeline(&flow, "request", None)?["code"];
        let tclaim = timeout_db.claim("codex")?.unwrap();
        assert_eq!(
            timeout_db
                .fail_transient(tid, tclaim.token.as_deref().unwrap(), "timed out", Timeout)?
                .status,
            "failed"
        );

        // Explicit max_retries: 0 disables automatic retries even for rate limits.
        let mut disabled_db = Inbox::open(&tmp.path().join("disabled.sqlite"))?;
        let disabled_flow = serde_json::from_value(serde_json::json!({
            "retry_policy":{"max_retries":0,"retry_on":["rate_limit"]},
            "nodes":[{"id":"r","agent":"codex","role":"report","instruction":"test"}]
        }))?;
        let did = disabled_db.submit_pipeline(&disabled_flow, "request", None)?["r"];
        let dclaim = disabled_db.claim("codex")?.unwrap();
        assert_eq!(
            disabled_db
                .fail_transient(
                    did,
                    dclaim.token.as_deref().unwrap(),
                    "Codex is at capacity",
                    RateLimit
                )?
                .status,
            "failed"
        );
        Ok(())
    }

    #[test]
    fn existing_v5_attempts_survive_read_only_open_migration_retry_and_cancel() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("run.sqlite");
        let mut db = Inbox::open(&path)?;
        let id = db.enqueue("agy", "work")?.id;
        assert!(db.attempts(id)?[0].started_at_ms.is_none());
        let claim = db.claim("agy")?.unwrap().token.unwrap();
        let started = db.attempts(id)?[0].started_at_ms.unwrap();
        // Recreate the original v5 schema with an active lease.
        db.conn.execute_batch("DROP TRIGGER qiao_attempt_started; DROP TRIGGER qiao_attempt_ended; DROP TABLE qiao_attempt_details;")?;
        drop(db);
        let reader = Inbox::open_read_only(&path)?;
        let legacy = reader.attempts(id)?;
        assert_eq!(legacy[0].started_at_ms, Some(started));
        assert!(legacy[0].ended_at_ms.is_none() && legacy[0].worktree.is_none());
        assert!(!crate::inbox::has_table(
            &reader.conn,
            "qiao_attempt_details"
        )?);
        let mut db = Inbox::open(&path)?;
        db.fail(id, &claim, "failed")?;
        let end = reader.attempts(id)?[0].ended_at_ms.unwrap();
        assert!(end >= started);
        db.fail(id, &claim, "failed")?;
        db.retry(id, false)?;
        let attempts = reader.attempts(id)?;
        assert_eq!(attempts[0].ended_at_ms, Some(end));
        assert!(attempts[1].started_at_ms.is_none());
        db.claim("agy")?.unwrap();
        db.cancel_run()?;
        let attempts = reader.attempts(id)?;
        assert!(attempts[1].started_at_ms.unwrap() >= end);
        assert!(attempts[1].ended_at_ms.unwrap() >= attempts[1].started_at_ms.unwrap());
        let version: i64 = reader
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))?;
        assert_eq!(version, 5);
        Ok(())
    }

    #[test]
    fn unrecorded_integration_claim_requires_its_original_worker() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut db = Inbox::open(&dir.path().join("run.sqlite"))?;
        let id = db.enqueue("integrator", "test the candidate")?.id;
        let receipt = db.claim("integrator")?.unwrap().token.unwrap();
        let cursor = db.latest_event_seq()?;
        let error = db
            .retry(id, true)
            .err()
            .context("untracked claim was requeued")?;
        assert!(error.to_string().contains("no boot-scoped launch identity"));
        assert_eq!(db.latest_event_seq()?, cursor);
        assert_eq!(db.claimed_attempt_number(id, &receipt)?, 1);

        // A worker can report a merge conflict before a check process exists.
        db.fail(id, &receipt, "integration merge conflicted")?;
        assert_eq!(db.retry(id, false)?.status, "queued");
        assert_eq!(db.attempt_number(id)?, 2);
        Ok(())
    }

    #[test]
    fn native_launch_evidence_stays_with_the_claim_that_started_it() -> Result<()> {
        check_launch_evidence("codex")?;
        check_launch_evidence("agy-cli")?;
        check_launch_evidence("integrator")
    }

    fn check_launch_evidence(agent: &str) -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("run.sqlite");
        let mut db = Inbox::open(&path)?;
        let id = db.enqueue(agent, "run task")?.id;
        assert!(db.attempts(id)?[0].native_process.is_none());
        let first = db.claim(agent)?.unwrap().token.unwrap();
        let cursor = db.latest_event_seq()?;
        let root = ProcessInstance {
            pid: 123,
            generation: 789,
        };
        let log = (agent == "integrator").then(|| CheckLogIdentity {
            path: dir.path().join("qiao-check.log"),
            device: 5,
            inode: 42,
            nonce: u128::MAX,
        });
        db.record_tracked_launch_with_log(
            id,
            &first,
            dir.path(),
            NativeLineage {
                root,
                boot: "boot".into(),
                host: "host".into(),
                observer: "observer".into(),
                descendants: Vec::new(),
            },
            log.as_ref(),
        )?;
        assert!(
            db.record_native_process(id, &first, dir.path(), 456)
                .is_err()
        );
        assert_eq!(db.latest_event_seq()?, cursor);
        let child = ProcessInstance {
            pid: 456,
            generation: 790,
        };
        assert!(
            db.retry_with_model(id, true, Some(1), ModelChoice::Inherit)
                .is_err()
        );
        assert!(
            db.retry_with_process_check(id, true, Some(1), ModelChoice::Inherit, |lineage| {
                assert_eq!(lineage.root, root);
                Ok(ProcessCheck {
                    observed: vec![child],
                    refusal: Some("still alive".into()),
                })
            })
            .is_err()
        );
        assert!(
            db.conn
                .execute(
                    "INSERT INTO qiao_attempts(task_id,number,status) VALUES(?1,1,'abandoned')",
                    [id]
                )
                .is_err()
        );
        assert_eq!(db.latest_event_seq()?, cursor);
        db.retry_with_process_check(id, true, Some(1), ModelChoice::Inherit, |lineage| {
            assert_eq!(lineage.descendants, [child]);
            Ok(ProcessCheck {
                observed: Vec::new(),
                refusal: None,
            })
        })?;
        let second = db.claim(agent)?.unwrap().token.unwrap();
        assert!(
            db.record_native_process(id, &first, dir.path(), 456)
                .is_err()
        );
        let view = Inbox::open_read_only(&path)?;
        if let Some(log) = log {
            let old = view.check_log_attempt(id, 1)?;
            assert_eq!(old.status, "abandoned");
            assert_eq!(old.log.unwrap().nonce, log.nonce);
            assert!(view.check_log_attempt(id, 2)?.log.is_none());
            assert!(view.check_log_attempt(id, 3).is_err());
        } else {
            assert!(view.check_log_attempt(id, 1).is_err());
        }
        assert!(view.attempts(id)?[1].native_process.is_none());
        db.record_native_process(id, &second, &dir.path().join("other"), 456)?;
        let attempts = view.attempts(id)?;
        let old = attempts[0].native_process.as_ref().unwrap();
        assert_eq!(
            (attempts[0].status.as_str(), old.native_pid),
            ("abandoned", 123)
        );
        assert_eq!(old.cwd, dir.path().to_str().unwrap());
        assert_eq!(attempts[1].native_process.as_ref().unwrap().native_pid, 456);
        Ok(())
    }

    #[test]
    fn retry_preserves_history_and_respects_other_failed_ancestors() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut db = Inbox::open(&dir.path().join("db"))?;
        let a = db.enqueue("w", "a")?;
        let b = db.enqueue("w", "b")?;
        let join = db.enqueue("join", "combine")?;
        db.conn.execute(
            "INSERT INTO qiao_deps(parent_id,child_id) VALUES (?1,?3),(?2,?3)",
            params![a.id, b.id, join.id],
        )?;
        let old_token = db.claim("w")?.unwrap().token.unwrap();
        db.fail(a.id, &old_token, "failed A")?;
        let other = db.claim("w")?.unwrap().token.unwrap();
        db.fail(b.id, &other, "failed B")?;
        db.retry(a.id, false)?;
        assert_eq!(db.get(join.id)?.status, "blocked");
        assert_eq!(
            db.get(join.id)?.result,
            Some(format!("upstream task {} failed", b.id))
        );
        db.retry(b.id, false)?;
        assert_eq!(db.get(join.id)?.status, "queued");
        assert!(db.claim("join")?.is_none());
        let live = db.claim("w")?.unwrap().token.unwrap();
        assert_eq!(db.claimed_attempt_number(a.id, &live)?, 2);
        assert!(db.claimed_attempt_number(a.id, &old_token).is_err());
        assert!(db.finish(a.id, &old_token, "late").is_err());
        assert!(db.retry(a.id, false).is_err());
        db.retry(a.id, true)?;
        assert_eq!(db.attempt_number(a.id)?, 3);
        assert!(db.finish(a.id, &live, "late").is_err());
        let history = db.attempts(a.id)?;
        assert_eq!(history[0].result.as_deref(), Some("failed A"));
        assert_eq!(history[1].status, "abandoned");
        assert_eq!(history[2].status, "queued");
        let last = db.claim("w")?.unwrap().token.unwrap();
        db.finish(a.id, &last, "done")?;
        assert!(db.retry(a.id, true).is_err());
        Ok(())
    }
}
