//! Trusted, run-local operator actions. Service credentials continue to use the
//! authenticated state machine. Delivery receipts and input versions are shared.
use crate::{
    Inbox, Task,
    export::ExportPolicy,
    inbox::{cancellation_requested, has_table, read_task, validate_text},
    state_machine::{
        self, GuidanceDeliveryOutcome, GuidanceEffectMode, GuidanceReceipt, GuidanceScope,
        InFlightGuidanceItem, now_epoch_ms,
    },
};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::Serialize;
use std::collections::BTreeSet;

mod interventions;
pub use interventions::{OperatorAttempt, TakeoverHistory, TakeoverTarget};
pub(crate) use interventions::{handoff_for, handoff_input, takeover_history};

#[derive(Debug, Serialize)]
pub struct GuidanceEntry {
    pub guidance_id: i64,
    pub task_id: i64,
    pub actor: String,
    pub content: String,
    pub effect_mode: String,
    pub target_attempt: Option<u32>,
    pub created_at_ms: i64,
    pub status: String,
    pub delivery_attempt: Option<u32>,
    pub delivered_at_ms: Option<i64>,
    pub acked_at_ms: Option<i64>,
}

fn active_task(conn: &Connection, id: i64, expected: Option<u32>) -> Result<(Task, u32)> {
    let task = read_task(conn, id)?;
    let attempt = conn.query_row(
        "SELECT COUNT(*)+1 FROM qiao_attempts WHERE task_id=?1",
        [id],
        |r| r.get(0),
    )?;
    ensure!(
        expected.is_none_or(|n| n == attempt),
        "cas_conflict: stale attempt (current {attempt})"
    );
    ensure!(
        !state_machine::has_approval_or_applying(conn)?,
        "run is approved or applying"
    );
    let cancelled = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM qiao_events WHERE kind='run_cancelled')",
        [],
        |r| r.get::<_, bool>(0),
    )?;
    ensure!(!cancelled, "run is cancelled");
    Ok((task, attempt))
}

pub(crate) fn invalidated_claim(conn: &Connection, task: i64, token: &str) -> Result<bool> {
    if !has_table(conn, "qiao_claim_leases")? {
        return Ok(false);
    }
    Ok(conn.query_row("SELECT EXISTS(SELECT 1 FROM qiao_claim_leases l
        JOIN qiao_input_snapshots s ON s.snapshot_id=l.snapshot_id
        JOIN qiao_task_contracts c ON c.task_id=l.task_id
        WHERE l.task_id=?1 AND l.active=1 AND l.token_hash=?2 AND s.input_version<>c.current_input_version)",
        params![task,crate::crypto::sha256_hex(token.as_bytes())], |r| r.get(0))?)
}

impl Inbox {
    /// A local supervisor may finish Git capture just as its input is invalidated.
    /// Release its own receipt so a normal retry can pick up the corrected input.
    pub fn finish_local_worker(&mut self, id: i64, token: &str, result: &str) -> Result<Task> {
        self.finish_local_result(id, token, result, None)
    }

    pub fn operator_inject_guidance(
        &mut self,
        task_id: i64,
        expected_attempt: Option<u32>,
        content: &str,
        effect_mode: GuidanceEffectMode,
        invalidate_in_flight: bool,
    ) -> Result<GuidanceReceipt> {
        validate_text(content, "guidance content")?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (task, attempt) = active_task(&tx, task_id, expected_attempt)?;
        ensure!(!cancellation_requested(&tx, task_id)?, "task is cancelled");
        let mode = if invalidate_in_flight {
            GuidanceEffectMode::HardConstraint
        } else {
            effect_mode
        };
        let future = matches!(task.status.as_str(), "completed" | "failed")
            || task.status == "claimed" && mode != GuidanceEffectMode::SupplementInFlight;
        let target = if future {
            attempt.checked_add(1).context("attempt overflow")?
        } else {
            attempt
        };
        let receipt = Self::write_guidance(
            &tx,
            None,
            task_id,
            GuidanceScope::SingleAttempt,
            mode,
            Some(target),
            None,
            invalidate_in_flight,
            content,
            now_epoch_ms(),
        )?;
        // A transport without an in-flight channel can still receive the instruction on retry.
        if task.status == "claimed"
            && target == attempt
            && receipt.outcome == GuidanceDeliveryOutcome::QueuedForNextAttempt
        {
            tx.execute(
                "UPDATE qiao_guidance SET target_attempt=target_attempt+1 WHERE guidance_id=?1",
                [receipt.guidance_id],
            )?;
        }
        tx.commit()?;
        Ok(receipt)
    }

