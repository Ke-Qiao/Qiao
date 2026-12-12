//! Boot-scoped kernel process identity and descendant liveness inspection across
//! macOS, Linux and Windows.

use anyhow::{Result, bail, ensure};
pub use qiao_protocol::lineage::{CleanupStatus, ContainmentLevel, ProcessInstance};

#[cfg(any(target_os = "linux", test))]
mod linux;
#[cfg(target_os = "linux")]
use linux as os;

#[cfg(any(target_os = "macos", test))]
mod macos;
#[cfg(target_os = "macos")]
use macos as os;

#[cfg(target_os = "windows")]
mod windows;
#[cfg(target_os = "windows")]
use windows as os;

#[cfg(target_os = "windows")]
pub(crate) use os::creation_time_from_handle;
#[cfg(target_os = "linux")]
pub(crate) use os::delegated_cgroup_root;
#[cfg(target_os = "windows")]
pub use os::is_running;
pub use os::{boot_id, containment_capability, host_id, observer_id};

/// Instances belong to exactly one boot. The caller compares boot IDs first.
pub struct Inspection {
    pub live: Vec<ProcessInstance>,
    pub unresolved: Vec<ProcessInstance>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Row {
    instance: ProcessInstance,
    // XNU's original parent generation, Linux's current PPID, or Windows parent PID.
    parent: u64,
    // Linux /proc session ID, used once the native process has created its own session.
    session: Option<u32>,
    zombie: bool,
}

/// Called after spawn, while Qiao still owns the unreaped Child/HANDLE. Even a CLI
/// that exits immediately has a stable birth identity until Qiao reaps/closes it.
pub fn identify_native(pid: u32) -> Result<Option<ProcessInstance>> {
    ensure!(pid > 0, "expected a positive PID");
    let Some(row) = os::read(pid)? else {
        return Ok(None);
    };
    ensure!(
        row.session.is_none_or(|sid| sid == pid),
        "native process did not start in its own session"
    );
    Ok(Some(row.instance))
}

fn sample() -> Result<Option<Vec<Row>>> {
    let mut rows = Vec::new();
    for pid in os::pids()? {
        // A process disappearing between enumeration and inspection could have
        // spawned a child while its original parent was still identifiable.
        let Some(row) = os::read(pid)? else {
            return Ok(None);
        };
        rows.push(row);
    }
    ensure!(
        rows.iter().any(|r| r.instance.pid == std::process::id()),
        "incomplete process listing"
    );
    rows.sort_unstable_by_key(|r| r.instance);
    Ok(Some(rows))
}

pub fn inspect(root: ProcessInstance, known: &[ProcessInstance]) -> Result<Inspection> {
    inspect_with(root, known, sample)
}

fn inspect_with(
    root: ProcessInstance,
    known: &[ProcessInstance],
    mut sample: impl FnMut() -> Result<Option<Vec<Row>>>,
) -> Result<Inspection> {
    let mut previous = None;
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(350);
    for pass in 0..160 {
        if pass != 0 && pass % 4 == 0 {
            if std::time::Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(4));
        }
        let Some(rows) = sample()? else {
            previous = None;
            continue;
        };
        let result = os::classify(root, known, &rows);
        let stable = previous.as_ref() == Some(&rows);
        // Darwin identifies a birth parent in one kernel read. Numeric PPIDs require
        // an unchanged parent generation across two complete samples.
        let darwin_evidence =
            cfg!(target_os = "macos") && (!result.live.is_empty() || !result.unresolved.is_empty());
        if stable || darwin_evidence {
            return Ok(result);
        }
        previous = Some(rows);
    }
    bail!("process membership changed during inspection; retry the inspection")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_membership_requires_two_complete_matching_process_tables() -> Result<()> {
        let root = ProcessInstance {
            pid: 20,
            generation: 10,
        };
        // Distinct kernel generations (> root.generation) with an older birth parent (< root.generation).
        let unrelated = |generation| {
            vec![Row {
                instance: ProcessInstance { pid: 7, generation },
                parent: 0,
                session: None,
                zombie: false,
            }]
        };
        let mut serial = 100;
        assert!(
            inspect_with(root, &[], || {
                serial += 1;
                Ok(Some(unrelated(serial)))
            })
            .is_err()
        );
        let mut calls = 0;
        let result = inspect_with(root, &[], || {
            calls += 1;
            Ok((calls != 2).then(|| unrelated(101)))
        })?;
        assert_eq!(calls, 4);
        assert!(result.live.is_empty() && result.unresolved.is_empty());
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn detects_an_exited_process_even_when_exit_code_is_still_active() -> Result<()> {
        use std::os::windows::process::CommandExt;
        let me = identify_native(std::process::id())?.unwrap();
        assert!(is_running(me)?);
        let shell = std::env::var_os("SystemRoot")
            .map(std::path::PathBuf::from)
            .unwrap();
        let mut child = std::process::Command::new(shell.join("System32").join("cmd.exe"))
            .args(["/d", "/c", "exit 259"])
            .creation_flags(0x08000000) // CREATE_NO_WINDOW
            .spawn()?;
        let instance = identify_native(child.id())?.unwrap();
        assert_eq!(child.wait()?.code(), Some(259));
        assert!(!is_running(instance)?);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn retains_immediate_exit_identity_until_the_cli_is_reaped() -> Result<()> {
        let mut command = std::process::Command::new("/bin/cat");
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::process::CommandExt;
            unsafe {
                command.pre_exec(|| nix::unistd::setsid().map(|_| ()).map_err(Into::into));
            }
        }
        let mut child = command.stdin(std::process::Stdio::piped()).spawn()?;
        let pid = child.id();
        let identity = identify_native(pid)?;
        drop(child.stdin.take());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while std::time::Instant::now() < deadline && !os::read(pid)?.is_some_and(|r| r.zombie) {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let exited = os::read(pid)?;
        let exited_identity = identify_native(pid);
        child.wait()?;
        assert_eq!(identity.map(|p| p.pid), Some(pid));
        assert!(exited.is_some_and(|row| row.zombie));
        assert_eq!(exited_identity?, identity);
        assert!(identify_native(pid)?.is_none());
        Ok(())
    }
}
