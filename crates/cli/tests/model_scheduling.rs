//! A model decision or retry can arrive while a different native process is still working.
#[path = "support/control.rs"]
mod control;

use anyhow::{Context, Result, ensure};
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

#[test]
fn same_role_workers_overlap_with_a_global_limit_and_cancel_only_one_tree() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let db = root.join("run.sqlite");
    let work = root.join("trees");
    let ids = control::request(
        &db,
        json!({"op":"submit","request":"parallel branches","pipeline":{"nodes":[
            {"id":"stop","agent":"codex","role":"report","instruction":"CANCEL_ME"},
            {"id":"keep","agent":"codex","role":"report","instruction":"KEEP_ME"},
            {"id":"third","agent":"codex","role":"report","instruction":"THIRD"}
        ]}}),
    )?;
    let id = |key: &str| ids[key].as_i64().unwrap();
    script(
        &root.join("worker"),
        r#"#!/bin/sh
set -eu
if test "$1" = mcp; then echo '[]'; exit 0; fi
dir=$(dirname "$0")
input=$(cat)
case "$input" in
  *CANCEL_ME*)
    case "$input" in
      *SECOND_TRY*) printf '%s' "$input" > "$dir/retried";;
      *) sleep 60 & echo $! > "$dir/child"; wait;;
    esac;;
  *KEEP_ME*) touch "$dir/keep"; while ! test -f "$dir/finish"; do sleep 0.05; done;;
  *THIRD*) touch "$dir/third";;
esac
echo '{"type":"item.completed","item":{"type":"agent_message","text":"done"}}'
echo '{"type":"turn.completed"}'
"#,
    )?;
    let cli = |action| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_qiao"));
        cmd.arg("--db")
            .arg(&db)
            .arg(action)
            .env("QIAO_CODEX_BIN", root.join("worker"));
        cmd
    };
    struct Cleanup(Inbox);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = self.0.cancel_run();
        }
    }
    let cleanup = Cleanup(Inbox::open(&db)?);
    let guidance = cli("guidance")
        .args([&id("stop").to_string(), "preserve this advice"])
        .output()?;
    ensure!(
        guidance.status.success(),
        "{}",
        String::from_utf8_lossy(&guidance.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&guidance.stdout)?["outcome"],
        "queued_for_next_attempt"
    );
    control::request(&db, json!({"op":"start","work_dir":work,"concurrency":2}))?;
    wait_for(|| Ok(root.join("child").is_file() && root.join("keep").is_file()))?;
    assert_eq!(cleanup.0.get(id("third"))?.status, "queued");
    assert!(!root.join("third").exists());
    let config = control::request(&db, json!({"op":"run_config"}))?;
    assert_eq!(config["concurrency"], 2);
    let pid = fs::read_to_string(root.join("child"))?
        .trim()
        .parse::<i32>()?;
    let cancelled = cli("cancel-task").arg(id("stop").to_string()).output()?;
    ensure!(
        cancelled.status.success(),
        "{}",
        String::from_utf8_lossy(&cancelled.stderr)
    );
    assert_eq!(cleanup.0.get(id("stop"))?.status, "failed");
    wait_for(|| {
        let state = Command::new("ps")
            .args(["-o", "stat=", "-p", &pid.to_string()])
            .output()?;
        let state = String::from_utf8_lossy(&state.stdout);
        Ok(state.trim().is_empty() || state.trim_start().starts_with('Z'))
    })?;
    assert!(!cleanup.0.is_cancelled()?);
    assert_eq!(cleanup.0.get(id("keep"))?.status, "claimed");
    wait_for(|| Ok(cleanup.0.get(id("third"))?.status == "completed"))?;
    let bad = cli("retry")
        .args([&id("stop").to_string(), "--feedback", " "])
        .output()?;
    assert!(!bad.status.success());
    assert_eq!(cleanup.0.attempt_number(id("stop"))?, 1);
    let retry = cli("retry")
        .args([&id("stop").to_string(), "--feedback", "SECOND_TRY"])
        .output()?;
    ensure!(
        retry.status.success(),
        "{}",
        String::from_utf8_lossy(&retry.stderr)
    );
    wait_for(|| Ok(cleanup.0.get(id("stop"))?.status == "completed"))?;
    assert!(fs::read_to_string(root.join("retried"))?.contains("preserve this advice"));
    fs::write(root.join("finish"), "")?;
    wait_for(|| Ok(control::request(&db, json!({"op":"driver"}))?["state"] == "completed"))?;
    assert_eq!(cleanup.0.attempts(id("stop"))?.len(), 2);
    assert_eq!(cleanup.0.attempts(id("third"))?.len(), 1);
    Ok(())
}

