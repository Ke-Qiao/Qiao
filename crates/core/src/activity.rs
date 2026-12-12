//! Per-attempt observations contain normalized activity and provider-reported counts only.
use crate::{Inbox, inbox::has_table};
use anyhow::{Context, Result, ensure};
pub use qiao_protocol::activity::{
    ACTIVITY_HEAD, ACTIVITY_LIMIT, ActivityEvent, ActivityKind, Observation, TokenUsage,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Debug, Serialize)]
pub struct ActivityPage {
    pub events: Vec<ActivityEvent>,
    pub next_cursor: i64,
    pub truncated: bool,
    pub usage: Option<TokenUsage>,
}

#[derive(Debug, serde::Deserialize, Serialize)]
pub struct AgentUsage {
    pub agent: String,
    pub attempts: u64,
    pub reported_attempts: u64,
    pub tokens: TokenUsage,
    pub field_attempts: FieldAttempts,
}

#[derive(Debug, Default, Eq, PartialEq, serde::Deserialize, Serialize)]
pub struct FieldAttempts {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
}

#[derive(Debug, serde::Deserialize, Serialize)]
pub struct RunUsage {
    pub agents: Vec<AgentUsage>,
}

/// Timing and attribution for replay without loading tool arguments or receipts.
#[derive(Default)]
pub struct AttemptObservation {
    pub first_activity: Option<String>,
    pub last_activity: Option<String>,
    pub activity_count: usize,
    pub executor: Option<String>,
    pub model: Option<String>,
    pub takeover: bool,
}

impl Inbox {
    pub fn attempt_observations(&self) -> Result<BTreeMap<(i64, u32), AttemptObservation>> {
        let mut observations = BTreeMap::new();
        if has_table(&self.conn, "qiao_activity")? {
            let mut stmt = self.conn.prepare(
                "SELECT task_id,attempt,MIN(timestamp),MAX(timestamp),COUNT(*)
                FROM qiao_activity WHERE kind <> 'truncated' GROUP BY task_id,attempt",
            )?;
            let mut rows = stmt.query([])?;
            while let Some(r) = rows.next()? {
                observations.insert(
                    (r.get(0)?, r.get(1)?),
                    AttemptObservation {
                        first_activity: r.get(2)?,
                        last_activity: r.get(3)?,
                        activity_count: r.get(4)?,
                        ..Default::default()
                    },
                );
            }
        }
        if has_table(&self.conn, "qiao_claim_leases")? {
            let mut stmt = self.conn.prepare(
                "SELECT task_id,attempt,executor_service,
                COALESCE(selected_model,requested_model) FROM qiao_claim_leases ORDER BY claim_seq",
            )?;
            let mut rows = stmt.query([])?;
            while let Some(r) = rows.next()? {
                let entry = observations.entry((r.get(0)?, r.get(1)?)).or_default();
                entry.executor = r.get(2)?;
                entry.model = r.get(3)?;
            }
        }
        if has_table(&self.conn, "qiao_interventions")? {
            let mut stmt = self.conn.prepare(
                "SELECT task_id,attempt FROM qiao_interventions WHERE kind='takeover' ORDER BY id",
            )?;
            let mut rows = stmt.query([])?;
            while let Some(r) = rows.next()? {
                observations
                    .entry((r.get(0)?, r.get(1)?))
                    .or_default()
                    .takeover = true;
            }
        }
        Ok(observations)
    }
}

pub(crate) fn task_usage(conn: &Connection, task: i64) -> Result<BTreeMap<u32, TokenUsage>> {
    let mut reports = BTreeMap::new();
    if has_table(conn, "qiao_token_usage")? {
        let mut stmt =
            conn.prepare("SELECT attempt,usage FROM qiao_token_usage WHERE task_id=?1")?;
        let mut rows = stmt.query([task])?;
        while let Some(row) = rows.next()? {
            let json: String = row.get(1)?;
            reports.insert(row.get(0)?, serde_json::from_str(&json)?);
        }
    }
    Ok(reports)
}

