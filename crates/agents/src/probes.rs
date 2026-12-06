use crate::discovery::{desktop_app, desktop_app_version_async, executable_with_source};
use anyhow::Result;
use qiao_protocol::redaction::scrub_diagnostic;
use serde::Serialize;
use std::{
    collections::HashSet,
    io,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::Command,
    task::JoinSet,
    time::timeout,
};

const VERSION_BYTES: usize = 8 * 1024;
const VERSION_TIMEOUT: Duration = Duration::from_secs(3);
const AUTH_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Serialize)]
pub struct ProbedAgent {
    pub id: &'static str,
    pub kind: &'static str,
    pub executable: Option<PathBuf>,
    pub executable_source: Option<&'static str>,
    pub cli_version: Option<String>,
    pub desktop_app: Option<PathBuf>,
    pub desktop_version: Option<String>,
    pub auth: &'static str,
    pub min_version: Option<&'static str>,
    pub version_supported: bool,
    pub mcp_host: Option<&'static str>,
}

/// Use only the first nonempty line. A CLI may also print build paths or notices.
pub fn parse_cli_version(bytes: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(bytes);
    let line = text.lines().map(str::trim).find(|line| !line.is_empty())?;
    let clean = scrub_diagnostic(line);
    let line = clean.trim();
    let bytes = line.as_bytes();
    let digits = |start: usize| {
        start
            + bytes[start..]
                .iter()
                .take_while(|b| b.is_ascii_digit())
                .count()
    };
    let mut i = 0;
    while i < bytes.len() {
        if !bytes[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        let start = i;
        i = digits(i);
        if bytes.get(i) != Some(&b'.') || !bytes.get(i + 1).is_some_and(u8::is_ascii_digit) {
            continue;
        }
        i = digits(i + 1);
        if bytes.get(i) == Some(&b'.') && bytes.get(i + 1).is_some_and(u8::is_ascii_digit) {
            i = digits(i + 1);
        }
        if bytes.get(i) == Some(&b'-') {
            let suffix = bytes[i + 1..]
                .iter()
                .take_while(|&&c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
                .count();
            if suffix > 0 {
                i += 1 + suffix;
            }
        }
        return Some(line[start..i].to_owned());
    }
    (!line.is_empty()).then(|| line.chars().take(48).collect())
}

fn agy_version_check(version: &str) -> Option<bool> {
    let mut components = version
        .trim_start()
        .split(|c: char| !c.is_ascii_digit() && c != '.')
        .next()?
        .split('.');
    let mut numbers = [0u64; 3];
    for number in &mut numbers {
        *number = components.next()?.parse().ok()?;
    }
    Some(numbers >= [1, 5, 18])
}

pub fn agy_version_supported(version: &str) -> bool {
    agy_version_check(version) == Some(true)
}

// The shared byte limit covers both pipes. Dropping the readers at the limit
// also prevents a verbose child from blocking forever on a full pipe.
async fn read_version_output(
    mut stdout: impl AsyncRead + Unpin,
    mut stderr: impl AsyncRead + Unpin,
) -> io::Result<(Vec<u8>, Vec<u8>)> {
    let (mut output, mut errors) = (Vec::new(), Vec::new());
    let (mut out_buf, mut err_buf) = ([0u8; 1024], [0u8; 1024]);
    let (mut out_open, mut err_open) = (true, true);
    while out_open || err_open {
        let limit = (VERSION_BYTES - output.len() - errors.len()).min(out_buf.len());
        if limit == 0 {
            break;
        }
        tokio::select! {
            biased;
            n = stdout.read(&mut out_buf[..limit]), if out_open => {
                let n = n?;
                out_open = n != 0;
                output.extend_from_slice(&out_buf[..n]);
            },
            n = stderr.read(&mut err_buf[..limit]), if err_open => {
                let n = n?;
                err_open = n != 0;
                errors.extend_from_slice(&err_buf[..n]);
            },
        }
    }
    Ok((output, errors))
}

async fn cli_version(binary: &Path, deadline: Duration) -> Option<String> {
    timeout(deadline, async {
        let mut child = Command::new(binary)
            .arg("--version")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .ok()?;
        let (output, errors) = read_version_output(child.stdout.take()?, child.stderr.take()?)
            .await
            .ok()?;
        if !child.wait().await.ok()?.success() {
            return None;
        }
        parse_cli_version(&output).or_else(|| parse_cli_version(&errors))
    })
    .await
    .ok()
    .flatten()
}

pub(super) async fn auth_status(
    binary: &Path,
    args: [&str; 2],
    deadline: Duration,
) -> &'static str {
    // Status output can include account details. Only the exit code is used.
    let mut command = Command::new(binary);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    match timeout(deadline, command.status()).await {
        Ok(Ok(status)) if status.success() => "authenticated",
        Ok(Ok(status)) if status.code() == Some(1) => "not_authenticated",
        Ok(_) => "probe_failed",
        Err(_) => "timed_out",
    }
}

impl ProbedAgent {
    fn discover(id: &'static str, kind: &'static str, mcp_host: Option<&'static str>) -> Self {
        let (executable, executable_source) = executable_with_source(id).unzip();
        let auth = match (id, executable.is_some()) {
            ("codex" | "claude" | "agy-cli", false) => "unavailable",
            ("agy" | "agy-cli", _) => "host_managed",
            ("codex" | "claude", true) => "not_checked",
            _ => "not_applicable",
        };
        Self {
            id,
            kind,
            executable,
            executable_source,
            cli_version: None,
            desktop_app: desktop_app(id),
            desktop_version: None,
            auth,
            min_version: (id == "agy-cli").then_some("1.5.18"),
            version_supported: true,
            mcp_host,
        }
    }
}

/// Collect local CLI, desktop, and optional login evidence. Catalog order is stable.
pub fn probe_environment(check_auth: bool) -> Result<Vec<ProbedAgent>> {
    let hosts = [
        ("agy", "agy"),
        ("cursor", "cursor"),
        ("claude-desktop", "claude-desktop"),
        ("codex-mcp", "codex"),
    ];
    let discovery_only = [
        "aider",
        "gemini-cli",
        "opencode",
        "cursor-cli",
        "deepseek-harness",
        "hermes",
        "grok",
        "pi",
        "deveco-code",
    ];
    let mut agents: Vec<_> = qiao_protocol::NATIVE_AGENT_IDS
        .into_iter()
        .map(|id| ProbedAgent::discover(id, "native", None))
        .chain(
            hosts
                .into_iter()
                .map(|(id, host)| ProbedAgent::discover(id, "mcp_host", Some(host))),
        )
        .chain(
            discovery_only
                .into_iter()
                .map(|id| ProbedAgent::discover(id, "discovery_only", None)),
        )
        .collect();
    run_probe_runtime(probe_agents(&mut agents, check_auth))??;
    Ok(agents)
}

/// Synchronous diagnostic entry points can also be called by a Tokio-based host.
pub(crate) fn run_probe_runtime<T: Send>(probe: impl Future<Output = T> + Send) -> Result<T> {
    let run = || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        Ok(runtime.block_on(probe))
    };
    if tokio::runtime::Handle::try_current().is_ok() {
        std::thread::scope(|scope| {
            std::thread::Builder::new()
                .spawn_scoped(scope, run)?
                .join()
                .map_err(|_| anyhow::anyhow!("agent probe thread panicked"))?
        })
    } else {
        run()
    }
}

