pub(crate) use qiao_sys::process_tree::{boot_id, host_id, identify_native, inspect, observer_id};

#[cfg(not(target_os = "linux"))]
pub(crate) use qiao_sys::process_tree::identify_native as identify_descendant;

/// Linux children normally share their parent's session. The session-leader
/// check in identify_native applies to the native leader. A descendant only
/// needs the kernel birth identity used by the process-tree inspector.
#[cfg(target_os = "linux")]
pub(crate) fn identify_descendant(
    pid: u32,
) -> anyhow::Result<Option<qiao_core::retry::ProcessInstance>> {
    use std::{fs, io::ErrorKind};

    let stat = match fs::read(format!("/proc/{pid}/stat")) {
        Ok(stat) => stat,
        Err(err)
            if err.kind() == ErrorKind::NotFound
                || err.raw_os_error() == Some(nix::libc::ESRCH) =>
        {
            return Ok(None);
        }
        Err(err) => return Err(err.into()),
    };
    Ok(Some(qiao_core::retry::ProcessInstance {
        pid,
        generation: start_ticks(&stat)?,
    }))
}

#[cfg(any(target_os = "linux", test))]
fn start_ticks(stat: &[u8]) -> anyhow::Result<u64> {
    use anyhow::Context;

    // The command name (field 2) may contain spaces, ')' and non-UTF-8 bytes.
    let end = stat
        .iter()
        .rposition(|&b| b == b')')
        .context("invalid proc stat")?;
    std::str::from_utf8(&stat[end + 1..])?
        .split_ascii_whitespace()
        .nth(19) // field 22: start time in clock ticks
        .context("missing process start time")?
        .parse()
        .context("invalid process start time")
}

#[cfg(test)]
#[test]
fn linux_birth_identity_uses_start_ticks_even_with_parentheses_in_the_command() {
    let stat = b"97 (test\xff) name) S 3 4 3 0 0 0 0 0 0 0 0 0 0 0 0 0 1 0 123456 4096";
    assert_eq!(start_ticks(stat).unwrap(), 123456);
    assert!(start_ticks(b"97 (cat) S 3 4 3").is_err());
}
