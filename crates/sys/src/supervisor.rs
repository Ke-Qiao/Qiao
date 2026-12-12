//! Cross-platform supervised child execution:
//! - Windows: `CreateJobObjectW` (`KILL_ON_JOB_CLOSE`, no breakaway) attached inside
//!   `CreateProcessW` via `PROC_THREAD_ATTRIBUTE_JOB_LIST` + `PROC_THREAD_ATTRIBUTE_HANDLE_LIST`
//!   and `CREATE_SUSPENDED`, verifying `IsProcessInJob` and recording `(pid, CreationTime)`
//!   before `ResumeThread` or writing a single byte of prompt input.
//! - Linux: Optional per-attempt delegated cgroup v2 (`StrictCgroupV2` via `cgroup.kill`)
//!   or `setsid` + `killpg` (`BestEffortSession`).
//! - macOS: `process_group(0)` + `killpg` (`StrictKernelGeneration`).

#[cfg(any(windows, test))]
use anyhow::bail;
use anyhow::{Context, Result, ensure};
use qiao_protocol::lineage::{CleanupStatus, ContainmentLevel};
use qiao_protocol::redaction::{diagnostic_tail, scrub_diagnostic};
use std::{
    path::Path,
    pin::Pin,
    sync::atomic::{AtomicU64, Ordering},
    task::{Context as TaskContext, Poll},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader, ReadBuf},
    process::Command,
    time::Instant,
};

pub type ObserveLine<'a> = dyn FnMut(&[u8]) -> Result<()> + 'a;

/// Input returned by the interactive protocol handler. Bytes are sent verbatim.
pub enum InteractiveAction {
    Continue,
    SendFollowUp(Vec<u8>),
    Finish,
}

/// A complete stdout line, or a timer tick on which the handler can check for a reply.
pub type InteractiveHandler<'a> = dyn FnMut(Option<&[u8]>) -> Result<InteractiveAction> + 'a;

const QUESTION_POLL: Duration = Duration::from_millis(50);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExecutionTimeouts {
    pub idle: Option<Duration>,
    pub wall: Duration,
}

impl ExecutionTimeouts {
    pub const fn wall_only(wall: Duration) -> Self {
        Self { idle: None, wall }
    }

    pub const fn new(idle: Option<Duration>, wall: Duration) -> Self {
        Self { idle, wall }
    }
}

pub struct InvocationOutcome {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub exit_code: i32,
    stderr_tail: String,
    exit_error: Option<String>,
    proxy_active: bool,
    pub containment: ContainmentLevel,
    pub cleanup: CleanupStatus,
}

/// Execute a deterministic check command under the platform supervisor (Windows Job Object,
/// Linux cgroup v2/setsid, or macOS process group) without requiring callers to manage a Tokio runtime.
pub fn run_check_command_sync(
    argv: &[String],
    cwd: &Path,
    timeouts: ExecutionTimeouts,
    cancel: &dyn Fn() -> Result<bool>,
) -> Result<InvocationOutcome> {
    let (program, args) = argv
        .split_first()
        .context("check command cannot be empty")?;
    ensure!(!program.trim().is_empty(), "check command cannot be empty");
    let mut cmd = Command::new(program);
    cmd.args(args);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(collect_with_timeouts(
        &mut cmd,
        cwd,
        b"",
        timeouts,
        cancel,
        None,
        None,
    ))
}

pub const DIAGNOSTIC_LIMIT: usize = 2048;

impl InvocationOutcome {
    /// Combine the exit status, adapter's structured error and stderr within one detail budget.
    pub fn check_result<T>(&self, parsed: Result<T>) -> Result<T> {
        if self.exit_error.is_none() && parsed.is_ok() {
            return parsed;
        }
        let error = parsed.err().map(|e| format!("{e:#}")).unwrap_or_default();
        let reason = self
            .exit_error
            .as_deref()
            .unwrap_or("agent CLI result failed");
        let stdout = String::from_utf8_lossy(&self.stdout);
        Err(worker_error(
            reason,
            &error,
            &self.stderr_tail,
            &stdout,
            self.proxy_active,
        ))
    }
}

fn diagnostic_error(reason: &str, report: &str, stderr: &str) -> anyhow::Error {
    let reason = diagnostic_tail(reason, DIAGNOSTIC_LIMIT);
    let budget = DIAGNOSTIC_LIMIT.saturating_sub(reason.len() + 1);
    let mut details = String::new();
    if !report.is_empty() {
        let limit = if stderr.is_empty() {
            budget
        } else {
            budget / 2
        };
        details = network_diagnostic(report, limit);
    }
    if !stderr.is_empty() {
        let label = if details.is_empty() {
            "stderr: "
        } else {
            "\nstderr: "
        };
        if details.len() + label.len() < budget {
            details.push_str(label);
            details.push_str(&network_diagnostic(stderr, budget - details.len()));
        }
    }
    if details.is_empty() {
        anyhow::anyhow!("{reason}")
    } else {
        anyhow::anyhow!("{reason}\n{details}")
    }
}

