//! The OS releases a live worker's exclusive file lock when its MCP server exits.
use anyhow::{Context, Result, ensure};
use qiao_core::inbox::validate_agent;
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, DirBuilder, File, OpenOptions, TryLockError},
    io::{ErrorKind, Read},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

const LIBRARY_REGISTRY: &str = ".qiao-library-sessions";

#[derive(Clone, Copy, Default, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SessionScope {
    #[default]
    Run,
    Library,
}

#[derive(Serialize, Deserialize, Debug)]
pub struct Session {
    #[serde(default)]
    pub scope: SessionScope,
    pub session_id: String,
    pub agent: String,
    pub client_name: String,
    pub source: String,
    pub connected_at_ms: u64,
    /// Time at which the caller observed this connection's live OS lock.
    pub last_seen_ms: u64,
}

pub struct Registration {
    path: PathBuf,
    _lock: File,
}

impl Drop for Registration {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn now_ms() -> Result<u64> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)?
        .as_millis()
        .try_into()?)
}

fn registry(db: &Path) -> Result<PathBuf> {
    let meta = fs::symlink_metadata(db).context("read run database identity")?;
    ensure!(
        meta.is_file() && meta.permissions().mode() & 0o077 == 0,
        "expected a private run database"
    );
    let parent = db
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    Ok(parent
        .canonicalize()?
        .join(format!(".qiao-sessions-{:x}-{:x}", meta.dev(), meta.ino())))
}

// Serializes publication with stale-file cleanup, including an interrupted registration.
fn lock_registry(dir: &Path, wait: bool) -> std::io::Result<File> {
    let lock = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY)
        .open(dir)?;
    if lock.metadata()?.permissions().mode() & 0o077 != 0 {
        return Err(std::io::Error::new(
            ErrorKind::PermissionDenied,
            "session directory must be owner-private",
        ));
    }
    if wait {
        lock.lock()?;
    } else {
        lock.try_lock()?;
    }
    Ok(lock)
}

pub struct SessionRegistry {
    dir: PathBuf,
    scope: SessionScope,
}

impl SessionRegistry {
    pub fn for_database(db: &Path) -> Result<Self> {
        Ok(Self {
            dir: registry(db)?,
            scope: SessionScope::Run,
        })
    }

    pub fn for_library(library: &Path) -> Result<Self> {
        Ok(Self {
            dir: library.canonicalize()?.join(LIBRARY_REGISTRY),
            scope: SessionScope::Library,
        })
    }

    pub(crate) fn register(&self, agent: &str, client_name: &str) -> Result<Registration> {
        validate_agent(agent)?;
        let dir = &self.dir;
        match DirBuilder::new().mode(0o700).create(dir) {
            Ok(_) => {}
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
        let _guard = lock_registry(dir, true)?;
        let mut random = [0u8; 16];
        File::open("/dev/urandom")?.read_exact(&mut random)?;
        let session_id: String = random.iter().map(|b| format!("{b:02x}")).collect();
        let path = dir.join(&session_id);
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)?;
        let registered = Registration { path, _lock: file };
        registered._lock.lock()?;
        let connected_at_ms = now_ms()?;
        let session = Session {
            scope: self.scope,
            session_id,
            agent: agent.to_owned(),
            client_name: client_name
                .chars()
                .filter(|c| !c.is_control())
                .take(128)
                .collect(),
            source: "mcp-stdio".into(),
            connected_at_ms,
            last_seen_ms: connected_at_ms,
        };
        serde_json::to_writer(&registered._lock, &session)?;
        Ok(registered)
    }
}

pub fn list(db: &Path) -> Result<Vec<Session>> {
    for_run(db, true)
}

/// Project overviews sample live locks without waiting on another observer or cleaning stale files.
pub fn live_count(db: &Path) -> Result<usize> {
    Ok(for_run(db, false)?.len())
}

