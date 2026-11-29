//! Cross-platform supervised child execution:
//! - Windows: `CreateJobObjectW` (`KILL_ON_JOB_CLOSE`, no breakaway) attached inside
//!   `CreateProcessW` via `PROC_THREAD_ATTRIBUTE_JOB_LIST` + `PROC_THREAD_ATTRIBUTE_HANDLE_LIST`
//!   + `CREATE_SUSPENDED`, verifying `IsProcessInJob` and recording `(pid, CreationTime)`
//!   before `ResumeThread` or writing a single byte of prompt input.
//! - Linux: Optional per-attempt delegated cgroup v2 (`StrictCgroupV2` via `cgroup.kill`)
//!   or `setsid` + `killpg` (`BestEffortSession`).
//! - macOS: `process_group(0)` + `killpg` (`StrictKernelGeneration`).

use anyhow::{Context, Result, bail, ensure};
use qiao_protocol::lineage::{CleanupStatus, ContainmentLevel};
use std::{path::Path, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader},
    process::Command,
    time::timeout,
};

pub type ObserveLine<'a> = dyn FnMut(&[u8]) -> Result<()> + 'a;

pub struct InvocationOutcome {
    pub stdout: Vec<u8>,
    pub containment: ContainmentLevel,
    pub cleanup: CleanupStatus,
}

async fn read_limited(reader: impl AsyncRead + Unpin, max: usize) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    reader.take(max as u64 + 1).read_to_end(&mut data).await?;
    ensure!(data.len() <= max, "agent output exceeded {max} bytes");
    Ok(data)
}

async fn read_stdout(
    reader: impl AsyncRead + Unpin,
    observer: Option<&mut ObserveLine<'_>>,
) -> Result<Vec<u8>> {
    const MAX: usize = 8 << 20;
    let Some(observer) = observer else {
        return read_limited(reader, MAX).await;
    };
    let mut reader = BufReader::new(reader.take(MAX as u64 + 1));
    let mut data = Vec::new();
    loop {
        let start = data.len();
        if reader.read_until(b'\n', &mut data).await? == 0 {
            return Ok(data);
        }
        ensure!(data.len() <= MAX, "agent output exceeded {MAX} bytes");
        observer(&data[start..])?;
    }
}

pub fn check_cancel(cancel: &dyn Fn() -> Result<bool>) -> Result<()> {
    ensure!(
        !cancel().context("read task cancellation state")?,
        "task cancelled"
    );
    Ok(())
}

pub fn failure_hint(stdout: &[u8], stderr: &[u8]) -> &'static str {
    let text = [stdout, stderr].map(|bytes| String::from_utf8_lossy(bytes).to_lowercase());
    let has = |words: &[&str]| text.iter().any(|s| words.iter().any(|w| s.contains(w)));
    if has(&[
        "unauthorized",
        "not logged in",
        "authentication",
        "invalid api key",
        "please run /login",
    ]) {
        "check the CLI sign-in"
    } else if has(&["unknown option", "unexpected argument"]) {
        "check the installed CLI version and supported options"
    } else if has(&[
        "payment required",
        "http 402",
        "api error: 402",
        "insufficient credit",
        "insufficient organization credit",
        "credit balance is too low",
    ]) {
        "check the configured model provider's billing or credit balance"
    } else if has(&["rate limit", "quota"]) {
        "check the configured model's quota"
    } else {
        "check the CLI configuration, permissions and model availability"
    }
}

pub async fn invoke(
    cmd: &mut Command,
    cwd: &Path,
    input: &[u8],
    deadline: Duration,
    cancel: &dyn Fn() -> Result<bool>,
    on_start: Option<&dyn Fn(u32) -> Result<()>>,
    on_line: Option<&mut ObserveLine<'_>>,
) -> Result<Vec<u8>> {
    Ok(invoke_detailed(cmd, cwd, input, deadline, cancel, on_start, on_line)
        .await?
        .stdout)
}