#[test]
fn driver_waits_for_shared_cooldown_before_retrying_and_claiming_a_sibling() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let db = root.join("run.sqlite");
    let ids = control::request(
        &db,
        json!({"op":"submit","request":"two reports","pipeline":{
        "retry_policy":{"max_retries":1,"backoff_secs":60,"retry_on":["timeout"]},
        "nodes":[
            {"id":"flaky","agent":"claude","role":"report","instruction":"FLAKY","model":"primary",
             "retry_policy":{"max_retries":1,"backoff_secs":1,"retry_on":["rate_limit"],"fallback_models":["fallback"]}},
            {"id":"sibling","agent":"claude","role":"report","instruction":"SIBLING"}
        ]}}),
    )?;
    script(
        &root.join("worker"),
        r#"#!/bin/sh
set -eu
dir=$(dirname "$0")
input=$(cat)
case "$input" in
  *FLAKY*) case " $* " in
      *' --model primary '*) echo primary >> "$dir/order"; echo 'HTTP 429: rate limit' >&2; exit 1;;
      *' --model fallback '*) echo fallback >> "$dir/order";;
      *) exit 3;;
    esac;;
  *SIBLING*) echo sibling >> "$dir/order";;
esac
echo '{"type":"result","is_error":false,"subtype":"success","result":"done"}'
"#,
    )?;
    let catalog = root.join("catalog");
    fs::write(&catalog, r#"{"claude":["primary","fallback"]}"#)?;
    let drive = Command::new(env!("CARGO_BIN_EXE_qiao"))
        .arg("--db")
        .arg(&db)
        .args(["drive", "--concurrency", "1", "--work-dir"])
        .arg(root.join("trees"))
        .env("QIAO_MODEL_CATALOG", &catalog)
        .env_remove("QIAO_MAGPIE_BIN")
        .env("QIAO_CLAUDE_BIN", root.join("worker"))
        .output()?;
    ensure!(
        drive.status.success(),
        "{}",
        String::from_utf8_lossy(&drive.stderr)
    );
    assert_eq!(
        fs::read_to_string(root.join("order"))?,
        "primary\nfallback\nsibling\n"
    );
    let inbox = Inbox::open_read_only(&db)?;
    let history = inbox.attempts(ids["flaky"].as_i64().unwrap())?;
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].status, "failed");
    assert!(history[0].result.as_deref().unwrap().contains("429"));
    assert_eq!(history[1].requested_model.as_deref(), Some("fallback"));
    assert_eq!(history[1].status, "completed");
    assert!(history[1].started_at_ms.unwrap() - history[0].ended_at_ms.unwrap() >= 990);
    let sibling = inbox.attempts(ids["sibling"].as_i64().unwrap())?;
    assert_eq!(sibling.len(), 1);
    assert!(sibling[0].started_at_ms.unwrap() - history[0].ended_at_ms.unwrap() >= 990);
    Ok(())
}

