use super::{AutoHealPolicy, ReviewVerdict, current_attempt, dossier};
use crate::{
    Inbox,
    activity::TokenUsage,
    inbox::has_table,
    pipeline::Project,
    retry::{ModelChoice, ReasoningEffortChoice},
    review::revise_in_tx,
};
use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::Serialize;
use std::fmt::Write;

const CHECK: &str = "check_failure";
const REJECT: &str = "review_reject";

#[derive(Debug, Serialize)]
pub struct HealRound {
    pub round: u32,
    pub trigger_task_id: i64,
    pub trigger_attempt: u32,
    pub trigger_kind: String,
    pub target_task_id: i64,
    pub revised_attempt: u32,
    pub tokens_used_snapshot: u64,
    pub feedback_summary: String,
    pub created_at: String,
}

#[derive(Debug, Serialize)]
pub struct HealStatus {
    pub policy: Option<AutoHealPolicy>,
    pub rounds_used: u32,
    pub tokens_used: u64,
    pub usage_complete: bool,
    pub budget_exhausted: bool,
    pub exhausted_reason: Option<String>,
    pub ledger: Vec<HealRound>,
}

fn policy(db: &Connection) -> Result<Option<AutoHealPolicy>> {
    if !has_table(db, "qiao_pipeline_template")? {
        return Ok(None);
    }
    let raw: Option<String> = db.query_row(
        "SELECT COALESCE(json_extract(body,'$.auto_heal'),
        json_extract(body,'$.heal_budget')) FROM qiao_pipeline_template",
        [],
        |r| r.get(0),
    )?;
    raw.map(|s| {
        let p: AutoHealPolicy = serde_json::from_str(&s)?;
        p.validate()?;
        Ok(p)
    })
    .transpose()
}

fn queue(tx: &Transaction<'_>, task: i64, attempt: u32, kind: &str, feedback: &str) -> Result<()> {
    // Durable before a worker reports completion. A restarted driver can consume exactly
    // this attempt; a manual retry or revision makes the row ineligible.
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS qiao_auto_heal_triggers(
        task_id INTEGER NOT NULL REFERENCES inbox_tasks(id), attempt INTEGER NOT NULL,
        kind TEXT NOT NULL, feedback TEXT NOT NULL, state TEXT NOT NULL DEFAULT 'pending',
        PRIMARY KEY(task_id,attempt)) WITHOUT ROWID",
    )?;
    tx.execute(
        "INSERT OR IGNORE INTO qiao_auto_heal_triggers(task_id,attempt,kind,feedback)
        VALUES(?1,?2,?3,?4)",
        params![task, attempt, kind, feedback],
    )?;
    Ok(())
}

pub(super) fn queue_review(
    tx: &Transaction<'_>,
    task: i64,
    attempt: u32,
    review: &ReviewVerdict,
) -> Result<()> {
    if policy(tx)?.is_some_and(|p| {
        p.max_revisions > 0
            && p.on_review_reject
            && review.findings.iter().any(|f| f.severity >= p.min_severity)
    }) {
        queue(tx, task, attempt, REJECT, "")?;
    }
    Ok(())
}

pub(crate) fn queue_check_failure(tx: &Transaction<'_>, task: i64, feedback: &str) -> Result<()> {
    if policy(tx)?.is_some_and(|p| p.max_revisions > 0 && p.on_check_failure) {
        let feedback = qiao_protocol::redaction::diagnostic_tail(feedback, 12 * 1024);
        queue(tx, task, current_attempt(tx, task)?, CHECK, &feedback)?;
    }
    Ok(())
}

