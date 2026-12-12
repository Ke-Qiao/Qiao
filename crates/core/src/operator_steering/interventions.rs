use super::active_task;
use crate::{
    Inbox, Task,
    contracts::{NATIVE_AGENT_IDS, RegisteredService, RequiredOutput, TaskRole, TransportKind},
    inbox::{cancellation_requested, has_table, read_task, validate_agent, validate_text},
    retry::{self, ModelChoice, NativeLineage, ProcessCheck, ReasoningEffortChoice},
    state_machine::{self, load_registered_service_and_latest_grant, load_task_contract},
};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use std::path::PathBuf;

#[derive(Debug, PartialEq, Eq)]
pub struct OperatorAttempt {
    pub task_id: i64,
    pub attempt: u32,
    pub agent: String,
    pub status: String,
    pub worktree: Option<PathBuf>,
    pub input_base: Option<String>,
    pub native: bool,
    pub lineage: Option<NativeLineage>,
    recorded_process: bool,
    revision: i64,
}

pub struct TakeoverTarget<'a> {
    pub agent: &'a str,
    pub model: Option<&'a str>,
    pub effort: Option<&'a str>,
    pub reason: Option<&'a str>,
}

impl TakeoverTarget<'_> {
    fn service(&self, conn: &Connection, task: i64) -> Result<RegisteredService> {
        validate_agent(self.agent)?;
        let exists = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM qiao_run_services WHERE service_id=?1)",
            [self.agent],
            |r| r.get::<_, bool>(0),
        )?;
        let svc = if exists {
            let (svc, _, grant) = load_registered_service_and_latest_grant(conn, self.agent)?;
            ensure!(
                grant.allowed_stage_roles.contains(&TaskRole::Code),
                "target service has no coding role in this run"
            );
            svc
        } else {
            ensure!(
                NATIVE_AGENT_IDS.contains(&self.agent),
                "target coding service is not registered in this run"
            );
            crate::contracts::builtin_services()
                .remove(self.agent)
                .context("unknown native coding service")?
        };
        ensure!(
            matches!(
                svc.adapter.transport,
                TransportKind::NativeCli | TransportKind::DesktopApp
                    | TransportKind::McpStdio
                    | TransportKind::McpStreamableHttp
            ) && svc
                .capability
                .satisfies(TaskRole::Code, RequiredOutput::GitCandidate),
            "target must be a coding service"
        );
        if matches!(
            svc.adapter.transport,
            TransportKind::McpStdio | TransportKind::McpStreamableHttp
        ) {
            ensure!(
                load_task_contract(conn, task)?
                    .origin_base_commit_oid
                    .is_some(),
                "MCP coding requires a pinned Git project"
            );
        }
        crate::pipeline::validate_worker_choices(&svc, self.model, self.effort)?;
        if let Some(reason) = self.reason {
            validate_text(reason, "takeover reason")?;
        }
        Ok(svc)
    }
}