#[test]
fn external_ready_hook_is_bounded_and_never_blocks_claims_or_driver_completion() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let db = root.join("run.sqlite");
    let ids = control::request(
        &db,
        json!({"op":"submit","request":"host notifications","pipeline":{"nodes":[
            {"id":"first","agent":"agy","instruction":"first"},
            {"id":"second","agent":"agy","instruction":"second","needs":["first"]}
        ]}}),
    )?;
    let first = ids["first"].as_i64().unwrap();
    let second = ids["second"].as_i64().unwrap();
    let hook = root.join("hook with spaces");
    script(
        &hook,
        r#"#!/bin/sh
set -eu
test -f "$QIAO_DB"
cd "$(dirname "$QIAO_DB")"
printf '%s %s %s\n' "$QIAO_AGENT" "$QIAO_TASK_ID" "$QIAO_ATTEMPT" >> notifications
if test "$QIAO_TASK_ID" = 1; then
    sleep 40 &
    echo $! > hook-child
    wait
fi
exit 7
"#,
    )?;
    let launch = Command::new(env!("CARGO_BIN_EXE_qiao"))
        .arg("--db")
        .arg(&db)
        .args(["start", "--work-dir"])
        .arg(root.join("work"))
        .env("QIAO_ON_EXTERNAL_READY", &hook)
        .output()?;
    ensure!(
        launch.status.success(),
        "{}",
        String::from_utf8_lossy(&launch.stderr)
    );
    let mut inbox = Inbox::open(&db)?;
    wait_for(|| Ok(root.join("hook-child").is_file()))?;
    assert_eq!(
        fs::read_to_string(root.join("notifications"))?,
        format!("agy {first} 1\n")
    );
    let a = inbox.claim("agy")?.unwrap();
    inbox.finish(first, a.token.as_deref().unwrap(), "first done")?;
    wait_for(|| {
        Ok(fs::read_to_string(root.join("notifications"))?
            .lines()
            .count()
            == 2)
    })?;
    let b = inbox.claim("agy")?.unwrap();
    let cancel = control::request(&db, json!({"op":"cancel_task","task":second}))?;
    assert_eq!(cancel["status"], "failed");
    assert!(
        inbox
            .finish(second, b.token.as_deref().unwrap(), "stale")
            .is_err()
    );
    control::request(
        &db,
        json!({"op":"retry","task":second,"expected_attempt":1,"feedback":"new attempt only"}),
    )?;
    let resumed = Command::new(env!("CARGO_BIN_EXE_qiao"))
        .arg("--db")
        .arg(&db)
        .arg("resume")
        .env("QIAO_ON_EXTERNAL_READY", &hook)
        .output()?;
    ensure!(
        resumed.status.success(),
        "{}",
        String::from_utf8_lossy(&resumed.stderr)
    );
    wait_for(|| {
        Ok(fs::read_to_string(root.join("notifications"))?
            .lines()
            .count()
            >= 3)
    })?;
    let b = inbox.claim("agy")?.unwrap();
    assert!(b.instruction.contains("new attempt only"));
    inbox.finish(second, b.token.as_deref().unwrap(), "done")?;
    wait_for(|| Ok(control::request(&db, json!({"op":"driver"}))?["state"] == "completed"))?;
    assert_eq!(
        fs::read_to_string(root.join("notifications"))?,
        format!("agy {first} 1\nagy {second} 1\nagy {second} 2\n")
    );
    let pid = fs::read_to_string(root.join("hook-child"))?;
    wait_for(|| {
        let ps = Command::new("ps")
            .args(["-o", "stat=", "-p", pid.trim()])
            .output()?;
        let state = String::from_utf8_lossy(&ps.stdout);
        Ok(state.trim().is_empty() || state.trim_start().starts_with('Z'))
    })?;
    Ok(())
}

