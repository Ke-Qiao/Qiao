use anyhow::{Context, Result, anyhow, bail, ensure};
use nix::{libc, unistd::setsid};
use qiao_core::Inbox;
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, DirBuilder, File, OpenOptions, TryLockError},
    io::{self, BufRead, BufReader, ErrorKind, Write},
    os::{
        fd::{AsFd, OwnedFd},
        unix::{
            fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
            net::UnixStream,
        },
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[derive(Debug, Deserialize, Serialize)]
pub struct DriverStatus {
    pub state: String,
    pub mode: Option<String>,
    pub pid: Option<u32>,
    pub started_at: Option<u64>,
    pub ended_at: Option<u64>,
    pub error: Option<String>,
    pub log: PathBuf,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

// The inbox contract requires an operator-controlled parent. Reject file aliases too:
// hard-linking one SQLite file would give its journal and its driver different names.
fn directory(db: &Path) -> Result<PathBuf> {
    let metadata = fs::symlink_metadata(db).context("open run database")?;
    ensure!(
        metadata.is_file() && metadata.nlink() == 1,
        "expected a regular unaliased run database"
    );
    ensure!(
        metadata.mode() & 0o077 == 0,
        "run database requires owner-only permissions"
    );
    let mut name = db
        .file_name()
        .context("expected a database filename")?
        .to_owned();
    name.push(".driver");
    Ok(db.canonicalize()?.with_file_name(name))
}

fn private_dir(dir: &Path, create: bool) -> Result<bool> {
    if create {
        match DirBuilder::new().mode(0o700).create(dir) {
            Ok(()) => {}
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
    }
    let meta = match fs::symlink_metadata(dir) {
        Ok(meta) => meta,
        Err(e) if !create && e.kind() == ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
    };
    ensure!(
        meta.is_dir() && meta.mode() & 0o077 == 0,
        "driver directory must be private"
    );
    Ok(true)
}

fn private_file(path: &Path, options: &mut OpenOptions) -> io::Result<File> {
    let file = options
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.mode() & 0o077 != 0 || meta.nlink() != 1 {
        return Err(io::Error::other(
            "driver file must be a private regular file",
        ));
    }
    Ok(file)
}

fn persist(dir: &Path, record: &DriverStatus) -> Result<()> {
    // Only the lock owner writes. A crash can leave state.next, never a partial state.json.
    let next = dir.join("state.next");
    let mut file = private_file(&next, OpenOptions::new().write(true).create(true))?;
    file.set_len(0)?;
    serde_json::to_writer(&mut file, record)?;
    file.sync_all()?;
    fs::rename(next, dir.join("state.json"))?;
    File::open(dir)?.sync_all()?;
    Ok(())
}

fn empty(dir: &Path) -> DriverStatus {
    DriverStatus {
        state: "idle".into(),
        mode: None,
        pid: None,
        started_at: None,
        ended_at: None,
        error: None,
        log: dir.join("driver.log"),
    }
}

pub struct DriverGuard {
    _lock: File,
    dir: PathBuf,
    record: DriverStatus,
}

impl DriverGuard {
    fn acquire(db: &Path, mode: &str) -> Result<Self> {
        let dir = directory(db)?;
        private_dir(&dir, true)?;
        let lock = private_file(
            &dir.join("lock"),
            OpenOptions::new().read(true).write(true).create(true),
        )?;
        // A status reader briefly shares this lock while sampling the atomic record.
        let deadline = Instant::now() + Duration::from_millis(150);
        loop {
            match lock.try_lock() {
                Ok(()) => break,
                Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(TryLockError::WouldBlock) => {
                    bail!("a driver is already running for this database")
                }
                Err(TryLockError::Error(error)) => return Err(error.into()),
            }
        }
        let record = DriverStatus {
            state: "running".into(),
            mode: Some(mode.into()),
            pid: Some(std::process::id()),
            started_at: Some(now()),
            ..empty(&dir)
        };
        persist(&dir, &record)?;
        Ok(Self {
            _lock: lock,
            dir,
            record,
        })
    }

    fn finish(&mut self, state: &str, error: Option<String>) -> Result<()> {
        self.record.state = state.to_owned();
        self.record.ended_at = Some(now());
        self.record.error = error;
        persist(&self.dir, &self.record)
    }
}

impl Drop for DriverGuard {
    fn drop(&mut self) {
        if self.record.mode.as_deref() == Some("foreground") && !std::thread::panicking() {
            // Foreground drive may return while external work is pending.
            let _ = self.finish("released", None);
        }
    }
}

pub fn foreground_guard(db: &Path) -> Result<DriverGuard> {
    DriverGuard::acquire(db, "foreground")
}

pub fn status(db: &Path) -> Result<DriverStatus> {
    let dir = directory(db)?;
    if !private_dir(&dir, false)? {
        return Ok(empty(&dir));
    }
    let lock = match private_file(&dir.join("lock"), OpenOptions::new().read(true)) {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(empty(&dir)),
        Err(e) => return Err(e.into()),
    };
    let active = match lock.try_lock_shared() {
        Ok(()) => false,
        Err(TryLockError::WouldBlock) => true,
        Err(TryLockError::Error(error)) => return Err(error.into()),
    };
    let mut record = match private_file(&dir.join("state.json"), OpenOptions::new().read(true)) {
        Ok(state) => serde_json::from_reader(state)?,
        Err(e) if e.kind() == ErrorKind::NotFound => empty(&dir),
        Err(e) => return Err(e.into()),
    };
    if !active && record.state == "running" {
        record.state = "interrupted".into();
    } else if active && record.state == "idle" {
        record.state = "starting".into();
    }
    Ok(record)
}

pub fn start(db: &Path, project: &Path, dir: &Path, check: &[String]) -> Result<DriverStatus> {
    let mut child = Command::new(std::env::current_exe()?);
    child
        .arg("--db")
        .arg(db.canonicalize()?)
        .arg("__drive-service")
        .arg("--project")
        .arg(project.canonicalize()?)
        .arg("--work-dir")
        .arg(std::path::absolute(dir)?);
    if !check.is_empty() {
        child.arg("--").args(check);
    }
    launch(db, child)
}

fn launch(db: &Path, mut child: Command) -> Result<DriverStatus> {
    let dir = directory(db)?;
    private_dir(&dir, true)?;
    let log_path = dir.join("driver.log");
    let log = private_file(&log_path, OpenOptions::new().append(true).create(true))?;
    // A dedicated socket on stdin lets the child acknowledge readiness independently
    // of its logs. The command never reads interactive input.
    let (parent, ready) = UnixStream::pair()?;
    parent.set_read_timeout(Some(Duration::from_secs(15)))?;
    let mut process = child
        .stdin(Stdio::from(OwnedFd::from(ready)))
        .stdout(Stdio::null())
        .stderr(Stdio::from(log))
        .spawn()
        .context("launch background driver")?;
    drop(child);
    let pid = process.id();
    std::thread::spawn(move || {
        let _ = process.wait();
    });
    let mut line = String::new();
    let received = BufReader::new(parent).read_line(&mut line);
    match received {
        Ok(0) => bail!(
            "driver exited before startup confirmation; see {}",
            log_path.display()
        ),
        Err(error) => return Err(error).context("driver startup unconfirmed; query driver status"),
        Ok(_) => {}
    }
    let record: std::result::Result<DriverStatus, String> = serde_json::from_str(&line)?;
    let record = record.map_err(|message| anyhow!(message))?;
    ensure!(
        record.pid == Some(pid),
        "unexpected driver startup confirmation"
    );
    Ok(record)
}

pub fn serve(db: &Path, run: impl FnOnce() -> Result<()>) -> Result<()> {
    let mut ready = UnixStream::from(io::stdin().as_fd().try_clone_to_owned()?);
    ready
        .peer_addr()
        .context("start the driver with 'qiao start'")?;
    let acquired = setsid()
        .context("detach driver session")
        .and_then(|_| DriverGuard::acquire(db, "background"));
    let response = acquired
        .as_ref()
        .map(|guard| &guard.record)
        .map_err(|err| format!("{err:#}"));
    let ack = (|| -> Result<()> {
        serde_json::to_writer(&mut ready, &response)?;
        ready.write_all(b"\n")?;
        Ok(())
    })();
    let mut guard = acquired?;
    let outcome = ack
        .context("launcher disconnected before startup confirmation")
        .and_then(|_| {
            let outcome = run();
            if Inbox::open_read_only(db)?.is_cancelled()? {
                Ok("cancelled")
            } else {
                outcome.map(|()| "completed")
            }
        });
    match outcome {
        Ok(state) => guard.finish(state, None),
        Err(error) => {
            guard.finish("failed", Some(format!("{error:#}")))?;
            Err(error)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn db(temp: &tempfile::TempDir) -> PathBuf {
        let db = temp.path().join("run.sqlite");
        Inbox::open(&db).unwrap();
        db
    }

    #[test]
    fn status_and_guard_preserve_private_files_and_report_stale_owners() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let db = db(&temp);
        let dir = directory(&db)?;
        assert_eq!(status(&db)?.state, "idle");
        assert!(!dir.exists());
        {
            let _guard = foreground_guard(&db)?;
            assert!(DriverGuard::acquire(&db, "background").is_err());
            assert_eq!(status(&db)?.mode.as_deref(), Some("foreground"));
            assert_eq!(fs::metadata(&dir)?.mode() & 0o777, 0o700);
            for name in ["lock", "state.json"] {
                assert_eq!(fs::metadata(dir.join(name))?.mode() & 0o777, 0o600);
            }
        }
        assert_eq!(status(&db)?.state, "released");
        drop(DriverGuard::acquire(&db, "background")?);
        assert_eq!(status(&db)?.state, "interrupted");
        let guard = foreground_guard(&db)?;
        drop(guard);
        let alias = temp.path().join("alias");
        symlink(&db, &alias)?;
        assert!(foreground_guard(&alias).is_err());
        fs::hard_link(&db, temp.path().join("hard-link"))?;
        assert!(foreground_guard(&db).is_err());
        Ok(())
    }

    #[test]
    fn short_status_probe_does_not_deny_startup() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let db = db(&temp);
        drop(foreground_guard(&db)?);
        let probe = File::open(directory(&db)?.join("lock"))?;
        probe.lock_shared()?;
        let holder = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            drop(probe);
        });
        let _guard = foreground_guard(&db)?;
        holder.join().unwrap();
        Ok(())
    }

    #[test]
    fn background_child_fixture() {
        let Some(db) = std::env::var_os("QIAO_DRIVER_FIXTURE_DB") else {
            return;
        };
        let db = Path::new(&db);
        let _ = serve(db, || {
            ensure!(
                nix::unistd::getsid(None)? == nix::unistd::getpid(),
                "worker did not detach"
            );
            eprintln!("background fixture entered");
            let gate = db.with_extension("release");
            let deadline = Instant::now() + Duration::from_secs(5);
            while !gate.exists() {
                ensure!(Instant::now() < deadline, "fixture gate timed out");
                std::thread::sleep(Duration::from_millis(10));
            }
            bail!("fixture operator check failed")
        });
    }

    fn fixture(db: &Path) -> Command {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "background::tests::background_child_fixture",
                "--nocapture",
            ])
            .env("QIAO_DRIVER_FIXTURE_DB", db);
        command
    }

    #[test]
    fn durable_cancellation_is_the_driver_terminal_state() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let db = db(&temp);
        let mut inbox = Inbox::open(&db)?;
        inbox.enqueue("external", "Wait for a host")?;
        launch(&db, fixture(&db))?;
        inbox.cancel_run()?;
        fs::write(db.with_extension("release"), b"")?;
        let deadline = Instant::now() + Duration::from_secs(5);
        while status(&db)?.state != "cancelled" {
            ensure!(
                Instant::now() < deadline,
                "driver did not record cancellation"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        Ok(())
    }

    #[test]
    fn detached_child_confirms_exclusion_and_persists_error_after_exit() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let db = db(&temp);
        let started = launch(&db, fixture(&db))?;
        assert_eq!(started.state, "running");
        assert_ne!(started.pid, Some(std::process::id()));
        assert_eq!(status(&db)?.pid, started.pid);
        assert!(foreground_guard(&db).is_err());
        assert!(
            launch(&db, fixture(&db))
                .unwrap_err()
                .to_string()
                .contains("already running")
        );
        fs::write(db.with_extension("release"), b"")?;
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let record = status(&db)?;
            if record.state == "failed" {
                assert_eq!(
                    record.error.as_deref(),
                    Some("fixture operator check failed")
                );
                assert!(record.ended_at.is_some());
                assert!(fs::read_to_string(&record.log)?.contains("background fixture entered"));
                assert_eq!(fs::metadata(&record.log)?.mode() & 0o777, 0o600);
                break;
            }
            ensure!(Instant::now() < deadline, "child did not exit");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(launch(&db, Command::new("/usr/bin/false")).is_err());
        Ok(())
    }
}
