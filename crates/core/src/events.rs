//! The operator journal records state changes and optional event metadata. A snapshot is
//! stamped when a legacy database is migrated, not when the task last changed.

use crate::Inbox;
use anyhow::{Result, ensure};
use rusqlite::{Transaction, TransactionBehavior, params};
use serde::Serialize;

#[derive(Debug, serde::Deserialize, Serialize)]
pub struct RunEvent {
    pub seq: i64,
    pub task_id: Option<i64>,
    pub kind: String,
    pub status: String,
    pub timestamp: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<serde_json::Value>,
}

pub(crate) fn has_event_payload(conn: &rusqlite::Connection) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('qiao_events') WHERE name='payload_json')",
        [],
        |r| r.get(0),
    )?)
}

pub(crate) fn migrate(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch(
        "CREATE TABLE qiao_events (
            seq INTEGER PRIMARY KEY,
            task_id INTEGER REFERENCES inbox_tasks(id),
            kind TEXT NOT NULL, status TEXT NOT NULL,
            timestamp TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
         );
         CREATE UNIQUE INDEX qiao_cancellation ON qiao_events(kind) WHERE kind='run_cancelled';
         INSERT INTO qiao_events(task_id,kind,status)
             SELECT id,'snapshot',status FROM inbox_tasks ORDER BY id;
         CREATE TRIGGER qiao_task_created AFTER INSERT ON inbox_tasks BEGIN
             INSERT INTO qiao_events(task_id,kind,status) VALUES (NEW.id,'task_created',NEW.status);
         END;
         CREATE TRIGGER qiao_task_status AFTER UPDATE OF status ON inbox_tasks WHEN OLD.status<>NEW.status BEGIN
             INSERT INTO qiao_events(task_id,kind,status) VALUES (NEW.id,'task_status',NEW.status);
         END;
         CREATE TRIGGER qiao_cancelled_insert BEFORE INSERT ON inbox_tasks
         WHEN EXISTS(SELECT 1 FROM qiao_events WHERE kind='run_cancelled') BEGIN
             SELECT RAISE(ABORT,'run is cancelled');
         END;
         CREATE TRIGGER qiao_cancelled_transition BEFORE UPDATE OF status ON inbox_tasks
         WHEN OLD.status<>NEW.status AND EXISTS(SELECT 1 FROM qiao_events WHERE kind='run_cancelled') BEGIN
             SELECT RAISE(ABORT,'run is cancelled');
         END;",
    )?;
    Ok(())
}

