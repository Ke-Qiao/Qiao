//! A fresh control client can reconnect to an independently running driver.
use anyhow::{Context, Result, ensure};
#[path = "support/control.rs"]
mod control;
#[path = "support/mcp.rs"]
mod mcp;

use control::{project, request};
use qiao_core::Inbox;
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    os::unix::fs::PermissionsExt,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

fn question_input() -> Value {
    json!({"title":"Release audience","questions":[{"id":"scope","question":"Who gets access?",
        "options":[{"label":"Pilot","recommended":true},{"label":"Everyone"}]}]})
}

fn send_question(host: &mut mcp::Host, arguments: Value) {
    host.send(json!({"jsonrpc":"2.0","id":27,"method":"tools/call",
        "params":{"name":"ask_user","arguments":arguments}}));
}

#[test]
fn mcp_ask_waits_for_ipc_answer_on_the_same_claim() -> Result<()> {
    let root = tempfile::tempdir()?;
    let db = root.path().join("run.sqlite");
    let mut inbox = Inbox::open(&db)?;
    let id = inbox.enqueue("codex", "Plan a release")?.id;
    let claim = inbox.claim_attempt("codex", id, 1)?.unwrap();
    let mut host = mcp::Host::spawn(
        Command::new(env!("CARGO_BIN_EXE_qiao"))
            .args(["mcp-ask", "--db"])
            .arg(&db)
            .args([
                "--task",
                &id.to_string(),
                "--attempt",
                "1",
                "--token",
                claim.token.as_deref().unwrap(),
            ]),
    );
    host.initialize("native-test");
    let catalog = host.request("tools/list", json!({}))["result"]["tools"].clone();
    let tools = catalog.as_array().unwrap();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0]["name"], "ask_user");
    let mut invalid = question_input();
    invalid["token"] = json!("override");
    assert!(host.call("ask_user", invalid).is_err());

    send_question(&mut host, question_input());
    wait_for(|| inbox.has_pending_question(id, 1))?;
    let cards = request(&db, json!({"op":"questions","task":id}))?;
    let card = &cards[0];
    let question_id = card["id"].as_i64().unwrap();
    assert_eq!(card["task_id"], id);
    assert_eq!(card["attempt"], 1);
    assert_eq!(card["status"], "pending");
    assert_eq!(card["allow_skip"], true);
    assert!(card.get("answers").is_none());
    assert_eq!(
        request(&db, json!({"op":"snapshot"}))?["pending_questions"],
        cards
    );
    assert_eq!(inbox.get(id)?.status, "claimed");
    assert!(matches!(
        host.receive(Duration::from_millis(50)),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout)
    ));

    let answers =
        json!([{"question_id":"scope","selected_labels":["Pilot"],"custom_text":"Internal staff"}]);
    let started = Instant::now();
    let updated = request(
        &db,
        json!({"op":"answer_question","question_id":question_id,"answers":answers}),
    )?;
    let reply = host.receive(Duration::from_secs(1))?;
    assert!(started.elapsed() < Duration::from_secs(1));
    assert_eq!(reply["id"], 27);
    let content = &reply["result"]["structuredContent"];
    assert_eq!(content["question_id"], question_id);
    assert_eq!(content["status"], "answered");
    assert_eq!(content["answers"], answers);
    assert!(content["summary"].as_str().unwrap().contains("Pilot"));
    assert_eq!(updated["answers"], answers);
    assert!(updated["answered_at_ms"].is_i64());
    assert_eq!(request(&db, json!({"op":"questions"}))?, json!([updated]));
    assert_eq!(
        request(&db, json!({"op":"snapshot"}))?["pending_questions"],
        json!([])
    );
    assert!(
        request(
            &db,
            json!({"op":"answer_question","question_id":question_id,"skipped":true})
        )
        .is_err()
    );
    assert_eq!(inbox.get(id)?.status, "claimed");
    host.close();
    Ok(())
}

