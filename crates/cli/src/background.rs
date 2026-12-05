use crate::RunOptions;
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

#[derive(Deserialize, Serialize, PartialEq)]
struct SavedConfig {
    device: u64,
    inode: u64,
    options: RunOptions,
}

#[derive(Deserialize, Serialize)]
struct DriverRecord {
    #[serde(flatten)]
    status: DriverStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    launch: Option<SavedConfig>,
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

pub(crate) fn existing_directory(db: &Path) -> Result<PathBuf> {
    let dir = directory(db)?;
    ensure!(private_dir(&dir, false)?, "missing run control directory");
    Ok(dir)
}

fn private_file(path: &Path, options: &mut OpenOptions) -> io::Result<File> {
    let file = options
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    if meta.nlink() == 0 {
        return Err(io::Error::new(
            ErrorKind::Interrupted,
            "driver file was replaced during open",
        ));
    }
    if !meta.is_file() || meta.mode() & 0o077 != 0 || meta.nlink() != 1 {
        return Err(io::Error::other(
            "driver file must be a private regular file",
        ));
    }
    Ok(file)
}

/// The worker holds this lock from before its SQLite claim through delivery of the result.
/// A coordinator can disappear without releasing the worker's ownership.
pub(crate) fn try_task_guard(db: &Path, task: i64) -> Result<Option<File>> {
    ensure!(task > 0, "task id must be positive");
    let dir = directory(db)?;
    private_dir(&dir, true)?;
    let meta = fs::symlink_metadata(db)?;
    let name = task_lock_name(&meta, task);
    let file = private_file(
        &dir.join(name),
        OpenOptions::new().read(true).write(true).create(true),
    )?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(err)) => Err(err.into()),
    }
}

fn task_lock_name(meta: &fs::Metadata, task: i64) -> String {
    format!("task-{:x}-{:x}-{task}.lock", meta.dev(), meta.ino())
}

/// Earlier v5 runs predate the artifact owner record. Their original driver state and
/// task lock names still identify the database inode, even when the DB itself was copied.
pub(crate) fn legacy_artifact_owner(db: &Path) -> Result<bool> {
    let dir = directory(db)?;
    if !private_dir(&dir, false)? {
        return Ok(false);
    }
    if read_config(db, &dir)?.is_some() {
        return Ok(true);
    }
    let meta = fs::metadata(db)?;
    let prefix = format!("task-{:x}-{:x}-", meta.dev(), meta.ino());
    for entry in fs::read_dir(&dir)? {
        let entry = entry?;
        let name = entry.file_name();
        if name
            .to_str()
            .is_some_and(|n| n.starts_with(&prefix) && n.ends_with(".lock"))
        {
            private_file(&entry.path(), OpenOptions::new().read(true))?;
            return Ok(true);
        }
    }
    Ok(false)
}

/// Hold every relevant lock through GC. The SQLite writer reservation also prevents new task
/// IDs and lease changes between enumeration and removal. A preview never creates lock files.
pub(crate) fn cleanup_locks(db: &Path, ids: &[i64], preview: bool) -> Result<Option<Vec<File>>> {
    let dir = directory(db)?;
    let meta = fs::symlink_metadata(db)?;
    let mut paths = std::collections::BTreeSet::new();
    if private_dir(&dir, !preview)? {
        paths.extend(["lock", "approve.lock"].map(|s| dir.join(s)));
        for id in ids {
            paths.insert(dir.join(task_lock_name(&meta, *id)));
        }
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let name = entry.file_name();
            let s = name.to_string_lossy();
            if s.starts_with("task-") && s.ends_with(".lock") {
                paths.insert(entry.path());
            }
        }
    }
    let mut snapshot = db.as_os_str().to_owned();
    snapshot.push(".snapshots.lock");
    paths.insert(snapshot.into());
    let mut locks = Vec::new();
    for path in paths {
        let file = match private_file(
            &path,
            OpenOptions::new()
                .read(true)
                .write(!preview)
                .create(!preview),
        ) {
            Ok(f) => f,
            Err(e) if preview && e.kind() == ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        };
        match file.try_lock() {
            Ok(()) => locks.push(file),
            Err(TryLockError::WouldBlock) => return Ok(None),
            Err(TryLockError::Error(e)) => return Err(e.into()),
        }
    }
    Ok(Some(locks))
}

