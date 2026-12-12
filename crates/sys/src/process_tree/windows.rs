use super::{ContainmentLevel, Inspection, ProcessInstance, Row};
use anyhow::{Context, Result, bail, ensure};
use std::{
    collections::BTreeSet,
    ffi::c_void,
    io,
    mem::{MaybeUninit, size_of},
    ptr::null_mut,
};
use windows_sys::Win32::{
    Foundation::{
        CloseHandle, FILETIME, HANDLE, HLOCAL, LocalFree, STILL_ACTIVE, WAIT_OBJECT_0, WAIT_TIMEOUT,
    },
    Security::{
        Authorization::ConvertSidToStringSidW, GetTokenInformation, TOKEN_QUERY, TOKEN_USER,
        TokenUser,
    },
    System::{
        Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW},
        SystemInformation::{GetSystemTimeAsFileTime, GetTickCount64},
        Threading::{
            GetCurrentProcess, GetExitCodeProcess, GetProcessTimes, OpenProcess, OpenProcessToken,
            PROCESS_ACCESS_RIGHTS, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
            WaitForSingleObject,
        },
    },
};

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtQuerySystemInformation(
        system_information_class: u32,
        system_information: *mut c_void,
        system_information_length: u32,
        return_length: *mut u32,
    ) -> i32;
}

#[repr(C)]
struct SystemTimeOfDayInformation {
    boot_time: i64,
    current_time: i64,
    time_zone_bias: i64,
    time_zone_id: u32,
    reserved: u32,
    boot_time_bias: u64,
    sleep_time_bias: u64,
}

struct OwnedWinHandle(HANDLE);
impl Drop for OwnedWinHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

pub fn containment_capability() -> ContainmentLevel {
    ContainmentLevel::StrictJobObject
}

pub fn boot_id() -> Result<String> {
    const SYSTEM_TIMEOFDAY_INFORMATION: u32 = 3;
    let mut info = MaybeUninit::<SystemTimeOfDayInformation>::zeroed();
    let mut ret_len = 0u32;
    let status = unsafe {
        NtQuerySystemInformation(
            SYSTEM_TIMEOFDAY_INFORMATION,
            info.as_mut_ptr().cast(),
            size_of::<SystemTimeOfDayInformation>() as u32,
            &mut ret_len,
        )
    };
    if status == 0 {
        let boot_time = unsafe { info.assume_init() }.boot_time;
        if boot_time > 0 {
            return Ok(format!("ntboot:{boot_time:016x}"));
        }
    }
    let mut now = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    unsafe { GetSystemTimeAsFileTime(&mut now) };
    let now_100ns = (u64::from(now.dwHighDateTime) << 32) | u64::from(now.dwLowDateTime);
    let uptime_100ns = unsafe { GetTickCount64() }.saturating_mul(10_000);
    // Quantize to 1-second buckets if fallback is ever reached.
    let approx_boot_sec = now_100ns.saturating_sub(uptime_100ns) / 10_000_000;
    Ok(format!("winboot:{approx_boot_sec}"))
}

pub fn host_id() -> Result<String> {
    let subkey: Vec<u16> = "SOFTWARE\\Microsoft\\Cryptography\0"
        .encode_utf16()
        .collect();
    let value: Vec<u16> = "MachineGuid\0".encode_utf16().collect();
    let mut buf = [0u16; 128];
    let mut bytes = (buf.len() * size_of::<u16>()) as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            subkey.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ,
            null_mut(),
            buf.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    if status == 0 && bytes >= 2 {
        let len = (bytes as usize / 2).saturating_sub(1);
        let guid = String::from_utf16_lossy(&buf[..len])
            .trim()
            .to_ascii_lowercase();
        if !guid.is_empty() {
            return Ok(guid);
        }
    }
    Ok(format!("boot:{}", boot_id()?))
}