impl OperatorAttempt {
    fn read(conn: &Connection, id: i64, expected: u32) -> Result<Self> {
        let (task, attempt) = active_task(conn, id, Some(expected))?;
        ensure!(
            matches!(task.status.as_str(), "queued" | "claimed" | "failed"),
            "task is already settled or blocked"
        );
        ensure!(
            task.status != "claimed" || !cancellation_requested(conn, id)?,
            "task cancellation is in progress"
        );
        let contract = load_task_contract(conn, id)?;
        ensure!(
            contract.required_role == TaskRole::Code
                && contract.required_output == RequiredOutput::GitCandidate,
            "operator takeover and human patch require a coding task"
        );
        let worktree: Option<String> = if has_table(conn, "qiao_attempt_details")? {
            conn.query_row(
                "SELECT worktree FROM qiao_attempt_details WHERE task_id=?1 AND attempt=?2",
                params![id, attempt],
                |r| r.get(0),
            )
            .optional()?
            .flatten()
        } else {
            None
        };
        let cwd = if has_table(conn, "qiao_native_processes")? {
            conn.query_row(
                "SELECT cwd FROM qiao_native_processes WHERE task_id=?1 AND attempt=?2",
                params![id, attempt],
                |r| r.get::<_, String>(0),
            )
            .optional()?
        } else {
            None
        };
        let recorded_process = cwd.is_some();
        let worktree = worktree.or(cwd);
        let lineage = if has_table(conn, "qiao_native_guards")? {
            conn.query_row(
                "SELECT lineage FROM qiao_native_guards WHERE task_id=?1 AND attempt=?2",
                params![id, attempt],
                |r| r.get::<_, String>(0),
            )
            .optional()?
            .map(|s| serde_json::from_str(&s))
            .transpose()?
        } else {
            None
        };
        let input_base = conn
            .query_row(
                "SELECT base_commit_oid FROM qiao_input_snapshots WHERE task_id=?1 AND attempt=?2
            ORDER BY snapshot_id DESC LIMIT 1",
                params![id, attempt],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        let native = state_machine::service_uses_local_worker(conn, &task.agent)?;
        Ok(Self {
            task_id: id,
            attempt,
            agent: task.agent,
            status: task.status,
            native,
            lineage,
            recorded_process,
            revision: contract.task_rev,
            worktree: worktree.map(PathBuf::from),
            input_base,
        })
    }

    fn remember_descendants(
        &self,
        tx: &Transaction,
        lineage: &NativeLineage,
        check: ProcessCheck,
    ) -> Result<()> {
        let mut known = lineage.clone();
        known
            .descendants
            .extend(check.observed.into_iter().filter(|p| *p != lineage.root));
        known.descendants.sort_unstable();
        known.descendants.dedup();
        if &known != lineage {
            tx.execute(
                "UPDATE qiao_native_guards SET lineage=?3 WHERE task_id=?1 AND attempt=?2",
                params![self.task_id, self.attempt, serde_json::to_string(&known)?],
            )?;
        }
        Ok(())
    }

    pub(crate) fn ensure_current(&self, conn: &Connection) -> Result<()> {
        ensure!(
            Self::read(conn, self.task_id, self.attempt)? == *self,
            "cas_conflict: attempt changed during intervention"
        );
        Ok(())
    }

    fn verify_worker(
        &self,
        conn: &mut Connection,
        check: impl FnOnce(&NativeLineage) -> Result<ProcessCheck>,
    ) -> Result<()> {
        let read = conn.transaction()?;
        self.ensure_current(&read)?;
        read.commit()?;
        let Some(lineage) = &self.lineage else {
            ensure!(
                !(self.recorded_process || self.native && self.status == "claimed"),
                "cannot verify native attempt: no boot-scoped launch identity is recorded"
            );
            return Ok(());
        };
        let outcome = check(lineage)?;
        if let Some(reason) = outcome.refusal.clone() {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            self.ensure_current(&tx)?;
            self.remember_descendants(&tx, lineage, outcome)?;
            tx.commit()?;
            anyhow::bail!("{reason}");
        }
        Ok(())
    }

    fn confirm_capture(&self, tx: &Transaction) -> Result<()> {
        self.ensure_current(tx)?;
        if self.lineage.is_some() {
            tx.execute(
                "UPDATE qiao_native_guards SET cleared=1 WHERE task_id=?1 AND attempt=?2",
                params![self.task_id, self.attempt],
            )?;
        }
        Ok(())
    }
}

#[derive(serde::Serialize)]
pub struct TakeoverHistory {
    pub from_agent: String,
    pub to_agent: String,
    pub reason: Option<String>,
    pub handoff_commit: Option<String>,
    pub handoff_summary: Option<String>,
}

pub(crate) fn takeover_history(
    conn: &Connection,
    id: i64,
) -> Result<std::collections::BTreeMap<u32, TakeoverHistory>> {
    if !has_table(conn, "qiao_operator_takeovers")? {
        return Ok(Default::default());
    }
    Ok(conn
        .prepare(
            "SELECT attempt,from_agent,to_agent,reason,json_extract(handoff,'$.commit'),
        json_extract(handoff,'$.summary') FROM qiao_operator_takeovers WHERE task_id=?1",
        )?
        .query_map([id], |r| {
            Ok((
                r.get(0)?,
                TakeoverHistory {
                    from_agent: r.get(1)?,
                    to_agent: r.get(2)?,
                    reason: r.get(3)?,
                    handoff_commit: r.get(4)?,
                    handoff_summary: r.get(5)?,
                },
            ))
        })?
        .collect::<rusqlite::Result<_>>()?)
}

/// A plain retry keeps the last operator baseline until a completed revision
/// supersedes it. A later clean takeover explicitly clears the old handoff.
pub(crate) fn handoff_for(conn: &Connection, id: i64, attempt: u32) -> Result<Option<String>> {
    if !has_table(conn, "qiao_operator_takeovers")? {
        return Ok(None);
    }
    Ok(conn.query_row("SELECT handoff FROM qiao_operator_takeovers WHERE task_id=?1 AND attempt<=?2
        AND attempt>COALESCE((SELECT MAX(number) FROM qiao_attempts WHERE task_id=?1 AND status='completed' AND number<?2),0)
        ORDER BY attempt DESC LIMIT 1",params![id,attempt], |r| r.get(0)).optional()?.flatten())
}

/// Retained edits still belong to the coding task, including edits made before a takeover.
/// A completed revision or a takeover without retained edits starts a new comparison.
pub(crate) fn handoff_input(conn: &Connection, id: i64, attempt: u32) -> Result<Option<String>> {
    if !has_table(conn, "qiao_operator_takeovers")? {
        return Ok(None);
    }
    let first: Option<u32> = conn.query_row(
        "SELECT MIN(attempt) FROM qiao_operator_takeovers WHERE task_id=?1 AND attempt<=?2
         AND handoff IS NOT NULL
         AND attempt>COALESCE((SELECT MAX(number) FROM qiao_attempts
             WHERE task_id=?1 AND number<?2 AND status='completed'),0)
         AND attempt>COALESCE((SELECT MAX(attempt) FROM qiao_operator_takeovers
             WHERE task_id=?1 AND attempt<=?2 AND handoff IS NULL),0)",
        params![id, attempt],
        |r| r.get(0),
    )?;
    first
        .map(|n| {
            conn.query_row(
                "SELECT base_commit_oid FROM qiao_input_snapshots
            WHERE task_id=?1 AND attempt=?2-1 ORDER BY snapshot_id DESC LIMIT 1",
                params![id, n],
                |r| r.get(0),
            )
            .context("missing frozen contract input before takeover")
        })
        .transpose()
}

impl Inbox {
    pub fn operator_attempt(&self, id: i64, attempt: u32) -> Result<OperatorAttempt> {
        let read = self.conn.unchecked_transaction()?;
        OperatorAttempt::read(&read, id, attempt)
    }

    pub fn check_takeover_target(&self, task: i64, target: &TakeoverTarget) -> Result<()> {
        target.service(&self.conn, task)?;
        Ok(())
    }

    pub fn attempt_handoff(&self, id: i64, attempt: u32) -> Result<Option<String>> {
        handoff_for(&self.conn, id, attempt)
    }

    /// The owning supervisor observes the version fence and stops its own process
    /// group. A stale completion is refused even if it races the cancellation poll.
    pub fn request_takeover_stop(
        &mut self,
        state: &OperatorAttempt,
        target: &TakeoverTarget,
        check: impl FnOnce(&NativeLineage) -> Result<ProcessCheck>,
    ) -> Result<()> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        target.service(&tx, state.task_id)?;
        ensure!(
            OperatorAttempt::read(&tx, state.task_id, state.attempt)? == *state,
            "cas_conflict: native attempt changed"
        );
        ensure!(
            state.native && state.status == "claimed",
            "force-stop requires a claimed local native attempt"
        );
        let lineage = state
            .lineage
            .as_ref()
            .context("cannot verify local supervisor: missing native launch identity")?;
        // Verify host/boot/observer before asking even a cooperating worker to stop.
        state.remember_descendants(&tx, lineage, check(lineage)?)?;
        tx.execute("UPDATE qiao_task_contracts SET current_input_version=current_input_version+1, task_rev=task_rev+1
            WHERE task_id=?1 AND current_input_version=(SELECT s.input_version FROM qiao_claim_leases l
            JOIN qiao_input_snapshots s USING(snapshot_id) WHERE l.task_id=?1 AND l.active=1)", [state.task_id])?;
        tx.commit()?;
        Ok(())
    }

    /// The CLI holds the worker's per-task lock across this call. Check OS
    /// identities and capture Git outside the SQLite writer, then compare the
    /// attempt again before publishing. Other tasks can keep recording activity.
    pub fn operator_takeover(
        &mut self,
        state: &OperatorAttempt,
        target: &TakeoverTarget,
        check: impl FnOnce(&NativeLineage) -> Result<ProcessCheck>,
        capture: impl FnOnce() -> Result<Option<String>>,
    ) -> Result<(Task, Option<String>)> {
        target.service(&self.conn, state.task_id)?;
        state.verify_worker(&mut self.conn, check)?;
        let handoff = capture()?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        state.confirm_capture(&tx)?;
        let svc = target.service(&tx, state.task_id)?;
        if !tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM qiao_run_services WHERE service_id=?1)",
            [target.agent],
            |r| r.get::<_, bool>(0),
        )? {
            state_machine::register_service_in_tx(&tx, &svc, &svc.default_grant, "runtime_attach")?;
        }
        let id = state.task_id;
        let next = state.attempt.checked_add(1).context("attempt overflow")?;
        let archived = if state.status == "claimed" {
            "abandoned"
        } else {
            &state.status
        };
        tx.execute(
            "UPDATE inbox_tasks SET agent=?2 WHERE id=?1",
            params![id, target.agent],
        )?;
        retry::requeue(
            &tx,
            id,
            state.attempt,
            archived,
            ModelChoice::Inherit,
            ReasoningEffortChoice::Inherit,
        )?;
        if state.agent != target.agent {
            // Model IDs and effort defaults belong to their original service.
            tx.execute(
                "DELETE FROM qiao_model_choices WHERE task_id=?1 AND attempt=?2",
                params![id, next],
            )?;
            if has_table(&tx, "qiao_reasoning_efforts")? {
                tx.execute(
                    "DELETE FROM qiao_reasoning_efforts WHERE task_id=?1 AND attempt=?2",
                    params![id, next],
                )?;
            }
        }
        if let Some(model) = target.model {
            ModelChoice::Set(model).apply(&tx, id, next)?;
        }
        if let Some(effort) = target.effort {
            ReasoningEffortChoice::Set(effort).apply(&tx, id, next)?;
        }
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS qiao_operator_takeovers(
            task_id INTEGER NOT NULL REFERENCES inbox_tasks(id), attempt INTEGER NOT NULL,
            from_agent TEXT NOT NULL, to_agent TEXT NOT NULL, reason TEXT, handoff TEXT,
            PRIMARY KEY(task_id,attempt)) WITHOUT ROWID",
        )?;
        tx.execute(
            "INSERT INTO qiao_operator_takeovers VALUES(?1,?2,?3,?4,?5,?6)",
            params![id, next, state.agent, target.agent, target.reason, handoff],
        )?;
        if let Some(raw) = &handoff {
            let data: serde_json::Value = serde_json::from_str(raw)?;
            let summary = data["summary"]
                .as_str()
                .context("missing handoff summary")?;
            Self::operator_guidance_in_tx(&tx, id, Some(next), summary)?;
        } else if let Some(reason) = target.reason {
            Self::operator_guidance_in_tx(&tx, id, Some(next), reason)?;
        }
        tx.execute(
            "INSERT INTO qiao_events(task_id,kind,status) VALUES(?1,'task_taken_over','queued')",
            [id],
        )?;
        let task = read_task(&tx, id)?;
        tx.commit()?;
        Ok((task, handoff))
    }

