//! Killing the coordinator must leave each native worker free to deliver its original claim.
#[path = "support/control.rs"]
mod control;

use anyhow::{Context, Result, ensure};
use nix::{
    sys::signal::{Signal, kill},
    unistd::{Pid, getsid},
};
use qiao_core::Inbox;
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

fn wait_for(message: &str, mut ready: impl FnMut() -> Result<bool>) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !ready()? {
        ensure!(Instant::now() < deadline, "{message}");
        thread::sleep(Duration::from_millis(25));
    }
    Ok(())
}

// A failed assertion must not leave a detached driver waiting for an external report.
struct StopRunOnDrop<'a>(&'a Path);

impl Drop for StopRunOnDrop<'_> {
    fn drop(&mut self) {
        if let Ok(mut inbox) = Inbox::open(self.0) {
            let _ = inbox.cancel_run();
        }
    }
}

fn install_workers(root: &Path, held_role: &str) -> Result<()> {
    let worker = root.join("worker");
    fs::write(root.join("held-role"), held_role)?;
    fs::write(
        &worker,
        r#"#!/bin/sh
set -eu
case "$1" in
  mcp) echo '[]'; exit 0 ;;
  exec) role=codex ;;
  -p) role=claude ;;
  *) exit 2 ;;
esac
cat >/dev/null
root=$(dirname "$0")
echo "$$" >> "$root/$role.calls"
if test "$role" = "$(cat "$root/held-role")"; then
  while ! test -f "$root/release"; do test -d "$root" || exit 3; sleep 0.05; done
fi
echo "$role" > "$role"
case "$role" in
  claude) echo '{"type":"result","subtype":"success","is_error":false,"result":"Claude finished"}' ;;
  codex) echo '{"type":"item.completed","item":{"type":"agent_message","text":"Codex finished"}}'
         echo '{"type":"turn.completed"}' ;;