#[test]
fn each_native_agent_can_edit_two_independent_worktrees_at_the_same_time() -> Result<()> {
    for agent in qiao_core::contracts::NATIVE_AGENT_IDS {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let db = root.join("run.sqlite");
        let repo = control::project(root)?;
        let ids = control::request(
            &db,
            json!({"op":"submit","request":"implement both parts","project":repo,
            "pipeline":{"nodes":[
                {"id":"left","agent":agent,"instruction":"BRANCH_LEFT"},
                {"id":"right","agent":agent,"instruction":"BRANCH_RIGHT"}
            ]}}),
        )?;
        let worker = root.join("native-fixture");
        script(
            &worker,
            r#"#!/bin/sh
set -eu
case "$1" in
    mcp) echo '[]'; exit 0;;
    --version) echo '1.5.18'; exit 0;;
esac
dir=$(dirname "$0")
if test "$1" = --input-format; then IFS= read -r input; else input=$(cat); fi
case "$input" in
    *BRANCH_LEFT*) side=left; other=right;;
    *BRANCH_RIGHT*) side=right; other=left;;
    *) exit 3;;
esac
echo "$PWD" > "$dir/$side.entered"
for i in $(seq 1 250); do test -f "$dir/$other.entered" && break; sleep 0.04; done
test -f "$dir/$other.entered"
echo "$side" > "$side.txt"
case "$1" in
    exec) echo '{"type":"item.completed","item":{"type":"agent_message","text":"done"}}'
          echo '{"type":"turn.completed"}';;
    -p) echo '{"type":"result","is_error":false,"subtype":"success","result":"done"}';;
    --input-format) echo '{"event":"result","result":{"status":"SUCCESS","response":"done"}}';;
    *) exit 4;;
esac
"#,
        )?;
        let run = Command::new(env!("CARGO_BIN_EXE_qiao"))
            .arg("--db")
            .arg(&db)
            .args(["drive", "--work-dir"])
            .arg(root.join("trees"))
            .env("QIAO_CODEX_BIN", &worker)
            .env("QIAO_CLAUDE_BIN", &worker)
            .env("QIAO_AGY_BIN", &worker)
            .output()?;
        ensure!(
            run.status.success(),
            "{agent}: {}",
            String::from_utf8_lossy(&run.stderr)
        );
        let inbox = Inbox::open_read_only(&db)?;
        for side in ["left", "right"] {
            let attempt = inbox.attempts(ids[side].as_i64().unwrap())?.pop().unwrap();
            assert_eq!(attempt.status, "completed");
            let worktree = std::path::PathBuf::from(attempt.native_process.unwrap().cwd);
            assert_eq!(
                fs::read_to_string(worktree.join(format!("{side}.txt")))?.trim(),
                side
            );
            assert_eq!(
                Path::new(fs::read_to_string(root.join(format!("{side}.entered")))?.trim()),
                worktree
            );
            assert!(!repo.join(format!("{side}.txt")).exists());
        }
    }
    Ok(())
}

#[test]
fn zero_wait_drive_can_exit_before_an_external_ready_shell_command_finishes() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let db = tmp.path().join("run");
    let inbox = Inbox::open(&db)?;
    let task = inbox.enqueue("agy", "notify the host")?;
    // The foreground command must return before the hook can possibly finish.
    let hook = r#"cd "$(dirname "$QIAO_DB")" && while ! test -f release; do sleep 0.05; done && echo "$QIAO_TASK_ID" > notified"#;
    let drive = Command::new(env!("CARGO_BIN_EXE_qiao"))
        .arg("--db")
        .arg(&db)
        .args(["drive", "--work-dir"])
        .arg(tmp.path().join("work"))
        .env("QIAO_ON_EXTERNAL_READY", hook)
        .output()?;
    assert_eq!(drive.status.code(), Some(2));
    fs::write(tmp.path().join("release"), "")?;
    wait_for(|| Ok(tmp.path().join("notified").is_file()))?;
    assert_eq!(
        fs::read_to_string(tmp.path().join("notified"))?.trim(),
        task.id.to_string()
    );
    assert_eq!(inbox.get(task.id)?.status, "queued");
    Ok(())
}

