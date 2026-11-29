//! Actual operator CLI and JSON-lines IPC, with service auth sent over stdin, never argv.
#[path = "support/control.rs"]
mod control;
use anyhow::{Result, ensure};
use qiao_core::{
    Inbox,
    state_machine::{DEFAULT_EXPORT_POLICY_TOML, now_epoch_ms},
};
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::Path,
    process::{Command, Stdio},
};
fn cli(db: &Path, args: &[&str], input: Option<&Value>) -> Result<Value> {
    let mut c = Command::new(env!("CARGO_BIN_EXE_qiao"))
        .arg("--db")
        .arg(db)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut pipe = c.stdin.take().unwrap();
    if let Some(v) = input {
        serde_json::to_writer(&mut pipe, v)?;
        pipe.write_all(b"\n")?;
    }
    drop(pipe);
    let out = c.wait_with_output()?;
    ensure!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(serde_json::from_slice(&out.stdout)?)
}
#[test]
fn f9_cli_and_ipc_share_snapshot_scope_policy_and_follow_up_receipts() -> Result<()> {
    let t = tempfile::tempdir()?;
    let p = control::project(t.path())?;
    let db = t.path().join("run.sqlite");
    fs::write(p.join("ok.rs"), "fn demo() {} // Bearer local_fixture\n")?;
    fs::write(p.join("hidden.custom"), "private-file-fixture")?;
    for args in [
        vec!["add", "."],
        vec![
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "commit.gpgSign=false",
            "-c",
            "user.name=Tests",
            "-c",
            "user.email=t@localhost",
            "commit",
            "-qm",
            "inputs",
        ],
    ] {
        ensure!(
            Command::new("git")
                .current_dir(&p)
                .args(args)
                .status()?
                .success(),
            "git fixture failed"
        );
    }
    let policy = t.path().join("export.toml");
    fs::write(
        &policy,
        DEFAULT_EXPORT_POLICY_TOML.replace("\".env\"", "\"*.custom\", \".env\""),
    )?;
    let flow = t.path().join("flow.json");
    fs::write(
        &flow,
        serde_json::to_vec(&json!({"nodes":[
        {"id":"backend","agent":"codex","instruction":"code"},{"id":"plan","agent":"agy","needs":["backend"],"instruction":"inspect"}],
        "attachments":[{"service":"dot","modes":["follow_up"],"visible_scope":{"scope":"node_slugs","targets":["plan"]}}]}))?,
    )?;
    let ids = cli(
        &db,
        &[
            "pipeline",
            "--file",
            flow.to_str().unwrap(),
            "--export-policy",
            policy.to_str().unwrap(),
            "--project",
            p.to_str().unwrap(),
            "inspect",
        ],
        None,
    )?;
    fs::remove_file(policy)?; // no filesystem policy needed on re-open
    let mut op = Inbox::open(&db)?;
    let project = op.project()?.unwrap();
    let code = op.claim("codex")?.unwrap();
    op.finish(
        code.id,
        &code.token.unwrap(),
        &json!({"project":project,"commit":project.base,"summary":"baseline"}).to_string(),
    )?;
    let (_, owner) = op.issue_service_credential("agy", now_epoch_ms())?;
    let (cred, watch) = op.issue_service_credential("dot", now_epoch_ms())?;
    let claim = op
        .claim_service_task_at(&owner, "get", None, now_epoch_ms, || Ok(()))?
        .unwrap();
    let sid = claim.snapshot_id;
    let s = sid.to_string();
    let auth = json!({"service_token":watch});
    let executor = json!({"service_token":owner,"task_id":claim.task_id,"claim_seq":claim.claim_seq,"claim_token":claim.token});
    let api = |q| control::request(&db, q);
    let tree = cli(&db, &["snapshot-tree", &s], Some(&auth))?;
    assert_eq!(
        tree,
        api(json!({"op":"snapshot_tree","auth":auth,"snapshot_id":sid}))?
    );
    assert!(
        tree["omitted_manifest"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["path"] == "hidden.custom")
    );
    let lines = cli(
        &db,
        &[
            "snapshot-read-file",
            &s,
            "ok.rs",
            "--start-line",
            "1",
            "--end-line",
            "1",
        ],
        Some(&executor),
    )?;
    assert_eq!(
        lines,
        api(
            json!({"op":"snapshot_read_file","auth":executor,"snapshot_id":sid,"path":"ok.rs","start_line":1,"end_line":1})
        )?
    );
    assert!(!lines.to_string().contains("local_fixture"));
    let search = cli(&db, &["snapshot-search", &s, "demo"], Some(&auth))?;
    assert_eq!(search["matches"][0]["line"], 1);
    assert_eq!(
        search,
        api(
            json!({"op":"snapshot_search","auth":auth,"snapshot_id":sid,"query":"demo","max_matches":100})
        )?
    );
    let artifact = cli(
        &db,
        &[
            "snapshot-read-artifact",
            &s,
            "--target-task-id",
            &code.id.to_string(),
            "--target-attempt",
            "1",
            "--kind",
            "diff",
        ],
        Some(&executor),
    )?;
    assert_eq!(artifact["total_bytes"], 0);
    assert_eq!(
        artifact,
        api(
            json!({"op":"snapshot_read_artifact","auth":executor,"snapshot_id":sid,"target_task_id":code.id,"target_attempt":1,"kind":"diff","offset":0,"limit":4096})
        )?
    );
    assert!(api(json!({"op":"snapshot_read_artifact","auth":auth,"snapshot_id":sid,"target_task_id":code.id,"target_attempt":1,"kind":"diff","offset":0,"limit":8})).is_err());
    assert!(api(json!({"op":"snapshot_tree","auth":{"service_token":watch,"claim_token":"partial"},"snapshot_id":sid})).is_err());
    let body = json!({"service_token":watch,"request_id":"card1","task_id":ids["plan"],"severity":"info","summary":"Bearer local_card_fixture"});
    let card = cli(&db, &["post-follow-up"], Some(&body))?;
    let mut replay = body.clone();
    replay["op"] = json!("post_follow_up");
    assert_eq!(card, api(replay.clone())?);
    assert!(!card.to_string().contains("local_card_fixture"));
    let page = cli(&db, &["poll-service-events"], Some(&auth))?;
    assert_eq!(
        page,
        api(json!({"op":"poll_service_events","service_token":watch,"limit":100}))?
    );
    assert_eq!(
        page["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["kind"] == "follow_up_posted")
            .count(),
        1
    );
    let ack = cli(
        &db,
        &["ack-service-events", &page["next_seq"].to_string()],
        Some(&auth),
    )?;
    assert_eq!(ack["acked_seq"], page["next_seq"]);
    assert_eq!(
        cli(&db, &["follow-ups"], None)?,
        api(json!({"op":"follow_ups","after_id":0,"limit":100}))?
    );
    op.revoke_service_credential(cred, now_epoch_ms())?;
    assert!(cli(&db, &["snapshot-tree", &s], Some(&auth)).is_err());
    assert!(api(replay).is_err());
    Ok(())
}
