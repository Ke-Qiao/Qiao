use super::{Inspection, ProcessInstance, Row};
#[cfg(target_os = "linux")]
use anyhow::ensure;
use anyhow::{Context, Result};
use std::collections::{BTreeMap, BTreeSet};

#[cfg(target_os = "linux")]
pub(crate) fn boot_id() -> Result<String> {
    let id = std::fs::read_to_string("/proc/sys/kernel/random/boot_id")?;
    let id = id.trim();
    ensure!(id.len() == 36, "invalid Linux boot ID");
    Ok(id.to_owned())
}

#[cfg(target_os = "linux")]
pub(crate) fn host_id() -> Result<String> {
    let value = std::fs::read_to_string("/etc/machine-id").unwrap_or_default();
    let id = value.trim();
    if id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()) && id.bytes().any(|b| b != b'0')
    {
        return Ok(id.to_ascii_lowercase());
    }
    // Minimal containers may not have a machine ID. This fallback only permits
    // comparisons within the same boot, never an inference across reboots.
    Ok(format!("boot:{}", boot_id()?))
}

#[cfg(target_os = "linux")]
pub(crate) fn observer_id() -> Result<String> {
    use std::os::unix::fs::MetadataExt;
    let self_pid = std::fs::read_link("/proc/self")?;
    ensure!(
        self_pid.to_str().and_then(|s| s.parse::<u32>().ok()) == Some(std::process::id()),
        "procfs is mounted for another PID namespace"
    );
    let pid = std::fs::metadata("/proc/self/ns/pid")?;
    let user = std::fs::metadata("/proc/self/ns/user")?;
    let uid = unsafe { nix::libc::geteuid() };
    Ok(format!(
        "uid:{uid}:pid:{}:{}:user:{}:{}",
        pid.dev(),
        pid.ino(),
        user.dev(),
        user.ino()
    ))
}

fn parse_stat(pid: u32, stat: &[u8]) -> Result<Row> {
    // comm is parenthesized and can contain spaces, ')' and non-UTF-8 bytes.
    let end = stat
        .iter()
        .rposition(|&b| b == b')')
        .context("malformed proc stat")?;
    let mut fields = std::str::from_utf8(&stat[end + 1..])?.split_ascii_whitespace();
    let state = fields.next().context("missing process state")?;
    let parent: u32 = fields.next().context("missing parent PID")?.parse()?;
    let session = fields.nth(1).context("missing session ID")?.parse()?;
    let generation = fields
        .nth(15)
        .context("missing process start ticks")?
        .parse()?;
    Ok(Row {
        instance: ProcessInstance { pid, generation },
        parent: parent.into(),
        session: Some(session),
        zombie: matches!(state, "Z" | "X" | "x"),
    })
}

#[cfg(target_os = "linux")]
pub(super) fn read(pid: u32) -> Result<Option<Row>> {
    match std::fs::read(format!("/proc/{pid}/stat")) {
        Ok(data) => Ok(Some(parse_stat(pid, &data)?)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err).context("read process identity"),
    }
}

#[cfg(target_os = "linux")]
pub(super) fn pids() -> Result<Vec<u32>> {
    use std::os::unix::fs::MetadataExt;
    let mut pids = Vec::new();
    let uid = unsafe { nix::libc::geteuid() };
    for entry in std::fs::read_dir("/proc")? {
        let entry = entry?;
        let Some(pid) = entry.file_name().to_str().and_then(|s| s.parse().ok()) else {
            continue;
        };
        match entry.metadata() {
            Ok(meta) if meta.uid() == uid => pids.push(pid),
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                // The caller will reject this partial sample when the stat is absent.
                pids.push(pid);
            }
            Err(err) => return Err(err).context("enumerate process identities"),
        }
    }
    Ok(pids)
}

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
    // The native CLI starts a new session. Its descendants can create another
    // session but cannot join one with a member born before the CLI.
    let older_sessions: BTreeSet<_> = rows
        .iter()
        .filter(|r| r.instance.generation < root.generation)
        .filter_map(|r| r.session)
        .collect();
    let in_older_session = |r: &Row| r.session.is_some_and(|sid| older_sessions.contains(&sid));
    // A PID alone never links an orphan to an earlier instance of its parent.
    let mut children = BTreeMap::<ProcessInstance, Vec<ProcessInstance>>::new();
    for row in rows {
        if in_older_session(row) {
            // PID and /proc start ticks may both collide on fast reuse.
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
            // PPID may be an arbitrary subreaper; /proc cannot identify the birth
            // parent after adoption. A later-born process can therefore remain ambiguous.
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
        let row = parse_stat(5, data)?;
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
            row(2, 20, 1, 9), // recycled PID inside an older session
            row(3, 11, 1, 3), // known child with a detached session
            row(4, 23, 2, 9),
            row(5, 13, 3, 3),
            row(9, 1, 1, 9),    // old terminal or API client
            row(12, 25, 9, 9),  // recovery caller, spawned after the task
            row(14, 27, 1, 14), // orphan in a new session with no birth parent evidence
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
        // An orphan in a new session might still descend from the old task.
        let uncertain = row(root.pid, 11, 1, root.pid);
        assert_eq!(
            classify(root, &[], &[controller, uncertain]).unresolved,
            [uncertain.instance]
        );
    }
}
