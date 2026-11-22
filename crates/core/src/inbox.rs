//! A durable inbox shared by hosts bound to the same project/run database.
//! Claiming is atomic. A host must retain its receipt across restarts. A lost
//! receipt leaves a task claimed so an ambiguous attempt is never reissued.
//! The private database and its parent path must be controlled by the user.

use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, OpenFlags, OptionalExtension, Row, TransactionBehavior, params};
use serde::Serialize;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{ErrorKind, Read};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::time::Duration;

#[derive(Serialize)]
pub struct Task {
    pub id: i64,
    pub agent: String,
    pub instruction: String,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    pub result: Option<String>,
}

pub struct Inbox {
    pub(crate) conn: Connection,
}

const APP_ID: i32 = i32::from_be_bytes(*b"QIAO");
const SCHEMA_VERSION: i32 = 4;
const NEXT_READY_TASK: &str =
    "SELECT t.id,(SELECT COUNT(*)+1 FROM qiao_attempts a WHERE a.task_id=t.id) FROM inbox_tasks t
     WHERE t.agent=?1 AND t.status='queued'
     AND (NOT ?2 OR NOT EXISTS (
         SELECT 1 FROM inbox_tasks current WHERE current.agent=t.agent AND current.status='claimed'
     ))
     AND NOT EXISTS (SELECT 1 FROM qiao_awaiting_model WHERE task_id=t.id)
     AND NOT EXISTS (
         SELECT 1 FROM qiao_deps d JOIN inbox_tasks p ON p.id=d.parent_id
         WHERE d.child_id=t.id AND p.status<>'completed'
     ) ORDER BY t.id LIMIT 1";