esac
"#,
    )?;
    fs::set_permissions(&worker, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

fn interrupt_driver(held_role: &str, finish_while_stopped: bool) -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let project = control::project(root)?;
    let db = root.join("run.sqlite");
    install_workers(root, held_role)?;
    let api = |op| control::request(&db, op);
    let template: Value = serde_json::from_str(include_str!("../../../examples/team.json"))?;
    let ids = api(
        json!({"op":"submit","pipeline":template,"request":"Complete the pair","project":project}),
    )?;
    let _cleanup = StopRunOnDrop(&db);
    let mut inbox = Inbox::open(&db)?;
    let plan = inbox.claim("agy")?.context("missing plan")?;
    inbox.finish(plan.id, &plan.token.unwrap(), "Implement both parts")?;
    let start = api(
        json!({"op":"start","project":project,"work_dir":root.join("work"),
        "check":["/bin/sh","-c","test \"$(cat codex)\" = codex && test \"$(cat claude)\" = claude && echo combined"]}),
    )?;
    let driver = || api(json!({"op":"driver"}));
    let codex = ids["backend"].as_i64().unwrap();
    let claude = ids["frontend"].as_i64().unwrap();
    let check = ids["test"].as_i64().unwrap();
    let (held, done) = if held_role == "codex" {
        (codex, claude)
    } else {
        (claude, codex)
    };
    let calls = root.join(format!("{held_role}.calls"));
    wait_for("first commit or second worker did not arrive", || {
        Ok(inbox.get(done)?.status == "completed"
            && inbox.get(held)?.status == "claimed"
            && calls.is_file())
    })?;
    let review = |task| api(json!({"op":"review","task":task}));
    let saved = review(done)?;
    let held_pid = fs::read_to_string(&calls)?.trim().parse::<i32>()?;
    let driver_pid = Pid::from_raw(start["pid"].as_i64().unwrap().try_into()?);
    let status = driver()?;
    ensure!(
        status["state"] == "running"
            && status["mode"] == "background"
            && status["pid"] == start["pid"]
    );
    ensure!(driver_pid.as_raw() > 1 && getsid(Some(driver_pid))? == driver_pid);
    kill(driver_pid, Signal::SIGKILL)?;
    wait_for("driver lock survived its SIGKILL", || {
        Ok(driver()?["state"] == "interrupted")
    })?;
    kill(Pid::from_raw(held_pid), None)?;
    let cursor = inbox.latest_event_seq()?;
    let attempt = api(json!({"op":"attempts","task":held}))?;
    assert!(
        api(json!({"op":"retry","task":held,"expected_attempt":1,"abandon_claim":true})).is_err()
    );
    assert_eq!(inbox.latest_event_seq()?, cursor);
    assert_eq!(api(json!({"op":"attempts","task":held}))?, attempt);
    let release = || fs::write(root.join("release"), "");
    if finish_while_stopped {
        release()?;
        wait_for("worker did not deliver while driver was absent", || {
            Ok(inbox.get(held)?.status == "completed")
        })?;
        assert_eq!(inbox.get(check)?.status, "queued");
    }
    let resumed = api(json!({"op":"resume"}))?;
    assert_ne!(resumed["pid"], start["pid"]);
    assert_eq!(api(json!({"op":"resume"}))?["pid"], resumed["pid"]);
    if !finish_while_stopped {
        assert_eq!(inbox.get(held)?.status, "claimed");
        kill(Pid::from_raw(held_pid), None)?;
        release()?;
    }
    wait_for("resumed driver did not integrate both commits", || {
        Ok(inbox.get(check)?.status == "completed")
    })?;
    let tested = review(check)?;
    assert!(
        tested["check_log"]
            .as_str()
            .unwrap()
            .lines()
            .any(|line| line == "combined")
    );
    assert_eq!(saved, review(done)?);
    let candidate = tested["commit"].as_str().unwrap();
    let parents = Command::new("git")
        .current_dir(&project)
        .args(["show", "-s", "--format=%P", candidate])
        .output()?;
    ensure!(parents.status.success());
    let parents = String::from_utf8(parents.stdout)?;
    let events = inbox.events(0, 100)?;
    for (role, id) in [("codex", codex), ("claude", claude)] {
        let commit = review(id)?;
        assert!(
            parents
                .split_whitespace()
                .any(|p| p == commit["commit"].as_str().unwrap())
        );
        assert_eq!(
            fs::read_to_string(root.join(format!("{role}.calls")))?
                .lines()
                .count(),
            1
        );
        assert_eq!(inbox.attempts(id)?.len(), 1);
        assert_eq!(
            events
                .iter()
                .filter(|e| e.task_id == Some(id) && e.status == "claimed")
                .count(),
            1
        );
    }
    let report = inbox.claim("agy")?.context("missing report")?;
    assert!(report.instruction.contains(candidate));
    inbox.finish(report.id, &report.token.unwrap(), candidate)?;
    wait_for("resumed driver did not finish", || {
        Ok(driver()?["state"] == "completed")
    })?;
    let snapshot = inbox.snapshot()?;
    assert_eq!(snapshot.status, "completed");
    assert!(snapshot.approval.is_none());
    Ok(())
}

#[test]
fn resume_while_claimed_worker_is_still_running() -> Result<()> {
    interrupt_driver("codex", false)
}

#[test]
fn resume_after_claimed_worker_delivered_without_a_driver() -> Result<()> {
    interrupt_driver("claude", true)
}

fn submit_codex(db: &Path, project: &Path) -> Result<i64> {
    let ids = control::request(
        db,
        json!({"op":"submit","project":project,"request":"update the service",
        "pipeline":{"nodes":[{"id":"code","agent":"codex","instruction":"implement"}]}}),
    )?;
    Ok(ids["code"].as_i64().unwrap())
}