impl Inbox {
    /// Returns false if the timeline has a gap. New events and final usage are always recorded.
    pub fn record_activity(
        &self,
        task: i64,
        receipt: &str,
        observation: &Observation,
    ) -> Result<bool> {
        let tx = rusqlite::Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        let resolver = if has_table(&tx, "qiao_conflict_resolutions")? {
            "OR (t.agent='integrator' AND EXISTS(SELECT 1 FROM qiao_conflict_resolutions r
                WHERE r.task_id=t.id AND r.attempt=1+(SELECT COUNT(*) FROM qiao_attempts WHERE task_id=t.id)
                AND json_extract(r.resolution,'$.mode')='agent'))"
        } else {
            ""
        };
        let attempt: u32 = tx.query_row(
            &format!("SELECT 1+(SELECT COUNT(*) FROM qiao_attempts WHERE task_id=t.id) FROM inbox_tasks t
             JOIN qiao_run_services s ON s.service_id=t.agent
             WHERE t.id=?1 AND t.token=?2 AND t.status='claimed'
               AND (json_extract(s.adapter_json,'$.transport') IN ('native_cli','desktop_app') {resolver})"),
            params![task,receipt], |r| r.get(0),
        ).optional()?.context("task no longer owns this native attempt")?;
        // Optional v4 metadata. Read-only clients can inspect older runs without migrating them.
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS qiao_activity (
                task_id INTEGER NOT NULL REFERENCES inbox_tasks(id), attempt INTEGER NOT NULL,
                seq INTEGER NOT NULL, kind TEXT NOT NULL,
                timestamp TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
                PRIMARY KEY(task_id,attempt,seq)
             ) WITHOUT ROWID;
             CREATE TABLE IF NOT EXISTS qiao_activity_details (
                task_id INTEGER NOT NULL, attempt INTEGER NOT NULL, seq INTEGER NOT NULL,
                tool_name TEXT, detail TEXT, PRIMARY KEY(task_id,attempt,seq),
                FOREIGN KEY(task_id,attempt,seq) REFERENCES qiao_activity(task_id,attempt,seq) ON DELETE CASCADE
             ) WITHOUT ROWID;
             CREATE TABLE IF NOT EXISTS qiao_token_usage (
                task_id INTEGER NOT NULL REFERENCES inbox_tasks(id), attempt INTEGER NOT NULL,
                usage TEXT NOT NULL, PRIMARY KEY(task_id,attempt)
             ) WITHOUT ROWID;",
        )?;
        let next: usize = tx.query_row(
            "SELECT COALESCE(MAX(seq),0)+1 FROM qiao_activity WHERE task_id=?1 AND attempt=?2",
            params![task, attempt],
            |r| r.get(0),
        )?;
        tx.execute(
            "INSERT INTO qiao_activity(task_id,attempt,seq,kind) VALUES (?1,?2,?3,?4)",
            params![task, attempt, next, observation.kind.as_str()],
        )?;
        if observation.tool_name.is_some() || observation.detail.is_some() {
            tx.execute(
                "INSERT INTO qiao_activity_details VALUES (?1,?2,?3,?4,?5)",
                params![
                    task,
                    attempt,
                    next,
                    observation.tool_name,
                    observation.detail
                ],
            )?;
        }
        if next > ACTIVITY_LIMIT {
            // Old v5 writers used seq 513 for a permanent truncation marker.
            tx.execute(
                "DELETE FROM qiao_activity WHERE task_id=?1 AND attempt=?2 AND seq=?3 AND kind='truncated'",
                params![task, attempt, ACTIVITY_LIMIT + 1],
            )?;
            tx.execute(
                "DELETE FROM qiao_activity WHERE task_id=?1 AND attempt=?2 AND seq=(
                    SELECT MIN(seq) FROM qiao_activity WHERE task_id=?1 AND attempt=?2 AND seq>?3)",
                params![task, attempt, ACTIVITY_HEAD],
            )?;
        }
        if let Some(usage) = observation.usage.filter(|u| *u != TokenUsage::default()) {
            // A report is cumulative for this attempt. Preserve counters omitted by a later snapshot.
            let mut patch = serde_json::to_value(usage)?;
            patch
                .as_object_mut()
                .context("invalid token usage object")?
                .retain(|_, v| !v.is_null());
            tx.execute(
                "INSERT INTO qiao_token_usage(task_id,attempt,usage) VALUES(?1,?2,?3)
                 ON CONFLICT(task_id,attempt) DO UPDATE SET usage=json_patch(qiao_token_usage.usage,excluded.usage)",
                params![task,attempt,serde_json::to_string(&patch)?],
            )?;
        }
        tx.commit()?;
        Ok(next <= ACTIVITY_LIMIT)
    }

    pub fn activity(
        &self,
        task: i64,
        attempt: u32,
        after: i64,
        limit: usize,
    ) -> Result<ActivityPage> {
        ensure!(task > 0 && attempt > 0, "task and attempt must be positive");
        ensure!(after >= 0, "activity cursor must be nonnegative");
        ensure!(
            (1..=1000).contains(&limit),
            "activity page size must be 1–1000"
        );
        let tx = self.conn.unchecked_transaction()?;
        let latest: u32 = if has_table(&tx, "qiao_attempts")? {
            self.attempt_number(task)?
        } else {
            tx.query_row("SELECT 1 FROM inbox_tasks WHERE id=?1", [task], |r| {
                r.get(0)
            })?
        };
        ensure!(attempt <= latest, "unknown task attempt");
        let mut page = ActivityPage {
            events: vec![],
            next_cursor: after,
            truncated: false,
            usage: None,
        };
        if has_table(&tx, "qiao_activity")? {
            let (fields, join) = if has_table(&tx, "qiao_activity_details")? {
                (
                    "d.tool_name,d.detail",
                    "LEFT JOIN qiao_activity_details d USING(task_id,attempt,seq)",
                )
            } else {
                ("NULL,NULL", "")
            };
            let mut stmt = tx.prepare(&format!(
                "SELECT a.seq,a.kind,a.timestamp,{fields} FROM qiao_activity a {join}
                 WHERE a.task_id=?1 AND a.attempt=?2 AND a.seq>?3 AND a.kind<>'truncated' ORDER BY a.seq LIMIT ?4"
            ))?;
            page.events = stmt
                .query_map(params![task, attempt, after, limit as i64], |r| {
                    Ok(ActivityEvent {
                        seq: r.get(0)?,
                        kind: r.get(1)?,
                        timestamp: r.get(2)?,
                        tool_name: r.get(3)?,
                        detail: r.get(4)?,
                    })
                })?
                .collect::<rusqlite::Result<_>>()?;
            page.next_cursor = page.events.last().map_or(after, |e| e.seq);
            page.truncated = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM qiao_activity WHERE task_id=?1 AND attempt=?2 AND seq>?3)",
                params![task,attempt,ACTIVITY_LIMIT], |r| r.get(0),
            )?;
            let usage: Option<String> = tx
                .query_row(
                    "SELECT usage FROM qiao_token_usage WHERE task_id=?1 AND attempt=?2",
                    params![task, attempt],
                    |r| r.get(0),
                )
                .optional()?;
            page.usage = usage.map(|json| serde_json::from_str(&json)).transpose()?;
        }
        tx.commit()?;
        Ok(page)
    }

    /// Includes the current attempt of every native CLI task, even before its first claim.
    pub fn usage(&self) -> Result<RunUsage> {
        let tx = self.conn.unchecked_transaction()?;
        let history = if has_table(&tx, "qiao_attempts")? {
            "+SUM((SELECT COUNT(*) FROM qiao_attempts a WHERE a.task_id=t.id))"
        } else {
            ""
        };
        let mut agents = BTreeMap::new();
        let resolutions = has_table(&tx, "qiao_conflict_resolutions")?;
        {
            let native = if has_table(&tx, "qiao_run_services")? {
                "agent IN (SELECT service_id FROM qiao_run_services
                 WHERE json_extract(adapter_json,'$.transport')='native_cli')"
            } else {
                "agent IN ('claude','codex')"
            };
            let resolver_attempts = if resolutions {
                "UNION ALL SELECT json_extract(resolution,'$.agent'), COUNT(*) FROM qiao_conflict_resolutions
                 WHERE json_extract(resolution,'$.mode')='agent' GROUP BY json_extract(resolution,'$.agent')"
            } else {
                ""
            };
            let mut stmt = tx.prepare(&format!(
                "SELECT agent,SUM(n) FROM (SELECT agent,COUNT(*){history} AS n FROM inbox_tasks t
                 WHERE {native} GROUP BY agent {resolver_attempts}) GROUP BY agent"
            ))?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                let agent: String = row.get(0)?;
                agents.insert(
                    agent.clone(),
                    AgentUsage {
                        agent,
                        attempts: row.get(1)?,
                        reported_attempts: 0,
                        tokens: TokenUsage::default(),
                        field_attempts: FieldAttempts::default(),
                    },
                );
            }
        }
        if has_table(&tx, "qiao_token_usage")? {
            let (agent, join) = if resolutions {
                (
                    "COALESCE(json_extract(r.resolution,'$.agent'),t.agent)",
                    "LEFT JOIN qiao_conflict_resolutions r ON r.task_id=u.task_id AND r.attempt=u.attempt",
                )
            } else {
                ("t.agent", "")
            };
            let mut stmt = tx.prepare(&format!(
                "SELECT {agent},u.usage FROM qiao_token_usage u JOIN inbox_tasks t ON t.id=u.task_id {join}"
            ))?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                let agent: String = row.get(0)?;
                let json: String = row.get(1)?;
                let usage: TokenUsage = serde_json::from_str(&json)?;
                let group = agents.get_mut(&agent).context("usage from unknown agent")?;
                group.reported_attempts += 1;
                let totals = &mut group.tokens;
                let counts = &mut group.field_attempts;
                add_report(
                    &mut totals.input_tokens,
                    &mut counts.input_tokens,
                    usage.input_tokens,
                )?;
                add_report(
                    &mut totals.output_tokens,
                    &mut counts.output_tokens,
                    usage.output_tokens,
                )?;
                add_report(
                    &mut totals.cache_read_tokens,
                    &mut counts.cache_read_tokens,
                    usage.cache_read_tokens,
                )?;
                add_report(
                    &mut totals.cache_write_tokens,
                    &mut counts.cache_write_tokens,
                    usage.cache_write_tokens,
                )?;
            }
        }
        tx.commit()?;
        Ok(RunUsage {
            agents: agents.into_values().collect(),
        })
    }
}

