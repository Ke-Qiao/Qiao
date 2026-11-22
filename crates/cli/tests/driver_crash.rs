//! Recovery across coordinator and worker process exits, with real worktrees and a local CLI fixture.
#[path = "support/control.rs"]
mod control;
#[path = "support/mcp.rs"]
mod mcp;

use anyhow::{Context, Result, ensure};
use nix::{
    errno::Errno,
    sys::signal::{Signal, kill},
    unistd::{Pid, getpgid, getppid, getsid, setsid},
};
use qiao_core::Inbox;
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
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
  check) role=integrator ;;
  *) exit 2 ;;
esac
cat >/dev/null
root=$(dirname "$0")
if test "$role" = "$(cat "$root/held-role")" && test -f "$root/make-wip" && ! test -f "$root/release"; then
  echo committed > partial
  git add -- partial
  git -c core.hooksPath=/dev/null -c user.name=Fixture -c user.email=fixture@localhost commit -q --no-gpg-sign -m 'Partial implementation'
  echo unstaged > partial
  QIAO_TEST_CHILD_ROOT="$root" "$root/child-fixture" --exact explicitly_recover_a_lost_worker_and_preserve_its_partial_worktree </dev/null >/dev/null 2>&1 &
  child=$!
  while ! test -s "$root/child-ready"; do kill -0 "$child" || exit 3; sleep 0.02; done
fi
pwd -P > "$root/$$.cwd"
echo "$PPID" > "$root/$$.owner"
echo "$$" >> "$root/$role.calls"
if test "$role" = "$(cat "$root/held-role")"; then
  while ! test -f "$root/release"; do test -d "$root" || exit 3; sleep 0.05; done
fi
case "$role" in
  integrator) test "$(cat codex)" = codex && test "$(cat claude)" = claude && echo combined ;;
  claude) echo claude > claude
          echo '{"type":"result","subtype":"success","is_error":false,"result":"Claude finished"}' ;;
  codex) echo codex > codex
         echo '{"type":"item.completed","item":{"type":"agent_message","text":"Codex finished"}}'
         echo '{"type":"turn.completed"}' ;;
esac
"#,
    )?;
    fs::set_permissions(&worker, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

#[derive(PartialEq)]
enum WorkerAtResume {
    Running,
    Delivered,
    Lost,
}

fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git").current_dir(dir).args(args).output()?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?.trim_end().to_owned())
}

fn check_partial(tree: &Path, commit: &str) -> Result<()> {
    assert_eq!(git(tree, &["rev-parse", "HEAD"])?, commit);
    assert_eq!(git(tree, &["show", "HEAD:partial"])?, "committed");
    assert_eq!(git(tree, &["status", "--porcelain"])?, " M partial");
    assert_eq!(fs::read_to_string(tree.join("partial"))?, "unstaged\n");
    Ok(())
}

fn check_native_process(root: &Path, native: Pid, attempt: &Value) -> Result<(PathBuf, Pid)> {
    let tree = PathBuf::from(fs::read_to_string(root.join(format!("{native}.cwd")))?.trim_end());
    let owner = Pid::from_raw(
        fs::read_to_string(root.join(format!("{native}.owner")))?
            .trim()
            .parse()?,
    );
    ensure!(tree.starts_with(root.join("work").canonicalize()?));
    let recorded = &attempt["native_process"];
    assert_eq!(recorded["cwd"].as_str(), tree.to_str());
    assert_eq!(recorded["worker_pid"], owner.as_raw());
    assert_eq!(recorded["native_pid"], native.as_raw());
    Ok((tree, owner))
}

// A container's PID 1 may leave a terminated orphan visible until the container exits.
#[cfg(target_os = "linux")]
fn stopped(pid: Pid) -> Result<bool> {
    let stat = match fs::read(format!("/proc/{pid}/stat")) {
        Ok(stat) => stat,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(true),
        Err(error) => return Err(error.into()),
    };
    // The command name is parenthesized and may itself contain ')'.
    let end = stat
        .iter()
        .rposition(|&b| b == b')')
        .context("invalid proc stat")?;
    let state = stat.get(end + 2).context("missing process state")?;
    Ok(matches!(state, b'Z' | b'X' | b'x'))
}