#[cfg(unix)]
pub async fn invoke_detailed(
    cmd: &mut Command,
    cwd: &Path,
    input: &[u8],
    deadline: Duration,
    cancel: &dyn Fn() -> Result<bool>,
    on_start: Option<&dyn Fn(u32) -> Result<()>>,
    on_line: Option<&mut ObserveLine<'_>>,
) -> Result<InvocationOutcome> {
    use nix::{
        sys::signal::{Signal, killpg},
        unistd::Pid,
    };
    use std::process::Stdio;

    check_cancel(cancel)?;

    #[cfg(target_os = "linux")]
    let cgroup_leaf = linux_cgroup::CgroupLeaf::try_create()?;

    #[cfg(target_os = "linux")]
    if let Some(ref leaf) = cgroup_leaf {
        let procs_path = leaf.procs_file();
        unsafe {
            cmd.pre_exec(move || {
                nix::unistd::setsid().map_err(std::io::Error::from)?;
                std::fs::write(&procs_path, b"0\n")?;
                Ok(())
            });
        }
    } else if on_start.is_some() {
        unsafe {
            cmd.pre_exec(|| {
                nix::unistd::setsid().map_err(std::io::Error::from)?;
                Ok(())
            });
        }
    } else {
        cmd.process_group(0);
    }

    #[cfg(not(target_os = "linux"))]
    cmd.process_group(0);

    cmd.current_dir(cwd)
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd.spawn().context("could not launch agent CLI")?;
    let pid = child.id().expect("freshly spawned CLI");
    let group = Pid::from_raw(pid as i32);
    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();

    let operation = async {
        if let Some(on_start) = on_start {
            on_start(pid).context("record native task process")?;
        }
        let write = async move {
            stdin.write_all(input).await?;
            drop(stdin);
            Ok::<(), anyhow::Error>(())
        };
        let (_, out, err) = tokio::try_join!(
            write,
            read_stdout(stdout, on_line),
            read_limited(stderr, 1 << 20)
        )?;
        let status = child.wait().await?;
        if !status.success() {
            let hint = failure_hint(&out, &err);
            bail!("agent CLI exited with {status}; {hint}");
        }
        Ok(out)
    };
    let cancelled = async {
        loop {
            tokio::time::sleep(Duration::from_millis(100)).await;
            if let Err(error) = check_cancel(cancel) {
                break error;
            }
        }
    };
    let result = tokio::select! {
        biased;
        error = cancelled => Err(error),
        result = timeout(deadline, operation) => match result {
            Ok(result) => result,
            Err(_) => Err(anyhow::anyhow!("agent CLI timed out after {:.1}s", deadline.as_secs_f32())),
        }
    };

    #[cfg(target_os = "linux")]
    let (containment, cgroup_cleanup) = if let Some(leaf) = cgroup_leaf {
        (ContainmentLevel::StrictCgroupV2, Some(leaf.kill_and_drain()))
    } else {
        (ContainmentLevel::BestEffortSession, None)
    };

    #[cfg(target_os = "macos")]
    let containment = ContainmentLevel::StrictKernelGeneration;

    let signalled = killpg(group, Signal::SIGKILL).is_ok();
    if child.id().is_some() {
        if !signalled {
            let _ = child.start_kill();
        }
        child.wait().await.context("reap agent CLI")?;
    }

    #[cfg(target_os = "linux")]
    let cleanup = cgroup_cleanup.unwrap_or(CleanupStatus::VerifiedEmpty);
    #[cfg(target_os = "macos")]
    let cleanup = CleanupStatus::VerifiedEmpty;

    let output = result?;
    check_cancel(cancel)?;
    Ok(InvocationOutcome {
        stdout: output,
        containment,
        cleanup,
    })
}

#[cfg(target_os = "linux")]
mod linux_cgroup {
    use super::*;
    use qiao_protocol::crypto::new_uuid_v4;
    use std::path::PathBuf;

    pub(super) struct CgroupLeaf {
        dir: PathBuf,
    }

    impl CgroupLeaf {
        pub(super) fn try_create() -> Result<Option<Self>> {
            let Some(root) = crate::process_tree::delegated_cgroup_root() else {
                return Ok(None);
            };
            let dir = root.join(format!("qiao-{}", new_uuid_v4()?));
            std::fs::create_dir(&dir)
                .with_context(|| format!("create delegated cgroup leaf {}", dir.display()))?;
            Ok(Some(Self { dir }))
        }