#[test]
fn background_collects_a_direct_work_claim_without_redispatching() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let project = control::project(root)?;
    let db = root.join("run.sqlite");
    install_workers(root, "codex")?;
    let task = submit_codex(&db, &project)?;
    let _cleanup = StopRunOnDrop(&db);
    let inbox = Inbox::open_read_only(&db)?;
    let direct = Command::new(env!("CARGO_BIN_EXE_qiao"))
        .arg("--db")
        .arg(&db)
        .args(["work", "--agent", "codex", "--project"])
        .arg(&project)
        .arg("--worktree")
        .arg(root.join("direct"))
        .env("QIAO_CODEX_BIN", root.join("worker"))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let calls = root.join("codex.calls");
    wait_for("direct work did not start", || {
        Ok(calls.exists() && inbox.get(task)?.status == "claimed")
    })?;
    let api = |op| control::request(&db, op);
    api(json!({"op":"start","project":project,"work_dir":root.join("work")}))?;
    let cursor = inbox.latest_event_seq()?;
    assert!(
        api(json!({"op":"retry","task":task,"expected_attempt":1,"abandon_claim":true})).is_err()
    );
    assert_eq!(inbox.latest_event_seq()?, cursor);

    fs::write(root.join("release"), "")?;
    let result = direct.wait_with_output()?;
    ensure!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let delivered: Value = serde_json::from_slice(&result.stdout)?;
    wait_for("driver did not collect the direct worker result", || {
        Ok(api(json!({"op":"driver"}))?["state"] == "completed")
    })?;
    assert_eq!(delivered["id"], task);
    assert_eq!(
        delivered["result"].as_str(),
        inbox.get(task)?.result.as_deref()
    );
    assert_eq!(inbox.attempts(task)?.len(), 1);
    assert_eq!(fs::read_to_string(calls)?.lines().count(), 1);
    Ok(())
}

#[test]
fn an_unowned_legacy_claim_waits_for_explicit_abandonment() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let project = control::project(root)?;
    let db = root.join("run.sqlite");
    install_workers(root, "")?;
    let api = |op| control::request(&db, op);
    submit_codex(&db, &project)?;
    let _cleanup = StopRunOnDrop(&db);
    let mut inbox = Inbox::open(&db)?;
    let claim = inbox.claim("codex")?.context("missing legacy claim")?;
    let cursor = inbox.latest_event_seq()?;
    let driver = || api(json!({"op":"driver"}));
    let wait_failed = || {
        wait_for("missing worker was not reported", || {
            Ok(driver()?["state"] == "failed")
        })
    };
    api(json!({"op":"start","project":project,"work_dir":root.join("work")}))?;
    wait_failed()?;
    api(json!({"op":"resume"}))?;
    wait_failed()?;
    assert!(
        driver()?["error"]
            .as_str()
            .unwrap()
            .contains("--abandon-claim")
    );
    assert_eq!(inbox.get(claim.id)?.status, "claimed");
    assert!(!root.join("codex.calls").exists());
    assert_eq!(inbox.latest_event_seq()?, cursor);
    assert!(api(json!({"op":"retry","task":claim.id,"expected_attempt":1})).is_err());

    api(json!({"op":"retry","task":claim.id,"expected_attempt":1,"abandon_claim":true}))?;
    assert!(
        inbox
            .finish(claim.id, &claim.token.unwrap(), "late")
            .is_err()
    );
    api(json!({"op":"resume"}))?;
    wait_for("explicitly recovered attempt did not finish", || {
        Ok(driver()?["state"] == "completed")
    })?;
    let attempts = inbox.attempts(claim.id)?;
    assert_eq!(attempts.len(), 2);
    assert_eq!(attempts[0].status, "abandoned");
    assert_eq!(attempts[1].status, "completed");
    assert_eq!(
        fs::read_to_string(root.join("codex.calls"))?
            .lines()
            .count(),
        1
    );
    Ok(())
}