#[test]
fn cancelled_branch_allows_an_independent_mcp_branch_to_release_a_local_worker() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let db = tmp.path().join("run");
    let ids = control::request(
        &db,
        json!({"op":"submit","request":"separate branches","pipeline":{"nodes":[
            {"id":"stop","agent":"agy","instruction":"cancel this"},
            {"id":"continue","agent":"agy","instruction":"keep this"},
            {"id":"tail","agent":"claude","role":"report","instruction":"use independent result","needs":["continue"]}
        ]}}),
    )?;
    script(
        &tmp.path().join("worker"),
        r#"#!/bin/sh
cat >/dev/null
echo '{"type":"result","is_error":false,"subtype":"success","result":"done"}'
"#,
    )?;
    let mut inbox = Inbox::open(&db)?;
    let victim = inbox.claim("agy")?.unwrap();
    control::request(&db, json!({"op":"cancel_task","task":victim.id}))?;
    control::request(
        &db,
        json!({"op":"start","work_dir":tmp.path().join("work")}),
    )?;
    let sibling = inbox.claim("agy")?.unwrap();
    assert_eq!(sibling.id, ids["continue"]);
    inbox.finish(sibling.id, sibling.token.as_deref().unwrap(), "delivered")?;
    wait_for(|| Ok(control::request(&db, json!({"op":"driver"}))?["state"] == "failed"))?;
    assert_eq!(
        inbox.get(ids["tail"].as_i64().unwrap())?.status,
        "completed"
    );
    assert!(!inbox.is_cancelled()?);
    Ok(())
}

#[test]
fn default_retry_policy_auto_retries_codex_usage_limit_on_coding_task() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let repo = control::project(root)?;
    let db = root.join("run.sqlite");
    let ids = control::request(
        &db,
        json!({"op":"submit","project":repo,"request":"codex capacity retry","pipeline":{"nodes":[
            {"id":"code","agent":"codex","model":"primary","reasoning_effort":"ultra","instruction":"make change"}
        ]}}),
    )?;
    let worker = root.join("codex");
    script(
        &worker,
        r#"#!/bin/sh
set -eu
dir=$(dirname "$0")
case "$1" in
  mcp) echo '[]'; exit 0 ;;
  exec)
    cat >/dev/null
    case " $* " in
      *' --model primary '*) ;;
      *) echo "missing model" >&2; exit 4 ;;
    esac
    case " $* " in
      *'model_reasoning_effort="ultra"'*) ;;
      *) echo "missing ultra effort" >&2; exit 5 ;;
    esac
    if test ! -f "$dir/seen"; then
      echo 1 > "$dir/seen"
      echo '{"type":"turn.failed","error":{"message":"You’ve hit your usage limit. Try again at 9:07 PM."}}'
      exit 1
    fi
    echo "retried ok" > retried.txt
    echo '{"type":"item.completed","item":{"type":"agent_message","text":"done after retry"}}'
    echo '{"type":"turn.completed"}'
    ;;
  *) exit 2 ;;
esac
"#,
    )?;
    let catalog = root.join("catalog");
    fs::write(&catalog, r#"{"codex":["primary"]}"#)?;
    let drive = Command::new(env!("CARGO_BIN_EXE_qiao"))
        .arg("--db")
        .arg(&db)
        .args(["drive", "--project"])
        .arg(&repo)
        .args(["--work-dir"])
        .arg(root.join("trees"))
        .env("QIAO_MODEL_CATALOG", &catalog)
        .env_remove("QIAO_MAGPIE_BIN")
        .env("QIAO_CODEX_BIN", &worker)
        .env("QIAO_MAX_AUTO_RETRY_DELAY_SECS", "1")
        .output()?;
    ensure!(
        drive.status.success(),
        "{}",
        String::from_utf8_lossy(&drive.stderr)
    );
    let inbox = Inbox::open_read_only(&db)?;
    let history = inbox.attempts(ids["code"].as_i64().unwrap())?;
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].status, "failed");
    let error = history[0].result.as_deref().unwrap();
    assert!(error.contains("You’ve hit your usage limit. Try again at 9:07 PM."));
    assert!(!error.contains("inspect retained worktree"), "{error}");
    let removed = root.join("trees/1-codex-1");
    assert!(!removed.exists());
    let list = Command::new("git")
        .current_dir(&repo)
        .args(["worktree", "list", "--porcelain"])
        .output()?;
    assert!(list.status.success());
    assert!(!String::from_utf8(list.stdout)?.contains("1-codex-1"));
    assert_eq!(history[1].status, "completed");
    assert_eq!(history[1].requested_model.as_deref(), Some("primary"));
    assert_eq!(history[1].requested_reasoning_effort.as_deref(), Some("ultra"));
    Ok(())
}

