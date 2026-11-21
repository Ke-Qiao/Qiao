use anyhow::{Result, bail, ensure};
use qiao_core::retry::ProcessInstance;

#[cfg(any(target_os = "linux", test))]
mod linux;
#[cfg(target_os = "linux")]
use linux as os;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
use macos as os;

pub(crate) use os::{boot_id, host_id, observer_id};

/// Instances belong to exactly one boot. The caller compares boot IDs first.
pub(crate) struct Inspection {
    pub live: Vec<ProcessInstance>,
    pub unresolved: Vec<ProcessInstance>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Row {
    instance: ProcessInstance,
    // XNU's original parent generation, or Linux's current parent PID.
    parent: u64,
    // Linux /proc session ID, used once the native process has created its own session.
    session: Option<u32>,
    zombie: bool,
}

/// Called after spawn, while Qiao still owns the unreaped Child. Even a CLI
/// that exits immediately has a stable birth identity until Qiao waits for it.
pub(crate) fn identify_native(pid: u32) -> Result<Option<ProcessInstance>> {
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
        // forked while its original parent was still identifiable.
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

pub(crate) fn inspect(root: ProcessInstance, known: &[ProcessInstance]) -> Result<Inspection> {
    inspect_with(root, known, sample)
}

fn inspect_with(
    root: ProcessInstance,
    known: &[ProcessInstance],
    mut sample: impl FnMut() -> Result<Option<Vec<Row>>>,
) -> Result<Inspection> {
    let mut previous = None;
    for _ in 0..5 {
        let Some(rows) = sample()? else {
            previous = None;
            continue;
        };
        let result = os::classify(root, known, &rows);
        let stable = previous.as_ref() == Some(&rows);
        // Darwin identifies a birth parent in one kernel read. Linux's numeric
        // PPID requires an unchanged parent generation across samples, even for a match.
        let darwin_evidence =
            cfg!(target_os = "macos") && (!result.live.is_empty() || !result.unresolved.is_empty());
        if stable || darwin_evidence {
            return Ok(result);
        }
        // A negative result requires two complete matching lists, including
        // generations and parentage, not just two empty lists of matches.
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
        let unrelated = |generation| {
            vec![Row {
                instance: ProcessInstance { pid: 7, generation },
                parent: 0,
                session: None,
                zombie: false,
            }]
        };
        let mut serial = 0;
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
            Ok((calls != 2).then(|| unrelated(1)))
        })?;
        assert_eq!(calls, 4);
        assert!(result.live.is_empty() && result.unresolved.is_empty());
        Ok(())
    }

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
