//! Staged plans use the public MCP and driver with real commits and controlled native CLIs.
#[path = "support/control.rs"]
mod control;
#[path = "support/mcp.rs"]
mod mcp;

use anyhow::{Context, Result, ensure};
use qiao_core::Inbox;
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::Command,
    thread,
    time::{Duration, Instant},
};

fn wait_for(description: &str, mut ready: impl FnMut() -> Result<bool>) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(12);
    while !ready()? {
        ensure!(
            Instant::now() < deadline,
            "timed out waiting for {description}"
        );
        thread::sleep(Duration::from_millis(25));
    }
    Ok(())
}

fn git(repo: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new("git").args(args).current_dir(repo).output()?;
    ensure!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?.trim_end().to_owned())
}

// Keep the external markers and rendezvous outside Git so each candidate contains only its own change.
const WORKER: &str = r#"#!/bin/sh
set -eu
root=$(dirname "$0")
case "$1" in
    mcp) echo '[]'; exit ;;
    check)
        test "$(cat contract)" = schema-v2
        test "$(cat backend)" = "api: schema-v2"
        test "$(cat frontend)" = "page: schema-v2"
        echo combined-contract-passed
        exit ;;
esac
input=$(cat)
case "$input" in
    *WRITE_API*) job=backend ;;
    *WRITE_PAGE*) job=frontend ;;
    *DEFINE_CONTRACT*) job=contract ;;
    *) exit 3 ;;
esac
echo "$job" >> "$root/$job.calls"
case "$job/$1" in
    contract/exec)
        while ! test -f "$root/publish-contract"; do test -d "$root" || exit 3; sleep 0.03; done
        echo schema-v2 > contract ;;
    backend/exec|frontend/-p)
        test "$(cat contract)" = schema-v2
        case "$input" in *schema-delivered*) ;; *) exit 3 ;; esac
        while ! test -f "$root/finish-parallel"; do test -d "$root" || exit 3; sleep 0.03; done
        if test "$job" = frontend; then
            test -f "$root/repair" || exit 4
            echo "page: $(cat contract)" > frontend
        else
            echo "api: $(cat contract)" > backend
        fi ;;
    *) exit 3 ;;
esac
if test "$1" = exec; then
    echo '{"type":"item.completed","item":{"type":"agent_message","text":"schema-delivered"}}'
    echo '{"type":"turn.completed"}'
else
    echo '{"type":"result","subtype":"success","is_error":false,"result":"Page delivered"}'
fi
"#;