#[test]
fn external_ask_user_checks_role_and_receipt_and_propagates_skip_and_cancel() -> Result<()> {
    let root = tempfile::tempdir()?;
    let db = root.path().join("run.sqlite");
    let mut inbox = Inbox::open(&db)?;
    let id = inbox.enqueue("planner", "Draft a plan")?.id;
    let mut host = mcp::Host::start_as(&db, "planner");
    host.initialize("external-test");
    let claim = host.call("claim_task", json!({}))?;
    let mut args = question_input();
    args["id"] = json!(id);
    args["token"] = claim["task"]["token"].clone();

    let mut other = mcp::Host::start_as(&db, "another-role");
    other.initialize("external-wrong-role");
    assert!(other.call("ask_user", args.clone()).is_err());
    other.close();

    send_question(&mut host, args.clone());
    wait_for(|| inbox.has_pending_question(id, 1))?;
    host.send(json!({"jsonrpc":"2.0","method":"notifications/cancelled",
        "params":{"requestId":27,"reason":"Withdraw this question"}}));
    wait_for(|| Ok(!inbox.has_pending_question(id, 1)?))?;
    assert_eq!(inbox.list_questions(Some(id))?[0].status, "cancelled");

    send_question(&mut host, args.clone());
    wait_for(|| inbox.has_pending_question(id, 1))?;
    let first = inbox.pending_questions()?.remove(0);
    request(
        &db,
        json!({"op":"answer_question","question_id":first.id,"skipped":true}),
    )?;
    let reply = host.receive(Duration::from_secs(1))?;
    assert_eq!(reply["result"]["structuredContent"]["status"], "skipped");

    send_question(&mut host, args);
    wait_for(|| inbox.has_pending_question(id, 1))?;
    inbox.cancel_run()?;
    let reply = host.receive(Duration::from_secs(1))?;
    assert_eq!(reply["result"]["isError"], true);
    assert!(
        reply["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("cancelled")
    );
    assert!(inbox.pending_questions()?.is_empty());
    host.close();
    Ok(())
}

#[test]
fn coding_mcp_ask_user_resumes_its_claimed_worktree() -> Result<()> {
    let root = tempfile::tempdir()?;
    let repo = project(root.path())?;
    let db = root.path().join("run.sqlite");
    let ids = request(
        &db,
        json!({"op":"submit","project":repo,"request":"Build a pilot","pipeline":{
            "nodes":[{"id":"edit","agent":"external","role":"code","instruction":"Implement the release."}]
        }}),
    )?;
    let mut host = mcp::Host::spawn(
        Command::new(env!("CARGO_BIN_EXE_qiao"))
            .arg("--db")
            .arg(&db)
            .args(["mcp", "--agent", "external", "--coding-work-dir"])
            .arg(root.path().join("trees")),
    );
    host.initialize("code-test");
    let claim = host.call("claim_code", json!({"id":ids["edit"],"attempt":1}))?;
    let task = &claim["task"];
    let id = task["id"].as_i64().context("expected coding claim")?;
    let mut args = question_input();
    args["id"] = json!(id);
    args["token"] = task["token"].clone();
    send_question(&mut host, args);
    let inbox = Inbox::open_read_only(&db)?;
    wait_for(|| inbox.has_pending_question(id, 1))?;
    let question = inbox.pending_questions()?.remove(0);
    let answers = json!([{"question_id":"scope","selected_labels":["Pilot"]}]);
    request(
        &db,
        json!({"op":"answer_question","question_id":question.id,"answers":answers}),
    )?;
    let reply = host.receive(Duration::from_secs(1))?;
    assert_eq!(reply["result"]["structuredContent"]["answers"], answers);
    let state = host.call(
        "code_status",
        json!({"id":id,"attempt":1,"token":task["token"]}),
    )?;
    assert_eq!(state["status"], "claimed");
    assert!(std::path::Path::new(claim["worktree"].as_str().unwrap()).is_dir());
    host.close();
    Ok(())
}

#[test]
fn killed_mcp_ask_releases_its_card_and_same_claim_can_ask_again() -> Result<()> {
    let root = tempfile::tempdir()?;
    let db = root.path().join("run.sqlite");
    let mut inbox = Inbox::open(&db)?;
    let id = inbox.enqueue("planner", "Plan a release")?.id;
    let claim = inbox.claim_attempt("planner", id, 1)?.unwrap();
    let start = || {
        let mut host = mcp::Host::spawn(
            Command::new(env!("CARGO_BIN_EXE_qiao"))
                .args(["mcp-ask", "--db"])
                .arg(&db)
                .args([
                    "--task",
                    &id.to_string(),
                    "--attempt",
                    "1",
                    "--token",
                    claim.token.as_deref().unwrap(),
                ]),
        );
        host.initialize("crash-test");
        host
    };
    let mut first = start();
    send_question(&mut first, question_input());
    wait_for(|| inbox.has_pending_question(id, 1))?;
    let gone = inbox.pending_questions()?.remove(0);
    first.child.kill()?;
    first.child.wait()?;
    assert_eq!(
        request(&db, json!({"op":"snapshot"}))?["pending_questions"],
        json!([])
    );
    assert_eq!(
        request(&db, json!({"op":"questions"}))?[0]["status"],
        "cancelled"
    );
    assert!(
        request(
            &db,
            json!({"op":"answer_question","question_id":gone.id,"skipped":true})
        )
        .is_err()
    );

    let mut second = start();
    send_question(&mut second, question_input());
    wait_for(|| inbox.has_pending_question(id, 1))?;
    let next = inbox.pending_questions()?.remove(0);
    assert!(next.id > gone.id);
    request(
        &db,
        json!({"op":"answer_question","question_id":next.id,"skipped":true}),
    )?;
    assert_eq!(
        second.receive(Duration::from_secs(1))?["result"]["structuredContent"]["status"],
        "skipped"
    );
    second.close();
    Ok(())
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
fn continue_task_queues_a_reply_then_starts_and_resumes_a_standalone_driver() -> Result<()> {
    let root = tempfile::tempdir()?;
    let db = root.path().join("text.sqlite");
    let initial = request(&db, json!({"op":"submit_auto","request":"Plan a launch"}))?["auto"]
        .as_i64()
        .unwrap();
    let mut inbox = Inbox::open_existing(&db)?;
    let claim = inbox.claim_attempt("agy-cli", initial, 1)?.unwrap();
    inbox.finish(initial, &claim.token.unwrap(), "What size?")?;
    assert_eq!(
        request(&db, json!({"op":"snapshot"}))?["can_continue_conversation"],
        true
    );
    let second = request(
        &db,
        json!({
            "op":"continue_task","task":initial,"message":"Small","agent":"agy-cli","start_driver":false
        }),
    )?;
    assert_eq!(second["status"], "queued");
    assert_eq!(second["node_key"], "reply-2");
    assert_eq!(second["role"], "plan");
    assert_eq!(
        request(&db, json!({"op":"snapshot"}))?["can_continue_conversation"],
        false
    );
    assert!(
        request(
            &db,
            json!({"op":"continue_task","task":initial,"message":"duplicate"})
        )
        .is_err()
    );
    assert!(request(&db, json!({"op":"run_config"}))?.is_null());
    let second = second["id"].as_i64().unwrap();
    let claim = inbox.claim_attempt("agy-cli", second, 1)?.unwrap();
    inbox.finish(second, &claim.token.unwrap(), "Which schedule?")?;
    // Manual selection keeps the driver observable until the operator picks the model.
    inbox.set_model_policy(true)?;
    let third = request(
        &db,
        json!({
            "op":"continue_task","task":second,"message":"Add a calendar","start_driver":true
        }),
    )?["id"]
        .as_i64()
        .unwrap();
    assert_eq!(inbox.model_policy()?.awaiting[0].task_id, third);
    assert_eq!(request(&db, json!({"op":"driver"}))?["state"], "running");
    request(&db, json!({"op":"stop"}))?;
    wait_for(|| Ok(request(&db, json!({"op":"driver"}))?["state"] == "stopped"))?;
    let config = request(&db, json!({"op":"run_config"}))?;
    assert!(config["project"].is_null());
    assert!(
        std::path::Path::new(config["work_dir"].as_str().unwrap())
            .starts_with(root.path().canonicalize()?)
    );
    inbox.select_model(third, 1, None)?;
    let claim = inbox.claim_attempt("agy-cli", third, 1)?.unwrap();
    inbox.finish(third, &claim.token.unwrap(), "Which week?")?;
    let fourth = request(
        &db,
        json!({"op":"continue_task","task":third,"message":"One week"}),
    )?["id"]
        .as_i64()
        .unwrap();
    assert_eq!(inbox.model_policy()?.awaiting[0].task_id, fourth);
    assert_eq!(request(&db, json!({"op":"driver"}))?["state"], "running");
    assert_eq!(request(&db, json!({"op":"run_config"}))?, config);
    request(&db, json!({"op":"stop"}))?;
    wait_for(|| Ok(request(&db, json!({"op":"driver"}))?["state"] == "stopped"))?;
    Ok(())
}

#[test]
fn submit_auto_enforces_custom_dispatch_limits() -> Result<()> {
    let root = tempfile::tempdir()?;
    let db = root.path().join("run.sqlite");
    let repo = project(root.path())?;
    let submit = |project: Option<&std::path::Path>, agents: &[&str], max_tasks: usize| {
        request(
            &db,
            json!({"op":"submit_auto","project":project,"request":"Fix settings",
                            "dispatch":{"agents":agents,"max_tasks":max_tasks}}),
        )
    };
    assert!(
        submit(None, &["claude"], 1)
            .unwrap_err()
            .to_string()
            .contains("require a project")
    );
    assert!(
        submit(Some(&repo), &[], 1)
            .unwrap_err()
            .to_string()
            .contains("at least one allowed role")
    );
    assert!(
        submit(Some(&repo), &["claude"], 0)
            .unwrap_err()
            .to_string()
            .contains("max_tasks")
    );

    let ids = submit(Some(&repo), &["claude"], 1)?;
    let template = request(&db, json!({"op":"pipeline_template"}))?;
    let dispatch = &template["nodes"][0]["dispatch"];
    assert_eq!(dispatch["agents"], json!(["claude"]));
    assert_eq!(dispatch["max_tasks"], 1);
    let mut inbox = Inbox::open(&db)?;
    let id = ids["plan"].as_i64().unwrap();
    let plan = inbox.claim_attempt("agy-cli", id, 1)?.unwrap();
    assert!(
        plan.instruction
            .contains("Return 1–1 tasks. Choose each agent from [claude].")
    );
    let token = plan.token.unwrap();
    let worker = |agent| json!({"agent":agent,"instruction":"Fix the settings window"});
    let mut publish = |tasks: Vec<Value>| {
        let result = json!({"summary":"Settings only","tasks":tasks});
        inbox.finish(id, &token, &result.to_string()).map(|_| ())
    };
    assert!(
        publish(vec![worker("codex")])
            .unwrap_err()
            .to_string()
            .contains("not permitted")
    );
    assert!(
        publish(vec![worker("claude"), worker("claude")])
            .unwrap_err()
            .to_string()
            .contains("1–1 tasks")
    );
    publish(vec![worker("claude")])?;
    assert_eq!(inbox.dispatch_plan(id)?.unwrap().tasks.len(), 1);
    Ok(())
}

#[test]
fn submit_auto_uses_the_goal_with_or_without_a_project() -> Result<()> {
    let root = tempfile::tempdir()?;
    // Exercise the public AGY headless protocol with a deterministic worker.
    let agy = root.path().join("agy");
    fs::write(
        &agy,
        r###"#!/bin/sh
set -eu
if test "$1" = --version; then echo 1.5.21; exit; fi
IFS= read -r input
case "$input" in
    *"Dispatch result contract"*)
        case "$input" in
            *"invalid draft"*) result='broken-plan' ;;
            *) result='{\"summary\":\"Settings only\",\"tasks\":[{\"id\":\"settings\",\"agent\":\"agy-cli\",\"instruction\":\"WRITE_SETTINGS\"}]}' ;;
        esac ;;
    *WRITE_SETTINGS*) test -f .git; echo checked > settings; result='Updated settings' ;;
    *"Explain the release"*"Release notes"*"Add a launch date"*) test ! -e .git; result='Release on Monday' ;;
    *"Explain the release"*) test ! -e .git; result='Release notes' ;;
    *"## 人话总结"*"## 专业技术报告"*) test -d .git; result='## 人话总结\n设置已经更新。\n\n## 专业技术报告\nsettings 已通过集成检查。' ;;
    *) exit 22 ;;