pub fn reported_error(reason: &str, message: &str) -> anyhow::Error {
    diagnostic_error(reason, message, "")
}

const PROXY_HINT: &str = "check worker_proxy in ~/.config/qiao/config.toml, QIAO_WORKER_PROXY, or Qiao Settings → 代理与服务 → Worker 代理";

fn worker_error(
    reason: &str,
    report: &str,
    stderr: &str,
    stdout: &str,
    proxy_active: bool,
) -> anyhow::Error {
    if !reason.contains(PROXY_HINT)
        && [report, stderr, stdout]
            .iter()
            .any(|s| has_proxy_failure(s, proxy_active))
    {
        diagnostic_error(&format!("{reason}; {PROXY_HINT}"), report, stderr)
    } else {
        diagnostic_error(reason, report, stderr)
    }
}

fn has_proxy_failure(text: &str, proxy_active: bool) -> bool {
    text.lines()
        .any(|line| network_failure(line).is_some_and(|(_, via_proxy)| via_proxy || proxy_active))
}

/// Read a variable for a native child that inherits its parent's environment.
/// Command overrides, including explicit removals, take precedence.
pub fn child_env(cmd: &Command, name: &str) -> Option<std::ffi::OsString> {
    let entry = cmd.as_std().get_envs().find(|(key, _)| {
        #[cfg(windows)]
        {
            key.to_str().is_some_and(|k| k.eq_ignore_ascii_case(name))
        }
        #[cfg(not(windows))]
        {
            *key == std::ffi::OsStr::new(name)
        }
    });
    match entry {
        Some((_, value)) => value.map(ToOwned::to_owned),
        None => std::env::var_os(name),
    }
}

fn proxy_active(cmd: Option<&Command>) -> bool {
    [
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "http_proxy",
        "https_proxy",
        "all_proxy",
    ]
    .into_iter()
    .filter_map(|name| match cmd {
        Some(cmd) => child_env(cmd, name),
        None => std::env::var_os(name),
    })
    .any(|v| !v.is_empty())
}

// Return the byte offset of the cause and whether this line implicates the proxy.
fn network_failure(line: &str) -> Option<(usize, bool)> {
    let lower = line.to_ascii_lowercase();
    for term in [
        "proxy connection failed",
        "failed to connect to proxy",
        "http connect failed",
        "proxy authentication required",
        "proxyconnect",
        "tunnel connection failed",
        "direct ip access is not allowed",
        "could not resolve proxy",
    ] {
        if let Some(index) = lower.find(term) {
            return Some((index, true));
        }
    }
    let via_proxy = lower.contains("proxy");
    for term in [
        "workspace routing discovery failed",
        "error sending request",
        "failed to connect",
        "connection reset",
        "connection refused",
        "econnrefused",
        "certificate",
        "tls",
        "dns",
        "could not resolve host",
        "failed to lookup address",
        "temporary failure in name resolution",
        "getaddrinfo",
        "enotfound",
    ] {
        if let Some(index) = lower.find(term) {
            return Some((index, via_proxy));
        }
    }
    if let Some(index) = lower.find("ssl")
        && ["failed", "failure", "error"]
            .iter()
            .any(|term| lower.contains(term))
    {
        return Some((index, via_proxy));
    }
    if matches!(lower.trim(), "400" | "403" | "407")
        || [
            "http",
            "status",
            "bad request",
            "forbidden",
            "proxy",
            "error",
            "\"code\"",
        ]
        .iter()
        .any(|term| lower.contains(term))
    {
        for (index, _) in lower.match_indices('4') {
            let bytes = lower.as_bytes();
            if matches!(bytes.get(index..index + 3), Some(b"400" | b"403" | b"407"))
                && (index == 0 || !bytes[index - 1].is_ascii_digit())
                && !bytes.get(index + 3).is_some_and(u8::is_ascii_digit)
            {
                return Some((index, via_proxy || &bytes[index..index + 3] == b"407"));
            }
        }
    }
    None
}

// A retry footer can bury the actual network error thousands of bytes above the end.
// Scrub the full stream first, then reserve part of the tail for that line.
fn network_diagnostic(raw: &str, limit: usize) -> String {
    let clean = scrub_diagnostic(raw);
    let clean = clean.trim();
    let tail = &clean[clean.ceil_char_boundary(clean.len().saturating_sub(limit))..];
    if limit == 0 || tail.len() == clean.len() {
        return tail.to_owned();
    }
    let cause = clean
        .lines()
        .filter_map(|line| {
            network_failure(line).map(|(offset, via_proxy)| (line, offset, via_proxy))
        })
        .max_by_key(|(_, _, via_proxy)| *via_proxy);
    let Some((line, offset, _)) = cause else {
        return tail.to_owned();
    };
    let size = 512.min(limit);
    let start = line.ceil_char_boundary(offset.saturating_sub(160.min(size / 3)));
    let end = line.floor_char_boundary((start + size).min(line.len()));
    let cause = &line[start..end];
    if tail.contains(cause) {
        return tail.to_owned();
    }
    if cause.len() + 1 >= limit {
        return cause.to_owned();
    }
    let tail_limit = limit - cause.len() - 1;
    let tail = &tail[tail.ceil_char_boundary(tail.len().saturating_sub(tail_limit))..];
    format!("{tail}\n{cause}")
}