fn token_total(db: &Connection) -> Result<(u64, bool)> {
    // One final cumulative report per attempt. Normalized input already includes cache.
    let reports = if has_table(db, "qiao_token_usage")? {
        "SELECT task_id,attempt,usage FROM qiao_token_usage"
    } else {
        "SELECT NULL AS task_id,NULL AS attempt,NULL AS usage WHERE 0"
    };
    let has_leases = has_table(db, "qiao_claim_leases")?;
    let claims = if has_leases {
        "UNION SELECT task_id,attempt FROM qiao_claim_leases WHERE executor_service<>'integrator'"
    } else {
        ""
    };
    let resolvers = if has_leases && has_table(db, "qiao_conflict_resolutions")? {
        "UNION SELECT task_id,attempt FROM qiao_conflict_resolutions
         WHERE json_extract(resolution,'$.mode')='agent' AND EXISTS(SELECT 1 FROM qiao_claim_leases l
            WHERE l.task_id=qiao_conflict_resolutions.task_id AND l.attempt=qiao_conflict_resolutions.attempt)"
    } else {
        ""
    };
    let mut stmt = db.prepare(&format!(
        "WITH reported AS ({reports}), billable AS (
        SELECT task_id,attempt FROM reported {claims} {resolvers})
        SELECT r.usage FROM billable b LEFT JOIN reported r USING(task_id,attempt)"
    ))?;
    let mut rows = stmt.query([])?;
    let (mut total, mut complete) = (0u64, true);
    while let Some(row) = rows.next()? {
        let raw: Option<String> = row.get(0)?;
        let u: TokenUsage = raw
            .map(|s| serde_json::from_str(&s))
            .transpose()?
            .unwrap_or_default();
        complete &= u.input_tokens.is_some() && u.output_tokens.is_some();
        total = total
            .saturating_add(u.input_tokens.unwrap_or(0))
            .saturating_add(u.output_tokens.unwrap_or(0));
    }
    Ok((total, complete))
}

fn rounds(db: &Connection) -> Result<u32> {
    if !has_table(db, "qiao_auto_heal_ledger")? {
        return Ok(0);
    }
    Ok(db.query_row(
        "SELECT COALESCE(MAX(round),0) FROM qiao_auto_heal_ledger",
        [],
        |r| r.get(0),
    )?)
}