pub(crate) fn worker_log(db: &Path) -> Result<File> {
    let dir = directory(db)?;
    private_dir(&dir, true)?;
    Ok(private_file(
        &dir.join("driver.log"),
        OpenOptions::new().append(true).create(true),
    )?)
}

// Serialize the short handoff between a resume caller and a driver entering or leaving its run loop.
fn handoff_lock(dir: &Path) -> Result<File> {
    let lock = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(dir)?;
    ensure!(
        lock.metadata()?.mode() & 0o077 == 0,
        "driver directory must be private"
    );
    lock.lock()?;
    Ok(lock)
}

fn take_resume_request(dir: &Path) -> Result<bool> {
    take_request(dir, "resume.request")
}

fn take_request(dir: &Path, name: &str) -> Result<bool> {
    match fs::remove_file(dir.join(name)) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

fn persist(dir: &Path, record: &DriverRecord) -> Result<()> {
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

fn read_record(dir: &Path) -> Result<Option<DriverRecord>> {
    loop {
        match private_file(&dir.join("state.json"), OpenOptions::new().read(true)) {
            Ok(file) => return Ok(Some(serde_json::from_reader(file)?)),
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        }
    }
}

fn read_config(db: &Path, dir: &Path) -> Result<Option<SavedConfig>> {
    let metadata = fs::symlink_metadata(db)?;
    Ok(read_record(dir)?
        .and_then(|state| state.launch)
        .filter(|cfg| cfg.device == metadata.dev() && cfg.inode == metadata.ino()))
}

pub fn saved_config(db: &Path) -> Result<Option<RunOptions>> {
    let dir = directory(db)?;
    if !private_dir(&dir, false)? {
        return Ok(None);
    }
    let _handoff = handoff_lock(&dir)?;
    Ok(read_config(db, &dir)?.map(|cfg| cfg.options))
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
    record: DriverRecord,
}

impl DriverGuard {
    fn acquire(db: &Path, mode: &str) -> Result<(Self, File)> {
        let dir = directory(db)?;
        private_dir(&dir, true)?;
        let lock = private_file(
            &dir.join("lock"),
            OpenOptions::new().read(true).write(true).create(true),
        )?;
        // A status reader briefly shares this lock while sampling the atomic record.
        let deadline = Instant::now() + Duration::from_millis(150);
        let handoff = loop {
            let handoff = handoff_lock(&dir)?;
            match lock.try_lock() {
                Ok(()) => break handoff,
                Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                    drop(handoff);
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(TryLockError::WouldBlock) => {
                    bail!("a driver is already running for this database")
                }
                Err(TryLockError::Error(error)) => return Err(error.into()),
            }
        };
        let launch = match read_config(db, &dir) {
            Err(e)
                if e.downcast_ref::<serde_json::Error>()
                    .is_some_and(|e| !e.is_io()) =>
            {
                None
            }
            result => result?,
        };
        let record = DriverRecord {
            launch,
            status: DriverStatus {
                state: "running".into(),
                mode: Some(mode.into()),
                pid: Some(std::process::id()),
                started_at: Some(now()),
                ..empty(&dir)
            },
        };
        Ok((
            Self {
                _lock: lock,
                dir,
                record,
            },
            handoff,
        ))
    }

    fn finish(&mut self, state: &str, error: Option<String>) -> Result<()> {
        self.record.status.state = state.to_owned();
        self.record.status.ended_at = Some(now());
        self.record.status.error = error;
        persist(&self.dir, &self.record)
    }

    fn background(
        db: &Path,
        opts: &RunOptions,
        resuming: bool,
    ) -> Result<(Self, Option<SavedConfig>, File)> {
        let (mut guard, handoff) = Self::acquire(db, "background")?;
        let metadata = fs::symlink_metadata(db)?;
        let previous = guard.record.launch.replace(SavedConfig {
            device: metadata.dev(),
            inode: metadata.ino(),
            options: opts.clone(),
        });
        if resuming {
            // A later explicit start may have replaced the configuration since the parent read it.
            ensure!(
                previous == guard.record.launch,
                "saved launch configuration changed; inspect run-config and resume again"
            );
        }
        // A fresh process starts by checking all ready tasks, including requests preceding a crash.
        take_resume_request(&guard.dir)?;
        take_request(&guard.dir, "stop.request")?;
        persist(&guard.dir, &guard.record)?;
        Ok((guard, previous, handoff))
    }

    fn drive(&mut self, db: &Path, mut run: impl FnMut() -> Result<()>) -> Result<()> {
        loop {
            let result = run();
            let _handoff = handoff_lock(&self.dir)?;
            let outcome = (|| {
                let resume = take_resume_request(&self.dir)?;
                if Inbox::open_read_only(db)?.is_cancelled()? {
                    Ok(Some("cancelled"))
                } else if take_request(&self.dir, "stop.request")? {
                    Ok(Some("stopped"))
                } else if resume {
                    Ok(None)
                } else {
                    result.map(|()| Some("completed"))
                }
            })();
            match outcome {
                Ok(None) => continue,
                Ok(Some(state)) => return self.finish(state, None),
                Err(error) => {
                    self.finish("failed", Some(format!("{error:#}")))?;
                    return Err(error);
                }
            }
        }
    }
}

impl Drop for DriverGuard {
    fn drop(&mut self) {
        if self.record.status.mode.as_deref() == Some("foreground") && !std::thread::panicking() {
            // Foreground drive may return while external work is pending.
            let _ = self.finish("released", None);
        }
        // Drop is the end of this driver's ownership. A concurrent fork can briefly
        // inherit the open file description until exec closes its CLOEXEC descriptors.
        let _ = self._lock.unlock();
    }
}

pub fn foreground_guard(db: &Path) -> Result<DriverGuard> {
    let (guard, _handoff) = DriverGuard::acquire(db, "foreground")?;
    persist(&guard.dir, &guard.record)?;
    Ok(guard)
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
    let mut record = read_record(&dir)?
        .map(|r| r.status)
        .unwrap_or_else(|| empty(&dir));
    if !active && record.state == "running" {
        record.state = "interrupted".into();
    } else if active && record.state == "idle" {
        record.state = "starting".into();
    }
    if active && record.state == "running" && dir.join("stop.request").try_exists()? {
        record.state = "stopping".into();
    }
    Ok(record)
}

pub fn wake_active(db: &Path) -> Result<Option<DriverStatus>> {
    let dir = directory(db)?;
    if !private_dir(&dir, false)? {
        return Ok(None);
    }
    let _handoff = handoff_lock(&dir)?;
    let driver = status(db)?;
    if !matches!(driver.state.as_str(), "running" | "stopping")
        || driver.mode.as_deref() != Some("background")
        || read_config(db, &dir)?.is_none()
    {
        return Ok(None);
    }
    ensure!(!Inbox::open_read_only(db)?.is_cancelled()?, "run cancelled");
    take_request(&dir, "stop.request")?;
    private_file(
        &dir.join("resume.request"),
        OpenOptions::new().write(true).create(true),
    )?;
    Ok(Some(status(db)?))
}

pub fn stop(db: &Path) -> Result<DriverStatus> {
    let dir = directory(db)?;
    if !private_dir(&dir, false)? {
        return Ok(empty(&dir));
    }
    let _handoff = handoff_lock(&dir)?;
    let driver = status(db)?;
    if driver.state == "running" {
        ensure!(
            driver.mode.as_deref() == Some("background"),
            "stop requires a background driver"
        );
        take_resume_request(&dir)?;
        private_file(
            &dir.join("stop.request"),
            OpenOptions::new().write(true).create(true),
        )?;
    }
    status(db)
}

pub fn stop_marker(db: &Path) -> Result<PathBuf> {
    Ok(directory(db)?.join("stop.request"))
}

pub fn read_log(db: &Path) -> Result<Option<File>> {
    let dir = directory(db)?;
    if !private_dir(&dir, false)? {
        return Ok(None);
    }
    match private_file(&dir.join("driver.log"), OpenOptions::new().read(true)) {
        Ok(f) => Ok(Some(f)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

pub fn start(db: &Path, opts: &RunOptions, resuming: bool) -> Result<DriverStatus> {
    // The detached driver inherits QIAO_WORKER_* and applies the policy when spawning native
    // workers. Proxy credentials must stay out of command-line arguments and saved RunOptions.
    let mut child = Command::new(std::env::current_exe()?);
    crate::config::forward_proxy_flags(&mut child);
    child
        .arg("--db")
        .arg(db.canonicalize()?)
        .arg("__drive-service");
    if resuming {
        child.arg("--resume");
    }
    launch(db, child, Some(opts))
}

fn launch(db: &Path, mut child: Command, opts: Option<&RunOptions>) -> Result<DriverStatus> {
    let dir = directory(db)?;
    private_dir(&dir, true)?;
    let log_path = dir.join("driver.log");
    let log = private_file(&log_path, OpenOptions::new().append(true).create(true))?;
    // A dedicated socket on stdin lets the child acknowledge readiness independently
    // of its logs. The command never reads interactive input.
    let (mut parent, ready) = UnixStream::pair()?;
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
    if let Some(opts) = opts {
        serde_json::to_writer(&mut parent, opts)?;
    }
    parent.shutdown(std::net::Shutdown::Write)?;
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

pub fn serve_launch(db: &Path, resume: bool) -> Result<()> {
    let opts: RunOptions = serde_json::from_reader(io::stdin().lock())?;
    serve(db, &opts, resume, || {
        let project =
            crate::driver_project(&crate::backend::existing(db)?, opts.project.as_deref())?;
        crate::runner::drive(db, project.as_ref(), None, &opts).map(|_| ())
    })
}

pub fn serve(
    db: &Path,
    opts: &RunOptions,
    resuming: bool,
    run: impl FnMut() -> Result<()>,
) -> Result<()> {
    let mut ready = UnixStream::from(io::stdin().as_fd().try_clone_to_owned()?);
    ready
        .peer_addr()
        .context("start the driver with 'qiao start'")?;
    let acquired = setsid()
        .context("detach driver session")
        .and_then(|_| DriverGuard::background(db, opts, resuming));
    let response = acquired
        .as_ref()
        .map(|(guard, _, _)| &guard.record.status)
        .map_err(|err| format!("{err:#}"));
    let ack = (|| -> Result<()> {
        serde_json::to_writer(&mut ready, &response)?;
        ready.write_all(b"\n")?;
        Ok(())
    })();
    let (mut guard, previous, handoff) = acquired?;
    if let Err(error) = ack.context("launcher disconnected before startup confirmation") {
        // A launcher that disconnected never confirmed this configuration.
        guard.record.launch = previous;
        guard.finish("failed", Some(format!("{error:#}")))?;
        return Err(error);
    }
    drop(handoff);
    guard.drive(db, run)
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

    fn options(db: &Path) -> RunOptions {
        RunOptions {
            visual: Default::default(),
            concurrency: None,
            project: Some(db.with_file_name("source project")),
            work_dir: Some(db.with_file_name("worker trees")),
            checks: None,
            check_mode: None,
            worktree_setup: None,
            check_idle_timeout_secs: None,
            check_wall_timeout_secs: None,
            no_coord: false,
            check: vec![
                "test-command".into(),
                "two words".into(),
                "".into(),
                "$HOME".into(),
            ],
        }
    }

    #[test]
    fn resume_uses_latest_locked_configuration_for_this_database() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let db = db(&temp);
        let dir = directory(&db)?;
        let opts = options(&db);
        assert!(saved_config(&db)?.is_none());
        assert!(!dir.exists());
        drop(foreground_guard(&db)?);
        // A pre-resume state.json contains only the public driver status.
        fs::write(dir.join("state.json"), serde_json::to_vec(&status(&db)?)?)?;
        assert!(saved_config(&db)?.is_none());
        let (first, _, handoff) = DriverGuard::background(&db, &opts, false)?;
        drop(handoff);
        let mut updated = opts.clone();
        updated.check.push("--updated".into());
        assert!(DriverGuard::background(&db, &updated, false).is_err());
        assert_eq!(saved_config(&db)?.as_ref(), Some(&opts));
        assert!(serde_json::to_value(status(&db)?)?.get("launch").is_none());
        drop(first);
        drop(DriverGuard::background(&db, &updated, false)?);
        let before = fs::read(dir.join("state.json"))?;
        assert!(DriverGuard::background(&db, &opts, true).is_err());
        assert_eq!(fs::read(dir.join("state.json"))?, before);
        drop(foreground_guard(&db)?);
        drop(DriverGuard::background(&db, &updated, true)?);
        assert_eq!(saved_config(&db)?.as_ref(), Some(&updated));
        fs::rename(&db, db.with_extension("previous"))?;
        Inbox::open(&db)?;
        assert!(saved_config(&db)?.is_none());
        assert!(DriverGuard::background(&db, &updated, true).is_err());
        fs::write(dir.join("state.json"), "{")?;
        assert!(saved_config(&db).is_err());
        assert!(DriverGuard::background(&db, &updated, true).is_err());
        fs::write(dir.join("resume.request"), b"")?;
        drop(DriverGuard::background(&db, &opts, false)?);
        assert_eq!(saved_config(&db)?.as_ref(), Some(&opts));
        assert!(!dir.join("resume.request").exists());
        Ok(())
    }

    #[test]
    fn retry_and_resume_before_terminal_publication_runs_the_new_attempt() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let db = db(&temp);
        let mut inbox = Inbox::open(&db)?;
        let task = inbox.enqueue("claude", "repair")?;
        let (mut guard, _, handoff) = DriverGuard::background(&db, &options(&db), false)?;
        drop(handoff);
        let pid = guard.record.status.pid;
        let (decided, decision) = std::sync::mpsc::channel();
        let (release, released) = std::sync::mpsc::channel();
        let path = db.as_path();
        std::thread::scope(|scope| -> Result<()> {
            let worker = scope.spawn(move || {
                let mut calls = 0;
                guard.drive(path, || {
                    let mut work = Inbox::open(path)?;
                    let task = work.claim("claude")?.context("no coding work")?;
                    let receipt = task.token.context("no receipt")?;
                    calls += 1;
                    if calls == 1 {
                        work.fail(task.id, &receipt, "first attempt failed")?;
                        decided.send(())?;
                        released.recv_timeout(Duration::from_secs(5))?;
                        bail!("previous run loop saw the failed task");
                    }
                    work.finish(task.id, &receipt, "repaired")?;
                    Ok(())
                })?;
                Ok::<_, anyhow::Error>(calls)
            });
            decision.recv_timeout(Duration::from_secs(5))?;
            inbox.retry(task.id, false)?;
            for _ in 0..2 {
                assert_eq!(crate::backend::resume(path)?.pid, pid);
            }
            release.send(())?;
            assert_eq!(worker.join().unwrap()?, 2);
            Ok(())
        })?;
        assert_eq!(inbox.get(task.id)?.status, "completed");
        assert_eq!(status(&db)?.state, "completed");
        Ok(())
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
        drop(DriverGuard::background(&db, &options(&db), false)?);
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
        let _ = serve(db, &options(db), false, || {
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
        launch(&db, fixture(&db), None)?;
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
        let started = launch(&db, fixture(&db), None)?;
        assert_eq!(started.state, "running");
        assert_ne!(started.pid, Some(std::process::id()));
        assert_eq!(status(&db)?.pid, started.pid);
        assert!(foreground_guard(&db).is_err());
        assert!(
            launch(&db, fixture(&db), None)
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
        assert!(launch(&db, Command::new("/usr/bin/false"), None).is_err());
        Ok(())
    }
}