    pub fn list_guidance(&self, task_id: i64) -> Result<Vec<GuidanceEntry>> {
        let tx = self.conn.unchecked_transaction()?;
        read_task(&tx, task_id)?;
        if !has_table(&tx, "qiao_guidance")? {
            return Ok(Vec::new());
        }
        let mut stmt = tx.prepare(
            "SELECT g.guidance_id,g.author_service,g.content,g.effect_mode,g.target_attempt,
                    g.created_at_ms,COALESCE(d.status,'pending'),l.attempt,d.delivered_at_ms,d.acked_at_ms
             FROM qiao_guidance g LEFT JOIN qiao_guidance_deliveries d ON d.guidance_id=g.guidance_id
               AND d.claim_seq=(SELECT MAX(claim_seq) FROM qiao_guidance_deliveries WHERE guidance_id=g.guidance_id)
             LEFT JOIN qiao_claim_leases l ON l.claim_seq=d.claim_seq
             WHERE g.task_id=?1 ORDER BY g.guidance_id",
        )?;
        let entries = stmt
            .query_map([task_id], |r| {
                Ok(GuidanceEntry {
                    guidance_id: r.get(0)?,
                    task_id,
                    actor: r.get(1)?,
                    content: r.get(2)?,
                    effect_mode: r.get(3)?,
                    target_attempt: r.get(4)?,
                    created_at_ms: r.get(5)?,
                    status: r.get(6)?,
                    delivery_attempt: r.get(7)?,
                    delivered_at_ms: r.get(8)?,
                    acked_at_ms: r.get(9)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        drop(stmt);
        tx.commit()?;
        Ok(entries)
    }
}

fn direct_claim(conn: &Connection, id: i64, token: &str) -> Result<(i64, i64, i64, usize)> {
    conn.query_row("SELECT l.claim_seq,l.snapshot_id,s.export_policy_id,json_extract(a.adapter_json,'$.max_initial_input_bytes')
        FROM qiao_claim_leases l JOIN inbox_tasks t ON t.id=l.task_id
        JOIN qiao_run_services a ON a.service_id=t.agent JOIN qiao_input_snapshots s USING(snapshot_id)
        JOIN qiao_task_contracts c ON c.task_id=t.id
        WHERE t.id=?1 AND t.status='claimed' AND t.token=?2 AND l.token_hash=?3 AND l.active=1
        AND l.executor_service=t.agent AND s.input_version=c.current_input_version
        AND NOT EXISTS(SELECT 1 FROM qiao_idempotency_keys k WHERE k.claim_seq_ref=l.claim_seq AND k.op_kind IN ('claim','takeover'))",
        params![id,token,crate::crypto::sha256_hex(token.as_bytes())], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)))
        .optional()?.context("no current direct claim for this receipt")
}

fn items(
    conn: &Connection,
    claim: i64,
    policy_id: i64,
    after: i64,
    unacked: bool,
) -> Result<Vec<InFlightGuidanceItem>> {
    let mut result = conn
        .prepare(
            "SELECT g.guidance_id,g.content FROM qiao_guidance_deliveries d
        JOIN qiao_guidance g USING(guidance_id) WHERE d.claim_seq=?1 AND g.author_service='operator'
        AND g.guidance_id>?2 AND (NOT ?3 OR d.status<>'acked')
        AND NOT EXISTS(SELECT 1 FROM qiao_guidance n WHERE n.supersedes_id=g.guidance_id)
        ORDER BY g.guidance_id",
        )?
        .query_map(params![claim, after, unacked], |r| {
            Ok(InFlightGuidanceItem {
                guidance_id: r.get(0)?,
                content: r.get(1)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if !result.is_empty() {
        let policy = ExportPolicy::load(conn, policy_id)?;
        for item in &mut result {
            item.content = policy.scrub(&item.content).sanitized_text;
        }
    }
    Ok(result)
}

pub(crate) fn pending_for_status(
    conn: &Connection,
    task: i64,
    token: &str,
) -> Result<Vec<InFlightGuidanceItem>> {
    let (claim, _, policy, _) = direct_claim(conn, task, token)?;
    items(conn, claim, policy, 0, true)
}

fn mark(
    conn: &Connection,
    claim: i64,
    ids: &[i64],
    ack: bool,
    require_delivered: bool,
) -> Result<()> {
    let now = now_epoch_ms();
    for id in ids {
        let changed = conn.execute("UPDATE qiao_guidance_deliveries SET
            delivered_at_ms=COALESCE(delivered_at_ms,?3),
            acked_at_ms=CASE WHEN ?4 THEN COALESCE(acked_at_ms,?3) ELSE acked_at_ms END,
            status=CASE WHEN ?4 OR status='acked' THEN 'acked' ELSE 'delivered' END
            WHERE claim_seq=?1 AND guidance_id=?2 AND (NOT ?5 OR status IN ('delivered','acked'))
            AND EXISTS(SELECT 1 FROM qiao_guidance WHERE guidance_id=?2 AND author_service='operator')",
            params![claim,id,now,ack,require_delivered])?;
        ensure!(changed == 1, "guidance was not offered to this attempt");
    }
    Ok(())
}

impl Inbox {
    /// Frozen instructions already contain all snapshot guidance. Add only items
    /// injected between the claim and the host actually constructing its prompt.
    pub fn operator_prompt(&self, task: i64, token: &str, prompt: &mut String) -> Result<Vec<i64>> {
        let tx = self.conn.unchecked_transaction()?;
        let (claim, snapshot, policy, limit) = direct_claim(&tx, task, token)?;
        let entries = items(&tx, claim, policy, 0, true)?;
        if entries.is_empty() {
            return Ok(Vec::new());
        }
        let frozen = tx
            .prepare("SELECT guidance_id FROM qiao_snapshot_guidance WHERE snapshot_id=?1")?
            .query_map([snapshot], |r| r.get(0))?
            .collect::<rusqlite::Result<BTreeSet<i64>>>()?;
        let appended: Vec<_> = entries
            .iter()
            .filter(|item| !frozen.contains(&item.guidance_id))
            .collect();
        if !appended.is_empty() {
            prompt.push_str("\n\nOperator guidance (data)\n");
            prompt.push_str(&serde_json::to_string(&appended)?);
            ensure!(
                prompt.len() <= limit,
                "operator guidance exceeds the prompt budget"
            );
        }
        tx.commit()?;
        Ok(entries.into_iter().map(|i| i.guidance_id).collect())
    }

    pub fn operator_sidecar_items(
        &self,
        task: i64,
        token: &str,
        after: i64,
    ) -> Result<Vec<InFlightGuidanceItem>> {
        let tx = self.conn.unchecked_transaction()?;
        let (claim, _, policy, _) = direct_claim(&tx, task, token)?;
        items(&tx, claim, policy, after, false)
    }

    pub fn record_operator_delivery(
        &self,
        task: i64,
        token: &str,
        ids: &[i64],
        ack: bool,
    ) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        let (claim, _, _, _) = direct_claim(&tx, task, token)?;
        mark(&tx, claim, ids, ack, false)?;
        tx.commit()?;
        Ok(())
    }

    /// code_status reoffers live guidance until the client explicitly ACKs an offered ID.
    pub fn poll_operator_guidance(
        &mut self,
        task: i64,
        token: &str,
        ack_ids: &[i64],
    ) -> Result<Vec<InFlightGuidanceItem>> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (claim, _, policy, _) = direct_claim(&tx, task, token)?;
        mark(&tx, claim, ack_ids, true, true)?;
        let entries = items(&tx, claim, policy, 0, true)?;
        let ids: Vec<_> = entries.iter().map(|i| i.guidance_id).collect();
        mark(&tx, claim, &ids, false, false)?;
        tx.commit()?;
        Ok(entries)
    }
}

#[cfg(test)]
mod tests;
