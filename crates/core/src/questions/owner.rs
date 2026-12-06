//! An MCP tool can disappear while its task receipt remains reusable. Its file
//! lock is held from before the question commits until the tool future exits.
//! A reader can detect process death without writing to the run.
use super::*;
use std::{
    fs::{self, File, OpenOptions, TryLockError},
    io::ErrorKind,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

pub struct QuestionOwner {
    _lock: File,
    path: PathBuf,
}

impl Drop for QuestionOwner {
    fn drop(&mut self) {
        // No other card reuses a committed question ID. Unlink before releasing
        // the lock so a concurrent probe never confuses this file with a caller.
        let _ = fs::remove_file(&self.path);
    }
}

fn directory(conn: &Connection) -> Result<PathBuf> {
    let db = Path::new(conn.path().context("expected a file-backed run")?);
    let mut name = db
        .file_name()
        .context("expected a database filename")?
        .to_owned();
    name.push(".question-locks");
    Ok(db.with_file_name(name))
}

fn existing_directory(dir: &Path) -> Result<bool> {
    match fs::symlink_metadata(dir) {
        Ok(meta) => {
            ensure!(
                meta.is_dir() && meta.permissions().mode() & 0o077 == 0,
                "question lock directory must be private"
            );
            Ok(true)
        }
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

impl QuestionOwner {
    pub(super) fn create(tx: &Transaction<'_>, id: i64) -> Result<Self> {
        let dir = directory(tx)?;
        qiao_sys::fs_private::create_private_dir_all(&dir)?;
        let path = dir.join(id.to_string());
        let file = state_machine::open_private_regular(
            &path,
            OpenOptions::new().read(true).write(true).create_new(true),
        )?;
        // A simultaneous read-side sweep can hold a short shared probe on our
        // new inode. No prior owner can hold it, so waiting here is safe.
        file.lock()?;
        let guard = Self { _lock: file, path };
        tx.execute(
            "INSERT INTO qiao_task_question_owners(question_id) VALUES(?1)",
            [id],
        )?;
        Ok(guard)
    }
}

fn file_live(path: &Path) -> Result<bool> {
    let file = match state_machine::open_private_regular(path, OpenOptions::new().read(true)) {
        Ok(file) => file,
        Err(error)
            if error.kind() == ErrorKind::NotFound
                || fs::symlink_metadata(path).is_err_and(|e| e.kind() == ErrorKind::NotFound) =>
        {
            return Ok(false);
        }
        Err(error) => return Err(error.into()),
    };
    // Shared probes never make a dead owner look alive to another reader.
    match file.try_lock_shared() {
        Ok(()) => Ok(false),
        Err(TryLockError::WouldBlock) => Ok(true),
        Err(TryLockError::Error(error)) => Err(error.into()),
    }
}

pub(super) fn live(conn: &Connection, id: i64) -> Result<bool> {
    let dir = directory(conn)?;
    Ok(existing_directory(&dir)? && file_live(&dir.join(id.to_string()))?)
}

pub(super) fn projection(conn: &Connection) -> Result<&'static str> {
    Ok(if inbox::has_table(conn, "qiao_task_question_owners")? {
        "EXISTS(SELECT 1 FROM qiao_task_question_owners o WHERE o.question_id=h.id)"
    } else {
        "0"
    })
}

// All marker creation takes an IMMEDIATE database transaction. Under that
// same reservation an unlocked file cannot be newly published by a writer.
// Also find files left by a crash before INSERT commits or just after closure.
fn abandoned(conn: &Connection) -> Result<Vec<i64>> {
    let mut ids: HashSet<i64> = conn
        .prepare("SELECT question_id FROM qiao_task_question_owners")?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let dir = directory(conn)?;
    if !existing_directory(&dir)? {
        return Ok(ids.into_iter().collect());
    }
    for entry in fs::read_dir(&dir)? {
        let name = entry?.file_name();
        if let Some(id) = name.to_str().and_then(|s| s.parse::<i64>().ok())
            && id > 0
            && name == id.to_string().as_str()
        {
            ids.insert(id);
        }
    }
    let mut dead = Vec::new();
    for id in ids {
        if !file_live(&dir.join(id.to_string()))? {
            dead.push(id);
        }
    }
    Ok(dead)
}

pub(super) fn reconcile(tx: &Transaction<'_>) -> Result<()> {
    let dir = directory(tx)?;
    for id in abandoned(tx)? {
        tx.execute(
            "UPDATE qiao_task_questions SET status='cancelled' WHERE id=?1 AND status='pending'
                AND EXISTS(SELECT 1 FROM qiao_task_question_owners WHERE question_id=?1)",
            [id],
        )?;
        match fs::remove_file(dir.join(id.to_string())) {
            Ok(()) => (),
            Err(error) if error.kind() == ErrorKind::NotFound => (),
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

pub(crate) fn reconcile_on_open(conn: &Connection) -> Result<()> {
    if !abandoned(conn)?.is_empty() {
        let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
        reconcile(&tx)?;
        tx.commit()?;
    }
    Ok(())
}