// An early CLI error can close stdin before a long prompt fits in the pipe. Drain the
// diagnostic streams and observe its exit status before reporting the incomplete delivery.
async fn deliver_input(mut stdin: impl AsyncWrite + Unpin, input: &[u8]) -> Result<Option<String>> {
    let delivery = async {
        stdin.write_all(input).await?;
        stdin.flush().await
    };
    match delivery.await {
        Ok(()) => Ok(None),
        Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => Ok(Some(format!(
            "agent closed stdin before receiving its input: {e}"
        ))),
        Err(e) => Err(e.into()),
    }
}

// Preserve partial stderr when the timeout or cancellation wins the select. Keep the original
// input cap; redaction needs the complete prefix, including any opening PEM or assignment.
async fn read_stderr(reader: impl AsyncRead + Unpin, bytes: &mut Vec<u8>) -> Result<()> {
    const MAX: usize = 1 << 20;
    reader.take(MAX as u64 + 1).read_to_end(bytes).await?;
    ensure!(bytes.len() <= MAX, "agent stderr exceeded {MAX} bytes");
    Ok(())
}

struct ActivityTracker {
    start: Instant,
    last_activity_ms: AtomicU64,
}

impl ActivityTracker {
    fn new() -> Self {
        Self {
            start: Instant::now(),
            last_activity_ms: AtomicU64::new(0),
        }
    }

    fn mark(&self) {
        let elapsed = self.start.elapsed().as_millis().min(u64::MAX as u128) as u64;
        self.last_activity_ms.store(elapsed, Ordering::Release);
    }

    fn last_activity(&self) -> Instant {
        let ms = self.last_activity_ms.load(Ordering::Acquire);
        self.start + Duration::from_millis(ms)
    }
}

struct ActivityReader<'a, R> {
    inner: R,
    tracker: &'a ActivityTracker,
}

impl<R: AsyncRead + Unpin> AsyncRead for ActivityReader<'_, R> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let before = buf.filled().len();
        let poll = Pin::new(&mut self.inner).poll_read(cx, buf);
        if matches!(poll, Poll::Ready(Ok(()))) && buf.filled().len() > before {
            self.tracker.mark();
        }
        poll
    }
}

async fn wait_for_timeout(
    timeouts: ExecutionTimeouts,
    tracker: &ActivityTracker,
    is_waiting_for_user: Option<&dyn Fn() -> Result<bool>>,
) -> anyhow::Error {
    let mut wall_deadline = tracker.start + timeouts.wall;
    let mut paused_since = None;
    loop {
        let now = Instant::now();
        if let Some(waiting) = is_waiting_for_user {
            match waiting().context("read pending task question") {
                Err(error) => return error,
                Ok(true) => {
                    paused_since.get_or_insert(now);
                    tokio::time::sleep(QUESTION_POLL).await;
                    continue;
                }
                Ok(false) => {}
            }
            if let Some(start) = paused_since.take() {
                wall_deadline += now - start;
                tracker.mark();
            }
        }
        if now >= wall_deadline {
            return anyhow::anyhow!(
                "agent CLI timed out after {:.1}s (wall-time limit)",
                timeouts.wall.as_secs_f32()
            );
        }
        let mut next_check = wall_deadline;
        if let Some(idle) = timeouts.idle {
            let idle_deadline = tracker.last_activity() + idle;
            if now >= idle_deadline {
                return anyhow::anyhow!(
                    "agent CLI timed out after {:.1}s without output (idle limit)",
                    idle.as_secs_f32()
                );
            }
            next_check = next_check.min(idle_deadline);
        }
        if is_waiting_for_user.is_some() {
            next_check = next_check.min(now + QUESTION_POLL);
        }
        tokio::time::sleep_until(next_check).await;
    }
}

async fn read_limited(reader: impl AsyncRead + Unpin, max: usize) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    reader.take(max as u64 + 1).read_to_end(&mut data).await?;
    ensure!(data.len() <= max, "agent output exceeded {max} bytes");
    Ok(data)
}