pub fn observer_id() -> Result<String> {
    let mut token: HANDLE = null_mut();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error()).context("open current Windows process token");
    }
    let _guard = OwnedWinHandle(token);
    let mut needed = 0u32;
    unsafe {
        let _ = GetTokenInformation(token, TokenUser, null_mut(), 0, &mut needed);
    }
    ensure!(needed > 0, "failed to query Windows TokenUser size");
    let mut buffer = vec![0u8; needed as usize];
    if unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            buffer.as_mut_ptr().cast(),
            needed,
            &mut needed,
        )
    } == 0
    {
        return Err(io::Error::last_os_error()).context("read Windows TokenUser");
    }
    let user = unsafe { &*(buffer.as_ptr() as *const TOKEN_USER) };
    let mut wide_sid: *mut u16 = null_mut();
    if unsafe { ConvertSidToStringSidW(user.User.Sid, &mut wide_sid) } == 0 {
        return Err(io::Error::last_os_error()).context("convert Windows SID to string");
    }
    let sid_str = unsafe {
        let mut len = 0usize;
        while *wide_sid.add(len) != 0 {
            len += 1;
        }
        let s = String::from_utf16_lossy(std::slice::from_raw_parts(wide_sid, len));
        let _ = LocalFree(wide_sid as HLOCAL);
        s
    };
    ensure!(!sid_str.is_empty(), "empty Windows user SID");
    Ok(format!("sid:{sid_str}"))
}

pub(crate) fn creation_time_from_handle(handle: HANDLE) -> Result<u64> {
    let mut creation = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let mut exit = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let mut kernel = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let mut user = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    if unsafe { GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user) } == 0 {
        return Err(io::Error::last_os_error()).context("GetProcessTimes failed");
    }
    let ticks = (u64::from(creation.dwHighDateTime) << 32) | u64::from(creation.dwLowDateTime);
    ensure!(ticks > 0, "Windows reported zero process CreationTime");
    Ok(ticks)
}

fn process_handle(pid: u32, extra: PROCESS_ACCESS_RIGHTS) -> Result<Option<OwnedWinHandle>> {
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | extra, 0, pid) };
    if handle.is_null() {
        let err = io::Error::last_os_error();
        // ERROR_INVALID_PARAMETER (87) is returned by OpenProcess when PID no longer exists;
        // ERROR_ACCESS_DENIED (5) indicates a process owned by another security principal.
        if matches!(err.raw_os_error(), Some(87 | 5)) {
            return Ok(None);
        }
        return Err(err).with_context(|| format!("OpenProcess({pid}) failed"));
    }
    Ok(Some(OwnedWinHandle(handle)))
}

fn exit_recorded(handle: HANDLE) -> Result<bool> {
    let mut code = 0u32;
    if unsafe { GetExitCodeProcess(handle, &mut code) } == 0 {
        return Err(io::Error::last_os_error()).context("GetExitCodeProcess failed");
    }
    Ok(code != STILL_ACTIVE as u32)
}

/// Test all three on the same handle. During termination the exit code may
/// already be set while the handle is unsignaled and locks are still held.
/// Conversely, a terminated process can have the exit code STILL_ACTIVE.
pub fn is_running(instance: ProcessInstance) -> Result<bool> {
    let Some(handle) = process_handle(instance.pid, PROCESS_SYNCHRONIZE)? else {
        return Ok(false);
    };
    if creation_time_from_handle(handle.0)? != instance.generation || exit_recorded(handle.0)? {
        return Ok(false);
    }
    match unsafe { WaitForSingleObject(handle.0, 0) } {
        WAIT_TIMEOUT => Ok(true),
        WAIT_OBJECT_0 => Ok(false),
        _ => Err(io::Error::last_os_error()).context("WaitForSingleObject failed"),
    }
}

pub(super) fn read(pid: u32) -> Result<Option<Row>> {
    let Some(handle) = process_handle(pid, 0)? else {
        return Ok(None);
    };
    let generation = creation_time_from_handle(handle.0)?;
    let zombie = exit_recorded(handle.0)?;
    Ok(Some(Row {
        instance: ProcessInstance { pid, generation },
        parent: 0,
        session: None,
        zombie,
    }))
}

pub(super) fn pids() -> Result<Vec<u32>> {
    // Primary containment on Windows is enforced via Job Object membership (`JobObjectBasicProcessIdList`).
    // For host-level `inspect(root, known)` after worker crash, check the current process + known PIDs;
    // unknown post-crash descendants without an open Job handle are conservatively treated via lease/reboot rules.
    bail!(
        "Windows post-crash global PID tree walk without an active Job Object handle is unsupported; rely on Job Object handle drain or boot_id fencing"
    )
}

pub(super) fn classify(
    root: ProcessInstance,
    known: &[ProcessInstance],
    rows: &[Row],
) -> Inspection {
    let tracked: BTreeSet<_> = std::iter::once(root).chain(known.iter().copied()).collect();
    let mut live = Vec::new();
    for row in rows.iter().filter(|r| !r.zombie) {
        if tracked.contains(&row.instance) {
            live.push(row.instance);
        }
    }
    live.sort_unstable();
    Inspection {
        live,
        unresolved: Vec::new(),
    }
}
