use super::{Inspection, ProcessInstance, Row};
use anyhow::{Context, Result, ensure};
use nix::libc;
use std::{
    collections::BTreeMap,
    ffi::CStr,
    io,
    mem::{MaybeUninit, size_of, size_of_val},
};

pub(crate) fn boot_id() -> Result<String> {
    let mut bytes = [0u8; 64];
    let mut size = bytes.len();
    // sysctlbyname fills this caller-owned buffer with the NUL-terminated UUID.
    let result = unsafe {
        libc::sysctlbyname(
            c"kern.bootsessionuuid".as_ptr(),
            bytes.as_mut_ptr().cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if result < 0 {
        return Err(io::Error::last_os_error()).context("read macOS boot session UUID");
    }
    let id = CStr::from_bytes_until_nul(bytes.get(..size).context("invalid boot ID length")?)?
        .to_str()?;
    ensure!(id.len() == 36, "invalid boot session UUID");
    Ok(id.to_owned())
}

pub(crate) fn host_id() -> Result<String> {
    let mut bytes = [0u8; 16];
    let timeout = libc::timespec {
        tv_sec: 1,
        tv_nsec: 0,
    };
    // gethostuuid writes one 16-byte UUID into this caller-owned buffer.
    if unsafe { libc::gethostuuid(bytes.as_mut_ptr(), &timeout) } != 0 {
        return Err(io::Error::last_os_error()).context("read macOS host UUID");
    }
    ensure!(bytes != [0; 16], "missing macOS host UUID");
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

pub(crate) fn observer_id() -> Result<String> {
    Ok(format!("uid:{}", unsafe { libc::geteuid() }))
}

// Stable XNU layout of proc_bsdinfowithuniqid (bsd/sys/proc_info_private.h).
#[repr(C)]
struct BsdWithId {
    bsd: libc::proc_bsdinfo,
    uuid: [u8; 16],
    unique: u64,
    original_parent: u64,
    versions: [i32; 2],
    reserved: [u64; 2],
}

pub(super) fn read(pid: u32) -> Result<Option<Row>> {
    const PROC_PIDT_BSDINFOWITHUNIQID: i32 = 18;
    let mut info = MaybeUninit::<BsdWithId>::uninit();
    // arg=1 includes zombies. Status and both generation IDs come from the same process reference.
    let n = unsafe {
        libc::proc_pidinfo(
            pid.try_into()?,
            PROC_PIDT_BSDINFOWITHUNIQID,
            1,
            info.as_mut_ptr().cast(),
            size_of::<BsdWithId>() as i32,
        )
    };
    if n <= 0 {
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ESRCH) {
            return Ok(None);
        }
        return Err(err).with_context(|| format!("inspect process {pid}"));
    }
    ensure!(
        n as usize == size_of::<BsdWithId>(),
        "incomplete process identity for {pid}"
    );
    // The preceding byte-count check covers the whole repr(C) struct.
    let info = unsafe { info.assume_init() };
    ensure!(
        info.bsd.pbi_pid == pid && info.unique > info.original_parent,
        "invalid process generation for {pid}"
    );
    Ok(Some(Row {
        instance: ProcessInstance {
            pid,
            generation: info.unique,
        },
        parent: info.original_parent,
        session: None,
        zombie: info.bsd.pbi_status == libc::SZOMB,
    }))
}

pub(super) fn pids() -> Result<Vec<u32>> {
    // Qiao and its native workers run as the invoking user. Exclude other users'
    // processes before requesting metadata, avoiding unrelated permission failures.
    const PROC_UID_ONLY: u32 = 4;
    let uid = unsafe { libc::geteuid() };
    let mut pids = vec![0u32; 1024];
    loop {
        let bytes = size_of_val(&pids[..]);
        let n = unsafe {
            libc::proc_listpids(
                PROC_UID_ONLY,
                uid,
                pids.as_mut_ptr().cast(),
                bytes.try_into()?,
            )
        };
        if n <= 0 {
            return Err(io::Error::last_os_error()).context("enumerate the user's processes");
        }
        let n = n as usize;
        ensure!(
            n <= bytes && n.is_multiple_of(size_of::<u32>()),
            "invalid PID listing length"
        );
        if n < bytes {
            pids.truncate(n / size_of::<u32>());
            return Ok(pids);
        }
        pids.resize(pids.len() * 2, 0);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Ancestry {
    Related,
    Unrelated,
    Unknown,
}

pub(super) fn classify(
    root: ProcessInstance,
    known: &[ProcessInstance],
    rows: &[Row],
) -> Inspection {
    let mut ancestry = BTreeMap::from([(root.generation, Ancestry::Related)]);
    for member in known {
        ancestry.insert(member.generation, Ancestry::Related);
    }
    let mut result = Inspection {
        live: vec![],
        unresolved: vec![],
    };
    let mut newer: Vec<_> = rows
        .iter()
        .filter(|r| r.instance.generation >= root.generation)
        .collect();
    // Unique IDs increase at birth and survive exec. Sorting puts every observed parent first.
    newer.sort_unstable_by_key(|r| r.instance.generation);
    for row in newer {
        let parent = if row.parent < root.generation {
            Ancestry::Unrelated
        } else {
            ancestry
                .get(&row.parent)
                .copied()
                .unwrap_or(Ancestry::Unknown)
        };
        let state = *ancestry.entry(row.instance.generation).or_insert(parent);
        if !row.zombie {
            match state {
                Ancestry::Related => result.live.push(row.instance),
                Ancestry::Unknown => result.unresolved.push(row.instance),
                Ancestry::Unrelated => {}
            }
        }
    }
    result.live.sort_unstable();
    result.unresolved.sort_unstable();
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(pid: u32, generation: u64, parent: u64) -> Row {
        Row {
            instance: ProcessInstance { pid, generation },
            parent,
            session: None,
            zombie: false,
        }
    }

    #[test]
    fn follows_original_parent_generations_across_exit_and_pid_reuse() {
        let root = row(10, 100, 9);
        let prior_child = row(11, 101, 100);
        let detached = row(12, 109, 100);
        let grandchild = row(13, 112, 101);
        let replacement = row(10, 180, 80);
        let other = row(14, 181, 180);
        let orphan = row(15, 190, 140);
        let mut zombie = row(16, 191, 100);
        zombie.zombie = true;
        let rows = [other, replacement, orphan, zombie, detached, grandchild];
        let result = classify(root.instance, &[prior_child.instance], &rows);
        assert_eq!(result.live, vec![detached.instance, grandchild.instance]);
        assert_eq!(result.unresolved, vec![orphan.instance]);
        // A never-seen intermediate parent could have belonged to the attempt.
        assert!(
            classify(root.instance, &[], &rows)
                .unresolved
                .contains(&grandchild.instance)
        );
    }
}
