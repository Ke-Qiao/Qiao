use crate::{
    Inbox, Task,
    retry::{ModelChoice, ReasoningEffortChoice},
};
use anyhow::{Context, Result, ensure};
pub use qiao_protocol::{VALID_REASONING_EFFORTS, validate_reasoning_effort};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::Serialize;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClaimedReasoningEffort {
    /// No node-level or attempt-level effort override was persisted; env fallback may apply.
    Unset,
    /// Operator explicitly cleared overrides (`--default-effort`); use native CLI default.
    Default,
    /// Explicit reasoning effort persisted for this attempt (or inherited from node/prior attempt).
    Set(String),
}

#[derive(Serialize)]
pub struct ModelPolicy {
    pub require_choice: bool,
    pub awaiting: Vec<AwaitingModel>,
}

#[derive(Serialize)]
pub struct AwaitingModel {
    pub task_id: i64,
    pub agent: String,
    pub attempt: u32,
}

pub(crate) fn migrate(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch(
        "CREATE TABLE qiao_model_choices (
            task_id INTEGER NOT NULL REFERENCES inbox_tasks(id),
            attempt INTEGER NOT NULL CHECK(attempt>0),
            model TEXT,
            PRIMARY KEY(task_id,attempt)
         );
         CREATE TABLE qiao_manual_models (id INTEGER PRIMARY KEY CHECK(id=1));
         CREATE VIEW qiao_current_models AS
             SELECT m.* FROM qiao_model_choices m WHERE NOT EXISTS (
                 SELECT 1 FROM qiao_attempts a WHERE a.task_id=m.task_id AND a.number=m.attempt
             );
         CREATE VIEW qiao_awaiting_model AS
             SELECT t.id AS task_id,t.agent,
                    (SELECT COUNT(*)+1 FROM qiao_attempts a WHERE a.task_id=t.id) AS attempt
             FROM inbox_tasks t WHERE t.agent IN ('claude','codex') AND t.status='queued'
             AND EXISTS(SELECT 1 FROM qiao_manual_models)
             AND NOT EXISTS(SELECT 1 FROM qiao_current_models m WHERE m.task_id=t.id);
         CREATE TRIGGER qiao_inherit_model AFTER INSERT ON qiao_attempts BEGIN
             INSERT INTO qiao_model_choices(task_id,attempt,model)
             SELECT task_id,attempt+1,model FROM qiao_model_choices
             WHERE task_id=NEW.task_id AND attempt=NEW.number;
         END;
         CREATE TRIGGER qiao_model_claim BEFORE UPDATE OF status ON inbox_tasks
         WHEN OLD.status='queued' AND NEW.status IN ('claimed','failed') AND (
             EXISTS(SELECT 1 FROM qiao_awaiting_model WHERE task_id=OLD.id)
             OR (substr(NEW.token,1,2) IS NOT 'DB' AND
                 EXISTS(SELECT 1 FROM qiao_current_models WHERE task_id=OLD.id))
         ) BEGIN SELECT RAISE(ABORT,'worker requires a current model choice and model-aware client'); END;",
    )?;
    Ok(())
}

pub(crate) fn has_choices(conn: &Connection) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='qiao_model_choices')",
        [],
        |r| r.get(0),
    )?)
}

pub(crate) fn has_reasoning_efforts(conn: &Connection) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='qiao_reasoning_efforts')",
        [],
        |r| r.get(0),
    )?)
}

fn ensure_reasoning_efforts(tx: &Transaction<'_>) -> Result<()> {
    // Optional metadata compatible with SQLite v5: existing v5 databases do not require
    // schema migration and read-only viewers treat a missing table as unset.
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS qiao_reasoning_efforts (
            task_id INTEGER NOT NULL REFERENCES inbox_tasks(id),
            attempt INTEGER NOT NULL CHECK(attempt>0),
            reasoning_effort TEXT,
            PRIMARY KEY(task_id,attempt)
         );
         CREATE TRIGGER IF NOT EXISTS qiao_inherit_reasoning_effort AFTER INSERT ON qiao_attempts BEGIN
             INSERT OR IGNORE INTO qiao_reasoning_efforts(task_id,attempt,reasoning_effort)
             SELECT task_id,attempt+1,reasoning_effort FROM qiao_reasoning_efforts
             WHERE task_id=NEW.task_id AND attempt=NEW.number;
         END;",
    )?;
    Ok(())
}

