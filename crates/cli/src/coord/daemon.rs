//! On-demand single-instance background Project Coordinator daemon (RFC Decision 2 & C7/C8/C19).
//! Mirrors `crates/cli/src/background.rs` using `flock` + `setsid` + idle auto-exit.
use super::{negotiator, open_store, project_identity, queue, radar, sync_run_record_if_present, tickets};
use crate::git;
use anyhow::{Context, Result, bail, ensure};
use nix::{libc, unistd::setsid};
use qiao_protocol::coordination::CoordDaemonStatus;
use std::{
    env,
    fs::{self, DirBuilder, File, OpenOptions, TryLockError},
    io::{self, ErrorKind, Write},
    os::unix::{
        fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
        process::CommandExt,
    },
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const DEFAULT_IDLE_EXIT_SECS: u64 = 60;

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn idle_exit_duration() -> Duration {
    let secs = env::var("QIAO_COORD_IDLE_SECS")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(DEFAULT_IDLE_EXIT_SECS);
    Duration::from_secs(secs.clamp(1, 3600))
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
        Ok(m) => m,
        Err(e) if !create && e.kind() == ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
    };
    ensure!(
        meta.is_dir() && meta.mode() & 0o077 == 0,
        "coordinator directory must be owner-private"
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
            "coordinator file must be a private regular file",
        ));
    }
    Ok(file)
}

fn persist_status(dir: &Path, status: &CoordDaemonStatus) -> Result<()> {
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(tmp.as_file_mut(), status)?;
    tmp.as_file().sync_all()?;
    tmp.persist(dir.join("coordinator.json"))?;
    Ok(())
}

fn read_status(dir: &Path) -> CoordDaemonStatus {
    let default = CoordDaemonStatus {
        state: "idle".into(),
        pid: None,
        started_at: None,
        ended_at: None,
        error: None,
        log: dir.join("coordinator.log"),
    };
    let path = dir.join("coordinator.json");
    let Ok(bytes) = qiao_sys::fs_private::read_regular_bounded(&path, 32 * 1024) else {
        return default;
    };
    serde_json::from_slice(&bytes).unwrap_or(default)
}

fn touch_flag(dir: &Path, name: &str) -> Result<()> {
    let mut f = private_file(
        &dir.join(name),
        OpenOptions::new().write(true).create(true).truncate(true),
    )?;
    let _ = writeln!(f, "{}", now_secs());
    Ok(())
}

fn take_flag(dir: &Path, name: &str) -> bool {
    let path = dir.join(name);
    if path.try_exists().unwrap_or(false) {
        let _ = fs::remove_file(path);
        true
    } else {
        false
    }
}

pub fn status(project_root: &Path) -> Result<CoordDaemonStatus> {
    let root = git::project_root(project_root)?;
    let (_, _, dir) = project_identity(&root)?;
    if !private_dir(&dir, false)? {
        return Ok(CoordDaemonStatus {
            state: "idle".into(),
            pid: None,
            started_at: None,
            ended_at: None,
            error: None,
            log: dir.join("coordinator.log"),
        });
    }
    let lock = match private_file(&dir.join("coordinator.lock"), OpenOptions::new().read(true)) {
        Ok(f) => f,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(read_status(&dir)),
        Err(e) => return Err(e.into()),
    };
    let active = match lock.try_lock_shared() {
        Ok(()) => false,
        Err(TryLockError::WouldBlock) => true,
        Err(TryLockError::Error(err)) => return Err(err.into()),
    };
    let mut st = read_status(&dir);
    if !active && st.state == "running" {
        st.state = "interrupted".into();
    } else if active && st.state == "idle" {
        st.state = "starting".into();
    }
    Ok(st)
}

pub fn stop(project_root: &Path) -> Result<CoordDaemonStatus> {
    let root = git::project_root(project_root)?;
    let (_, _, dir) = project_identity(&root)?;
    if private_dir(&dir, false)? {
        touch_flag(&dir, "stop.request")?;
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            let st = status(&root)?;
            if st.state != "running" && st.state != "starting" {
                return Ok(st);
            }
            thread::sleep(Duration::from_millis(50));
        }
    }
    status(&root)
}

/// Ensure a single detached background Coordinator process is alive for `project_root`.
pub fn ensure(project_root: &Path) -> Result<CoordDaemonStatus> {
    let root = git::project_root(project_root)?;
    let (_, _, dir) = project_identity(&root)?;
    private_dir(&dir, true)?;
    let current = status(&root)?;
    if current.state == "running" || current.state == "starting" {
        let _ = touch_flag(&dir, "wake.request");
        return Ok(current);
    }

    let exe = env::current_exe().context("resolve qiao executable for coordinator")?;
    let log_path = dir.join("coordinator.log");
    let log = private_file(
        &log_path,
        OpenOptions::new().create(true).append(true),
    )?;
    let log_err = log.try_clone()?;

    let mut cmd = Command::new(exe);
    cmd.args(["coord", "serve", "--project"])
        .arg(&root)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(log_err));
    // Detach into its own session so closing GUI/terminal never kills the coordinator (C7).
    unsafe {
        cmd.pre_exec(|| {
            setsid().map_err(io::Error::other)?;
            Ok(())
        });
    }
    let _child = cmd.spawn().context("spawn background project coordinator")?;

    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        let st = status(&root)?;
        if st.state == "running" {
            return Ok(st);
        }
        thread::sleep(Duration::from_millis(30));
    }
    status(&root)
}

