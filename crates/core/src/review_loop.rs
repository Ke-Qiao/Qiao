//! Attempt-bound model verdicts and the run-wide, opt-in revision budget.
use crate::{
    Inbox,
    contracts::TaskRole,
    export::normalize_path,
    inbox::{has_table, validate_agent, validate_text},
};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};

pub(crate) mod dossier;
mod heal;
pub use heal::{HealRound, HealStatus};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Minor,
    #[default]
    Major,
    Critical,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct AutoHealPolicy {
    pub max_revisions: u32,
    pub max_tokens: Option<u64>,
    pub on_check_failure: bool,
    pub on_review_reject: bool,
    pub min_severity: Severity,
}

impl AutoHealPolicy {
    pub(crate) fn validate(&self) -> Result<()> {
        ensure!(
            self.max_revisions <= 5,
            "auto_heal.max_revisions must be in 0..=5"
        );
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Approve,
    ChangesRequested,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Finding {
    pub severity: Severity,
    pub file: String,
    pub line: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_node: Option<String>,
    pub comment: String,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewVerdict {
    pub verdict: Verdict,
    pub summary: String,
    pub findings: Vec<Finding>,
}

impl ReviewVerdict {
    pub fn parse(output: &str) -> Result<Self> {
        validate_text(output, "review output")?;
        let raw = output.trim();
        let data = if raw.starts_with('{') {
            raw
        } else {
            let (_, fenced) = raw
                .split_once("```")
                .context("review requires a JSON verdict")?;
            let (lang, body) = fenced
                .split_once('\n')
                .context("invalid review JSON fence")?;
            ensure!(
                lang.trim().is_empty() || lang.trim().eq_ignore_ascii_case("json"),
                "expected a JSON fence"
            );
            let (json, _) = body
                .rsplit_once("```")
                .context("expected a closed review JSON block")?;
            json
        };
        let mut parsed: Self = serde_json::from_str(data).context("invalid ReviewVerdict JSON")?;
        validate_text(&parsed.summary, "review summary")?;
        parsed.summary = qiao_protocol::redaction::scrub_diagnostic(&parsed.summary);
        for finding in &mut parsed.findings {
            ensure!(finding.line > 0, "finding line must be positive");
            finding.file = normalize_path(&finding.file).context("invalid finding file")?;
            if let Some(node) = &finding.target_node {
                validate_agent(node).context("invalid finding target_node")?;
            }
            validate_text(&finding.comment, "finding comment")?;
            finding.comment = qiao_protocol::redaction::scrub_diagnostic(&finding.comment);
        }
        Ok(parsed)
    }
}

#[derive(Debug, Serialize)]
pub struct RecordedVerdict {
    pub task_id: i64,
    pub attempt: u32,
    #[serde(flatten)]
    pub review: ReviewVerdict,
    pub created_at: String,
}

fn current_attempt(db: &Connection, id: i64) -> Result<u32> {
    Ok(db.query_row(
        "SELECT COUNT(*)+1 FROM qiao_attempts WHERE task_id=?1",
        [id],
        |r| r.get(0),
    )?)
}

pub(crate) fn record_verdict(tx: &Transaction<'_>, id: i64, review: &ReviewVerdict) -> Result<()> {
    let attempt = current_attempt(tx, id)?;
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS qiao_review_verdicts(
        task_id INTEGER NOT NULL REFERENCES inbox_tasks(id), attempt INTEGER NOT NULL,
        body TEXT NOT NULL, created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
        PRIMARY KEY(task_id,attempt)) WITHOUT ROWID",
    )?;
    tx.execute(
        "INSERT OR IGNORE INTO qiao_review_verdicts(task_id,attempt,body) VALUES(?1,?2,?3)",
        params![id, attempt, serde_json::to_string(review)?],
    )?;
    if review.verdict == Verdict::ChangesRequested {
        heal::queue_review(tx, id, attempt, review)?;
    }
    Ok(())
}

pub(crate) use heal::queue_check_failure;

pub(crate) fn review_gate_passed(db: &Connection) -> Result<bool> {
    if !has_table(db, "qiao_task_contracts")? {
        return Ok(true);
    }
    let approved = if has_table(db, "qiao_review_verdicts")? {
        "AND NOT (t.status='completed' AND EXISTS(
           SELECT 1 FROM qiao_review_verdicts v WHERE v.task_id=t.id
           AND v.attempt=(SELECT COUNT(*)+1 FROM qiao_attempts WHERE task_id=t.id)
           AND json_extract(v.body,'$.verdict')='approve'))"
    } else {
        ""
    };
    Ok(db.query_row(
        &format!(
            "SELECT NOT EXISTS(SELECT 1 FROM qiao_task_contracts c
        JOIN inbox_tasks t ON t.id=c.task_id WHERE c.required_role='review' {approved})"
        ),
        [],
        |r| r.get(0),
    )?)
}