#[test]
fn coding_preflight_removes_only_untouched_transient_worktrees() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let project = control::project(root)?;
    let worker = root.join("worker");
    script(
        &worker,
        r#"#!/bin/sh
set -eu
test "$1" = mcp
message="usage limit reached"
case "$SCENARIO" in
  untracked) echo 'unfinished work' > partial.txt ;;
  committed) git -c user.name=Test -c user.email=test@example.org -c commit.gpgSign=false commit --quiet --allow-empty -m partial ;;
  permanent) message="invalid API key" ;;
esac
echo "$message" >&2
exit 1
"#,
    )?;
    for scenario in ["empty", "untracked", "committed", "permanent"] {
        let db = root.join(format!("{scenario}.sqlite"));
        let tree = root.join(scenario);
        control::request(
            &db,
            json!({"op":"submit","project":project,"request":"code","pipeline":{
                "nodes":[{"id":"code","agent":"codex","instruction":"code"}]
            }}),
        )?;
        let outcome = Command::new(env!("CARGO_BIN_EXE_qiao"))
            .arg("--db")
            .arg(&db)
            .args(["work", "--agent", "codex", "--project"])
            .arg(&project)
            .arg("--worktree")
            .arg(&tree)
            .env("QIAO_CODEX_BIN", &worker)
            .env("SCENARIO", scenario)
            .output()?;
        let attempts = Inbox::open_read_only(&db)?.attempts(1)?;
        let error = attempts[0]
            .result
            .as_deref()
            .context("missing worker diagnostic")?;
        assert_eq!(
            tree.join(".git").exists(),
            scenario != "empty",
            "{scenario}: {error}"
        );
        assert_eq!(
            error.contains("inspect retained worktree"),
            scenario != "empty",
            "{scenario}: {error}"
        );
        if scenario == "permanent" {
            assert!(!outcome.status.success());
            assert!(error.contains("invalid API key"));
            assert_eq!(attempts.len(), 1);
        } else {
            assert!(
                outcome.status.success(),
                "{}",
                String::from_utf8_lossy(&outcome.stderr)
            );
            assert!(error.contains("usage limit reached"));
            assert_eq!(attempts[1].status, "queued");
        }
        if scenario == "untracked" {
            assert_eq!(
                fs::read_to_string(tree.join("partial.txt"))?,
                "unfinished work\n"
            );
        }
    }
    Ok(())
}