pub(crate) fn validate_model_id(model: &str) -> Result<()> {
    ensure!(
        !model.is_empty()
            && model.len() <= 256
            && !model.starts_with('-')
            && !model.chars().any(|c| c.is_control() || c.is_whitespace()),
        "invalid model identifier"
    );
    Ok(())
}

pub(crate) fn write_choice(
    tx: &Transaction<'_>,
    id: i64,
    attempt: u32,
    model: Option<&str>,
) -> Result<bool> {
    if let Some(model) = model {
        validate_model_id(model)?;
    }
    let changed = tx.execute(
        "INSERT INTO qiao_model_choices(task_id,attempt,model) VALUES (?1,?2,?3)
         ON CONFLICT(task_id,attempt) DO UPDATE SET model=excluded.model
         WHERE model IS NOT excluded.model",
        params![id, attempt, model],
    )?;
    if changed != 0 {
        tx.execute(
            "INSERT INTO qiao_events(task_id,kind,status) VALUES (?1,'model_selected','queued')",
            [id],
        )?;
    }
    Ok(changed != 0)
}

pub(crate) fn write_reasoning_effort(
    tx: &Transaction<'_>,
    id: i64,
    attempt: u32,
    effort: Option<&str>,
) -> Result<bool> {
    if let Some(effort) = effort {
        validate_reasoning_effort(effort)?;
    }
    ensure_reasoning_efforts(tx)?;
    let changed = tx.execute(
        "INSERT INTO qiao_reasoning_efforts(task_id,attempt,reasoning_effort) VALUES (?1,?2,?3)
         ON CONFLICT(task_id,attempt) DO UPDATE SET reasoning_effort=excluded.reasoning_effort
         WHERE reasoning_effort IS NOT excluded.reasoning_effort",
        params![id, attempt, effort],
    )?;
    Ok(changed != 0)
}

