use super::{Inspection, ProcessInstance, Row};
#[cfg(target_os = "linux")]
use super::ContainmentLevel;
#[cfg(target_os = "linux")]
use anyhow::ensure;
use anyhow::{Context, Result};
use std::collections::{BTreeMap, BTreeSet};

#[cfg(target_os = "linux")]
pub fn containment_capability() -> ContainmentLevel {
    if delegated_cgroup_root().is_some() {
        ContainmentLevel::StrictCgroupV2
    } else {
        ContainmentLevel::BestEffortSession
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn delegated_cgroup_root() -> Option<std::path::PathBuf> {
    let raw = std::env::var_os("QIAO_CGROUP_ROOT")?;
    let dir = std::path::PathBuf::from(raw);
    if dir.is_absolute() && dir.join("cgroup.procs").is_file() && dir.join("cgroup.controllers").is_file() {
        Some(dir)
    } else {
        None
    }
}

#[cfg(target_os = "linux")]
pub fn boot_id() -> Result<String> {
    let id = std::fs::read_to_string("/proc/sys/kernel/random/boot_id")?;
    let id = id.trim();
    ensure!(id.len() == 36, "invalid Linux boot ID");
    Ok(id.to_owned())
}

#[cfg(target_os = "linux")]
pub fn host_id() -> Result<String> {
    let value = std::fs::read_to_string("/etc/machine-id").unwrap_or_default();
    let id = value.trim();
    if id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()) && id.bytes().any(|b| b != b'0')
    {
        return Ok(id.to_ascii_lowercase());
    }
    Ok(format!("boot:{}", boot_id()?))
}

#[cfg(target_os = "linux")]
pub fn observer_id() -> Result<String> {
    use std::os::unix::fs::MetadataExt;
    let self_pid = std::fs::read_link("/proc/self")?;
    ensure!(
        self_pid.to_str().and_then(|s| s.parse::<u32>().ok()) == Some(std::process::id()),
        "procfs is mounted for another PID namespace"
    );
    let pid = std::fs::metadata("/proc/self/ns/pid")?;
    let user = std::fs::metadata("/proc/self/ns/user")?;
    let uid = unsafe { libc::geteuid() };
    Ok(format!(
        "uid:{uid}:pid:{}:{}:user:{}:{}",
        pid.dev(),
        pid.ino(),
        user.dev(),
        user.ino()
    ))
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn parse_stat(pid: u32, stat: &[u8]) -> Result<Option<Row>> {
    let end = stat
        .iter()
        .rposition(|&b| b == b')')
        .context("malformed proc stat")?;
    let mut fields = std::str::from_utf8(&stat[end + 1..])?.split_ascii_whitespace();
    let state = fields.next().context("missing process state")?;
    let parent: u32 = fields
        .next()
        .context("missing parent PID")?
        .parse()
        .context("invalid parent PID in proc stat")?;
    let sid = fields.nth(1).context("missing session ID")?;
    if sid == "-1" {
        return Ok(None);
    }
    let session = sid.parse().context("invalid session ID in proc stat")?;
    let generation = fields
        .nth(15)
        .context("missing process start ticks")?
        .parse()
        .context("invalid start ticks in proc stat")?;
    Ok(Some(Row {
        instance: ProcessInstance { pid, generation },
        parent: parent.into(),
        session: Some(session),
        zombie: matches!(state, "Z" | "X" | "x"),
    }))
}

#[cfg(target_os = "linux")]
pub(super) fn read(pid: u32) -> Result<Option<Row>> {
    match std::fs::read(format!("/proc/{pid}/stat")) {
        Ok(data) => parse_stat(pid, &data),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err).context("read process identity"),
    }
}

#[cfg(target_os = "linux")]
pub(super) fn pids() -> Result<Vec<u32>> {
    use std::os::unix::fs::MetadataExt;
    let mut pids = Vec::new();
    let uid = unsafe { libc::geteuid() };
    for entry in std::fs::read_dir("/proc")? {
        let entry = entry?;
        let Some(pid) = entry.file_name().to_str().and_then(|s| s.parse().ok()) else {
            continue;
        };
        match entry.metadata() {
            Ok(meta) if meta.uid() == uid => pids.push(pid),
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                pids.push(pid);
            }
            Err(err) => return Err(err).context("enumerate process identities"),
        }
    }
    Ok(pids)
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(super) fn classify(
    root: ProcessInstance,
    known: &[ProcessInstance],
    rows: &[Row],
) -> Inspection {
    let by_pid: BTreeMap<_, _> = rows
        .iter()
        .map(|r| (u64::from(r.instance.pid), r.instance))
        .collect();
    let mut related: BTreeSet<_> = known.iter().copied().collect();
    related.insert(root);
    let older_sessions: BTreeSet<_> = rows
        .iter()
        .filter(|r| r.instance.generation < root.generation)
        .filter_map(|r| r.session)
        .collect();
    let in_older_session = |r: &Row| r.session.is_some_and(|sid| older_sessions.contains(&sid));
    let mut children = BTreeMap::<ProcessInstance, Vec<ProcessInstance>>::new();
    for row in rows {
        if in_older_session(row) {
            related.remove(&row.instance);
            continue;
        }
        if let Some(parent) = by_pid.get(&row.parent)
            && parent.generation <= row.instance.generation
        {
            children.entry(*parent).or_default().push(row.instance);
        }
    }
    let mut pending: Vec<_> = related.iter().copied().collect();
    while let Some(member) = pending.pop() {
        for child in children.remove(&member).unwrap_or_default() {
            if related.insert(child) {
                pending.push(child);
            }
        }
    }
    let mut result = Inspection {
        live: vec![],
        unresolved: vec![],
    };
    for row in rows
        .iter()
        .filter(|r| !r.zombie && r.instance.generation >= root.generation)
    {
        if related.contains(&row.instance) {
            result.live.push(row.instance);
        } else if !in_older_session(row) {
            result.unresolved.push(row.instance);
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(pid: u32, generation: u64, parent: u64, session: u32) -> Row {
        Row {
            instance: ProcessInstance { pid, generation },
            parent,
            session: Some(session),
            zombie: false,
        }
    }

    #[test]
    fn proc_stat_uses_start_ticks_and_tolerates_non_utf8_names() -> Result<()> {
        let data = b"5 (test\xff)x)) Z 1 123 123 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 42 0";
        assert!(parse_stat(5, b"5 (exiting) X 1 123 -1 0 0 0")?.is_none());
        let row = parse_stat(5, data)?.unwrap();
        assert!(row.zombie);
        assert_eq!(row.parent, 1);
        assert_eq!(row.session, Some(123));
        assert_eq!(row.instance.generation, 42);
        Ok(())
    }

    #[test]
    fn linux_never_links_descendants_to_a_recycled_parent_pid() {
        let root = ProcessInstance {
            pid: 2,
            generation: 10,
        };
        let known = ProcessInstance {
            pid: 3,
            generation: 11,
        };
        let rows = [
            row(2, 20, 1, 9),
            row(3, 11, 1, 3),
            row(4, 23, 2, 9),
            row(5, 13, 3, 3),
            row(9, 1, 1, 9),
            row(12, 25, 9, 9),
            row(14, 27, 1, 14),
        ];
        let result = classify(root, &[known], &rows);
        assert_eq!(result.live, [known, rows[3].instance]);
        assert_eq!(result.unresolved, [rows[6].instance]);
    }

    #[test]
    fn a_recycled_pid_in_an_older_session_does_not_hold_the_retry() {
        let root = row(20, 10, 9, 20).instance;
        let detached = row(21, 10, 1, 21);
        let controller = row(9, 1, 1, 9);
        for birth in [10, 11] {
            let replacement = row(root.pid, birth, 9, 9);
            let result = classify(
                root,
                &[detached.instance],
                &[controller, replacement, detached],
            );
            assert_eq!(result.live, [detached.instance]);
            assert!(result.unresolved.is_empty());
            let result = classify(root, &[detached.instance], &[controller, replacement]);
            assert!(result.live.is_empty() && result.unresolved.is_empty());
        }
        let uncertain = row(root.pid, 11, 1, root.pid);
        assert_eq!(
            classify(root, &[], &[controller, uncertain]).unresolved,
            [uncertain.instance]
        );
    }
}