#[test]
fn snapshot_and_status_show_the_same_pending_retry_and_agent_cooldown() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let db = temp.path().join("run.sqlite");
    control::request(
        &db,
        json!({"op":"submit","request":"report","pipeline":{
            "retry_policy":{"max_retries":3,"backoff_secs":10,"retry_on":["rate_limit"]},
            "nodes":[{"id":"first","agent":"codex","role":"report","instruction":"first"},
                     {"id":"second","agent":"codex","role":"report","instruction":"second"},
                     {"id":"third","agent":"claude","role":"report","instruction":"third"}]
        }}),
    )?;
    let legacy = control::request(&db, json!({"op":"snapshot"}))?;
    assert!(legacy.get("next_retry_at_ms").is_none() && legacy.get("agent_cooldowns").is_none());
    assert!(legacy["tasks"][0].get("retry_after_ms").is_none());
    let mut inbox = Inbox::open(&db)?;
    let first = inbox.claim("codex")?.unwrap();
    let reason = "You’ve hit your usage limit. Try again in 2 minutes.";
    inbox.fail_transient(
        first.id,
        first.token.as_deref().unwrap(),
        &format!("Codex reported a failed turn\n{reason}"),
        qiao_core::pipeline::TransientClass::RateLimit,
    )?;
    let snap = control::request(&db, json!({"op":"snapshot"}))?;
    let tasks = snap["tasks"].as_array().unwrap();
    let first = &tasks[0];
    assert_eq!(first["retry_error_class"], "rate_limit");
    assert_eq!(first["retry_reason"], reason);
    assert_eq!(first["auto_retries_used"], 1);
    assert_eq!(first["auto_retries_max"], 3);
    let due = first["retry_after_ms"].as_i64().unwrap();
    assert!(due > qiao_core::state_machine::now_epoch_ms());
    assert_eq!(snap["next_retry_at_ms"], due);
    assert_eq!(snap["agent_cooldowns"][0]["agent"], "codex");
    assert_eq!(snap["agent_cooldowns"][0]["reason"], reason);
    assert_eq!(tasks[1]["retry_error_class"], "rate_limit");
    assert_eq!(tasks[1]["auto_retries_used"], 0);
    assert!(tasks[1]["retry_after_ms"].as_i64().unwrap() > due);
    assert!(tasks[2].get("retry_after_ms").is_none());
    let task = control::request(&db, json!({"op":"status","task":first["id"]}))?;
    assert_eq!(task["retry_after_ms"], due);
    Ok(())
}

#[test]
fn zero_wait_driver_wakes_each_codex_task_at_its_persisted_deadline() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let db = temp.path().join("run.sqlite");
    let repo = control::project(temp.path())?;
    control::request(
        &db,
        json!({"op":"submit","request":"two changes","project":repo,"pipeline":{
            "retry_policy":{"max_retries":1,"backoff_secs":0,"retry_on":["rate_limit"]},
            "nodes":[{"id":"first","agent":"codex","instruction":"first"},
                     {"id":"second","agent":"codex","instruction":"second"}]
        }}),
    )?;
    let worker = temp.path().join("codex");
    script(
        &worker,
        r#"#!/bin/sh
set -eu
test "$1" = mcp
case "$PWD" in
  */1-codex-1) echo 'usage limit reached. Retry-After: 2' >&2 ;;
  *) echo 'invalid API key' >&2 ;;
esac
exit 1
"#,
    )?;
    let driver = Command::new(env!("CARGO_BIN_EXE_qiao"))
        .arg("--db")
        .arg(&db)
        .args(["drive", "--concurrency", "1", "--wait", "0", "--work-dir"])
        .arg(temp.path().join("trees"))
        .env("QIAO_CODEX_BIN", &worker)
        .env("QIAO_MAX_AUTO_RETRY_DELAY_SECS", "2")
        .spawn()?;
    let reader = Inbox::open_read_only(&db)?;
    wait_for(|| Ok(reader.retry_wakeup_ms()?.is_some()))?;
    let first_due = reader.get(1)?.retry_after_ms.unwrap();
    let second_due = reader.get(2)?.retry_after_ms.unwrap();
    assert_eq!(second_due - first_due, 2000);
    // Both final probes deliberately fail permanently. Their start times prove
    // that a zero external wait did not stop drive at either internal deadline.
    assert!(!driver.wait_with_output()?.status.success());
    let first = reader.attempts(1)?;
    let second = reader.attempts(2)?;
    assert_eq!(first.len(), 2);
    assert_eq!(second.len(), 1);
    assert!(first[1].started_at_ms.unwrap() >= first_due);
    assert!(second[0].started_at_ms.unwrap() >= second_due);
    for attempt in [&first[1], &second[0]] {
        assert!(
            attempt
                .result
                .as_deref()
                .unwrap()
                .contains("invalid API key")
        );
    }
    Ok(())
}