esac
printf '{"event":"result","result":{"status":"SUCCESS","response":"%s","usage":{"output_tokens":3}}}\n' "$result"
"###,
    )?;
    fs::set_permissions(&agy, fs::Permissions::from_mode(0o700))?;
    let db = root.path().join("text.sqlite");
    let ids = request(
        &db,
        json!({"op":"submit_auto","request":"Explain the release"}),
    )?;
    assert_eq!(ids["auto"], 1);
    request(
        &db,
        json!({"op":"start","work_dir":root.path().join("standalone-work")}),
    )?;
    wait_for(|| Ok(request(&db, json!({"op":"driver"}))?["state"] == "completed"))?;
    let snapshot = request(&db, json!({"op":"snapshot"}))?;
    assert!(snapshot["project"].is_null());
    assert_eq!(snapshot["tasks"][0]["result"], "Release notes");
    assert_eq!(
        request(&db, json!({"op":"run_config"}))?["project"],
        Value::Null
    );
    let follow_up = request(
        &db,
        json!({"op":"continue_task","task":ids["auto"],"message":"Add a launch date"}),
    )?;
    wait_for(|| Ok(request(&db, json!({"op":"driver"}))?["state"] == "completed"))?;
    assert_eq!(
        Inbox::open_read_only(&db)?
            .get(follow_up["id"].as_i64().unwrap())?
            .result
            .as_deref(),
        Some("Release on Monday")
    );

    let repo = project(root.path())?;
    let db = root.path().join("coding.sqlite");
    let goal = json!({"op":"submit_auto","request":"Update the settings window","project":repo});
    let ids = request(&db, goal.clone())?;
    let template = request(&db, json!({"op":"pipeline_template"}))?;
    assert_eq!(
        template["nodes"][0]["dispatch"]["agents"],
        json!(["codex", "claude", "agy-cli"])
    );
    assert_eq!(template["nodes"][0]["dispatch"]["max_tasks"], 3);
    assert!(request(&db, goal).is_err());
    request(
        &db,
        json!({"op":"start","project":repo,"work_dir":root.path().join("work"),
                        "check":["test","-f","settings"]}),
    )?;
    wait_for(|| Ok(request(&db, json!({"op":"driver"}))?["state"] == "completed"))?;
    let snapshot = request(&db, json!({"op":"snapshot"}))?;
    assert_eq!(snapshot["project"]["root"], json!(repo.canonicalize()?));
    let tasks = snapshot["tasks"].as_array().unwrap();
    assert_eq!(tasks.len(), 4);
    let report = tasks.iter().find(|t| t["id"] == ids["report"]).unwrap();
    assert_eq!(
        report["result"],
        "## 人话总结\n设置已经更新。\n\n## 专业技术报告\nsettings 已通过集成检查。"
    );
    let plan = request(&db, json!({"op":"dispatch_plan","task":ids["plan"]}))?;
    let worker = &plan["tasks"][0];
    assert_eq!(worker["agent"], "agy-cli");
    let edges = snapshot["edges"].as_array().unwrap();
    assert!(edges.contains(&json!({"from":ids["plan"],"to":worker["task_id"]})));
    assert!(edges.contains(&json!({"from":worker["task_id"],"to":ids["test"]})));
    assert!(edges.contains(&json!({"from":ids["test"],"to":ids["report"]})));
    let usage = request(&db, json!({"op":"usage"}))?;
    assert_eq!(usage["agents"][0]["tokens"]["output_tokens"], 9);
    assert!(!repo.join("settings").exists());
    assert!(
        request(&db, json!({"op":"review","task":ids["test"]}))?["diff"]
            .as_str()
            .unwrap()
            .contains("+checked")
    );

    let db = root.path().join("invalid.sqlite");
    let ids = request(
        &db,
        json!({"op":"submit_auto","request":"invalid draft","project":repo}),
    )?;
    request(
        &db,
        json!({"op":"start","work_dir":root.path().join("invalid-work"),
                        "check":["true"]}),
    )?;
    wait_for(|| Ok(request(&db, json!({"op":"driver"}))?["state"] == "failed"))?;
    assert_eq!(
        Inbox::open_read_only(&db)?
            .get(ids["plan"].as_i64().unwrap())?
            .status,
        "failed"
    );
    Ok(())
}

