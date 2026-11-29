//! Cross-platform agent CLI execution wrapper delegating process-tree containment
//! to `qiao_sys::supervisor` (Windows Job Object / Linux cgroup or session / macOS PGID).

use anyhow::Result;
use std::{path::Path, time::Duration};
use tokio::process::Command;

pub(super) use qiao_sys::supervisor::ObserveLine;
pub(crate) use qiao_sys::supervisor::check_cancel;

pub(crate) async fn invoke(
    cmd: &mut Command,
    cwd: &Path,
    input: &[u8],
    deadline: Duration,
    cancel: &dyn Fn() -> Result<bool>,
    on_start: Option<&dyn Fn(u32) -> Result<()>>,
    on_line: Option<&mut ObserveLine<'_>>,
) -> Result<Vec<u8>> {
    qiao_sys::supervisor::invoke(cmd, cwd, input, deadline, cancel, on_start, on_line).await
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use anyhow::ensure;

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