async fn read_stdout(
    reader: impl AsyncRead + Unpin,
    mut observer: Option<&mut ObserveLine<'_>>,
    mut handler: Option<&mut InteractiveHandler<'_>>,
    mut followups: Option<tokio::sync::mpsc::Sender<Vec<u8>>>,
) -> Result<Vec<u8>> {
    const MAX: usize = 8 << 20;
    if observer.is_none() && handler.is_none() {
        return read_limited(reader, MAX).await;
    }
    let mut reader = BufReader::new(reader.take(MAX as u64 + 1));
    let mut data = Vec::new();
    let mut start = 0;
    let mut tick = tokio::time::interval_at(Instant::now() + QUESTION_POLL, QUESTION_POLL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        // read_until retains partial bytes across a tick, including a final unterminated line.
        let read = tokio::select! {
            biased;
            _ = tick.tick(), if followups.is_some() => {
                tokio::task::yield_now().await;
                None
            }
            count = reader.read_until(b'\n', &mut data) => Some(count?),
        };
        ensure!(data.len() <= MAX, "agent output exceeded {MAX} bytes");
        if read == Some(0) && start == data.len() {
            return Ok(data);
        }
        let event = read.map(|_| &data[start..]);
        if let Some(line) = event {
            if let Some(observe) = observer.as_mut() {
                observe(line)?;
            }
            start = data.len();
        }
        if let Some(handle) = handler.as_mut() {
            match handle(event)? {
                InteractiveAction::Continue => {}
                InteractiveAction::SendFollowUp(input) => {
                    let tx = followups
                        .as_ref()
                        .context("follow-up after final agent result")?;
                    // If the writer encountered a broken pipe it already recorded the delivery
                    // error. Continue draining stdout/stderr for the agent's actual exit reason.
                    let _ = tx.send(input).await;
                }
                InteractiveAction::Finish => followups = None,
            }
        }
    }
}

async fn exchange(
    mut stdin: impl AsyncWrite + Unpin,
    stdout: impl AsyncRead + Unpin,
    input: &[u8],
    observer: Option<&mut ObserveLine<'_>>,
    handler: Option<&mut InteractiveHandler<'_>>,
) -> Result<(Option<String>, Vec<u8>)> {
    let (tx, mut rx) = tokio::sync::mpsc::channel::<Vec<u8>>(1);
    let followups = handler.is_some().then_some(tx);
    let write = async move {
        if let Some(error) = deliver_input(&mut stdin, input).await? {
            return Ok(Some(error));
        }
        while let Some(bytes) = rx.recv().await {
            if let Some(error) = deliver_input(&mut stdin, &bytes).await? {
                return Ok(Some(error));
            }
        }
        Ok(None)
    };
    tokio::try_join!(write, read_stdout(stdout, observer, handler, followups))
}