    pub fn operator_human_patch(
        &mut self,
        state: &OperatorAttempt,
        check: impl FnOnce(&NativeLineage) -> Result<ProcessCheck>,
        capture: impl FnOnce() -> Result<String>,
    ) -> Result<Task> {
        ensure!(
            matches!(state.status.as_str(), "claimed" | "failed"),
            "human patch requires a retained coding attempt"
        );
        state.verify_worker(&mut self.conn, check)?;
        let result = capture()?;
        validate_text(&result, "human candidate")?;
        let gate = self.contract_gate(state.task_id)?;
        let verified = if let Some(gate) = gate {
            let project = self
                .project()?
                .context("human contract capture requires a project")?;
            let commit = crate::review::checked_commit_result(Some(&result), &project)?;
            let base = state
                .input_base
                .as_deref()
                .context("missing frozen contract input")?;
            gate.verify_operator(self, state, &project, base, &commit)?;
            Some((base, commit))
        } else {
            None
        };
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        state.confirm_capture(&tx)?;
        let id = state.task_id;
        if let Some((base, commit)) = verified {
            crate::contract_gate::publish(&tx, id, &commit, Some(base))?;
        }
        tx.execute(
            "UPDATE inbox_tasks SET status='completed',token=NULL,result=?2 WHERE id=?1",
            params![id, result],
        )?;
        tx.execute(
            "UPDATE qiao_claim_leases SET active=0 WHERE task_id=?1 AND active=1",
            [id],
        )?;
        tx.execute(
            "UPDATE qiao_task_contracts SET task_rev=task_rev+1 WHERE task_id=?1",
            [id],
        )?;
        retry::refresh_blocked(&tx, id)?;
        tx.execute(
            "INSERT INTO qiao_events(task_id,kind,status) VALUES(?1,'human_patched','completed')",
            [id],
        )?;
        state_machine::maybe_publish_review_candidate_in_tx(
            &tx,
            id,
            &result,
            state_machine::now_epoch_ms(),
            true,
        )?;
        let task = read_task(&tx, id)?;
        tx.commit()?;
        Ok(task)
    }
}
