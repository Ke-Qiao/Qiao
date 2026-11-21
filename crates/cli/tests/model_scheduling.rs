//! A model decision or retry can arrive while a different native process is still working.
#[path = "support/control.rs"]
mod control;

use anyhow::{Result, ensure};
use qiao_core::{Inbox, retry::ModelChoice};
use serde_json::json;
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::Command,
    thread,
    time::{Duration, Instant},
};

fn script(path: &Path, code: &str) -> Result<()> {
    fs::write(path, code)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

fn wait_for(mut ready: impl FnMut() -> Result<bool>) -> Result<()> {
    let until = Instant::now() + Duration::from_secs(8);
    while !ready()? {
        ensure!(Instant::now() < until, "timed out waiting for worker");
        thread::sleep(Duration::from_millis(25));
    }
    Ok(())
}

#[test]
fn failed_run_can_start_an_independent_worker_after_a_late_choice() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let repo = control::project(root)?;
    let db = root.join("run");
    let trees = root.join("trees");
    let worker = root.join("worker");
    script(
        &worker,
        r#"#!/bin/sh
set -eu
case "$1" in
  mcp) echo '[]';;
  -p) echo claude >> "$CALLS"; exit 1;;
  exec) echo codex >> "$CALLS"; cat >/dev/null; echo accepted > good
        echo '{"type":"item.completed","item":{"type":"agent_message","text":"good branch"}}'
        echo '{"type":"turn.completed"}';;
  *) exit 2;;
esac
"#,
    )?;
    let ids = control::request(
        &db,
        json!({"op":"submit","project":repo,"request":"two branches","pipeline":{"nodes":[
            {"id":"bad","agent":"claude","instruction":"fails"},
            {"id":"good","agent":"codex","instruction":"runs independently"},
            {"id":"downstream","agent":"codex","instruction":"requires failed branch","needs":["bad"]},
            {"id":"test","agent":"integrator","instruction":"combine","needs":["good","downstream"]}
        ]}}),
    )?;
    let id = |name: &str| ids[name].as_i64().unwrap();
    let mut inbox = Inbox::open(&db)?;
    inbox.set_model_policy(true)?;
    inbox.select_model(id("bad"), 1, None)?;
    inbox.select_model(id("downstream"), 1, None)?;
    let calls = root.join("calls");
    let cli = |action: &str| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_qiao"));
        cmd.arg("--db")
            .arg(&db)
            .arg(action)
            .env("QIAO_CODEX_BIN", &worker)
            .env("QIAO_CLAUDE_BIN", &worker)
            .env("CALLS", &calls);
        cmd
    };
    let run = |action: &str| {
        cli(action)
            .arg("--project")
            .arg(&repo)
            .arg("--work-dir")
            .arg(&trees)
            .args(["--", "/usr/bin/true"])
            .output()
    };
    assert!(!run("drive")?.status.success());
    assert_eq!(inbox.get(id("good"))?.status, "queued");
    assert_eq!(inbox.get(id("downstream"))?.status, "blocked");
    let failure = inbox.get(id("bad"))?.result;
    let without_choice = run("start")?;
    assert!(!without_choice.status.success());
    assert!(String::from_utf8_lossy(&without_choice.stderr).contains("(claude) failed"));

    inbox.select_model(id("good"), 1, None)?;
    let started = run("start")?;
    ensure!(
        started.status.success(),
        "{}",
        String::from_utf8_lossy(&started.stderr)
    );
    wait_for(|| {
        let state: serde_json::Value = serde_json::from_slice(&cli("driver").output()?.stdout)?;
        Ok(state["state"] == "failed")
    })?;
    assert_eq!(inbox.get(id("good"))?.status, "completed");
    assert_eq!(inbox.get(id("bad"))?.result, failure);
    assert_eq!(inbox.attempts(id("bad"))?.len(), 1);
    assert_eq!(inbox.attempts(id("good"))?.len(), 1);
    assert_eq!(inbox.get(id("downstream"))?.status, "blocked");
    assert_eq!(inbox.get(id("test"))?.status, "blocked");
    assert!(!run("start")?.status.success());
    assert_eq!(fs::read_to_string(&calls)?, "claude\ncodex\n");

    inbox.retry(id("bad"), false)?;
    inbox.cancel_run()?;
    assert!(!run("start")?.status.success());
    assert_eq!(fs::read_to_string(&calls)?, "claude\ncodex\n");
    Ok(())
}

#[test]
fn staggered_choices_and_retry_start_while_the_other_worker_is_running() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let project = control::project(root)?;
    let db = root.join("run.sqlite");
    let trees = root.join("trees");
    let codex = root.join("codex");
    let claude = root.join("claude");
    script(
        &codex,
        r#"#!/bin/sh
set -eu
if [ "$1" = mcp ]; then echo '[]'; exit 0; fi
cat >/dev/null
touch "$TEST_RUN/codex-entered"
for _ in $(seq 1 220); do
  if test -f "$TEST_RUN/claude-retried"; then
    echo done > server
    echo '{"type":"item.completed","item":{"type":"agent_message","text":"server done"}}'
    echo '{"type":"turn.completed"}'
    exit 0
  fi
  sleep 0.05
done
exit 1
"#,
    )?;
    script(
        &claude,
        r#"#!/bin/sh
set -eu
cat >/dev/null
case "$PWD" in *-claude-1) exit 1;; esac
echo done > peer
touch "$TEST_RUN/claude-retried"
echo '{"type":"result","is_error":false,"subtype":"success","result":"peer done"}'
"#,
    )?;
    control::request(
        &db,
        json!({"op":"submit","project":project,"request":"repair","pipeline":{"nodes":[
            {"id":"server","agent":"codex","instruction":"server"},
            {"id":"peer","agent":"claude","instruction":"peer"},
            {"id":"test","agent":"integrator","instruction":"test","needs":["server","peer"]}
        ]}}),
    )?;
    let mut inbox = Inbox::open(&db)?;
    inbox.set_model_policy(true)?;
    inbox.select_model(1, 1, None)?;
    let mut driver = Command::new(env!("CARGO_BIN_EXE_qiao"))
        .arg("--db")
        .arg(&db)
        .arg("drive")
        .arg("--project")
        .arg(&project)
        .arg("--work-dir")
        .arg(&trees)
        .args(["--", "/bin/sh", "-c", "test -s server && test -s peer"])
        .env("QIAO_CODEX_BIN", codex)
        .env("QIAO_CLAUDE_BIN", claude)
        .env("TEST_RUN", root)
        .stdout(std::process::Stdio::null())
        .spawn()?;
    wait_for(|| Ok(root.join("codex-entered").is_file()))?;
    assert_eq!(inbox.get(2)?.status, "queued");
    inbox.select_model(2, 1, None)?;
    wait_for(|| Ok(inbox.get(2)?.status == "failed"))?;
    assert_eq!(inbox.get(1)?.status, "claimed");
    inbox.retry_with_model(2, false, Some(1), ModelChoice::Default)?;
    wait_for(|| Ok(driver.try_wait()?.is_some()))?;
    ensure!(driver.wait()?.success(), "foreground driver failed");
    let peer = inbox.attempts(2)?;
    assert_eq!(peer.len(), 2);
    assert_eq!(peer[0].status, "failed");
    assert_eq!(peer[1].status, "completed");
    assert_eq!(inbox.attempts(1)?.len(), 1);
    assert_eq!(inbox.get(3)?.status, "completed");
    Ok(())
}