fn exhausted(db: &Connection) -> Result<Option<String>> {
    if !has_table(db, "qiao_events")? {
        return Ok(None);
    }
    Ok(db
        .query_row(
            "SELECT status FROM qiao_events WHERE kind='auto_heal_budget_exhausted'
        ORDER BY seq LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()?)
}

struct Trigger {
    task: i64,
    attempt: u32,
    kind: String,
    feedback: String,
}

fn pending(db: &Connection) -> Result<Vec<Trigger>> {
    if !has_table(db, "qiao_auto_heal_triggers")? {
        return Ok(Vec::new());
    }
    let mut stmt = db.prepare("SELECT h.task_id,h.attempt,h.kind,h.feedback
        FROM qiao_auto_heal_triggers h JOIN inbox_tasks t ON t.id=h.task_id
        WHERE h.state='pending' AND h.attempt=(SELECT COUNT(*)+1 FROM qiao_attempts WHERE task_id=t.id)
        AND NOT EXISTS(SELECT 1 FROM qiao_events WHERE kind='run_cancelled')
        AND NOT EXISTS(SELECT 1 FROM qiao_approval)
        AND ((h.kind='check_failure' AND t.status='failed') OR (h.kind='review_reject' AND t.status='completed'))
        ORDER BY h.task_id")?;
    Ok(stmt
        .query_map([], |r| {
            Ok(Trigger {
                task: r.get(0)?,
                attempt: r.get(1)?,
                kind: r.get(2)?,
                feedback: r.get(3)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?)
}

impl Trigger {
    fn finish(&self, tx: &Transaction<'_>, state: &str) -> Result<()> {
        tx.execute(
            "UPDATE qiao_auto_heal_triggers SET state=?3 WHERE task_id=?1 AND attempt=?2",
            params![self.task, self.attempt, state],
        )?;
        Ok(())
    }

    fn targets(&self, tx: &Transaction<'_>) -> Result<Vec<(dossier::Ancestor, String)>> {
        let mut code = dossier::ancestors(tx, self.task)?;
        code.retain(|a| !a.integrated);
        if self.kind == CHECK {
            let has_direct = code.iter().any(|a| a.direct);
            return Ok(code
                .into_iter()
                .filter(|a| a.direct || !has_direct)
                .map(|a| (a, self.feedback.clone()))
                .collect());
        }
        let raw: String = tx.query_row(
            "SELECT body FROM qiao_review_verdicts WHERE task_id=?1 AND attempt=?2",
            params![self.task, self.attempt],
            |r| r.get(0),
        )?;
        let review: ReviewVerdict = serde_json::from_str(&raw)?;
        let mut targets = Vec::new();
        for a in code {
            let mut findings = review
                .findings
                .iter()
                .filter(|f| f.target_node.is_none() || f.target_node == a.slug)
                .peekable();
            if findings.peek().is_none() {
                continue;
            }
            let mut feedback = format!(
                "Review requested changes: {}",
                dossier::prefix(&review.summary, 2048)
            );
            for f in findings {
                write!(feedback, "\n{}", serde_json::to_string(f)?)?;
                if feedback.len() >= 8192 {
                    break;
                }
            }
            targets.push((a, dossier::prefix(&feedback, 8192)));
        }
        Ok(targets)
    }
}

fn has_claimed_descendant(db: &Connection, id: i64) -> Result<bool> {
    Ok(db.query_row("WITH RECURSIVE affected(id) AS (
        SELECT ?1 UNION SELECT d.child_id FROM qiao_deps d JOIN affected a ON a.id=d.parent_id)
        SELECT EXISTS(SELECT 1 FROM affected a JOIN inbox_tasks t ON t.id=a.id WHERE t.status='claimed')",
        [id], |r| r.get(0))?)
}

impl Inbox {
    pub fn has_pending_auto_heal(&self) -> Result<bool> {
        Ok(!pending(&self.conn)?.is_empty())
    }

    pub fn failed_check_feedback(
        &self,
        task: i64,
        attempt: u32,
        error: &str,
    ) -> Result<Option<String>> {
        if !policy(&self.conn)?.is_some_and(|p| p.on_check_failure && p.max_revisions > 0) {
            return Ok(None);
        }
        let message = qiao_protocol::redaction::diagnostic_tail(error, 2048);
        let project = self
            .project()?
            .context("integration requires a Git project")?;
        // An unavailable/binary/replaced log never supplies bytes to the next worker.
        let tail = dossier::log_tail(&self.conn, &project, task, attempt)
            .unwrap_or(None)
            .unwrap_or_else(|| "[check log unavailable]".to_owned());
        Ok(Some(format!("{message}\nFailing check log (tail)\n{tail}")))
    }

    /// All target revisions, descendant invalidation, the budget debit and the event
    /// commit together. A second driver rechecks all four under the same writer lock.
    pub fn advance_auto_heal(
        &mut self,
        verify: impl Fn(&Project, &str) -> Result<()>,
    ) -> Result<bool> {
        if !self.has_pending_auto_heal()? {
            return Ok(false);
        }
        let project = self.project()?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let p = policy(&tx)?.context("missing auto-heal policy")?;
        for trigger in pending(&tx)? {
            let targets = trigger.targets(&tx)?;
            if targets.is_empty() {
                trigger.finish(&tx, "no_targets")?;
                continue;
            }
            let mut busy = false;
            for (target, _) in &targets {
                busy |= has_claimed_descendant(&tx, target.id)?;
            }
            if busy {
                continue;
            }
            let used = rounds(&tx)?;
            let (tokens, complete) = token_total(&tx)?;
            let previous = exhausted(&tx)?;
            let reason = if used >= p.max_revisions {
                Some("max_revisions")
            } else if p.max_tokens.is_some_and(|cap| tokens >= cap) {
                Some("max_tokens")
            } else if p.max_tokens.is_some() && !complete {
                // Wait for live reports before deciding that metering is unavailable.
                if tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM inbox_tasks WHERE status='claimed')",
                    [],
                    |r| r.get::<_, bool>(0),
                )? {
                    continue;
                }
                Some("usage_unknown")
            } else {
                None
            };
            if let Some(stop) = previous.as_deref().or(reason) {
                if previous.is_none() {
                    tx.execute("INSERT INTO qiao_events(task_id,kind,status) VALUES(?1,'auto_heal_budget_exhausted',?2)",
                        params![trigger.task,stop])?;
                }
                trigger.finish(&tx, stop)?;
                continue;
            }
            let project = project
                .as_ref()
                .context("auto-heal requires a pinned Git project")?;
            let round = used + 1;
            tx.execute_batch("CREATE TABLE IF NOT EXISTS qiao_auto_heal_ledger(
                round INTEGER NOT NULL, trigger_task_id INTEGER NOT NULL REFERENCES inbox_tasks(id),
                trigger_attempt INTEGER NOT NULL, trigger_kind TEXT NOT NULL,
                target_task_id INTEGER NOT NULL REFERENCES inbox_tasks(id), revised_attempt INTEGER NOT NULL,
                tokens_used_snapshot NOT NULL, feedback_summary TEXT NOT NULL,
                created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
                PRIMARY KEY(round,target_task_id)) WITHOUT ROWID")?;
            let mut invalidated = std::collections::BTreeSet::new();
            // SQLite integers are signed. Preserve very large provider counts losslessly.
            let snapshot = i64::try_from(tokens)
                .map(rusqlite::types::Value::Integer)
                .unwrap_or_else(|_| rusqlite::types::Value::Text(tokens.to_string()));
            for (target, detail) in targets {
                let feedback = format!(
                    "[Auto-Heal Round {round}/{}] {} from task {} attempt {}\n{detail}",
                    p.max_revisions, trigger.kind, trigger.task, trigger.attempt
                );
                revise_in_tx(
                    &tx,
                    project,
                    target.id,
                    target.attempt,
                    &feedback,
                    ModelChoice::Inherit,
                    ReasoningEffortChoice::Inherit,
                    &mut invalidated,
                    &verify,
                )?;
                tx.execute("INSERT INTO qiao_auto_heal_ledger(round,trigger_task_id,trigger_attempt,trigger_kind,
                    target_task_id,revised_attempt,tokens_used_snapshot,feedback_summary) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
                    params![round,trigger.task,trigger.attempt,trigger.kind,target.id,target.attempt+1,snapshot,feedback])?;
            }
            trigger.finish(&tx, "applied")?;
            tx.execute(
                "INSERT INTO qiao_events(task_id,kind,status) VALUES(?1,'auto_healed','queued')",
                [trigger.task],
            )?;
            tx.commit()?;
            return Ok(true);
        }
        tx.commit()?;
        Ok(false)
    }

    pub fn heal_status(&self) -> Result<HealStatus> {
        let tx = self.conn.unchecked_transaction()?;
        let mut ledger = Vec::new();
        if has_table(&tx, "qiao_auto_heal_ledger")? {
            let mut stmt = tx.prepare(
                "SELECT round,trigger_task_id,trigger_attempt,trigger_kind,target_task_id,
                revised_attempt,CAST(tokens_used_snapshot AS TEXT),feedback_summary,created_at
                FROM qiao_auto_heal_ledger ORDER BY round,target_task_id",
            )?;
            let mut rows = stmt.query([])?;
            while let Some(r) = rows.next()? {
                ledger.push(HealRound {
                    round: r.get(0)?,
                    trigger_task_id: r.get(1)?,
                    trigger_attempt: r.get(2)?,
                    trigger_kind: r.get(3)?,
                    target_task_id: r.get(4)?,
                    revised_attempt: r.get(5)?,
                    tokens_used_snapshot: r.get::<_, String>(6)?.parse()?,
                    feedback_summary: r.get(7)?,
                    created_at: r.get(8)?,
                });
            }
        }
        let (tokens_used, usage_complete) = token_total(&tx)?;
        let reason = exhausted(&tx)?;
        let status = HealStatus {
            policy: policy(&tx)?,
            rounds_used: rounds(&tx)?,
            tokens_used,
            usage_complete,
            budget_exhausted: reason.is_some(),
            exhausted_reason: reason,
            ledger,
        };
        tx.commit()?;
        Ok(status)
    }
}
