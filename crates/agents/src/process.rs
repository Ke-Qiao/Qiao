use anyhow::{Context, Result, bail, ensure};
use nix::{
    sys::signal::{Signal, killpg},
    unistd::Pid,
};
use std::{path::Path, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    process::Command,
    time::timeout,
};

async fn read_limited(reader: impl AsyncRead + Unpin, max: usize) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    reader.take(max as u64 + 1).read_to_end(&mut data).await?;
    ensure!(data.len() <= max, "agent output exceeded {max} bytes");
    Ok(data)
}

pub(crate) async fn invoke(
    cmd: &mut Command,
    cwd: &Path,
    input: &[u8],
    deadline: Duration,
) -> Result<Vec<u8>> {
    cmd.current_dir(cwd)
        .process_group(0)
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().context("could not launch agent CLI")?;
    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let operation = async {
        let write = async move {
            stdin.write_all(input).await?;
            drop(stdin);
            Ok::<(), anyhow::Error>(())
        };
        let (_, out, err) = tokio::try_join!(
            write,
            read_limited(stdout, 8 << 20),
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
    let result = match timeout(deadline, operation).await {
        Ok(result) => result,
        Err(_) => Err(anyhow::anyhow!(
            "agent CLI timed out after {:.1}s",
            deadline.as_secs_f32()
        )),
    };
    if result.is_err()
        && let Some(pid) = child.id()
    {
        // CLI helpers can inherit our pipes even when their parent has already exited.
        // Adapted from hcom's Unix kill_child_group. License in docs/upstream.md.
        let group_killed =
            i32::try_from(pid).is_ok_and(|id| killpg(Pid::from_raw(id), Signal::SIGKILL).is_ok());
        if !group_killed {
            let _ = child.start_kill();
        }
        let _ = child.wait().await;
    }
    result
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
            ))
            .unwrap_err();
        assert!(err.to_string().contains("timed out"));
        assert!(start.elapsed() < Duration::from_secs(4));
    }
}