#[test]
fn observe_live_workers_and_read_each_check_log_after_retry() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let repo = project(root)?;
    let db = root.join("run.sqlite");
    let api = |op| request(&db, op);
    let worker = root.join("worker");
    fs::write(
        &worker,
        r#"#!/bin/sh
set -eu
if test "$1" = mcp; then echo '[]'; exit; fi
root=$(dirname "$0")
if test "$1" = check; then
    test "$(cat backend)" = codex && test "$(cat frontend)" = claude || exit 3
    if test -f "$root/second"; then echo 'second check passed'; exit; fi
    echo 'first check in progress'
    while ! test -f "$root/end-check"; do test -d "$root" || exit 3; sleep 0.03; done
    echo 'first check failed' >&2
    exit 1
fi
cat >/dev/null
case "$1" in
    -p) echo '{"type":"system","subtype":"init","session_id":"private-example-id"}' ;;
    exec) echo '{"type":"turn.started"}' ;;
    *) exit 3 ;;
esac
while ! test -f "$root/end-workers"; do test -d "$root" || exit 3; sleep 0.03; done
case "$1" in
    -p) echo claude > frontend
        echo '{"type":"result","subtype":"success","is_error":false,"result":"ready"}' ;;
    exec) echo codex > backend
        echo '{"type":"item.completed","item":{"type":"agent_message","text":"private-example-answer"}}'
        echo '{"type":"turn.completed","usage":{"input_tokens":12,"output_tokens":0}}' ;;
