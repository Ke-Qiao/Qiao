use crate::{Inbox, Task};
use anyhow::{Result, ensure};
use rusqlite::{TransactionBehavior, params};
use serde::Serialize;

#[derive(Serialize)]
pub struct Attempt {
    pub number: u32,
    pub status: String,
    pub result: Option<String>,
    pub requested_model: Option<String>,
    pub model_selected: bool,
}

#[derive(Clone, Copy)]
pub enum ModelChoice<'a> {
    Inherit,
    Default,
    Set(&'a str),
}

impl ModelChoice<'_> {
    pub(crate) fn apply(self, tx: &rusqlite::Transaction<'_>, id: i64, attempt: u32) -> Result<()> {
        match self {
            Self::Inherit => Ok(()),
            Self::Default => crate::models::write_choice(tx, id, attempt, None),
            Self::Set(model) => crate::models::write_choice(tx, id, attempt, Some(model)),
        }
    }
}

impl Inbox {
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
                 LEFT JOIN qiao_model_choices m ON m.task_id=?1 AND m.attempt=h.number ORDER BY h.number")
        } else if tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='qiao_attempts')",
            [],
            |r| r.get::<_, bool>(0),
        )? {
            format!("{history} SELECT number,status,result,NULL,0 FROM history ORDER BY number")
        } else {
            "SELECT 1,status,result,NULL,0 FROM inbox_tasks WHERE id=?1".into()
        };
        let attempts = tx
            .prepare(&query)?
            .query_map([id], |r| {
                Ok(Attempt {
                    number: r.get(0)?,
                    status: r.get(1)?,
                    result: r.get(2)?,
                    requested_model: r.get(3)?,
                    model_selected: r.get(4)?,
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
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (status, agent, attempt): (String, String, u32) = tx.query_row(
            "SELECT status,agent,(SELECT COUNT(*)+1 FROM qiao_attempts WHERE task_id=?1)
             FROM inbox_tasks WHERE id=?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        ensure!(
            expected_attempt.is_none_or(|n| n == attempt),
            "retry refers to a stale attempt"
        );
        if !matches!(choice, ModelChoice::Inherit) {
            ensure!(
                expected_attempt.is_some(),
                "selecting a retry model requires the expected attempt"
            );
            ensure!(
                matches!(agent.as_str(), "claude" | "codex"),
                "model selection requires a native coding task"
            );
        }
        ensure!(
            status == "failed" || (status == "claimed" && abandon_claim),
            "retry requires a failed task or explicit abandonment of a claimed task"
        );
        tx.execute(
            "INSERT INTO qiao_attempts(task_id,number,status,result)
             SELECT id,(SELECT COUNT(*)+1 FROM qiao_attempts WHERE task_id=?1),?2,result
             FROM inbox_tasks WHERE id=?1",
            params![
                id,
                if status == "claimed" {
                    "abandoned"
                } else {
                    "failed"
                }
            ],
        )?;
        tx.execute(
            "UPDATE inbox_tasks SET status='queued',token=NULL,result=NULL WHERE id=?1",
            [id],
        )?;
        choice.apply(&tx, id, attempt + 1)?;
        refresh_blocked(&tx, id)?;
        let task = tx.query_row(
            "SELECT id,agent,instruction,status,NULL,result FROM inbox_tasks WHERE id=?1",
            [id],
            crate::inbox::task_from_row,
        )?;
        tx.commit()?;
        Ok(task)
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