impl Inbox {
    /// Manual mode gates future native claims, including tasks published by a planner.
    pub fn set_model_policy(&mut self, require_choice: bool) -> Result<()> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        ensure!(
            !tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM qiao_events WHERE kind='run_cancelled')",
                [],
                |r| r.get::<_, bool>(0)
            )?,
            "run is cancelled"
        );
        let changed = if require_choice {
            tx.execute(
                "INSERT OR IGNORE INTO qiao_manual_models(id) VALUES (1)",
                [],
            )?
        } else {
            tx.execute("DELETE FROM qiao_manual_models", [])?
        };
        if changed != 0 {
            tx.execute(
                "INSERT INTO qiao_events(kind,status) VALUES ('model_policy_changed',?1)",
                [if require_choice {
                    "manual"
                } else {
                    "automatic"
                }],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn model_policy(&self) -> Result<ModelPolicy> {
        let tx = self.conn.unchecked_transaction()?;
        if !has_choices(&tx)? {
            return Ok(ModelPolicy {
                require_choice: false,
                awaiting: Vec::new(),
            });
        }
        let require_choice =
            tx.query_row("SELECT EXISTS(SELECT 1 FROM qiao_manual_models)", [], |r| {
                r.get(0)
            })?;
        let awaiting = tx
            .prepare("SELECT task_id,agent,attempt FROM qiao_awaiting_model ORDER BY task_id")?
            .query_map([], |r| {
                Ok(AwaitingModel {
                    task_id: r.get(0)?,
                    agent: r.get(1)?,
                    attempt: r.get(2)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        tx.commit()?;
        Ok(ModelPolicy {
            require_choice,
            awaiting,
        })
    }

    /// None is an explicit choice to use this worker's native default.
    pub fn select_model(
        &mut self,
        id: i64,
        expected_attempt: u32,
        model: Option<&str>,
    ) -> Result<Task> {
        self.select_model_cas(id, expected_attempt, None, model)
    }

    /// Select a model and/or reasoning effort for the queued attempt in one transaction.
    pub fn select_model_and_effort(
        &mut self,
        id: i64,
        expected_attempt: u32,
        model: ModelChoice<'_>,
        effort: ReasoningEffortChoice<'_>,
    ) -> Result<Task> {
        self.select_model_and_effort_cas(id, expected_attempt, None, model, effort)
    }

    pub fn claimed_model(&self, id: i64, token: &str) -> Result<Option<String>> {
        self.conn
            .query_row(
                "SELECT m.model FROM inbox_tasks t LEFT JOIN qiao_current_models m ON m.task_id=t.id
                 WHERE t.id=?1 AND t.status='claimed' AND t.token=?2",
                params![id, token],
                |r| r.get(0),
            )
            .optional()?
            .context("task or claim receipt does not match")
    }

    /// Read the persisted reasoning effort choice for a live claimed attempt.
    /// Returns `Unset` on legacy databases or when no node/attempt override exists.
    pub fn claimed_reasoning_effort(
        &self,
        id: i64,
        token: &str,
    ) -> Result<ClaimedReasoningEffort> {
        let tx = self.conn.unchecked_transaction()?;
        let attempt: u32 = tx
            .query_row(
                "SELECT (SELECT COUNT(*)+1 FROM qiao_attempts a WHERE a.task_id=t.id)
                 FROM inbox_tasks t
                 WHERE t.id=?1 AND t.status='claimed' AND t.token=?2",
                params![id, token],
                |r| r.get(0),
            )
            .optional()?
            .context("task or claim receipt does not match")?;
        if !has_reasoning_efforts(&tx)? {
            tx.commit()?;
            return Ok(ClaimedReasoningEffort::Unset);
        }
        let row: Option<Option<String>> = tx
            .query_row(
                "SELECT reasoning_effort FROM qiao_reasoning_efforts WHERE task_id=?1 AND attempt=?2",
                params![id, attempt],
                |r| r.get(0),
            )
            .optional()?;
        tx.commit()?;
        match row {
            None => Ok(ClaimedReasoningEffort::Unset),
            Some(None) => Ok(ClaimedReasoningEffort::Default),
            Some(Some(effort)) => {
                validate_reasoning_effort(&effort)?;
                Ok(ClaimedReasoningEffort::Set(effort))
            }
        }
    }
}

#[cfg(test)]
pub(crate) const V3_SCHEMA: &str = "DROP TRIGGER qiao_model_claim; DROP TRIGGER qiao_inherit_model;
    DROP VIEW qiao_awaiting_model; DROP VIEW qiao_current_models;
    DROP TABLE qiao_model_choices; DROP TABLE qiao_manual_models; PRAGMA user_version=3;";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::retry::ModelChoice;

    #[test]
    fn manual_choices_wait_for_future_native_tasks_and_wake_the_driver() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("run");
        let mut db = Inbox::open(&path)?;
        db.set_model_policy(true)?;
        let t = db.enqueue("claude", "work")?;
        let t2 = db.enqueue("claude", "another")?;
        let external = db.enqueue("agy", "plan")?;
        assert!(db.claim("claude")?.is_none());
        assert_eq!(db.claim("agy")?.unwrap().id, external.id);
        assert!(db.select_model(external.id, 1, None).is_err());
        assert!(db.select_model(t2.id, 2, Some("later")).is_err());
        let cursor = db.latest_event_seq()?;
        db.select_model(t2.id, 1, None)?;
        assert!(db.latest_event_seq()? > cursor);
        let mut db = Inbox::open(&path)?;
        assert_eq!(db.model_policy()?.awaiting.len(), 1);
        let model = db.attempts(t2.id)?.pop().unwrap();
        assert!(model.model_selected && model.requested_model.is_none());
        let claimed = db.claim("claude")?.unwrap();
        assert_eq!(claimed.id, t2.id);
        assert!(db.select_model(t2.id, 1, Some("late")).is_err());
        assert_eq!(
            db.claimed_model(t2.id, claimed.token.as_deref().unwrap())?,
            None
        );
        db.set_model_policy(false)?;
        assert!(db.model_policy()?.awaiting.is_empty());
        assert_eq!(db.claim("claude")?.unwrap().id, t.id);
        Ok(())
    }

    #[test]
    fn retry_changes_only_the_failed_attempt_and_preserves_sibling() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let mut db = Inbox::open(&temp.path().join("db"))?;
        let ok = db.enqueue("codex", "code")?;
        let bad = db.enqueue("claude", "code")?;
        let join = db.enqueue("integrator", "test")?;
        db.conn.execute(
            "INSERT INTO qiao_deps(parent_id,child_id) VALUES(?1,?3),(?2,?3)",
            params![ok.id, bad.id, join.id],
        )?;
        db.select_model(bad.id, 1, Some("provider/first"))?;
        let receipt = db.claim("claude")?.unwrap().token.unwrap();
        assert_eq!(
            db.claimed_model(bad.id, &receipt)?.as_deref(),
            Some("provider/first")
        );
        db.fail(bad.id, &receipt, "unavailable")?;
        let sibling = db.claim("codex")?.unwrap().token.unwrap();
        db.finish(ok.id, &sibling, "unchanged commit")?;
        let cursor = db.latest_event_seq()?;
        for (attempt, choice) in [
            (Some(2), ModelChoice::Set("other")),
            (None, ModelChoice::Default),
            (Some(1), ModelChoice::Set("--bad")),
        ] {
            assert!(db.retry_with_model(bad.id, false, attempt, choice).is_err());
        }
        assert_eq!(db.latest_event_seq()?, cursor);
        assert_eq!(db.get(join.id)?.status, "blocked");
        db.retry_with_model(bad.id, false, Some(1), ModelChoice::Set("provider/second"))?;
        assert!(db.claim("codex")?.is_none());
        assert!(db.claim("integrator")?.is_none());
        let next = db.claim("claude")?.unwrap().token.unwrap();
        assert!(db.claimed_model(bad.id, &receipt).is_err());
        assert_eq!(
            db.claimed_model(bad.id, &next)?.as_deref(),
            Some("provider/second")
        );
        let attempts = db.attempts(bad.id)?;
        assert_eq!(attempts.len(), 2);
        assert_eq!(
            attempts[0].requested_model.as_deref(),
            Some("provider/first")
        );
        assert_eq!(attempts[0].status, "failed");
        db.fail(bad.id, &next, "repeat")?;
        db.retry(bad.id, false)?;
        assert_eq!(
            db.attempts(bad.id)?[2].requested_model.as_deref(),
            Some("provider/second")
        );
        db.select_model(bad.id, 3, None)?;
        let next = db.claim("claude")?.unwrap().token.unwrap();
        db.finish(bad.id, &next, "repair")?;
        let tested = db.claim("integrator")?.unwrap();
        assert!(tested.instruction.contains("unchanged commit"));
        assert_eq!(db.attempts(ok.id)?.len(), 1);
        Ok(())
    }

    #[test]
    fn migration_keeps_old_claims_and_prevents_old_clients_from_ignoring_choices() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("db");
        let db = Inbox::open(&path)?;
        let active = db.enqueue("claude", "old")?;
        db.conn.execute_batch(V3_SCHEMA)?;
        let token = format!("D{}", "0".repeat(63));
        let claim_v3 = |id| {
            db.conn.execute(
                "UPDATE inbox_tasks SET status='claimed',token=?2 WHERE id=?1",
                params![id, token],
            )
        };
        claim_v3(active.id)?;
        let queued = db.enqueue("claude", "new")?;
        let view = Inbox::open_read_only(&path)?;
        assert!(!view.model_policy()?.require_choice);
        assert!(!view.attempts(active.id)?[0].model_selected);
        let mut current = Inbox::open(&path)?;
        current.finish(active.id, &token, "old result")?;
        current.set_model_policy(true)?;
        assert!(claim_v3(queued.id).is_err());
        current.select_model(queued.id, 1, Some("new-model"))?;
        current.set_model_policy(false)?;
        assert!(claim_v3(queued.id).is_err());
        let fresh = current.claim("claude")?.unwrap().token.unwrap();
        assert_eq!(
            current.claimed_model(queued.id, &fresh)?.as_deref(),
            Some("new-model")
        );
        Ok(())
    }

    #[test]
    fn reasoning_effort_persists_inherits_clears_and_stays_v5_compatible() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("v5-legacy.sqlite");
        let mut db = Inbox::open(&path)?;
        let task = db.enqueue("codex", "implement")?;
        // Existing v5 database has no qiao_reasoning_efforts table yet.
        assert!(!has_reasoning_efforts(&db.conn)?);
        let ro = Inbox::open_read_only(&path)?;
        assert_eq!(ro.attempts(task.id)?[0].requested_reasoning_effort, None);
        assert!(!ro.attempts(task.id)?[0].reasoning_effort_selected);
        assert_eq!(ro.readiness()?.tasks[0].requested_reasoning_effort, None);

        // Selecting effort alone under manual model policy must not bypass awaiting_model.
        db.set_model_policy(true)?;
        db.select_model_and_effort(
            task.id,
            1,
            ModelChoice::Inherit,
            ReasoningEffortChoice::Set("max"),
        )?;
        assert_eq!(db.model_policy()?.awaiting.len(), 1);
        assert_eq!(
            db.attempts(task.id)?[0].requested_reasoning_effort.as_deref(),
            Some("max")
        );
        assert!(db.attempts(task.id)?[0].reasoning_effort_selected);

        // Invalid effort fails atomically without modifying existing choice or event cursor.
        let cursor = db.latest_event_seq()?;
        assert!(
            db.select_model_and_effort(
                task.id,
                1,
                ModelChoice::Set("gpt-6.2-astra"),
                ReasoningEffortChoice::Set("invalid"),
            )
            .is_err()
        );
        assert_eq!(db.latest_event_seq()?, cursor);

        // Select model while inheriting the previously chosen effort.
        db.select_model(task.id, 1, Some("gpt-6.2-astra"))?;
        assert!(db.model_policy()?.awaiting.is_empty());
        let tok1 = db.claim("codex")?.unwrap().token.unwrap();
        assert_eq!(
            db.claimed_model(task.id, &tok1)?.as_deref(),
            Some("gpt-6.2-astra")
        );
        assert_eq!(
            db.claimed_reasoning_effort(task.id, &tok1)?,
            ClaimedReasoningEffort::Set("max".into())
        );

        // Fail and retry without effort flags -> inherits "max".
        db.fail(task.id, &tok1, "boom")?;
        db.retry(task.id, false)?;
        let tok2 = db.claim("codex")?.unwrap().token.unwrap();
        assert_eq!(
            db.claimed_reasoning_effort(task.id, &tok2)?,
            ClaimedReasoningEffort::Set("max".into())
        );

        // Fail and retry with explicit --default-effort -> clears to Default.
        db.fail(task.id, &tok2, "boom2")?;
        db.retry_with_choices(
            task.id,
            false,
            Some(2),
            ModelChoice::Inherit,
            ReasoningEffortChoice::Default,
        )?;
        let tok3 = db.claim("codex")?.unwrap().token.unwrap();
        assert_eq!(
            db.claimed_reasoning_effort(task.id, &tok3)?,
            ClaimedReasoningEffort::Default
        );
        let history = db.attempts(task.id)?;
        assert_eq!(history[0].requested_reasoning_effort.as_deref(), Some("max"));
        assert_eq!(history[1].requested_reasoning_effort.as_deref(), Some("max"));
        assert_eq!(history[2].requested_reasoning_effort, None);
        assert!(history[2].reasoning_effort_selected);
        Ok(())
    }
}