impl Inbox {
    // A read-only viewer may stay open while another process migrates its database.
    fn has_journal(&self) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='qiao_events')",
            [],
            |r| r.get(0),
        )?)
    }

    /// Reads ordered events strictly after the supplied cursor. Legacy databases
    /// have no event history until opened for writing by this version.
    pub fn events(&self, after: i64, limit: usize) -> Result<Vec<RunEvent>> {
        ensure!(after >= 0, "event cursor must be nonnegative");
        ensure!(
            (1..=1000).contains(&limit),
            "event page size must be 1–1000"
        );
        if !self.has_journal()? {
            return Ok(Vec::new());
        }
        let tx = self.conn.unchecked_transaction()?;
        let payload = if has_event_payload(&tx)? {
            "payload_json"
        } else {
            "NULL"
        };
        let mut stmt = tx.prepare(&format!(
            "SELECT seq,task_id,kind,status,timestamp,{payload} FROM qiao_events WHERE seq>?1 ORDER BY seq LIMIT ?2"
        ))?;
        let events = stmt
            .query_map(params![after, limit as i64], |r| {
                Ok(RunEvent {
                    seq: r.get(0)?,
                    task_id: r.get(1)?,
                    kind: r.get(2)?,
                    status: r.get(3)?,
                    timestamp: r.get(4)?,
                    payload: crate::inbox::json_column(r, 5)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        drop(stmt);
        tx.commit()?;
        Ok(events)
    }

    pub fn is_cancelled(&self) -> Result<bool> {
        if !self.has_journal()? {
            return Ok(false);
        }
        Ok(self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM qiao_events WHERE kind='run_cancelled')",
            [],
            |r| r.get(0),
        )?)
    }

    pub fn latest_event_seq(&self) -> Result<i64> {
        if !self.has_journal()? {
            return Ok(0);
        }
        Ok(self
            .conn
            .query_row("SELECT COALESCE(MAX(seq),0) FROM qiao_events", [], |r| {
                r.get(0)
            })?)
    }

    /// Retires active receipts and freezes this run in one transaction. A run
    /// that already completed can still be approved and cannot be cancelled.
    pub fn cancel_run(&mut self) -> Result<bool> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let cancelled: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM qiao_events WHERE kind='run_cancelled')",
            [],
            |r| r.get(0),
        )?;
        if cancelled {
            return Ok(false);
        }
        ensure!(
            !crate::state_machine::has_approval_or_applying(&tx)?,
            "cannot cancel an approved or applying run"
        );
        let (any,unfinished):(bool,bool)=tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM inbox_tasks),EXISTS(SELECT 1 FROM inbox_tasks WHERE status<>'completed')",
            [],|r|Ok((r.get(0)?,r.get(1)?))
        )?;
        ensure!(any, "cannot cancel an empty run");
        ensure!(unfinished, "cannot cancel a completed run");
        tx.execute(
            "UPDATE inbox_tasks SET status='blocked',token=NULL,result='run cancelled by operator'
             WHERE status IN ('queued','claimed')",
            [],
        )?;
        let has_leases: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='qiao_claim_leases')",
            [],
            |r| r.get(0),
        )?;
        if has_leases {
            tx.execute("UPDATE qiao_claim_leases SET active=0 WHERE active=1", [])?;
            tx.execute("UPDATE qiao_review_candidates SET active=0 WHERE active=1", [])?;
        }
        tx.execute(
            "INSERT INTO qiao_events(kind,status) VALUES ('run_cancelled','cancelled')",
            [],
        )?;
        tx.commit()?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::{Arc, Barrier};
    use std::thread;

    #[test]
    fn cancelling_freezes_new_work_and_invalidates_active_receipts() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("db");
        let mut db = Inbox::open(&path)?;
        assert!(db.cancel_run().is_err());
        let done = db.enqueue("w", "private prompt one")?.id;
        let failed = db.enqueue("w", "private prompt two")?.id;
        let active = db.enqueue("w", "private prompt three")?.id;
        let queued = db.enqueue("w", "private prompt four")?.id;
        let receipt = db.claim("w")?.unwrap().token.unwrap();
        db.finish(done, &receipt, "private report")?;
        db.finish(done, &receipt, "private report")?;
        let bad = db.claim("w")?.unwrap().token.unwrap();
        db.fail(failed, &bad, "private error")?;
        let active_receipt = db.claim("w")?.unwrap().token.unwrap();
        assert!(db.cancel_run()?);
        let mut db = Inbox::open(&path)?;
        assert!(!db.cancel_run()?);
        assert!(db.is_cancelled()?);
        assert!(!db.snapshot()?.can_enqueue);
        assert!(db.claim("w")?.is_none());
        assert!(db.enqueue("w", "new").is_err());
        assert!(db.finish(active, &active_receipt, "late").is_err());
        assert!(db.fail(active, &active_receipt, "late").is_err());
        assert!(db.retry(failed, false).is_err());
        assert_eq!(db.attempt_number(failed)?, 1);
        assert_eq!(db.get(done)?.result.as_deref(), Some("private report"));
        assert_eq!(db.get(failed)?.status, "failed");
        assert_eq!(db.get(active)?.status, "blocked");
        assert_eq!(db.get(queued)?.status, "blocked");
        let events = db.events(0, 100)?;
        assert_eq!(events.len(), 12);
        assert!(events.windows(2).all(|pair| pair[0].seq < pair[1].seq));
        assert!(
            events
                .iter()
                .all(|e| e.timestamp.contains('T') && e.timestamp.ends_with('Z'))
        );
        let last = events.last().unwrap();
        assert_eq!(last.kind, "run_cancelled");
        assert_eq!(last.task_id, None);
        assert_eq!(last.seq, db.latest_event_seq()?);
        let json = serde_json::to_string(&events)?;
        for secret in ["private", &receipt, &active_receipt] {
            assert!(!json.contains(secret));
        }
        assert_eq!(db.events(events[2].seq, 1)?[0].seq, events[3].seq);
        assert!(db.events(-1, 1).is_err() && db.events(0, 1001).is_err());
        Ok(())
    }

    #[test]
    fn old_read_only_database_gains_one_snapshot_per_existing_task_on_migration() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("old.sqlite");
        let conn = Connection::open(&path)?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
        conn.execute_batch(
            "CREATE TABLE inbox_tasks(id INTEGER PRIMARY KEY, agent TEXT,instruction TEXT,status TEXT,token TEXT,result TEXT);
             CREATE TABLE qiao_deps(child_id INTEGER,parent_id INTEGER);
             INSERT INTO inbox_tasks VALUES(5,'codex','old prompt','completed',NULL,'old result')"
        )?;
        drop(conn);
        let view = Inbox::open_read_only(&path)?;
        assert!(view.activity(5, 1, 0, 1)?.events.is_empty());
        assert!(view.attempts(5)?[0].usage.is_none());
        let usage = view.usage()?;
        assert_eq!(usage.agents[0].attempts, 1);
        assert_eq!(usage.agents[0].reported_attempts, 0);
        assert!(!view.is_cancelled()?);
        assert!(view.events(0, 10)?.is_empty());
        assert_eq!(view.latest_event_seq()?, 0);
        let mut db = Inbox::open(&path)?;
        assert!(db.cancel_run().is_err());
        // Current-schema opens need no migration lock.
        let tx = db
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        drop(Inbox::open(&path)?);
        tx.commit()?;
        let events = view.events(0, 100)?;
        assert_eq!(events.len(), 1);
        assert_eq!(
            (
                events[0].kind.as_str(),
                events[0].task_id,
                events[0].status.as_str()
            ),
            ("snapshot", Some(5), "completed")
        );
        Ok(())
    }

    #[test]
    fn final_completion_and_cancellation_have_one_winner() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("db");
        let mut db = Inbox::open(&path)?;
        let task = db.enqueue("worker", "work")?;
        let receipt = db.claim("worker")?.unwrap().token.unwrap();
        let mut other = Inbox::open(&path)?;
        let barrier = Arc::new(Barrier::new(2));
        let start = barrier.clone();
        let worker = thread::spawn(move || {
            start.wait();
            other.finish(task.id, &receipt, "done").is_ok()
        });
        barrier.wait();
        let cancelled = db.cancel_run().is_ok();
        assert_ne!(worker.join().unwrap(), cancelled);
        assert_eq!(
            db.get(task.id)?.status,
            if cancelled { "blocked" } else { "completed" }
        );
        assert_eq!(db.is_cancelled()?, cancelled);
        Ok(())
    }
}