fn next_ready(conn: &Connection, agent: &str, one_per_role: bool) -> Result<Option<(i64, u32)>> {
    Ok(conn
        .query_row(NEXT_READY_TASK, params![agent, one_per_role], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .optional()?)
}

fn read_task(conn: &Connection, id: i64) -> Result<Task> {
    conn.query_row(
        "SELECT id,agent,instruction,status,NULL,result FROM inbox_tasks WHERE id=?1",
        [id],
        task_from_row,
    )
    .optional()?
    .context("unknown task id")
}

fn schema_version(db: &Connection) -> Result<(i32, i32)> {
    Ok(db.query_row(
        "SELECT application_id,user_version FROM pragma_application_id,pragma_user_version",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?)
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
        let metadata = fs::symlink_metadata(&path)?;
        ensure!(metadata.is_file(), "inbox must be a regular file");
        ensure!(
            metadata.permissions().mode() & 0o077 == 0,
            "inbox requires owner-only permissions"
        );
        let mut db = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        db.busy_timeout(Duration::from_secs(5))?;
        db.pragma_update(None, "foreign_keys", true)?;
        // Reopening a current database does not acquire a migration write lock.
        if schema_version(&db)? == (APP_ID, SCHEMA_VERSION) {
            return Ok(Self { conn: db });
        }
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (app_id, version) = schema_version(&tx)?;
        if (app_id, version) == (APP_ID, SCHEMA_VERSION) {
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
            crate::models::migrate(&tx)?;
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
        tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        tx.commit()?;
        Ok(Self { conn: db })
    }

    pub fn enqueue(&self, agent: &str, instruction: &str) -> Result<Task> {
        validate_agent(agent)?;
        validate_text(instruction, "instruction")?;
        self.conn.query_row(
            "INSERT INTO inbox_tasks (agent,instruction)
             SELECT ?1,?2 WHERE NOT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='qiao_project' AND type='table')
             AND NOT EXISTS(SELECT 1 FROM qiao_deps)
             RETURNING id,agent,instruction,status,NULL,result",
            params![agent, instruction],
            task_from_row,
        ).optional()?.context("cannot append a standalone task to a submitted pipeline")
    }

    /// Check readiness without claiming a task or changing its attempt.
    pub fn has_ready_task(&self, agent: &str) -> Result<bool> {
        validate_agent(agent)?;
        Ok(next_ready(&self.conn, agent, false)?.is_some())
    }

    /// Identifies one dispatchable attempt without passing a prompt or receipt to the scheduler.
    pub fn ready_attempt(&self, agent: &str) -> Result<Option<(i64, u32)>> {
        validate_agent(agent)?;
        next_ready(&self.conn, agent, true)
    }

    /// A delayed worker may claim only the offered attempt, with one active local worker per role.
    pub fn claim_attempt(&mut self, agent: &str, id: i64, attempt: u32) -> Result<Option<Task>> {
        ensure!(id > 0 && attempt > 0, "task and attempt must be positive");
        Ok(self
            .claim_ready(agent, Some((id, attempt)), |_| Ok(()))?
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
        self.claim_ready(agent, None, guard)
    }

    fn claim_ready<G>(
        &mut self,
        agent: &str,
        expected: Option<(i64, u32)>,
        mut guard: impl FnMut(i64) -> Result<G>,
    ) -> Result<Option<(Task, G)>> {
        validate_agent(agent)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        loop {
            let ready = next_ready(&tx, agent, expected.is_some())?;
            let Some((id, _)) = ready.filter(|&key| expected.is_none_or(|pinned| pinned == key))
            else {
                tx.commit()?;
                return Ok(None);
            };
            let mut task = read_task(&tx, id)?;
            let mut bytes = [0_u8; 32];
            File::open("/dev/urandom")?.read_exact(&mut bytes)?;
            let mut token = bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
            // V2 used lowercase hex; V3 used D + lowercase. Triggers protect newer handoffs.
            token.replace_range(..2, "DB");
            match crate::pipeline::with_inputs(&tx, task.id, &task.instruction) {
                Ok(instruction) => task.instruction = instruction,
                Err(error) if error.is::<crate::pipeline::InputTooLarge>() => {
                    tx.execute(
                        "UPDATE inbox_tasks SET status='failed',result=?2,token=?3 WHERE id=?1",
                        params![task.id, error.to_string(), token],
                    )?;
                    block_descendants(&tx, task.id)?;
                    continue;
                }
                Err(error) => return Err(error),
            }
            let owner = guard(id)?;
            tx.execute(
                "UPDATE inbox_tasks SET status='claimed',token=?2 WHERE id=?1",
                params![task.id, token],
            )?;
            tx.commit()?;
            task.status = "claimed".into();
            task.token = Some(token);
            return Ok(Some((task, owner)));
        }
    }

    /// A receipt authorizes exactly one result. Identical retries are accepted.
    pub fn finish(&mut self, id: i64, token: &str, result: &str) -> Result<Task> {
        self.resolve(id, token, "completed", result)
    }

    /// Records a failed attempt, keeping its dependents from becoming runnable.
    pub fn fail(&mut self, id: i64, token: &str, error: &str) -> Result<Task> {
        self.resolve(id, token, "failed", error)
    }

    fn resolve(&mut self, id: i64, token: &str, status: &str, result: &str) -> Result<Task> {
        ensure!(id > 0, "task id must be positive");
        ensure!(
            token.len() == 64 && token.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid claim receipt"
        );
        validate_text(result, "result")?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if status == "completed" {
            crate::dispatch::expand(&tx, id, token, result)?;
        }
        let task = tx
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
        if status == "failed" {
            block_descendants(&tx, id)?;
        }
        tx.commit()?;
        Ok(task)
    }

    /// Public status never includes the claim receipt.
    pub fn get(&self, id: i64) -> Result<Task> {
        ensure!(id > 0, "task id must be positive");
        read_task(&self.conn, id)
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
        let dir = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let path = dir
            .canonicalize()?
            .join(path.file_name().context("expected a database file")?);
        let conn = Connection::open_with_flags(
            path,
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
        let mut statement = self.conn.prepare(
            "SELECT id,agent,instruction,status,NULL,result FROM inbox_tasks ORDER BY id",
        )?;
        let rows = statement.query_map([], task_from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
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
    fn stale_worker_cannot_take_a_sibling_or_a_later_attempt() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("run.sqlite");
        let mut db = Inbox::open(&path)?;
        let first = db.enqueue("codex", "first")?.id;
        let second = db.enqueue("codex", "second")?.id;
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