/// Execute a single synchronous coordinator pass (crash recovery + run sync + ticket dispatch + queue tick + radar).
/// Useful for deterministic CLI invocations and offline tests.
pub fn tick_once(project_root: &Path, no_start_tickets: bool) -> Result<bool> {
    let root = git::project_root(project_root)?;
    let (_, mut store) = open_store(&root)?;

    // 1. Crash recovery for dispatching tickets (C19), delivery queue (C8), and expired leases.
    let _ = store.expire_stale_leases();
    let recovered_tickets = store.recover_dispatching_tickets()?;
    if !no_start_tickets {
        for (_, maybe_db) in recovered_tickets {
            if let Some(db) = maybe_db {
                let _ = crate::backend::resume(&db);
            }
        }
    }
    drop(store);
    queue::recover_queue(&root)?;

    // 2. Refresh all live registered runs from their run.sqlite (catching external completions/cancels/approvals).
    let (_, mut store) = open_store(&root)?;
    let runs = store.list_runs(false)?;
    for run in runs {
        let _ = sync_run_record_if_present(&mut store, &run.db_path);
    }
    drop(store);

    // 3. Advance delivery queue (fast-forward / clean replay / landing / waking waiting tickets).
    let mut progressed = queue::tick_queue(&root)?;

    // 4. Dispatch ready tickets up to max_concurrent_runs.
    let dispatched = tickets::dispatch_ready_tickets(&root, None, no_start_tickets)?;
    if !dispatched.is_empty() {
        progressed = true;
    }

    // 5. Refresh collision radar if there are multiple active/unlanded runs.
    let (_, store) = open_store(&root)?;
    let live_count = store.list_runs(false)?.len();
    drop(store);
    if live_count > 0 {
        let _ = radar::scan(&root, None);
        if let Ok(reqs) = negotiator::coordinate_open_collisions(&root)
            && !reqs.is_empty()
        {
            progressed = true;
        }
    }

    Ok(progressed)
}

/// Main loop for `qiao coord serve --project <ROOT>`.
pub fn serve(project_root: &Path) -> Result<()> {
    let root = git::project_root(project_root)?;
    let (_, _, dir) = project_identity(&root)?;
    private_dir(&dir, true)?;

    let lock = private_file(
        &dir.join("coordinator.lock"),
        OpenOptions::new().read(true).write(true).create(true),
    )?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => {
            bail!("another project coordinator is already running for {}", root.display());
        }
        Err(TryLockError::Error(err)) => return Err(err.into()),
    }

    let _ = take_flag(&dir, "stop.request");
    let _ = take_flag(&dir, "wake.request");

    let mut st = CoordDaemonStatus {
        state: "running".into(),
        pid: Some(std::process::id()),
        started_at: Some(now_secs()),
        ended_at: None,
        error: None,
        log: dir.join("coordinator.log"),
    };
    persist_status(&dir, &st)?;

    // Initial crash recovery pass on boot.
    let _ = queue::recover_queue(&root);
    if let Ok((_, mut store)) = open_store(&root) {
        if let Ok(recs) = store.recover_dispatching_tickets() {
            for (_, maybe_db) in recs {
                if let Some(db) = maybe_db {
                    let _ = crate::backend::resume(&db);
                }
            }
        }
    }

    let idle_limit = idle_exit_duration();
    let mut last_activity = Instant::now();
    let mut last_radar = Instant::now() - Duration::from_secs(10);

    loop {
        if take_flag(&dir, "stop.request") {
            st.state = "stopped".into();
            st.ended_at = Some(now_secs());
            persist_status(&dir, &st)?;
            break;
        }
        let woken = take_flag(&dir, "wake.request");

        let mut busy = woken;
        if let Ok((_, mut store)) = open_store(&root) {
            let _ = store.expire_stale_leases();
            if let Ok(runs) = store.list_runs(false) {
                for run in &runs {
                    let _ = sync_run_record_if_present(&mut store, &run.db_path);
                }
                if runs
                    .iter()
                    .any(|r| matches!(r.run_status.as_str(), "pending" | "running"))
                {
                    busy = true;
                }
            }
            if let Ok(tix) = store.list_tickets(false)
                && !tix.is_empty()
            {
                busy = true;
            }
            if let Ok(q) = store.list_delivery_queue(None, false)
                && q.iter().any(|e| !e.paused && matches!(
                    e.state,
                    qiao_protocol::coordination::DeliveryQueueState::Queued
                        | qiao_protocol::coordination::DeliveryQueueState::Rebasing
                        | qiao_protocol::coordination::DeliveryQueueState::Verifying
                        | qiao_protocol::coordination::DeliveryQueueState::ReadyToLand
                        | qiao_protocol::coordination::DeliveryQueueState::Applying
                ))
            {
                busy = true;
            }
        }

        if let Ok(true) = queue::tick_queue(&root) {
            busy = true;
        }
        if let Ok(dispatched) = tickets::dispatch_ready_tickets(&root, None, false)
            && !dispatched.is_empty()
        {
            busy = true;
        }

        if last_radar.elapsed() >= Duration::from_secs(2) {
            if let Ok((_, store)) = open_store(&root)
                && !store.list_runs(false).unwrap_or_default().is_empty()
            {
                drop(store);
                let _ = radar::scan(&root, None);
                let _ = negotiator::coordinate_open_collisions(&root);
                last_radar = Instant::now();
            }
        }

        if busy {
            last_activity = Instant::now();
        } else if last_activity.elapsed() >= idle_limit {
            st.state = "idle".into();
            st.ended_at = Some(now_secs());
            persist_status(&dir, &st)?;
            break;
        }

        thread::sleep(Duration::from_millis(200));
    }
    let _ = lock.unlock();
    Ok(())
}