impl Inbox {
    pub fn review_gate_passed(&self) -> Result<bool> {
        review_gate_passed(&self.conn)
    }

    pub fn review_verdicts(&self) -> Result<Vec<RecordedVerdict>> {
        if !has_table(&self.conn, "qiao_review_verdicts")? {
            return Ok(Vec::new());
        }
        let mut stmt = self.conn.prepare(
            "SELECT task_id,attempt,body,created_at
            FROM qiao_review_verdicts ORDER BY task_id,attempt",
        )?;
        let mut rows = stmt.query([])?;
        let mut records = Vec::new();
        while let Some(r) = rows.next()? {
            records.push(RecordedVerdict {
                task_id: r.get(0)?,
                attempt: r.get(1)?,
                review: serde_json::from_str(&r.get::<_, String>(2)?)?,
                created_at: r.get(3)?,
            });
        }
        Ok(records)
    }

    /// Only the immutable snapshot of the presently owned review claim may be checked out.
    pub fn review_base(&self, id: i64, token: &str) -> Result<Option<String>> {
        ensure!(
            self.task_contract(id)?.required_role == TaskRole::Review,
            "expected review role"
        );
        self.conn
            .query_row(
                "SELECT s.base_commit_oid FROM qiao_claim_leases l
            JOIN qiao_input_snapshots s ON s.snapshot_id=l.snapshot_id
            JOIN inbox_tasks t ON t.id=l.task_id WHERE t.id=?1 AND t.status='claimed'
            AND l.active=1 AND l.token_hash=?2 AND t.token=?3",
                params![id, crate::crypto::sha256_hex(token.as_bytes()), token],
                |r| r.get(0),
            )
            .optional()?
            .context("review claim is no longer current")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_only_queries_leave_optional_tables_and_schema_version_untouched() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("run.sqlite");
        let mut writer = Inbox::open(&path)?;
        let version =
            |db: &Connection| db.pragma_query_value(None, "user_version", |r| r.get::<_, u32>(0));
        let before = version(&writer.conn)?;
        let flow = serde_json::from_value(serde_json::json!({"nodes":[
            {"id":"audit","agent":"agy","role":"review","instruction":"inspect"}
        ]}))?;
        writer.submit_pipeline(&flow, "check", None)?;
        let reader = Inbox::open_read_only(&path)?;
        assert!(reader.review_verdicts()?.is_empty());
        assert!(reader.heal_status()?.ledger.is_empty());
        assert!(!reader.review_gate_passed()?);
        for name in [
            "qiao_review_verdicts",
            "qiao_auto_heal_ledger",
            "qiao_auto_heal_triggers",
        ] {
            assert!(!has_table(&writer.conn, name)?);
        }
        let claim = writer.claim("agy")?.unwrap();
        let reply = r#"{"verdict":"approve","summary":"reviewed","findings":[]}"#;
        writer.finish(claim.id, claim.token.as_ref().unwrap(), reply)?;
        writer.finish(claim.id, claim.token.as_ref().unwrap(), reply)?;
        assert_eq!(reader.review_verdicts()?.len(), 1);
        assert!(reader.review_gate_passed()?);
        assert!(!has_table(&reader.conn, "qiao_auto_heal_ledger")?);
        assert_eq!(version(&reader.conn)?, before);
        Ok(())
    }
}