#[test]
fn staged_dispatch_waits_for_the_contract_and_retries_only_the_failed_consumer() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let repo = control::project(root)?;
    let base = git(&repo, &["rev-parse", "HEAD"])?;
    let db = root.join("run.sqlite");
    let api = |op| control::request(&db, op);
    let worker = root.join("worker");
    fs::write(&worker, WORKER)?;
    fs::set_permissions(&worker, fs::Permissions::from_mode(0o700))?;
    let flow: Value = serde_json::from_str(include_str!("../../../examples/dispatch.json"))?;
    let ids = api(
        json!({"op":"submit","pipeline":flow,"request":"Build the schema consumers","project":repo}),
    )?;
    let mut agy = mcp::Host::start(&db);
    agy.initialize("staged-plan-fixture");
    let planner = agy.call("claim_task", json!({}))?["task"].clone();
    assert_eq!(planner["id"], ids["plan"]);
    let result = json!({"summary":"Both consumers must implement the agreed schema.","tasks":[
        {"id":"frontend","agent":"claude","instruction":"WRITE_PAGE","needs":["contract"]},
        {"id":"backend","agent":"codex","instruction":"WRITE_API","needs":["contract"]},
        {"id":"contract","agent":"codex","instruction":"DEFINE_CONTRACT"}
    ]});
    let payload = json!({"id":planner["id"],"token":planner["token"],"result":result.to_string()});
    let initial = api(json!({"op":"snapshot"}))?;
    let preview = agy.call("preview_plan", payload.clone())?;
    assert_eq!(preview["tasks"].as_array().unwrap().len(), 3);
    assert_eq!(api(json!({"op":"snapshot"}))?, initial);
    agy.call("complete_task", payload)?;
    let published = api(json!({"op":"dispatch_plan","task":ids["plan"]}))?;
    let assignments = published["tasks"]
        .as_array()
        .context("missing published assignments")?;
    let task = |name| -> Result<i64> {
        assignments
            .iter()
            .find(|a| a["id"] == name)
            .and_then(|a| a["task_id"].as_i64())
            .context("missing published task id")
    };
    let (contract, frontend, backend) = (task("contract")?, task("frontend")?, task("backend")?);
    let calls = |job: &str| root.join(format!("{job}.calls"));
    let review = |task| api(json!({"op":"review","task":task}));
    let attempts = |task| api(json!({"op":"attempts","task":task}));
    // If the test exits before AGY completes its report, let the detached driver wind down.
    struct Cleanup(Inbox);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = self.0.cancel_run();
        }
    }
    let _cleanup = Cleanup(Inbox::open(&db)?);
    api(
        json!({"op":"start","project":repo,"work_dir":root.join("work"),"check":[worker,"check"]}),
    )?;
    wait_for("the contract worker", || Ok(calls("contract").exists()))?;
    let inbox = Inbox::open_read_only(&db)?;
    assert_eq!(inbox.get(contract)?.status, "claimed");
    let readiness = api(json!({"op":"readiness"}))?;
    for (id, job) in [(frontend, "frontend"), (backend, "backend")] {
        let queued = readiness["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["id"] == id)
            .context("missing consumer readiness")?;
        assert_eq!(queued["status"], "queued");
        assert_eq!(queued["waiting_on"], json!([contract]));
        assert_eq!(queued["next_for_role"], false);
        assert!(!calls(job).exists());
    }
    fs::write(root.join("publish-contract"), "")?;
    wait_for("both consumers to enter", || {
        Ok(calls("frontend").exists() && calls("backend").exists())
    })?;
    for id in [frontend, backend] {
        assert_eq!(inbox.get(id)?.status, "claimed");
    }
    fs::write(root.join("finish-parallel"), "")?;
    wait_for("the failed run to settle", || {
        Ok(api(json!({"op":"driver"}))?["state"] == "failed")
    })?;
    let contract_sha = review(contract)?["commit"].as_str().unwrap().to_owned();
    let backend_sha = review(backend)?["commit"].as_str().unwrap().to_owned();
    assert_eq!(
        git(&repo, &["rev-parse", &format!("{backend_sha}^")])?,
        contract_sha
    );
    assert_eq!(attempts(frontend)?[0]["status"], "failed");
    assert_eq!(inbox.get(ids["test"].as_i64().unwrap())?.status, "blocked");
    assert!(agy.call("claim_task", json!({}))?["task"].is_null());

    fs::write(root.join("repair"), "")?;
    api(json!({"op":"retry","task":frontend,"expected_attempt":1}))?;
    api(json!({"op":"resume"}))?;
    let integration = ids["test"].as_i64().unwrap();
    wait_for("the combined check", || {
        Ok(inbox.get(integration)?.status == "completed")
    })?;
    let tested = review(integration)?;
    let candidate = tested["commit"].as_str().unwrap();
    assert!(
        tested["check_log"]
            .as_str()
            .unwrap()
            .lines()
            .any(|line| line == "combined-contract-passed")
    );
    assert_eq!(review(contract)?["commit"], contract_sha);
    assert_eq!(review(backend)?["commit"], backend_sha);
    let frontend_sha = review(frontend)?["commit"].as_str().unwrap().to_owned();
    assert_eq!(
        git(&repo, &["rev-parse", &format!("{frontend_sha}^")])?,
        contract_sha
    );
    for sha in [&contract_sha, &backend_sha, &frontend_sha] {
        git(&repo, &["merge-base", "--is-ancestor", sha, candidate])?;
    }
    for (job, id, expected) in [
        ("contract", contract, 1),
        ("backend", backend, 1),
        ("frontend", frontend, 2),
    ] {
        assert_eq!(fs::read_to_string(calls(job))?.lines().count(), expected);
        assert_eq!(attempts(id)?.as_array().unwrap().len(), expected);
    }
    assert_eq!(
        api(json!({"op":"dispatch_plan","task":ids["plan"]}))?,
        published
    );
    let report = agy.call("claim_task", json!({}))?["task"].clone();
    assert_eq!(report["id"], ids["report"]);
    assert!(report["instruction"].as_str().unwrap().contains(candidate));
    agy.call("complete_task", json!({"id":report["id"],"token":report["token"],"result":format!("Consumers passed at {candidate}")}))?;
    agy.close();
    wait_for("AGY report completion", || {
        Ok(api(json!({"op":"driver"}))?["state"] == "completed")
    })?;
    assert_eq!(git(&repo, &["rev-parse", "HEAD"])?, base);
    // The report was still pending at the first review; only the completed run publishes a revision.
    assert!(tested["review_revision"].is_null());
    let ready = review(integration)?;
    assert_eq!(ready["commit"], tested["commit"]);
    let snapshot = api(json!({"op":"snapshot"}))?;
    assert_eq!(snapshot["active_review_task_id"], integration);
    assert_eq!(snapshot["active_review_revision"], ready["review_revision"]);
    api(
        json!({"op":"approve","project":repo,"task":integration,"expect":ready["commit"],
              "review_revision":ready["review_revision"]}),
    )?;
    assert_eq!(git(&repo, &["rev-parse", "main"])?, candidate);
    assert_eq!(
        fs::read_to_string(repo.join("frontend"))?,
        "page: schema-v2\n"
    );
    assert_eq!(
        fs::read_to_string(repo.join("backend"))?,
        "api: schema-v2\n"
    );
    Ok(())
}