fn add_report(total: &mut Option<u64>, reports: &mut u64, value: Option<u64>) -> Result<()> {
    if let Some(value) = value {
        *total = Some(
            total
                .unwrap_or(0)
                .checked_add(value)
                .context("token subtotal exceeds u64")?,
        );
        *reports += 1;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshots_and_cursors_stay_with_their_native_attempt() -> Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("run.db");
        let mut db = Inbox::open(&path)?;
        let id = db.enqueue("codex", "private prompt")?.id;
        let external = db.enqueue("agy", "private plan")?.id;
        let pending = db.enqueue("claude", "queued")?.id;
        let receipt = db.claim("codex")?.unwrap().token.unwrap();
        let viewer = Inbox::open_read_only(&path)?;
        let mut observation = Observation {
            kind: ActivityKind::TurnStarted,
            tool_name: None,
            detail: None,
            usage: None,
        };
        let agy_receipt = db.claim("agy")?.unwrap().token.unwrap();
        assert!(
            db.record_activity(external, &agy_receipt, &observation)
                .is_err()
        );
        assert!(viewer.activity(external, 1, 0, 10)?.events.is_empty());
        assert!(viewer.activity(pending, 1, -1, 10).is_err());
        assert!(viewer.activity(id, 1, 0, 1001).is_err());
        assert!(viewer.activity(id, 2, 0, 10).is_err());
        db.record_activity(id, &receipt, &observation)?;
        let first = viewer.activity(id, 1, 0, 1)?;
        assert_eq!(first.next_cursor, 1);
        assert_eq!(first.events[0].kind, "turn_started");
        assert!(first.events[0].timestamp.ends_with('Z'));
        assert_eq!(first.usage, None);
        let run_cursor = viewer.latest_event_seq()?;

        observation.kind = ActivityKind::TurnFailed;
        observation.usage = Some(TokenUsage {
            input_tokens: Some(0),
            output_tokens: Some(7),
            ..Default::default()
        });
        db.record_activity(id, &receipt, &observation)?;
        // A duplicate snapshot and a partial update do not double-count or clear a reported zero.
        db.record_activity(id, &receipt, &observation)?;
        observation.usage = Some(TokenUsage {
            output_tokens: Some(8),
            ..Default::default()
        });
        db.record_activity(id, &receipt, &observation)?;
        let next = viewer.activity(id, 1, first.next_cursor, 10)?;
        assert_eq!(
            next.events.iter().map(|e| e.seq).collect::<Vec<_>>(),
            [2, 3, 4]
        );
        assert_eq!(viewer.activity(id, 1, next.next_cursor, 1)?.next_cursor, 4);
        assert_eq!(viewer.latest_event_seq()?, run_cursor);
        let old_usage = TokenUsage {
            input_tokens: Some(0),
            output_tokens: Some(8),
            ..Default::default()
        };
        assert_eq!(next.usage, Some(old_usage));
        assert!(!serde_json::to_string(&next)?.contains(&receipt));
        db.fail(id, &receipt, "private error")?;
        db.retry(id, false)?;
        let new_receipt = db.claim("codex")?.unwrap().token.unwrap();
        assert!(db.record_activity(id, &receipt, &observation).is_err());
        observation.kind = ActivityKind::TurnCompleted;
        observation.usage = Some(TokenUsage {
            output_tokens: Some(5),
            cache_read_tokens: Some(0),
            ..Default::default()
        });
        db.record_activity(id, &new_receipt, &observation)?;
        db.finish(id, &new_receipt, "private result")?;
        assert!(db.record_activity(id, &new_receipt, &observation).is_err());
        assert_eq!(viewer.activity(id, 1, 4, 1)?.usage, Some(old_usage));
        assert_eq!(viewer.activity(id, 2, 0, 1)?.next_cursor, 1);
        assert_eq!(viewer.attempts(id)?[0].usage, Some(old_usage));
        assert_eq!(viewer.attempts(id)?[1].usage, observation.usage);
        let aggregate = viewer.usage()?;
        let [claude, codex] = aggregate.agents.as_slice() else {
            anyhow::bail!("missing coding groups")
        };
        assert_eq!(
            (
                claude.agent.as_str(),
                claude.attempts,
                claude.reported_attempts
            ),
            ("claude", 1, 0)
        );
        assert_eq!(claude.tokens, TokenUsage::default());
        assert_eq!(claude.field_attempts, FieldAttempts::default());
        assert_eq!(
            (
                codex.agent.as_str(),
                codex.attempts,
                codex.reported_attempts
            ),
            ("codex", 2, 2)
        );
        assert_eq!(
            codex.tokens,
            TokenUsage {
                input_tokens: Some(0),
                output_tokens: Some(13),
                cache_read_tokens: Some(0),
                cache_write_tokens: None
            }
        );
        assert_eq!(
            codex.field_attempts,
            FieldAttempts {
                input_tokens: 1,
                output_tokens: 2,
                cache_read_tokens: 1,
                cache_write_tokens: 0
            }
        );
        Ok(())
    }

    #[test]
    fn legacy_activity_overflow_resumes_without_reusing_a_cursor() -> Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("old.db");
        let mut db = Inbox::open(&path)?;
        let id = db.enqueue("codex", "work")?.id;
        let token = db.claim("codex")?.unwrap().token.unwrap();
        db.conn.execute_batch("CREATE TABLE qiao_activity(task_id INTEGER,attempt INTEGER,seq INTEGER,kind TEXT,
            timestamp TEXT DEFAULT '2026-01-01T00:00:00.000Z', PRIMARY KEY(task_id,attempt,seq)) WITHOUT ROWID;
            CREATE TABLE qiao_token_usage(task_id INTEGER, attempt INTEGER, usage TEXT, PRIMARY KEY(task_id,attempt));
            WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM n WHERE x<513)
            INSERT INTO qiao_activity(task_id,attempt,seq,kind) SELECT 1,1,x,CASE WHEN x=513 THEN 'truncated' ELSE 'message' END FROM n;")?;
        let view = Inbox::open_read_only(&path)?;
        let old = view.activity(id, 1, 0, 1000)?;
        assert!(old.truncated && old.events.len() == 512);
        assert!(
            old.events
                .iter()
                .all(|e| e.detail.is_none() && e.tool_name.is_none())
        );
        let event: Observation =
            serde_json::from_str(r#"{"kind":"tool_started","tool_name":"Bash","detail":"cargo"}"#)?;
        db.record_activity(id, &token, &event)?;
        let latest = view.activity(id, 1, 512, 1)?;
        assert_eq!(latest.next_cursor, 514);
        assert_eq!(latest.events[0].detail.as_deref(), Some("cargo"));
        assert_eq!(latest.events[0].tool_name.as_deref(), Some("Bash"));
        assert_eq!(view.activity(id, 1, 0, 1000)?.events.len(), 512);
        assert_eq!(view.activity(id, 1, 64, 1)?.next_cursor, 66);
        let old_event: Observation = serde_json::from_str(r#"{"kind":"message"}"#)?;
        assert!(old_event.tool_name.is_none() && old_event.detail.is_none());
        let old_row: ActivityEvent =
            serde_json::from_str(r#"{"seq":7,"kind":"message","timestamp":"t"}"#)?;
        assert!(old_row.tool_name.is_none() && old_row.detail.is_none());
        Ok(())
    }

    #[test]
    fn activity_cap_keeps_the_final_usage_and_limits_rows() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut db = Inbox::open(&root.path().join("run.db"))?;
        let id = db.enqueue("claude", "several tools")?.id;
        let receipt = db.claim("claude")?.unwrap().token.unwrap();
        let event = Observation {
            kind: ActivityKind::ToolCompleted,
            tool_name: None,
            detail: None,
            usage: None,
        };
        for _ in 0..ACTIVITY_LIMIT {
            assert!(db.record_activity(id, &receipt, &event)?);
        }
        let full = db.activity(id, 1, 0, 1000)?;
        assert_eq!(full.events.len(), ACTIVITY_LIMIT);
        assert!(!full.truncated);
        assert!(!db.record_activity(id, &receipt, &event)?);
        let usage = TokenUsage {
            output_tokens: Some(u64::MAX),
            ..Default::default()
        };
        db.record_activity(
            id,
            &receipt,
            &Observation {
                kind: ActivityKind::TurnCompleted,
                tool_name: None,
                detail: None,
                usage: Some(usage),
            },
        )?;
        let end = db.activity(id, 1, full.next_cursor, 10)?;
        assert!(end.truncated);
        assert_eq!(
            end.events
                .iter()
                .map(|e| e.kind.as_str())
                .collect::<Vec<_>>(),
            ["tool_completed", "turn_completed"]
        );
        assert_eq!(end.next_cursor, full.next_cursor + 2);
        let all = db.activity(id, 1, 0, 1000)?.events;
        assert_eq!(all.len(), ACTIVITY_LIMIT);
        let head = ACTIVITY_HEAD as i64;
        assert!(
            all.iter()
                .map(|e| e.seq)
                .eq((1..=head).chain(head + 3..=end.next_cursor))
        );
        assert_eq!(db.activity(id, 1, head + 1, 1)?.events[0].seq, head + 3);
        assert_eq!(end.usage, Some(usage));
        assert_eq!(db.usage()?.agents[0].tokens, usage);
        let stored: usize = db
            .conn
            .query_row("SELECT COUNT(*) FROM qiao_activity", [], |r| r.get(0))?;
        assert_eq!(stored, ACTIVITY_LIMIT);
        Ok(())
    }
}