enum ProbeResult {
    Cli(PathBuf, Option<String>),
    Desktop(PathBuf, Option<String>),
    Auth(&'static str, &'static str),
}

async fn probe_agents(agents: &mut [ProbedAgent], check_auth: bool) -> Result<()> {
    let mut jobs = JoinSet::new();
    let mut binaries = HashSet::new();
    let mut bundles = HashSet::new();
    for agent in agents.iter() {
        if let Some(binary) = &agent.executable {
            if binaries.insert(binary) {
                let binary = binary.clone();
                jobs.spawn(async move {
                    let version = cli_version(&binary, VERSION_TIMEOUT).await;
                    ProbeResult::Cli(binary, version)
                });
            }
            let args = match agent.id {
                "codex" => Some(["login", "status"]),
                "claude" => Some(["auth", "status"]),
                _ => None,
            };
            if check_auth && let Some(args) = args {
                let binary = binary.clone();
                let id = agent.id;
                jobs.spawn(async move {
                    ProbeResult::Auth(id, auth_status(&binary, args, AUTH_TIMEOUT).await)
                });
            }
        }
        if let Some(bundle) = &agent.desktop_app
            && bundles.insert(bundle)
        {
            let bundle = bundle.clone();
            jobs.spawn(async move {
                let version = desktop_app_version_async(&bundle).await;
                ProbeResult::Desktop(bundle, version)
            });
        }
    }
    while let Some(result) = jobs.join_next().await {
        match result? {
            ProbeResult::Cli(path, version) => {
                for agent in agents
                    .iter_mut()
                    .filter(|a| a.executable.as_ref() == Some(&path))
                {
                    agent.cli_version.clone_from(&version);
                    if agent.id == "agy-cli" {
                        agent.version_supported =
                            version.as_deref().and_then(agy_version_check) != Some(false);
                    }
                }
            }
            ProbeResult::Desktop(path, version) => {
                for agent in agents
                    .iter_mut()
                    .filter(|a| a.desktop_app.as_ref() == Some(&path))
                {
                    agent.desktop_version.clone_from(&version);
                }
            }
            ProbeResult::Auth(id, status) => {
                if let Some(agent) = agents.iter_mut().find(|a| a.id == id) {
                    agent.auth = status;
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn sync_diagnostics_can_be_called_from_a_tokio_host() -> Result<()> {
        assert_eq!(run_probe_runtime(async { 7 })?, 7);
        Ok(())
    }

    #[test]
    fn parses_first_version_on_first_nonempty_line() {
        for (line, expected) in [
            (
                "\r\n   \ncodex-cli 0.173.0-alpha.4.1\n2026.12",
                "0.173.0-alpha.4.1",
            ),
            ("2.1.331 (Claude Code)", "2.1.331"),
            ("1.5.23", "1.5.23"),
            ("version v2.1.331 (build V8.22)", "2.1.331"),
            ("V7.15-devel_rc-1", "7.15-devel_rc-1"),
            ("build 35 using 1.24", "1.24"),
            (" edge channel \n2.3.4", "edge channel"),
        ] {
            assert_eq!(
                parse_cli_version(line.as_bytes()).as_deref(),
                Some(expected)
            );
        }
        assert_eq!(parse_cli_version(b"\r\n\t "), None);
        assert_eq!(parse_cli_version(b"\x00"), None);
    }

    #[test]
    fn scrubs_fallback_and_limits_unicode_by_characters() {
        let line = format!("Bearer private-value {}", "长".repeat(80));
        let version = parse_cli_version(line.as_bytes()).unwrap();
        assert!(version.contains("[REDACTED:"));
        assert!(!version.contains("private-value"));
        assert_eq!(version.chars().count(), 48);
    }

    #[test]
    fn minimum_agy_version_uses_numeric_release_components() {
        for old in ["1.5.17", "1.4.99", "0.11.21", "1.5", "unavailable", "1.5.x"] {
            assert!(!agy_version_supported(old), "{old}");
        }
        for recent in [
            "1.5.18",
            "1.5.23",
            "1.5.23-rc.1",
            "1.5.18+build.1",
            "1.5.18 (AGY)",
            "1.10.0",
            "2.0.0",
        ] {
            assert!(agy_version_supported(recent), "{recent}");
        }
    }

    #[tokio::test]
    async fn version_output_limit_is_shared_by_both_pipes() {
        let stdout = vec![b'a'; 3000];
        let stderr = vec![b'b'; VERSION_BYTES];
        let (out, err) = read_version_output(stdout.as_slice(), stderr.as_slice())
            .await
            .unwrap();
        assert_eq!(out, stdout);
        assert_eq!(err, stderr[..VERSION_BYTES - out.len()]);
    }

    #[cfg(unix)]
    fn script(binary: &Path, body: &str) -> io::Result<()> {
        use std::{fs, os::unix::fs::PermissionsExt};
        fs::write(binary, format!("#!/bin/sh\n{body}\n"))?;
        fs::set_permissions(binary, fs::Permissions::from_mode(0o700))
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn empty_failed_and_timed_out_commands_never_supply_a_version() -> Result<()> {
        let root = tempfile::tempdir()?;
        let binary = root.path().join("agent");
        assert_eq!(cli_version(&binary, VERSION_TIMEOUT).await, None);
        assert_eq!(
            auth_status(&binary, ["auth", "status"], AUTH_TIMEOUT).await,
            "probe_failed"
        );
        for body in ["exit 0", "echo 8.3.1 >&2; exit 1"] {
            script(&binary, body)?;
            assert_eq!(cli_version(&binary, VERSION_TIMEOUT).await, None);
        }
        script(&binary, "echo v1.2.3 >&2")?;
        assert_eq!(
            cli_version(&binary, VERSION_TIMEOUT).await.as_deref(),
            Some("1.2.3")
        );
        script(&binary, "exec /bin/sleep 10")?;
        let short = Duration::from_millis(30);
        assert_eq!(cli_version(&binary, short).await, None);
        assert_eq!(
            auth_status(&binary, ["login", "status"], short).await,
            "timed_out"
        );
        Ok(())
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn alias_versions_run_once_and_auth_checks_use_only_exit_codes() -> Result<()> {
        let root = tempfile::tempdir()?;
        let binary = root.path().join("agent");
        script(
            &binary,
            r#"
case "$*" in
    --version) echo version >> "$0.log"; echo 1.5.17 ;;
    "login status"|"auth status")
        test /dev/fd/0 -ef /dev/null && test /dev/fd/1 -ef /dev/null &&
            test /dev/fd/2 -ef /dev/null || exit 2
        echo "$*" >> "$0.log"
        # Both checks must be in flight before either may return.
        if test "$1" = login; then peer=auth; else peer=login; fi
        : > "$0.$1"
        while test ! -f "$0.$peer"; do /bin/sleep 0.02; done
        echo private-account-information
        echo private-token >&2
        test "$1" = login ;;
    *) exit 3 ;;
esac
"#,
        )?;
        let mut agents: Vec<_> = [
            ("agy-cli", "native", None),
            ("agy", "mcp_host", Some("agy")),
            ("codex", "native", None),
            ("codex-mcp", "mcp_host", Some("codex")),
            ("claude", "native", None),
        ]
        .into_iter()
        .map(|(id, kind, mcp_host)| {
            let mut agent = ProbedAgent::discover(id, kind, mcp_host);
            agent.executable = Some(binary.clone());
            agent.desktop_app = None;
            agent
        })
        .collect();
        probe_agents(&mut agents, false).await?;
        let log = root.path().join("agent.log");
        assert_eq!(std::fs::read_to_string(&log)?, "version\n");
        for agent in &agents {
            assert_eq!(agent.cli_version.as_deref(), Some("1.5.17"));
            assert_eq!(agent.version_supported, agent.id != "agy-cli");
        }
        std::fs::remove_file(&log)?;
        probe_agents(&mut agents, true).await?;
        let calls = std::fs::read_to_string(&log)?;
        let mut calls: Vec<_> = calls.lines().collect();
        calls.sort_unstable();
        assert_eq!(calls, ["auth status", "login status", "version"]);
        assert_eq!(agents[2].auth, "authenticated");
        assert_eq!(agents[4].auth, "not_authenticated");
        assert!(!serde_json::to_string(&agents)?.contains("private-"));
        script(&binary, "echo unstable")?;
        probe_agents(&mut agents, false).await?;
        assert!(agents[0].version_supported);
        Ok(())
    }
}