#[cfg(not(target_os = "linux"))]
fn stopped(pid: Pid) -> Result<bool> {
    Ok(kill(pid, None) == Err(Errno::ESRCH))
}

#[cfg(target_os = "linux")]
fn group_stopped(group: Pid) -> Result<bool> {
    for entry in fs::read_dir("/proc")? {
        let Some(pid) = entry?.file_name().to_str().and_then(|s| s.parse().ok()) else {
            continue;
        };
        let pid = Pid::from_raw(pid);
        match getpgid(Some(pid)) {
            Ok(id) if id == group && !stopped(pid)? => return Ok(false),
            Ok(_) | Err(Errno::ESRCH) => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(true)
}

#[cfg(not(target_os = "linux"))]
fn group_stopped(group: Pid) -> Result<bool> {
    Ok(nix::sys::signal::killpg(group, None) == Err(Errno::ESRCH))
}

fn kill_worker(
    root: &Path,
    driver: Pid,
    native: Pid,
    attempt: &Value,
    reject_retry: impl Fn(Option<Pid>) -> Result<()>,
) -> Result<(PathBuf, String)> {
    let (tree, owner) = check_native_process(root, native, attempt)?;
    let commit = git(&tree, &["rev-parse", "HEAD"])?;
    check_partial(&tree, &commit)?;

    // The blocked fixture reported its own parent before the coordinator died.
    ensure!(owner != native && driver != owner && driver != native);
    ensure!(owner.as_raw() > 1 && getsid(Some(owner))? == driver);
    let native_session = if cfg!(target_os = "linux") {
        native
    } else {
        driver
    };
    ensure!(native.as_raw() > 1 && getsid(Some(native))? == native_session);
    ensure!(getpgid(Some(native))? == native);
    let child = Pid::from_raw(fs::read_to_string(root.join("child-ready"))?.parse()?);
    let parent: i32 = fs::read_to_string(root.join("child-parent"))?.parse()?;
    ensure!(parent == native.as_raw() && child.as_raw() > 1 && getsid(Some(child))? == child);
    ensure!(getpgid(Some(child))? == child && child != native);

    let stop = |pid| {
        kill(pid, Signal::SIGKILL)?;
        wait_for(&format!("fixture PID {pid} survived SIGKILL"), || {
            stopped(pid)
        })
    };
    stop(owner)?;
    ensure!(!stopped(native)?);
    reject_retry(Some(native))?;
    check_partial(&tree, &commit)?;
    stop(native)?;
    wait_for(
        "a fixture subprocess still owns the old process group",
        || group_stopped(native),
    )?;
    ensure!(!stopped(child)?);
    reject_retry(Some(child))?;
    check_partial(&tree, &commit)?;
    fs::write(root.join("release-child"), "")?;
    wait_for("detached child did not exit", || stopped(child))?;
    Ok((tree, commit))
}

fn interrupt_driver(held_role: &str, at_resume: WorkerAtResume) -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let project = control::project(root)?;
    let base = git(&project, &["rev-parse", "HEAD"])?;
    let db = root.join("run.sqlite");
    install_workers(root, held_role)?;
    if at_resume == WorkerAtResume::Lost {
        fs::write(root.join("make-wip"), "")?;
        symlink(std::env::current_exe()?, root.join("child-fixture"))?;
    }
    let api = |op| control::request(&db, op);
    let template: Value = serde_json::from_str(include_str!("../../../examples/team.json"))?;
    let ids = api(
        json!({"op":"submit","pipeline":template,"request":"Complete the pair","project":project}),
    )?;
    let _cleanup = StopRunOnDrop(&db);
    let inbox = Inbox::open_read_only(&db)?;
    let plan_id = ids["plan"].as_i64().unwrap();
    let mut planner = mcp::Host::start(&db);
    planner.initialize("recovery-plan-fixture");
    let plan = planner.call("claim_task", json!({}))?["task"].clone();
    assert_eq!(plan["id"], plan_id);
    let planned = planner.call(
        "complete_task",
        json!({"id":plan_id, "token":plan["token"], "result":"Implement both parts"}),
    )?;
    assert_eq!(planned, json!({"id":plan_id,"status":"completed"}));
    planner.close();
    let start = api(
        json!({"op":"start","project":project,"work_dir":root.join("work"),
        "check":[root.join("worker"),"check"]}),
    )?;
    let driver = || api(json!({"op":"driver"}));
    let codex = ids["backend"].as_i64().unwrap();
    let claude = ids["frontend"].as_i64().unwrap();
    let check = ids["test"].as_i64().unwrap();
    let (held, done) = match held_role {
        "codex" => (codex, claude),
        "claude" => (claude, codex),
        "integrator" => (check, codex),
        _ => unreachable!(),
    };
    let calls = root.join(format!("{held_role}.calls"));
    wait_for("coding commit or held command did not arrive", || {
        Ok(inbox.get(done)?.status == "completed"
            && inbox.get(held)?.status == "claimed"
            && calls.metadata().is_ok_and(|m| m.len() > 0))
    })?;
    let review = |task| api(json!({"op":"review","task":task}));
    let delivered_workers = || {
        [codex, claude]
            .into_iter()
            .filter(|&id| id != held)
            .map(review)
            .collect::<Result<Vec<_>>>()
    };
    let saved = delivered_workers()?;
    let held_pid = Pid::from_raw(fs::read_to_string(&calls)?.trim().parse()?);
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
    kill(held_pid, None)?;
    let cursor = inbox.latest_event_seq()?;
    let attempt = api(json!({"op":"attempts","task":held}))?;
    let reject_retry = |expected_pid: Option<Pid>| -> Result<()> {
        let message =
            api(json!({"op":"retry","task":held,"expected_attempt":1,"abandon_claim":true}))
                .expect_err("retry accepted while an executor can still write")
                .to_string()
                .to_lowercase();
        assert!(
            ["worker", "process", "descendant", "executor", "native"]
                .iter()
                .any(|word| message.contains(word))
                && ["still", "active", "alive", "running"]
                    .iter()
                    .any(|word| message.contains(word)),
            "{message}"
        );
        if let Some(pid) = expected_pid {
            assert!(
                message
                    .split(|c: char| !c.is_ascii_digit())
                    .any(|n| n == pid.to_string()),
                "{message}"
            );
        }
        assert_eq!(inbox.latest_event_seq()?, cursor);
        assert_eq!(api(json!({"op":"attempts","task":held}))?, attempt);
        assert_eq!(inbox.get(held)?.status, "claimed");
        assert_eq!(fs::read_to_string(&calls)?.lines().count(), 1);
        Ok(())
    };
    reject_retry(None)?;
    let release = || fs::write(root.join("release"), "");
    let partial = match at_resume {
        WorkerAtResume::Running => None,
        WorkerAtResume::Delivered => {
            release()?;
            wait_for("worker did not deliver while driver was absent", || {
                Ok(inbox.get(held)?.status == "completed")
            })?;
            assert_eq!(inbox.get(check)?.status, "queued");
            None
        }
        WorkerAtResume::Lost => {
            let (tree, commit) =
                kill_worker(root, driver_pid, held_pid, &attempt[0], reject_retry)?;
            api(json!({"op":"resume"}))?;
            wait_for("missing owner was not reported", || {
                Ok(driver()?["state"] == "failed")
            })?;
            assert!(
                driver()?["error"]
                    .as_str()
                    .unwrap()
                    .contains("--abandon-claim")
            );
            assert_eq!(inbox.latest_event_seq()?, cursor);
            assert_eq!(api(json!({"op":"attempts","task":held}))?, attempt);
            assert_eq!(fs::read_to_string(&calls)?.lines().count(), 1);
            assert_eq!(delivered_workers()?, saved);
            check_partial(&tree, &commit)?;
            assert!(api(json!({"op":"retry","task":held,"expected_attempt":1})).is_err());
            assert!(
                api(json!({"op":"retry","task":held,"expected_attempt":2,"abandon_claim":true}))
                    .is_err()
            );
            // Other concurrent fixtures may have a short-lived orphan whose ancestry
            // the host cannot resolve yet. Each refusal must leave this claim intact.
            wait_for(
                "explicit recovery stayed blocked after all fixture processes exited",
                || match api(
                    json!({"op":"retry","task":held,"expected_attempt":1,"abandon_claim":true}),
                ) {
                    Ok(queued) => {
                        assert_eq!(queued["status"], "queued");
                        Ok(true)
                    }
                    Err(error) => {
                        let reason = error.to_string();
                        if !reason.contains("cannot exclude a live descendant")
                            && !reason.contains("membership changed during inspection")
                        {
                            return Err(error);
                        }
                        assert_eq!(inbox.latest_event_seq()?, cursor);
                        assert_eq!(api(json!({"op":"attempts","task":held}))?, attempt);
                        Ok(false)
                    }
                },
            )?;
            release()?;
            Some((tree, commit))
        }
    };
    let resumed = api(json!({"op":"resume"}))?;
    assert_ne!(resumed["pid"], start["pid"]);
    assert_eq!(api(json!({"op":"resume"}))?["pid"], resumed["pid"]);
    if at_resume == WorkerAtResume::Running {
        assert_eq!(inbox.get(held)?.status, "claimed");
        kill(held_pid, None)?;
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
    assert_eq!(saved, delivered_workers()?);
    let candidate = tested["commit"].as_str().unwrap();
    assert_eq!(git(&project, &["rev-parse", "HEAD"])?, base);
    let parents = git(&project, &["show", "-s", "--format=%P", candidate])?;
    assert_eq!(parents.split_whitespace().count(), 2);
    if let Some((tree, commit)) = partial {
        check_partial(&tree, &commit)?;
        let history = api(json!({"op":"attempts","task":held}))?;
        assert_eq!(history[0]["native_process"], attempt[0]["native_process"]);
        let fresh_pid = Pid::from_raw(
            fs::read_to_string(&calls)?
                .lines()
                .last()
                .unwrap()
                .parse()?,
        );
        assert_ne!(fresh_pid, held_pid);
        let (fresh, _) = check_native_process(root, fresh_pid, &history[1])?;
        let receipt: Value = serde_json::from_str(inbox.get(held)?.result.as_deref().unwrap())?;
        assert_eq!(fresh.to_str(), receipt["worktree"].as_str());
        assert_ne!(fresh, tree);
        assert!(
            !git(&project, &["rev-list", candidate])?
                .lines()
                .any(|id| id == commit)
        );
        assert_eq!(
            git(&project, &["ls-tree", "--name-only", candidate])?,
            "claude\ncodex"
        );
        assert_eq!(git(&project, &["status", "--porcelain"])?, "");
    }
    let events = inbox.events(0, 100)?;
    for (role, id) in [("codex", codex), ("claude", claude), ("integrator", check)] {
        let count = if at_resume == WorkerAtResume::Lost && id == held {
            2
        } else {
            1
        };
        if id != check {
            let commit = review(id)?;
            assert!(
                parents
                    .split_whitespace()
                    .any(|p| p == commit["commit"].as_str().unwrap())
            );
        }
        assert_eq!(
            fs::read_to_string(root.join(format!("{role}.calls")))?
                .lines()
                .count(),
            count
        );
        let attempts = inbox.attempts(id)?;
        assert_eq!(attempts.len(), count);
        if count == 2 {
            assert_eq!(attempts[0].status, "abandoned");
        }
        assert_eq!(attempts.last().unwrap().status, "completed");
        assert_eq!(
            events
                .iter()
                .filter(|e| e.task_id == Some(id) && e.status == "claimed")
                .count(),
            count
        );
    }
    let mut agy = mcp::Host::start(&db);
    agy.initialize("recovery-report-fixture");
    let report = agy.call("claim_task", json!({}))?["task"].clone();
    assert_eq!(report["id"], ids["report"]);
    assert!(
        report["instruction"]
            .as_str()
            .context("missing report instruction")?
            .contains(candidate)
    );
    let summary = format!("Claude and Codex changes passed the combined check at {candidate}.");
    let done = agy.call(
        "complete_task",
        json!({"id":report["id"], "token":report["token"], "result":summary}),
    )?;
    assert_eq!(done, json!({"id":ids["report"],"status":"completed"}));
    agy.close();
    let report_id = report["id"].as_i64().unwrap();
    assert_eq!(
        inbox.get(report_id)?.result.as_deref(),
        Some(summary.as_str())
    );
    wait_for("resumed driver did not finish", || {
        Ok(driver()?["state"] == "completed")
    })?;
    let snapshot = inbox.snapshot()?;
    assert_eq!(snapshot.status, "completed");
    assert!(snapshot.approval.is_none());
    for task in [plan_id, report_id] {
        assert_eq!(inbox.attempts(task)?.len(), 1);
    }
    Ok(())
}

#[test]
fn resume_while_claimed_worker_is_still_running() -> Result<()> {
    interrupt_driver("codex", WorkerAtResume::Running)
}

#[test]
fn resume_after_claimed_worker_delivered_without_a_driver() -> Result<()> {
    interrupt_driver("claude", WorkerAtResume::Delivered)
}

#[test]
fn explicitly_recover_a_lost_worker_and_preserve_its_partial_worktree() -> Result<()> {
    // The native fixture re-executes this one test as its child. Keep a writable file
    // open after leaving the native's process group and session, with no standard streams.
    if let Some(root) = std::env::var_os("QIAO_TEST_CHILD_ROOT") {
        let root = PathBuf::from(root);
        let pid = setsid()?;
        let _partial = fs::OpenOptions::new().append(true).open("partial")?;
        fs::write(root.join("child-parent"), getppid().to_string())?;
        fs::write(root.join("child-ready"), pid.to_string())?;
        while root.is_dir() && !root.join("release-child").is_file() {
            thread::sleep(Duration::from_millis(25));
        }
        return Ok(());
    }
    interrupt_driver("codex", WorkerAtResume::Lost)
}

#[test]
fn recover_a_lost_integrator_only_after_its_check_and_detached_child_exit() -> Result<()> {
    interrupt_driver("integrator", WorkerAtResume::Lost)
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
fn a_legacy_claim_without_launch_identity_keeps_its_original_receipt() -> Result<()> {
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
    let history = || api(json!({"op":"attempts","task":claim.id}));
    let before = history()?;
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
    assert!(api(json!({"op":"retry","task":claim.id,"expected_attempt":1})).is_err());
    let error =
        api(json!({"op":"retry","task":claim.id,"expected_attempt":1,"abandon_claim":true}))
            .expect_err("a legacy receipt has no native identity to inspect");
    assert!(
        error.to_string().contains("no boot-scoped launch identity"),
        "{error}"
    );
    assert_eq!(inbox.get(claim.id)?.status, "claimed");
    assert_eq!(history()?, before);
    assert_eq!(inbox.latest_event_seq()?, cursor);
    inbox.finish(claim.id, &claim.token.unwrap(), "late delivery")?;
    let attempts = inbox.attempts(claim.id)?;
    assert_eq!(attempts.len(), 1);
    assert_eq!(attempts[0].status, "completed");
    assert_eq!(attempts[0].result.as_deref(), Some("late delivery"));
    assert_eq!(inbox.snapshot()?.status, "completed");
    assert!(!root.join("codex.calls").exists());
    Ok(())
}
