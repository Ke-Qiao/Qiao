//! A fresh control client can reconnect to an independently running driver.
use anyhow::{Context, Result, ensure};
use qiao_core::Inbox;
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

fn request(db: &Path, op: Value) -> Result<Value> {
    let mut client = Command::new(env!("CARGO_BIN_EXE_qiao"))
        .args(["--db"])
        .arg(db)
        .arg("api")
        .env("QIAO_CODEX_BIN", db.with_file_name("worker"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    writeln!(
        client.stdin.take().unwrap(),
        "{}",
        json!({"v":1,"id":17,"request":op})
    )?;
    let output = client.wait_with_output()?;
    ensure!(
        output.status.success(),
        "control client exited unsuccessfully"
    );
    let reply: Value = serde_json::from_slice(&output.stdout)?;
    ensure!(
        reply["v"] == 1 && reply["id"] == 17 && reply.get("result").is_some(),
        "{reply}"
    );
    Ok(reply["result"].clone())
}

fn project(root: &Path) -> Result<PathBuf> {
    let repo = root.join("source");
    fs::create_dir(&repo)?;
    for args in [
        vec!["init", "-q", "-b", "main"],
        vec![
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@localhost",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "commit.gpgSign=false",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "Initial",
        ],
    ] {
        ensure!(
            Command::new("git")
                .current_dir(&repo)
                .args(args)
                .status()?
                .success(),
            "git init failed"
        );
    }
    Ok(repo)
}

fn wait_for(mut check: impl FnMut() -> Result<bool>) -> Result<()> {
    let start = Instant::now();
    while !check()? {
        ensure!(
            start.elapsed() < Duration::from_secs(8),
            "timeout waiting for backend"
        );
        thread::sleep(Duration::from_millis(30));
    }
    Ok(())
}

#[test]
fn detached_worker_reconnects_replays_events_and_stops_on_cancel() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let repo = project(tmp.path())?;
    let db = tmp.path().join("run.sqlite");
    let dir = tmp.path().join("trees");
    let worker = tmp.path().join("worker");
    fs::write(
        &worker,
        r#"#!/bin/sh
if [ "$1" = mcp ]; then echo '[]'; exit 0; fi
cat >/dev/null
echo ready > entered
(sleep 2; echo survived > survivor) &
wait
"#,
    )?;
    fs::set_permissions(&worker, fs::Permissions::from_mode(0o700))?;
    request(
        &db,
        json!({"op":"submit","project":repo,"request":"test","pipeline":{"nodes":[
            {"id":"plan","agent":"agy","instruction":"plan"},{"id":"code","agent":"codex","instruction":"code","needs":["plan"]}
        ]}}),
    )?;
    let initial = request(&db, json!({"op":"snapshot"}))?;
    let cursor = initial["cursor"].as_i64().context("no cursor")?;
    ensure!(
        initial["edges"] == json!([{"from":1,"to":2}]),
        "incorrect graph"
    );
    let start = json!({"op":"start","project":repo,"work_dir":dir});
    ensure!(request(&db, start.clone())?["state"] == "running");
    ensure!(request(&db, start).is_err(), "duplicate driver started");
    // The submitter and launcher above have both exited before the planner replies.
    let mut inbox = Inbox::open(&db)?;
    let plan = inbox.claim("agy")?.unwrap();
    inbox.finish(plan.id, plan.token.as_deref().unwrap(), "use our interface")?;
    let tree = dir.join("2-codex-1");
    wait_for(|| Ok(tree.join("entered").is_file()))?;
    ensure!(request(&db, json!({"op":"cancel"}))?["changed"] == true);
    ensure!(request(&db, json!({"op":"cancel"}))?["changed"] == false);
    wait_for(|| Ok(request(&db, json!({"op":"driver"}))?["state"] == "cancelled"))?;
    let cancelled = request(&db, json!({"op":"snapshot"}))?;
    ensure!(cancelled["status"] == "cancelled");
    ensure!(
        cancelled["tasks"][0]["status"] == "completed"
            && cancelled["tasks"][1]["status"] == "blocked"
    );
    let mut after = cursor;
    while after < cancelled["cursor"].as_i64().unwrap() {
        let page = request(&db, json!({"op":"events","after":after,"limit":1}))?;
        let seq = page["events"][0]["seq"]
            .as_i64()
            .context("missing replay event")?;
        ensure!(seq > after && page["next_cursor"] == seq);
        after = seq;
    }
    thread::sleep(Duration::from_millis(2100));
    ensure!(
        !tree.join("survivor").exists(),
        "cancelled grandchild still running"
    );
    ensure!(
        !repo.join("entered").exists(),
        "source checkout was changed"
    );
    Ok(())
}

#[test]
fn framing_recovers_from_bad_or_oversized_requests() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let db = tmp.path().join("unused");
    let mut child = Command::new(env!("CARGO_BIN_EXE_qiao"))
        .arg("--db")
        .arg(&db)
        .arg("api")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut input = child.stdin.take().unwrap();
    writeln!(input, "broken")?;
    input.write_all(&vec![b'x'; 2 * 1024 * 1024 + 2])?;
    writeln!(input)?;
    writeln!(input, r#"{{"v":99,"id":2,"request":{{"op":"doctor"}}}}"#)?;
    writeln!(input, r#"{{"v":1,"id":3,"request":{{"op":"doctor"}}}}"#)?;
    drop(input);
    let out = child.wait_with_output()?;
    let replies = String::from_utf8(out.stdout)?
        .lines()
        .map(serde_json::from_str)
        .collect::<serde_json::Result<Vec<Value>>>()?;
    assert_eq!(replies.len(), 4);
    assert_eq!(replies[0]["error"]["code"], "invalid_request");
    assert_eq!(replies[1]["error"]["code"], "frame_too_large");
    assert_eq!(replies[2]["error"]["code"], "unsupported_version");
    assert!(replies[3]["result"].is_array());
    assert!(!db.exists());
    Ok(())
}
