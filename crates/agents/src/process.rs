use anyhow::{Context, Result, bail, ensure};
use nix::{
    sys::signal::{Signal, killpg},
    unistd::Pid,
};
use std::{path::Path, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader},
    process::Command,
    time::timeout,
};

async fn read_limited(reader: impl AsyncRead + Unpin, max: usize) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    reader.take(max as u64 + 1).read_to_end(&mut data).await?;
    ensure!(data.len() <= max, "agent output exceeded {max} bytes");
    Ok(data)
}

pub(super) type ObserveLine<'a> = dyn FnMut(&[u8]) -> Result<()> + 'a;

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

pub(crate) fn check_cancel(cancel: &dyn Fn() -> Result<bool>) -> Result<()> {
    ensure!(
        !cancel().context("read task cancellation state")?,
        "task cancelled"
    );
    Ok(())
}

pub(crate) async fn invoke(
    cmd: &mut Command,
    cwd: &Path,
    input: &[u8],
    deadline: Duration,
    cancel: &dyn Fn() -> Result<bool>,
    on_start: Option<&dyn Fn(u32) -> Result<()>>,
    on_line: Option<&mut ObserveLine<'_>>,
) -> Result<Vec<u8>> {
    check_cancel(cancel)?;
    // A native task starts its own session on Linux, so recovery can rule out
    // processes in pre-existing sessions even after the original parent dies.
    #[cfg(target_os = "linux")]
    if on_start.is_some() {
        // setsid is async-signal-safe and also makes the task its process-group leader.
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
            // Print mode can put authentication errors in a JSON result on stdout.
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
    // Stop helpers even if the CLI exited first and they closed their own pipes.
    // Adapted from hcom's Unix kill_child_group. License in docs/upstream.md.
    let signalled = killpg(group, Signal::SIGKILL).is_ok();
    if child.id().is_some() {
        if !signalled {
            let _ = child.start_kill();
        }
        child.wait().await.context("reap agent CLI")?;
    }
    let output = result?;
    check_cancel(cancel)?;
    Ok(output)
}

fn failure_hint(stdout: &[u8], stderr: &[u8]) -> &'static str {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn print_mode_login_failure_has_a_redacted_hint() {
        assert_eq!(
            failure_hint(br#"{"result":"Not logged in. Please run /login"}"#, b""),
            "check the CLI sign-in"
        );
    }

    #[test]
    fn provider_billing_errors_give_a_hint_without_repeating_account_details() {
        assert_eq!(
            failure_hint(
                b"",
                b"API Error: 402 - insufficient organization credit balance (private account)"
            ),
            "check the configured model provider's billing or credit balance"
        );
    }

    #[test]
    fn cancellation_read_failure_stops_worker_and_pre_cancelled_never_spawns() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", "(sleep 0.7; touch survived) & touch started; sleep 2"]);
        let run = |cmd: &mut Command, cancel: &dyn Fn() -> Result<bool>| {
            runtime.block_on(invoke(
                cmd,
                tmp.path(),
                b"",
                Duration::from_secs(3),
                cancel,
                None,
                None,
            ))
        };
        assert!(run(&mut cmd, &|| Ok(true)).is_err());
        assert!(!tmp.path().join("started").exists());
        let err = run(&mut cmd, &|| {
            ensure!(!tmp.path().join("started").exists(), "cannot read receipt");
            Ok(false)
        })
        .unwrap_err();
        assert!(format!("{err:#}").contains("cannot read receipt"));
        std::thread::sleep(Duration::from_millis(800));
        assert!(!tmp.path().join("survived").exists());
        Ok(())
    }

    #[test]
    fn rejected_start_reaps_the_cli_without_delivering_the_prompt() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let mut cmd = Command::new("/bin/sh");
        cmd.args([
            "-c",
            "if read -r message; then printf '%s' \"$message\" > delivered; fi",
        ]);
        let reported = std::cell::Cell::new(None);
        let error = runtime
            .block_on(invoke(
                &mut cmd,
                tmp.path(),
                b"private instruction\n",
                Duration::from_secs(3),
                &|| Ok(false),
                Some(&|pid| {
                    let pid = Pid::from_raw(pid as i32);
                    assert_eq!(nix::unistd::getpgid(Some(pid))?, pid);
                    reported.set(Some(pid));
                    bail!("cannot save PID")
                }),
                None,
            ))
            .unwrap_err();
        assert!(format!("{error:#}").contains("cannot save PID"));
        assert_eq!(
            nix::sys::signal::kill(reported.get().unwrap(), None),
            Err(nix::errno::Errno::ESRCH)
        );
        assert!(!tmp.path().join("delivered").exists());
        Ok(())
    }

    #[test]
    fn timeout_closes_pipes_inherited_by_a_grandchild() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "sleep 10 & exit 0"]);
        let start = std::time::Instant::now();
        let err = runtime
            .block_on(invoke(
                &mut command,
                Path::new("/"),
                b"",
                Duration::from_millis(150),
                &|| Ok(false),
                None,
                None,
            ))
            .unwrap_err();
        assert!(err.to_string().contains("timed out"));
        assert!(start.elapsed() < Duration::from_secs(4));
    }
}