// An agent can exit with a question outstanding while a grandchild still holds a
// pipe open. Terminate remaining members on that exit, then collect buffered output.
async fn collect_until_exit<T, S>(
    io: impl Future<Output = Result<T>>,
    wait: impl Future<Output = Result<S>>,
    question_hooks: bool,
    close_descendants: impl FnOnce(),
) -> Result<(T, S)> {
    if question_hooks {
        tokio::try_join!(io, async {
            let status = wait.await?;
            close_descendants();
            Ok(status)
        })
    } else {
        Ok((io.await?, wait.await?))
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
    failure_hint_with_proxy(stdout, stderr, proxy_active(None))
}

fn failure_hint_with_proxy(stdout: &[u8], stderr: &[u8], proxy_active: bool) -> &'static str {
    let text = [stdout, stderr].map(|bytes| String::from_utf8_lossy(bytes).to_lowercase());
    let has = |words: &[&str]| text.iter().any(|s| words.iter().any(|w| s.contains(w)));
    if text.iter().any(|s| has_proxy_failure(s, proxy_active)) {
        PROXY_HINT
    } else if has(&[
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
        "insufficient_quota",
        "insufficient organization credit",
        "credit balance is too low",
    ]) {
        "check the configured model provider's billing or credit balance"
    } else if has(&[
        "usage limit",
        "hit your limit",
        "rate_limit_error",
        "at capacity",
        "overloaded",
    ]) {
        "provider is rate-limited or temporarily at capacity"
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
    invoke_with_timeouts(
        cmd,
        cwd,
        input,
        ExecutionTimeouts::wall_only(deadline),
        cancel,
        on_start,
        on_line,
    )
    .await
}

pub async fn invoke_with_timeouts(
    cmd: &mut Command,
    cwd: &Path,
    input: &[u8],
    timeouts: ExecutionTimeouts,
    cancel: &dyn Fn() -> Result<bool>,
    on_start: Option<&dyn Fn(u32) -> Result<()>>,
    on_line: Option<&mut ObserveLine<'_>>,
) -> Result<Vec<u8>> {
    Ok(
        invoke_detailed_with_timeouts(cmd, cwd, input, timeouts, cancel, on_start, on_line)
            .await?
            .stdout,
    )
}

pub async fn invoke_detailed(
    cmd: &mut Command,
    cwd: &Path,
    input: &[u8],
    deadline: Duration,
    cancel: &dyn Fn() -> Result<bool>,
    on_start: Option<&dyn Fn(u32) -> Result<()>>,
    on_line: Option<&mut ObserveLine<'_>>,
) -> Result<InvocationOutcome> {
    invoke_detailed_with_timeouts(
        cmd,
        cwd,
        input,
        ExecutionTimeouts::wall_only(deadline),
        cancel,
        on_start,
        on_line,
    )
    .await
}

pub async fn invoke_detailed_with_timeouts(
    cmd: &mut Command,
    cwd: &Path,
    input: &[u8],
    timeouts: ExecutionTimeouts,
    cancel: &dyn Fn() -> Result<bool>,
    on_start: Option<&dyn Fn(u32) -> Result<()>>,
    on_line: Option<&mut ObserveLine<'_>>,
) -> Result<InvocationOutcome> {
    let outcome =
        collect_with_timeouts(cmd, cwd, input, timeouts, cancel, on_start, on_line).await?;
    outcome.check_result(Ok(()))?;
    Ok(outcome)
}

pub async fn collect_with_timeouts(
    cmd: &mut Command,
    cwd: &Path,
    input: &[u8],
    timeouts: ExecutionTimeouts,
    cancel: &dyn Fn() -> Result<bool>,
    on_start: Option<&dyn Fn(u32) -> Result<()>>,
    on_line: Option<&mut ObserveLine<'_>>,
) -> Result<InvocationOutcome> {
    collect_with_hooks(cmd, cwd, input, timeouts, cancel, on_start, on_line, None).await
}

#[allow(clippy::too_many_arguments)]
pub async fn collect_with_hooks(
    cmd: &mut Command,
    cwd: &Path,
    input: &[u8],
    timeouts: ExecutionTimeouts,
    cancel: &dyn Fn() -> Result<bool>,
    on_start: Option<&dyn Fn(u32) -> Result<()>>,
    on_line: Option<&mut ObserveLine<'_>>,
    is_waiting_for_user: Option<&dyn Fn() -> Result<bool>>,
) -> Result<InvocationOutcome> {
    collect(
        cmd,
        cwd,
        input,
        timeouts,
        cancel,
        on_start,
        on_line,
        is_waiting_for_user,
        None,
    )
    .await
}

/// Keep stdin open until Finish or stdout EOF. Callbacks must return promptly.
/// While an answer is pending, return Continue and check again on timer ticks.
/// Like collect_with_hooks, the outcome retains exit errors for check_result.
#[allow(clippy::too_many_arguments)]
pub async fn invoke_interactive(
    cmd: &mut Command,
    cwd: &Path,
    input: &[u8],
    timeouts: ExecutionTimeouts,
    cancel: &dyn Fn() -> Result<bool>,
    on_start: Option<&dyn Fn(u32) -> Result<()>>,
    on_line: Option<&mut ObserveLine<'_>>,
    is_waiting_for_user: Option<&dyn Fn() -> Result<bool>>,
    on_event: &mut InteractiveHandler<'_>,
) -> Result<InvocationOutcome> {
    collect(
        cmd,
        cwd,
        input,
        timeouts,
        cancel,
        on_start,
        on_line,
        is_waiting_for_user,
        Some(on_event),
    )
    .await
}

#[cfg(unix)]
#[allow(clippy::too_many_arguments)]
async fn collect(
    cmd: &mut Command,
    cwd: &Path,
    input: &[u8],
    timeouts: ExecutionTimeouts,
    cancel: &dyn Fn() -> Result<bool>,
    on_start: Option<&dyn Fn(u32) -> Result<()>>,
    on_line: Option<&mut ObserveLine<'_>>,
    is_waiting_for_user: Option<&dyn Fn() -> Result<bool>>,
    on_event: Option<&mut InteractiveHandler<'_>>,
) -> Result<InvocationOutcome> {
    use nix::{
        sys::signal::{Signal, killpg},
        unistd::Pid,
    };
    use std::process::Stdio;

    check_cancel(cancel)?;

    let proxy_active = proxy_active(Some(cmd));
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
    let stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let tracker = ActivityTracker::new();
    let mut stderr_bytes = Vec::new();
    let question_hooks = on_event.is_some() || is_waiting_for_user.is_some();
    let mut group_closed_at_exit = false;

    let operation = async {
        if let Some(on_start) = on_start {
            on_start(pid).context("record native task process")?;
        }
        let tracked_stdout = ActivityReader {
            inner: stdout,
            tracker: &tracker,
        };
        let tracked_stderr = ActivityReader {
            inner: stderr,
            tracker: &tracker,
        };
        let io = async {
            let (output, ()) = tokio::try_join!(
                exchange(stdin, tracked_stdout, input, on_line, on_event),
                read_stderr(tracked_stderr, &mut stderr_bytes)
            )?;
            Ok(output)
        };
        let ((delivery_error, out), status) = collect_until_exit(
            io,
            async { Ok(child.wait().await?) },
            question_hooks,
            || {
                let _ = killpg(group, Signal::SIGKILL);
                group_closed_at_exit = true;
                #[cfg(target_os = "linux")]
                if let Some(leaf) = &cgroup_leaf {
                    leaf.kill();
                }
            },
        )
        .await?;
        let exit_code = status.code().unwrap_or(1);
        let exit_error = (!status.success()).then(|| {
            format!(
                "agent CLI exited with {status}; {}",
                failure_hint_with_proxy(&out, &stderr_bytes, proxy_active)
            )
        });
        Ok((out, exit_code, exit_error.or(delivery_error)))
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
        result = operation => result,
        error = wait_for_timeout(timeouts, &tracker, is_waiting_for_user) => Err(error),
    };

    #[cfg(target_os = "linux")]
    let (containment, cgroup_cleanup) = if let Some(leaf) = cgroup_leaf {
        (
            ContainmentLevel::StrictCgroupV2,
            Some(leaf.kill_and_drain()),
        )
    } else {
        (ContainmentLevel::BestEffortSession, None)
    };

    #[cfg(target_os = "macos")]
    let containment = ContainmentLevel::StrictKernelGeneration;

    // Once the root was reaped, a stale group ID could be reused while buffered
    // output is being drained. Its descendants were already signalled at exit.
    let signalled = group_closed_at_exit || killpg(group, Signal::SIGKILL).is_ok();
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

    let stderr_tail = network_diagnostic(&String::from_utf8_lossy(&stderr_bytes), DIAGNOSTIC_LIMIT);
    let (stdout, exit_code, exit_error) =
        result.map_err(|e| worker_error(&format!("{e:#}"), "", &stderr_tail, "", proxy_active))?;
    check_cancel(cancel)?;
    Ok(InvocationOutcome {
        stdout,
        stderr: stderr_bytes,
        exit_code,
        stderr_tail,
        exit_error,
        proxy_active,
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

        pub(super) fn kill(&self) {
            let _ = std::fs::write(self.dir.join("cgroup.kill"), b"1\n");
        }

        pub(super) fn kill_and_drain(self) -> CleanupStatus {
            self.kill();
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
            self.kill();
            let _ = std::fs::remove_dir(&self.dir);
        }
    }
}

#[cfg(windows)]
#[allow(clippy::too_many_arguments)]
async fn collect(
    cmd: &mut Command,
    cwd: &Path,
    input: &[u8],
    timeouts: ExecutionTimeouts,
    cancel: &dyn Fn() -> Result<bool>,
    on_start: Option<&dyn Fn(u32) -> Result<()>>,
    on_line: Option<&mut ObserveLine<'_>>,
    is_waiting_for_user: Option<&dyn Fn() -> Result<bool>>,
    on_event: Option<&mut InteractiveHandler<'_>>,
) -> Result<InvocationOutcome> {
    use crate::win_cmd::{
        encode_batch_command_line, encode_msvcrt_command_line, is_batch_script,
        resolve_windows_executable,
    };
    use std::{
        collections::BTreeMap,
        ffi::{OsStr, OsString, c_void},
        io,
        mem::size_of,
        os::windows::{
            ffi::OsStrExt,
            io::{AsRawHandle, FromRawHandle, OwnedHandle},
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
            let mut buf =
                vec![0u8; size_of::<JOBOBJECT_BASIC_PROCESS_ID_LIST>() + 64 * size_of::<usize>()];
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

    struct ProcAttrList {
        buf: Vec<u8>,
    }
    impl ProcAttrList {
        fn new(count: u32) -> Result<Self> {
            let mut size = 0usize;
            unsafe {
                let _ = InitializeProcThreadAttributeList(null_mut(), count, 0, &mut size);
            }
            ensure!(
                size > 0,
                "InitializeProcThreadAttributeList returned zero size"
            );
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
    let proxy_active = proxy_active(Some(cmd));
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

    // Build effective environment map first so executable resolution uses the child's PATH/PATHEXT/SystemRoot.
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

    let path_env = env_map.get("PATH").map(|(_, v)| v.as_os_str());
    let pathext_env = env_map.get("PATHEXT").map(|(_, v)| v.as_os_str());
    let sys_root = env_map
        .get("SYSTEMROOT")
        .map(|(_, v)| std::path::PathBuf::from(v));

    let resolved_program =
        resolve_windows_executable(program, cwd, path_env, pathext_env)?;
    let (app_path, cmd_line) = if is_batch_script(&resolved_program) {
        encode_batch_command_line(sys_root.as_deref(), &resolved_program, &args)?
    } else {
        let prog_str = resolved_program
            .to_str()
            .context("non-UTF8 Windows executable path")?;
        (
            resolved_program.clone(),
            encode_msvcrt_command_line(prog_str, &args)?,
        )
    };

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
    // A successful CreateProcessW gives the caller ownership of both handles.
    let proc_handle = unsafe { OwnedHandle::from_raw_handle(pi.hProcess) };
    let thread_handle = unsafe { OwnedHandle::from_raw_handle(pi.hThread) };
    let pid = pi.dwProcessId;

    // Verify containment fail-closed before resuming instruction 0 (F17).
    let mut in_job = 0i32;
    if unsafe { IsProcessInJob(proc_handle.as_raw_handle(), job.0, &mut in_job) } == 0
        || in_job == 0
    {
        let _ = job.terminate_and_drain(Duration::from_secs(2));
        bail!(
            "refusing to start uncontained Windows process (nested Job hierarchy rejected containment)"
        );
    }

    // Record identity while the child is still suspended at instruction 0.
    let _creation_ticks =
        crate::process_tree::creation_time_from_handle(proc_handle.as_raw_handle())?;
    if let Some(on_start) = on_start
        && let Err(err) = on_start(pid).context("record native task process")
    {
        let _ = job.terminate_and_drain(Duration::from_secs(2));
        let _ = unsafe { WaitForSingleObject(proc_handle.as_raw_handle(), 2_000) };
        return Err(err);
    }

    if unsafe { ResumeThread(thread_handle.as_raw_handle()) } == u32::MAX {
        let err = io::Error::last_os_error();
        let _ = job.terminate_and_drain(Duration::from_secs(2));
        return Err(err).context("ResumeThread failed");
    }
    drop(thread_handle);

    let stdin = tokio::fs::File::from_std(std::fs::File::from(OwnedHandle::from(stdin_tx)));
    let stdout = tokio::fs::File::from_std(std::fs::File::from(OwnedHandle::from(stdout_rx)));
    let stderr = tokio::fs::File::from_std(std::fs::File::from(OwnedHandle::from(stderr_rx)));

    let mut wait_task = tokio::task::spawn_blocking(move || -> Result<u32> {
        let rc = unsafe { WaitForSingleObject(proc_handle.as_raw_handle(), INFINITE) };
        ensure!(rc == WAIT_OBJECT_0, "WaitForSingleObject failed ({rc})");
        let mut code = 1u32;
        if unsafe { GetExitCodeProcess(proc_handle.as_raw_handle(), &mut code) } == 0 {
            return Err(io::Error::last_os_error()).context("GetExitCodeProcess failed");
        }
        Ok(code)
    });

    let tracker = ActivityTracker::new();
    let mut stderr_bytes = Vec::new();
    let operation = async {
        let tracked_stdout = ActivityReader {
            inner: stdout,
            tracker: &tracker,
        };
        let tracked_stderr = ActivityReader {
            inner: stderr,
            tracker: &tracker,
        };
        let question_hooks = on_event.is_some() || is_waiting_for_user.is_some();
        let io = async {
            let (output, ()) = tokio::try_join!(
                exchange(stdin, tracked_stdout, input, on_line, on_event),
                read_stderr(tracked_stderr, &mut stderr_bytes)
            )?;
            Ok(output)
        };
        let wait = async {
            (&mut wait_task)
                .await
                .context("join Windows process waiter")?
        };
        let ((delivery_error, out), exit_code) =
            collect_until_exit(io, wait, question_hooks, || unsafe {
                let _ = TerminateJobObject(job.0, 1);
            })
            .await?;
        let exit_error = (exit_code != 0).then(|| {
            format!(
                "agent CLI exited with code {exit_code}; {}",
                failure_hint_with_proxy(&out, &stderr_bytes, proxy_active)
            )
        });
        Ok((out, exit_code as i32, exit_error.or(delivery_error)))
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
        result = operation => result,
        error = wait_for_timeout(timeouts, &tracker, is_waiting_for_user) => Err(error),
    };

    let cleanup = job.terminate_and_drain(Duration::from_secs(2));
    if !wait_task.is_finished() {
        let _ = tokio::time::timeout(Duration::from_secs(2), wait_task).await;
    }
    let stderr_tail = network_diagnostic(&String::from_utf8_lossy(&stderr_bytes), DIAGNOSTIC_LIMIT);
    let (stdout, exit_code, exit_error) =
        result.map_err(|e| worker_error(&format!("{e:#}"), "", &stderr_tail, "", proxy_active))?;
    check_cancel(cancel)?;
    Ok(InvocationOutcome {
        stdout,
        stderr: stderr_bytes,
        exit_code,
        stderr_tail,
        exit_error,
        proxy_active,
        containment: ContainmentLevel::StrictJobObject,
        cleanup,
    })
}

#[cfg(test)]
mod question_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn network_errors_keep_the_cause_after_scrubbing_and_add_a_settings_hint() {
        for cause in [
            "Proxy connection failed",
            "HTTP CONNECT failed",
            "Direct IP access is not allowed",
            "HTTP 400",
            "HTTP/1.1 403 Forbidden",
            "HTTP 407",
            "connection refused",
            "TLS handshake failed",
            "DNS lookup error",
        ] {
            let raw = format!(
                "proxy socks5h://private-user:sk-private@proxy.test:1080: {cause}\n{}",
                "reconnecting…\n".repeat(400)
            );
            let captured = network_diagnostic(&raw, DIAGNOSTIC_LIMIT);
            for (stderr, report) in [
                (captured.as_str(), "stream disconnected"),
                ("", captured.as_str()),
            ] {
                let error =
                    worker_error("agent CLI result failed", report, stderr, "", false).to_string();
                assert!(
                    error.len() <= DIAGNOSTIC_LIMIT && !error.contains("private"),
                    "{error}"
                );
                assert!(
                    error.contains(PROXY_HINT) && error.contains(cause),
                    "{error}"
                );
            }
        }
        assert!(
            !worker_error("invalid CLI result", "", "usage error", "", false)
                .to_string()
                .contains(PROXY_HINT)
        );
        for cause in [
            "HTTP 403",
            "connection refused",
            "TLS handshake failed",
            "DNS lookup error",
        ] {
            let stderr = format!("{cause}\n{}", "retrying\n".repeat(190));
            let report = "turn.failed without further information ".repeat(60);
            let error = worker_error("failed", &report, &stderr, "", false).to_string();
            assert!(
                error.contains(cause) && !error.contains(PROXY_HINT),
                "{error}"
            );
        }
    }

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
        for message in [
            "You've hit your limit",
            "usage limit reached",
            "rate_limit_error",
            "overloaded_error",
        ] {
            assert_eq!(
                failure_hint(message.as_bytes(), b""),
                "provider is rate-limited or temporarily at capacity"
            );
        }
        assert_eq!(
            failure_hint(b"rate_limit_error: insufficient_quota", b""),
            "check the configured model provider's billing or credit balance"
        );
        for cause in [
            "workspace routing discovery failed",
            "error sending request",
            "failed to connect",
            "TLS certificate error",
            "DNS error",
            "400",
            "403",
            "407",
        ] {
            assert_eq!(
                failure_hint_with_proxy(cause.as_bytes(), b"", true),
                PROXY_HINT,
                "{cause}"
            );
            assert_eq!(
                failure_hint_with_proxy(b"", cause.as_bytes(), true),
                PROXY_HINT,
                "{cause}"
            );
        }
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

    #[cfg(unix)]
    #[test]
    fn continuous_output_exceeding_idle_completes_within_wall_cap() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;

        // Emits 6 lines spaced 80ms apart (~480ms total), exceeding idle=220ms while under wall=3s.
        let mut cmd = Command::new("/bin/sh");
        cmd.args([
            "-c",
            "for i in 1 2 3 4 5 6; do printf 'tick-%s\\n' \"$i\"; sleep 0.08; done",
        ]);
        let mut observed = Vec::new();
        let output = runtime.block_on(invoke_with_timeouts(
            &mut cmd,
            tmp.path(),
            b"",
            ExecutionTimeouts {
                idle: Some(Duration::from_millis(220)),
                wall: Duration::from_secs(3),
            },
            &|| Ok(false),
            None,
            Some(&mut |line| {
                observed.push(String::from_utf8_lossy(line).trim().to_owned());
                Ok(())
            }),
        ))?;
        assert_eq!(observed.len(), 6);
        assert!(String::from_utf8_lossy(&output).contains("tick-6"));

        // Stderr-only output also refreshes last_activity.
        let mut stderr_cmd = Command::new("/bin/sh");
        stderr_cmd.args([
            "-c",
            "for i in 1 2 3 4 5; do printf 'err-%s\\n' \"$i\" >&2; sleep 0.08; done; printf 'ok\\n'",
        ]);
        let stderr_out = runtime.block_on(invoke_with_timeouts(
            &mut stderr_cmd,
            tmp.path(),
            b"",
            ExecutionTimeouts {
                idle: Some(Duration::from_millis(220)),
                wall: Duration::from_secs(3),
            },
            &|| Ok(false),
            None,
            None,
        ))?;
        assert_eq!(String::from_utf8_lossy(&stderr_out).trim(), "ok");
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn silent_process_hits_idle_timeout_and_kills_process_tree() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;

        let mut cmd = Command::new("/bin/sh");
        cmd.args([
            "-c",
            "(sleep 0.7; touch survived-idle) & printf 'started\\n'; printf 'Bearer private-idle\\nwaiting for service\\n' >&2; sleep 5",
        ]);
        let start = std::time::Instant::now();
        let err = runtime
            .block_on(invoke_with_timeouts(
                &mut cmd,
                tmp.path(),
                b"",
                ExecutionTimeouts {
                    idle: Some(Duration::from_millis(200)),
                    wall: Duration::from_secs(5),
                },
                &|| Ok(false),
                None,
                None,
            ))
            .unwrap_err();
        let msg = format!("{err:#}");
        assert!(msg.contains("without output (idle limit)"), "got: {msg}");
        assert!(msg.contains("waiting for service") && !msg.contains("private-idle"));
        assert!(start.elapsed() < Duration::from_secs(2));
        std::thread::sleep(Duration::from_millis(800));
        assert!(!tmp.path().join("survived-idle").exists());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn noisy_process_hits_wall_timeout_and_kills_process_tree() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;

        let mut cmd = Command::new("/bin/sh");
        cmd.args([
            "-c",
            "(sleep 0.9; touch survived-wall) & while true; do printf 'busy\\n'; sleep 0.05; done",
        ]);
        let start = std::time::Instant::now();
        let err = runtime
            .block_on(invoke_with_timeouts(
                &mut cmd,
                tmp.path(),
                b"",
                ExecutionTimeouts {
                    idle: Some(Duration::from_millis(250)),
                    wall: Duration::from_millis(400),
                },
                &|| Ok(false),
                None,
                None,
            ))
            .unwrap_err();
        let msg = format!("{err:#}");
        assert!(msg.contains("(wall-time limit)"), "got: {msg}");
        assert!(start.elapsed() < Duration::from_secs(2));
        std::thread::sleep(Duration::from_millis(1000));
        assert!(!tmp.path().join("survived-wall").exists());
        Ok(())
    }
}