esac
"#,
    )?;
    fs::set_permissions(&worker, fs::Permissions::from_mode(0o700))?;
    let template: Value = serde_json::from_str(include_str!("fixtures/mcp-team.json"))?;
    let ids = api(
        json!({"op":"submit","pipeline":template,"request":"private-example-prompt","project":repo}),
    )?;
    let check = ids["test"].as_i64().unwrap();
    let page = |attempt, offset, limit| {
        api(json!({"op":"check_log","task":check,"attempt":attempt,"offset":offset,"limit":limit}))
    };
    assert_eq!(page(1, 0, 64)?["available"], false);
    let submit_result = |expected: &Value, result: &str| -> Result<()> {
        let mut host = mcp::Host::start(&db);
        host.initialize("observability-fixture");
        let task = host.call("claim_task", json!({}))?["task"].clone();
        assert_eq!(&task["id"], expected);
        assert_eq!(
            host.call(
                "complete_task",
                json!({"id":task["id"],"token":task["token"],"result":result})
            )?["status"],
            "completed"
        );
        host.close();
        Ok(())
    };
    submit_result(&ids["plan"], "Implement both parts.")?;
    api(
        json!({"op":"start","project":repo,"work_dir":root.join("work"),"check":[worker,"check"]}),
    )?;
    // Cancel before TempDir drops if an assertion fails while the driver awaits the MCP host.
    struct CancelRun(Inbox);
    impl Drop for CancelRun {
        fn drop(&mut self) {
            let _ = self.0.cancel_run();
        }
    }
    let _cleanup = CancelRun(Inbox::open(&db)?);
    for role in ["frontend", "backend"] {
        let activity = |after| {
            api(json!({"op":"activity","task":ids[role],"attempt":1,"after":after,"limit":1}))
        };
        wait_for(|| Ok(activity(0)?["events"][0]["kind"] == "turn_started"))?;
        let first = activity(0)?;
        assert!(first["usage"].is_null());
        assert!(!first.to_string().contains("private-example"));
        assert_eq!(
            activity(first["next_cursor"].as_i64().unwrap())?["events"],
            json!([])
        );
    }
    let mut observer = mcp::Host::start(&db);
    observer.initialize("project-overview-fixture");
    let overview = Command::new(env!("CARGO_BIN_EXE_qiao"))
        .args(["project-runs", "--project"])
        .arg(&repo)
        .arg("--library")
        .arg(root)
        .output()?;
    ensure!(
        overview.status.success(),
        "{}",
        String::from_utf8_lossy(&overview.stderr)
    );
    let overview: Value = serde_json::from_slice(&overview.stdout)?;
    assert_eq!(overview["runs"].as_array().unwrap().len(), 1);
    assert_eq!(overview["runs"][0]["driver_state"], "running");
    assert_eq!(overview["runs"][0]["live_sessions"], 1);
    assert_eq!(overview["runs"][0]["task_counts"]["claimed"], 2);
    assert_eq!(
        overview["runs"][0]["request_summary"],
        "private-example-prompt"
    );
    assert!(!overview.to_string().contains("private-example-id"));
    assert!(!overview.to_string().contains("private-example-answer"));
    observer.close();
    fs::write(root.join("end-workers"), "")?;
    let bytes = |p: &Value| serde_json::from_value::<Vec<u8>>(p["data"].clone());
    wait_for(|| {
        Ok(String::from_utf8(bytes(&page(1, 0, 4096)?)?)?.contains("first check in progress"))
    })?;
    let live = page(1, 0, 4096)?;
    assert_eq!(live["status"], "claimed");
    fs::write(root.join("end-check"), "")?;
    wait_for(|| Ok(api(json!({"op":"driver"}))?["state"] == "failed"))?;
    let failed = page(1, 0, 4096)?;
    assert_eq!(failed["status"], "failed");
    let end = page(1, live["next_offset"].as_u64().unwrap(), 4096)?;
    assert!(String::from_utf8(bytes(&end)?)?.contains("first check failed"));
    let prefix = page(1, 0, 3)?;
    assert_eq!(prefix["has_more"], true);
    assert_eq!(
        [bytes(&prefix)?, bytes(&page(1, 3, 4096)?)?].concat(),
        bytes(&failed)?
    );
    fs::write(root.join("second"), "")?;
    api(json!({"op":"retry","task":check,"expected_attempt":1}))?;
    api(json!({"op":"resume"}))?;
    wait_for(|| Ok(page(2, 0, 4096)?["status"] == "completed"))?;
    let second = page(2, 0, 4096)?;
    assert!(String::from_utf8(bytes(&second)?)?.contains("second check passed"));
    assert_eq!(page(1, 0, 4096)?, failed);
    let raw = Command::new(env!("CARGO_BIN_EXE_qiao"))
        .arg("--db")
        .arg(&db)
        .args(["check-log", &check.to_string(), "--attempt", "2", "--raw"])
        .output()?;
    assert!(raw.status.success());
    assert_eq!(raw.stdout, bytes(&second)?);
    let candidate = api(json!({"op":"review","task":check}))?;
    submit_result(&ids["report"], candidate["commit"].as_str().unwrap())?;
    wait_for(|| Ok(api(json!({"op":"driver"}))?["state"] == "completed"))?;
    for role in ["frontend", "backend"] {
        assert_eq!(
            api(json!({"op":"attempts","task":ids[role]}))?
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert!(
            !api(json!({"op":"activity","task":ids[role],"attempt":1}))?
                .to_string()
                .contains("private-example")
        );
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
    ensure!(request(&db, json!({"op":"resume"})).is_err());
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
    writeln!(
        input,
        r#"{{"v":1,"id":4,"request":{{"op":"resume","check":["other"]}}}}"#
    )?;
    drop(input);
    let out = child.wait_with_output()?;
    let replies = String::from_utf8(out.stdout)?
        .lines()
        .map(serde_json::from_str)
        .collect::<serde_json::Result<Vec<Value>>>()?;
    assert_eq!(replies.len(), 5);
    assert_eq!(replies[0]["error"]["code"], "invalid_request");
    assert_eq!(replies[1]["error"]["code"], "frame_too_large");
    assert_eq!(replies[2]["error"]["code"], "unsupported_version");
    assert!(replies[3]["result"].is_array());
    assert_eq!(replies[4]["error"]["code"], "invalid_request");
    assert!(!db.exists());
    Ok(())
}