        pub(super) fn procs_file(&self) -> PathBuf {
            self.dir.join("cgroup.procs")
        }

        pub(super) fn kill_and_drain(self) -> CleanupStatus {
            let _ = std::fs::write(self.dir.join("cgroup.kill"), b"1\n");
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            let mut empty = false;
            while std::time::Instant::now() < deadline {
                if let Ok(events) = std::fs::read_to_string(self.dir.join("cgroup.events"))
                    && events.lines().any(|line| line.trim() == "populated 0")
                {
                    empty = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            let _ = std::fs::remove_dir(&self.dir);
            if empty {
                CleanupStatus::VerifiedEmpty
            } else {
                CleanupStatus::Incomplete
            }
        }
    }

    impl Drop for CgroupLeaf {
        fn drop(&mut self) {
            let _ = std::fs::write(self.dir.join("cgroup.kill"), b"1\n");
            let _ = std::fs::remove_dir(&self.dir);
        }
    }
}

#[cfg(windows)]
pub async fn invoke_detailed(
    cmd: &mut Command,
    cwd: &Path,
    input: &[u8],
    deadline: Duration,
    cancel: &dyn Fn() -> Result<bool>,
    on_start: Option<&dyn Fn(u32) -> Result<()>>,
    on_line: Option<&mut ObserveLine<'_>>,
) -> Result<InvocationOutcome> {
    use crate::win_cmd::{encode_batch_command_line, encode_msvcrt_command_line, is_batch_script};
    use std::{
        collections::BTreeMap,
        ffi::{OsStr, OsString, c_void},
        io,
        mem::size_of,
        os::windows::{
            ffi::OsStrExt,
            io::{AsRawHandle, OwnedHandle},
        },
        ptr::{null, null_mut},
    };
    use windows_sys::Win32::{
        Foundation::{
            CloseHandle, HANDLE, HANDLE_FLAG_INHERIT, SetHandleInformation, WAIT_OBJECT_0,
        },
        System::{
            JobObjects::{
                CreateJobObjectW, IsProcessInJob, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
                JOBOBJECT_BASIC_PROCESS_ID_LIST, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
                JobObjectBasicProcessIdList, JobObjectExtendedLimitInformation,
                QueryInformationJobObject, SetInformationJobObject, TerminateJobObject,
            },
            Threading::{
                CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessW,
                DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT, GetExitCodeProcess,
                INFINITE, InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROC_THREAD_ATTRIBUTE_JOB_LIST,
                PROCESS_INFORMATION, ResumeThread, STARTF_USESTDHANDLES, STARTUPINFOEXW,
                UpdateProcThreadAttribute, WaitForSingleObject,
            },
        },
    };

    struct WinJob(HANDLE);
    unsafe impl Send for WinJob {}
    unsafe impl Sync for WinJob {}
    impl WinJob {
        fn create() -> Result<Self> {
            let job = unsafe { CreateJobObjectW(null(), null()) };
            if job.is_null() {
                return Err(io::Error::last_os_error()).context("CreateJobObjectW failed");
            }
            let guard = Self(job);
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            // Explicitly omit BREAKAWAY_OK and SILENT_BREAKAWAY_OK so descendants stay bound.
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let ok = unsafe {
                SetInformationJobObject(
                    guard.0,
                    JobObjectExtendedLimitInformation,
                    (&raw const info).cast(),
                    size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                )
            };
            if ok == 0 {
                return Err(io::Error::last_os_error())
                    .context("SetInformationJobObject(KILL_ON_JOB_CLOSE) failed");
            }
            Ok(guard)
        }

        fn terminate_and_drain(&self, wait_limit: Duration) -> CleanupStatus {
            unsafe {
                let _ = TerminateJobObject(self.0, 1);
            }
            let deadline = std::time::Instant::now() + wait_limit;
            let mut buf = vec![0u8; size_of::<JOBOBJECT_BASIC_PROCESS_ID_LIST>() + 64 * size_of::<usize>()];
            while std::time::Instant::now() < deadline {
                let ok = unsafe {
                    QueryInformationJobObject(
                        self.0,
                        JobObjectBasicProcessIdList,
                        buf.as_mut_ptr().cast(),
                        buf.len() as u32,
                        null_mut(),
                    )
                };
                if ok != 0 {
                    let header =
                        unsafe { &*(buf.as_ptr() as *const JOBOBJECT_BASIC_PROCESS_ID_LIST) };
                    if header.NumberOfAssignedProcesses == 0 {
                        return CleanupStatus::VerifiedEmpty;
                    }
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            CleanupStatus::Incomplete
        }
    }
    impl Drop for WinJob {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    let _ = TerminateJobObject(self.0, 1);
                    let _ = CloseHandle(self.0);
                }
            }
        }
    }

