//! A new control client resumes a failed or revised pipeline using its saved start arguments.
#[path = "support/control.rs"]
mod control;

use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::Command,
    thread,
    time::{Duration, Instant},
};

fn wait_for_driver(db: &Path, state: &str) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let driver = control::request(db, json!({"op":"driver"}))?;
        if driver["state"] == state {
            return Ok(());
        }
        ensure!(
            driver["state"] == "running" && Instant::now() < deadline,
            "expected {state}, driver reported {driver}"
        );
        thread::sleep(Duration::from_millis(30));
    }
}

#[test]
fn resume_from_another_client_keeps_the_recipe_and_successful_sibling() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let repo = control::project(tmp.path())?;
    let db = tmp.path().join("run.sqlite");
    let dir = tmp.path().join("work trees");
    let worker = tmp.path().join("worker");
    fs::write(
        &worker,
        r#"#!/bin/sh
set -eu
if [ "$1" = mcp ]; then echo '[]'; exit 0; fi
cat >/dev/null
case "$1" in
  -p) echo peer > peer
      echo '{"type":"result","is_error":false,"subtype":"success","result":"peer done"}' ;;
  exec) case "$PWD" in *-codex-1) exit 1;; esac
      if test -f server; then echo revised > server; else echo fixed > server; fi
      echo '{"type":"item.completed","item":{"type":"agent_message","text":"server done"}}'
      echo '{"type":"turn.completed"}' ;;
  *) exit 2 ;;
esac
"#,
    )?;
    fs::set_permissions(&worker, fs::Permissions::from_mode(0o700))?;
    let check = tmp.path().join("contract with spaces.sh");
    fs::write(
        &check,
        r#"set -eu
test "$#" = 3 && test "$1" = 'two words' && test "$2" = '' && test "$3" = '*; $literal' || exit 19
test "$(cat peer)" = peer
cat server
"#,
    )?;
    let argv = [
        "/bin/sh",
        check.to_str().unwrap(),
        "two words",
        "",
        "*; $literal",
    ];
    let api = |op| control::request(&db, op);
    let cli = |cwd: &Path| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_qiao"));
        cmd.current_dir(cwd)
            .arg("--db")
            .arg(&db)
            .env("QIAO_CODEX_BIN", &worker)
            .env("QIAO_CLAUDE_BIN", &worker);
        cmd
    };
    let ids = api(
        json!({"op":"submit","project":repo,"request":"fix the server","pipeline":{"nodes":[
            {"id":"server","agent":"codex","instruction":"fix the server"},
            {"id":"peer","agent":"claude","instruction":"write the peer"},
            {"id":"check","agent":"integrator","instruction":"check both","needs":["server","peer"]}
        ]}}),
    )?;
    let snapshot = || api(json!({"op":"snapshot"}));
    let initial = snapshot()?;
    assert!(api(json!({"op":"run_config"}))?.is_null());
    ensure!(
        api(json!({"op":"resume"}))
            .unwrap_err()
            .to_string()
            .contains("start")
    );
    assert_eq!(snapshot()?, initial);
    api(json!({"op":"set_model_policy","require_choice":true}))?;
    let start = cli(tmp.path())
        .args([
            "start",
            "--project",
            "source",
            "--work-dir",
            "work trees",
            "--",
        ])
        .args(argv)
        .output()?;
    ensure!(
        start.status.success(),
        "{}",
        String::from_utf8_lossy(&start.stderr)
    );
    let launched: Value = serde_json::from_slice(&start.stdout)?;
    let config =
        json!({"project":repo.canonicalize()?,"work_dir":dir.canonicalize()?,"check":argv});
    assert_eq!(api(json!({"op":"run_config"}))?, config);
    let query = cli(&repo).arg("run-config").output()?;
    assert_eq!(serde_json::from_slice::<Value>(&query.stdout)?, config);
    assert_eq!(api(json!({"op":"resume"}))?["pid"], launched["pid"]);
    api(json!({"op":"set_model_policy","require_choice":false}))?;
    wait_for_driver(&db, "failed")?;
    let attempts = |task: &Value| api(json!({"op":"attempts","task":task}));
    let peer = attempts(&ids["peer"])?;
    assert_eq!(peer.as_array().unwrap().len(), 1);
    assert_eq!(peer[0]["status"], "completed");

    api(json!({"op":"set_model_policy","require_choice":true}))?;
    api(json!({"op":"retry","task":ids["server"],"expected_attempt":1}))?;
    // Keep the worker waiting for a choice while two reconnected clients resume the same run.
    let resumed = cli(&repo)
        .arg("resume")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()?;
    let concurrent = api(json!({"op":"resume"}))?;
    let resumed = resumed.wait_with_output()?;
    ensure!(
        resumed.status.success(),
        "{}",
        String::from_utf8_lossy(&resumed.stderr)
    );
    let resumed_driver: Value = serde_json::from_slice(&resumed.stdout)?;
    assert_eq!(resumed_driver["pid"], concurrent["pid"]);
    api(
        json!({"op":"select_model","task":ids["server"],"expected_attempt":2,"default_model":true}),
    )?;
    wait_for_driver(&db, "completed")?;
    let review = || api(json!({"op":"review","task":ids["check"]}));
    let first = review()?;
    assert_eq!(first["attempt"], 1);
    assert!(
        first["check_log"]
            .as_str()
            .unwrap()
            .lines()
            .any(|line| line == "fixed")
    );
    assert_eq!(attempts(&ids["peer"])?, peer);
    let server = attempts(&ids["server"])?;
    assert_eq!(server[0]["status"], "failed");
    assert_eq!(server[1]["status"], "completed");

    api(
        json!({"op":"revise","task":ids["server"],"expected_attempt":2,"feedback":"revise the server"}),
    )?;
    api(json!({"op":"resume"}))?;
    wait_for_driver(&db, "completed")?;
    let second = review()?;
    assert_eq!(second["attempt"], 2);
    assert_ne!(second["commit"], first["commit"]);
    assert!(
        second["check_log"]
            .as_str()
            .unwrap()
            .lines()
            .any(|line| line == "revised")
    );
    assert_eq!(attempts(&ids["peer"])?, peer);
    assert_eq!(attempts(&ids["server"])?[2]["status"], "completed");
    assert!(dir.join("3-integration-2").join("server").is_file());
    assert!(snapshot()?["approval"].is_null());
    assert!(!repo.join("server").exists());
    assert_eq!(api(json!({"op":"run_config"}))?, config);
    Ok(())
}