fn for_run(db: &Path, cleanup: bool) -> Result<Vec<Session>> {
    let (db, mut sessions, exists) = match fs::symlink_metadata(db) {
        Ok(_) => (
            db.canonicalize()?,
            live_sessions(&registry(db)?, cleanup)?,
            true,
        ),
        Err(e) if e.kind() == ErrorKind::NotFound => (std::path::absolute(db)?, Vec::new(), false),
        Err(e) => return Err(e.into()),
    };
    if db.file_name().is_some_and(|name| name == "run.sqlite")
        && let Some(run) = db.parent()
        && let (Some(library), Some(name)) =
            (run.parent(), run.file_name().and_then(|n| n.to_str()))
        && crate::library::valid_name(name)
        && (!exists || crate::library::run_paths(library, name).is_ok())
    {
        sessions.extend(live_sessions(&library.join(LIBRARY_REGISTRY), cleanup)?);
    }
    sort(&mut sessions);
    Ok(sessions)
}

/// Include each library host once, plus the single-run connections in this library.
pub fn list_library(library: &Path) -> Result<Vec<Session>> {
    let mut sessions = live_sessions(&SessionRegistry::for_library(library)?.dir, true)?;
    for (_, db) in crate::library::databases(library, None)? {
        sessions.extend(live_sessions(&registry(&db)?, true)?);
    }
    sort(&mut sessions);
    Ok(sessions)
}

fn sort(sessions: &mut [Session]) {
    sessions.sort_by(|a, b| {
        (a.connected_at_ms, &a.session_id).cmp(&(b.connected_at_ms, &b.session_id))
    });
}

fn live_sessions(dir: &Path, cleanup: bool) -> Result<Vec<Session>> {
    let _guard = match lock_registry(dir, cleanup) {
        Ok(guard) => guard,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let mut sessions = Vec::new();
    for (index, entry) in fs::read_dir(dir)?.enumerate() {
        ensure!(
            cleanup || index < 1024,
            "too many session records to sample"
        );
        let entry = entry?;
        let id = entry.file_name();
        let Some(id) = id
            .to_str()
            .filter(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        else {
            continue;
        };
        let path = entry.path();
        let file = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&path)
        {
            Ok(file) => file,
            Err(err) if err.kind() == ErrorKind::NotFound => continue, // A host just disconnected.
            Err(err) => return Err(err.into()),
        };
        let meta = file.metadata()?;
        if meta.nlink() == 0 {
            continue;
        } // Disconnected after open.
        ensure!(
            meta.is_file() && meta.nlink() == 1 && meta.permissions().mode() & 0o077 == 0,
            "invalid session record"
        );
        match file.try_lock() {
            Ok(()) if cleanup => match fs::remove_file(path) {
                Err(e) if e.kind() != ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            },
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                ensure!(meta.len() <= 4096, "invalid session metadata");
                let mut session: Session = serde_json::from_reader(file.take(4097))?;
                ensure!(
                    session.session_id == id,
                    "session id differs from registration"
                );
                session.last_seen_ms = now_ms()?;
                sessions.push(session);
            }
            Err(TryLockError::Error(e)) => return Err(e.into()),
        }
    }
    Ok(sessions)
}

#[cfg(test)]
mod tests {
    use super::*;
    use qiao_core::Inbox;

    #[test]
    fn same_named_databases_and_simultaneous_hosts_stay_distinct() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let db = temp.path().join("run.sqlite");
        let other = temp.path().join("other/run.sqlite");
        Inbox::open(&db)?;
        Inbox::open(&other)?;
        let run = SessionRegistry::for_database(&db)?;
        let a = run.register("agy", "planner")?;
        let b = run.register("claude", "reviewer")?;
        let stale = run.dir.join("f".repeat(32));
        OpenOptions::new()
            .create_new(true)
            .mode(0o600)
            .write(true)
            .open(&stale)?;
        assert_eq!(live_count(&db)?, 2);
        assert!(stale.exists());
        let busy = lock_registry(&run.dir, true)?;
        assert!(live_count(&db).is_err());
        drop(busy);
        assert_eq!(list(&db)?.len(), 2);
        assert!(!stale.exists());
        assert!(list(&other)?.is_empty());
        drop(a);
        let mine = list(&db)?;
        assert_eq!(mine[0].client_name, "reviewer");
        assert_eq!(mine[0].agent, "claude");
        drop(b);
        assert!(list(&db)?.is_empty());
        Ok(())
    }
}