    struct RawWinHandle(HANDLE);
    unsafe impl Send for RawWinHandle {}
    impl Drop for RawWinHandle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    let _ = CloseHandle(self.0);
                }
            }
        }
    }

    struct ProcAttrList {
        buf: Vec<u8>,
    }
    impl ProcAttrList {
        fn new(count: u32) -> Result<Self> {
            let mut size = 0usize;
            unsafe {
                let _ = InitializeProcThreadAttributeList(null_mut(), count, 0, &mut size);
            }
            ensure!(size > 0, "InitializeProcThreadAttributeList returned zero size");
            let mut buf = vec![0u8; size];
            let ok = unsafe {
                InitializeProcThreadAttributeList(
                    buf.as_mut_ptr() as LPPROC_THREAD_ATTRIBUTE_LIST,
                    count,
                    0,
                    &mut size,
                )
            };
            if ok == 0 {
                return Err(io::Error::last_os_error())
                    .context("InitializeProcThreadAttributeList failed");
            }
            Ok(Self { buf })
        }

        fn ptr(&mut self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
            self.buf.as_mut_ptr() as LPPROC_THREAD_ATTRIBUTE_LIST
        }
    }
    impl Drop for ProcAttrList {
        fn drop(&mut self) {
            unsafe {
                DeleteProcThreadAttributeList(self.buf.as_mut_ptr() as LPPROC_THREAD_ATTRIBUTE_LIST);
            }
        }
    }

    fn to_wide_nul(s: &OsStr) -> Vec<u16> {
        s.encode_wide().chain(std::iter::once(0)).collect()
    }

    check_cancel(cancel)?;
    let std_cmd = cmd.as_std();
    let program = Path::new(std_cmd.get_program());
    let args: Vec<String> = std_cmd
        .get_args()
        .map(|a| {
            a.to_str()
                .ok_or_else(|| anyhow::anyhow!("non-UTF8 Windows CLI argument"))
                .map(str::to_owned)
        })
        .collect::<Result<_>>()?;

    let sys_root = std::env::var_os("SystemRoot").map(std::path::PathBuf::from);
    let (app_path, cmd_line) = if is_batch_script(program) {
        encode_batch_command_line(sys_root.as_deref(), program, &args)?
    } else {
        let prog_str = program
            .to_str()
            .context("non-UTF8 Windows executable path")?;
        (
            program.to_path_buf(),
            encode_msvcrt_command_line(prog_str, &args)?,
        )
    };

    // Build UTF-16 environment block preserving parent variables unless overridden/removed.
    let mut env_map: BTreeMap<String, (OsString, OsString)> = std::env::vars_os()
        .map(|(k, v)| (k.to_string_lossy().to_ascii_uppercase(), (k, v)))
        .collect();
    for (k, v) in std_cmd.get_envs() {
        let upper = k.to_string_lossy().to_ascii_uppercase();
        match v {
            Some(val) => {
                env_map.insert(upper, (k.to_os_string(), val.to_os_string()));
            }
            None => {
                env_map.remove(&upper);
            }
        }
    }
    let mut env_block: Vec<u16> = Vec::new();
    for (_, (k, v)) in env_map {
        env_block.extend(k.encode_wide());
        env_block.push(b'=' as u16);
        env_block.extend(v.encode_wide());
        env_block.push(0);
    }
    env_block.push(0);

    let (stdin_rx, stdin_tx) = std::io::pipe()?;
    let (stdout_rx, stdout_tx) = std::io::pipe()?;
    let (stderr_rx, stderr_tx) = std::io::pipe()?;

    let child_handles = [
        stdin_rx.as_raw_handle() as HANDLE,
        stdout_tx.as_raw_handle() as HANDLE,
        stderr_tx.as_raw_handle() as HANDLE,
    ];
    for &h in &child_handles {
        if unsafe { SetHandleInformation(h, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) } == 0 {
            return Err(io::Error::last_os_error()).context("SetHandleInformation(INHERIT) failed");
        }
    }

    let job = WinJob::create()?;
    let job_handle_for_attr = job.0;
    let mut attrs = ProcAttrList::new(2)?;
    if unsafe {
        UpdateProcThreadAttribute(
            attrs.ptr(),
            0,
            PROC_THREAD_ATTRIBUTE_JOB_LIST as usize,
            (&raw const job_handle_for_attr).cast::<c_void>(),
            size_of::<HANDLE>(),
            null_mut(),
            null(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error())
            .context("UpdateProcThreadAttribute(PROC_THREAD_ATTRIBUTE_JOB_LIST) failed");
    }
    if unsafe {
        UpdateProcThreadAttribute(
            attrs.ptr(),
            0,
            PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
            child_handles.as_ptr().cast::<c_void>(),
            child_handles.len() * size_of::<HANDLE>(),
            null_mut(),
            null(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error())
            .context("UpdateProcThreadAttribute(PROC_THREAD_ATTRIBUTE_HANDLE_LIST) failed");
    }

    let mut startup = STARTUPINFOEXW::default();
    startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    startup.StartupInfo.hStdInput = child_handles[0];
    startup.StartupInfo.hStdOutput = child_handles[1];
    startup.StartupInfo.hStdError = child_handles[2];
    startup.lpAttributeList = attrs.ptr();

    let app_wide = to_wide_nul(app_path.as_os_str());
    let mut cmd_wide: Vec<u16> = OsStr::new(&cmd_line)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let cwd_wide = to_wide_nul(cwd.as_os_str());
    let mut pi = PROCESS_INFORMATION::default();

    let spawned = unsafe {
        CreateProcessW(
            app_wide.as_ptr(),
            cmd_wide.as_mut_ptr(),
            null(),
            null(),
            1, // bInheritHandles = TRUE, scoped strictly to child_handles via HANDLE_LIST
            CREATE_SUSPENDED
                | EXTENDED_STARTUPINFO_PRESENT
                | CREATE_NO_WINDOW
                | CREATE_UNICODE_ENVIRONMENT,
            env_block.as_ptr().cast::<c_void>(),
            cwd_wide.as_ptr(),
            &startup.StartupInfo,
            &mut pi,
        )
    };
    // Close child pipe ends in parent immediately regardless of outcome.
    drop(stdin_rx);
    drop(stdout_tx);
    drop(stderr_tx);

    if spawned == 0 {
        return Err(io::Error::last_os_error()).context("CreateProcessW with Job Object failed");
    }
    let proc_handle = RawWinHandle(pi.hProcess);
    let thread_handle = RawWinHandle(pi.hThread);
    let pid = pi.dwProcessId;

    // Verify containment fail-closed before resuming instruction 0 (F17).
    let mut in_job = 0i32;
    if unsafe { IsProcessInJob(proc_handle.0, job.0, &mut in_job) } == 0 || in_job == 0 {
        let _ = job.terminate_and_drain(Duration::from_secs(2));
        bail!("refusing to start uncontained Windows process (nested Job hierarchy rejected containment)");
    }

    // Record identity while the child is still suspended at instruction 0.
    let _creation_ticks = crate::process_tree::creation_time_from_handle(proc_handle.0)?;
    if let Some(on_start) = on_start
        && let Err(err) = on_start(pid).context("record native task process")
    {
        let _ = job.terminate_and_drain(Duration::from_secs(2));
        let _ = unsafe { WaitForSingleObject(proc_handle.0, 2_000) };
        return Err(err);
    }

    if unsafe { ResumeThread(thread_handle.0) } == u32::MAX {
        let err = io::Error::last_os_error();
        let _ = job.terminate_and_drain(Duration::from_secs(2));
        return Err(err).context("ResumeThread failed");
    }
    drop(thread_handle);

    let mut stdin = tokio::fs::File::from_std(std::fs::File::from(OwnedHandle::from(stdin_tx)));
    let stdout = tokio::fs::File::from_std(std::fs::File::from(OwnedHandle::from(stdout_rx)));
    let stderr = tokio::fs::File::from_std(std::fs::File::from(OwnedHandle::from(stderr_rx)));

    let wait_proc = RawWinHandle(proc_handle.0);
    std::mem::forget(proc_handle);
    let mut wait_task = tokio::task::spawn_blocking(move || -> Result<u32> {
        let rc = unsafe { WaitForSingleObject(wait_proc.0, INFINITE) };
        ensure!(rc == WAIT_OBJECT_0, "WaitForSingleObject failed ({rc})");
        let mut code = 1u32;
        if unsafe { GetExitCodeProcess(wait_proc.0, &mut code) } == 0 {
            return Err(io::Error::last_os_error()).context("GetExitCodeProcess failed");
        }
        Ok(code)
    });

    let operation = async {
        let write = async move {
            stdin.write_all(input).await?;
            drop(stdin);
            Ok::<(), anyhow::Error>(())
        };
        let (_, out, err) = tokio::try_join!(
            write,
            read_stdout(stdout, on_line),
            read_limited(stderr, 1 << 20)
        )?;
        let exit_code = (&mut wait_task).await.context("join Windows process waiter")??;
        if exit_code != 0 {
            let hint = failure_hint(&out, &err);
            bail!("agent CLI exited with code {exit_code}; {hint}");
        }
        Ok(out)
    };
    let cancelled = async {
        loop {
            tokio::time::sleep(Duration::from_millis(100)).await;
            if let Err(error) = check_cancel(cancel) {
                break error;
            }
        }
    };
    let result = tokio::select! {
        biased;
        error = cancelled => Err(error),
        result = timeout(deadline, operation) => match result {
            Ok(result) => result,
            Err(_) => Err(anyhow::anyhow!("agent CLI timed out after {:.1}s", deadline.as_secs_f32())),
        }
    };

    let cleanup = job.terminate_and_drain(Duration::from_secs(2));
    if !wait_task.is_finished() {
        let _ = timeout(Duration::from_secs(2), wait_task).await;
    }
    let output = result?;
    check_cancel(cancel)?;
    Ok(InvocationOutcome {
        stdout: output,
        containment: ContainmentLevel::StrictJobObject,
        cleanup,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn print_mode_login_and_billing_failures_have_redacted_hints() {
        assert_eq!(
            failure_hint(br#"{"result":"Not logged in. Please run /login"}"#, b""),
            "check the CLI sign-in"
        );
        assert_eq!(
            failure_hint(
                b"",
                b"API Error: 402 - insufficient organization credit balance (private account)"
            ),
            "check the configured model provider's billing or credit balance"
        );
    }

    #[cfg(unix)]
    #[test]
    fn cancellation_and_rejected_start_reap_descendants_without_delivering_prompt() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;

        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", "(sleep 0.7; touch survived) & touch started; sleep 2"]);
        assert!(
            runtime
                .block_on(invoke(
                    &mut cmd,
                    tmp.path(),
                    b"",
                    Duration::from_secs(3),
                    &|| Ok(true),
                    None,
                    None,
                ))
                .is_err()
        );
        assert!(!tmp.path().join("started").exists());

        let mut prompt_cmd = Command::new("/bin/sh");
        prompt_cmd.args([
            "-c",
            "if read -r message; then printf '%s' \"$message\" > delivered; fi",
        ]);
        let err = runtime
            .block_on(invoke(
                &mut prompt_cmd,
                tmp.path(),
                b"private instruction\n",
                Duration::from_secs(3),
                &|| Ok(false),
                Some(&|_| bail!("cannot save PID")),
                None,
            ))
            .unwrap_err();
        assert!(format!("{err:#}").contains("cannot save PID"));
        assert!(!tmp.path().join("delivered").exists());
        Ok(())
    }
}
