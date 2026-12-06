#[path = "support/control.rs"]
mod control;
#[path = "support/mcp.rs"]
mod mcp;

use anyhow::{Context, Result, ensure};
use control::{project, request};
use mcp::Host;
use qiao_core::Inbox;
use qiao_mcp::sessions;
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::Command,
    sync::mpsc::RecvTimeoutError,
    time::{Duration, Instant},
};

fn library_host(root: &Path, role: &str) -> Host {
    let mut host = Host::spawn(
        Command::new(env!("CARGO_BIN_EXE_qiao"))
            .args(["mcp", "--agent", role, "--library"])
            .arg(root),
    );
    host.initialize(role);
    host
}

fn rejected(host: &mut Host, tool: &str, args: Value) {
    let reply = host.request("tools/call", json!({"name":tool,"arguments":args}));
    assert_eq!(reply["result"]["isError"], true, "{tool}");
    if let Some(receipt) = args["token"].as_str() {
        assert!(
            !reply.to_string().contains(receipt),
            "{tool} echoed the receipt"
        );
    }
}

#[test]
fn unified_library_discovers_claims_previews_and_delivers_for_custom_roles() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let repo = project(tmp.path())?;
    fs::write(repo.join("tracked"), "old\n")?;
    let git = |dir: &Path, args: &[&str]| -> Result<Vec<u8>> {
        let out = Command::new("git").current_dir(dir).args(args).output()?;
        ensure!(out.status.success(), "git {} failed", args[0]);
        Ok(out.stdout)
    };
    git(&repo, &["add", "tracked"])?;
    git(
        &repo,
        &[
            "-c",
            "user.email=test@localhost",
            "-c",
            "user.name=Test",
            "-c",
            "commit.gpgSign=false",
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "-qm",
            "Fixture",
        ],
    )?;
    let run = "two roles";
    let db = tmp.path().join(run).join("run.sqlite");
    let ids = request(
        &db,
        json!({"op":"submit","project":repo,"request":"private original request","pipeline":{"nodes":[
            {"id":"edit","agent":"cursor","role":"code","instruction":"Update tracked file"},
            {"id":"review","agent":"cursor","role":"review","instruction":"Review the design"},
            {"id":"later","agent":"cursor","role":"report","instruction":"After edit","needs":["edit"]},
            {"id":"second","agent":"agy-fe","role":"code","instruction":"Other role"}
        ]}}),
    )?;
    let mut host = library_host(tmp.path(), "cursor");
    let tools = host.request("tools/list", json!({}))["result"]["tools"]
        .as_array()
        .unwrap()
        .clone();
    let mut names = tools
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect::<Vec<_>>();
    names.sort();
    assert_eq!(
        names,
        [
            "ask_user",
            "claim_code",
            "claim_task",
            "code_status",
            "complete_task",
            "coordination_respond",
            "finish_code",
            "get_project_board",
            "list_ready_tasks",
            "list_runs",
            "preview_code_diff",
            "preview_plan",
            "submit_ticket"
        ]
    );
    for name in [
        "get_project_board",
        "list_ready_tasks",
        "list_runs",
        "preview_code_diff",
    ] {
        let tool = tools.iter().find(|t| t["name"] == name).unwrap();
        assert_eq!(tool["annotations"]["readOnlyHint"], true);
    }
    let before = request(&db, json!({"op":"snapshot"}))?;
    assert_eq!(
        host.call("list_runs", json!({}))?,
        json!({"runs":[{"run":run}]})
    );
    let ready = host.call("list_ready_tasks", json!({"run":run}))?;
    assert_eq!(
        ready,
        json!({"tasks":[
            {"run":run,"id":ids["edit"],"key":"edit","attempt":1,"summary":"Update tracked file","claim_tool":"claim_code"},
            {"run":run,"id":ids["review"],"key":"review","attempt":1,"summary":"Review the design","claim_tool":"claim_task"}
        ]})
    );
    assert_eq!(before, request(&db, json!({"op":"snapshot"}))?);
    assert!(!db.parent().unwrap().join("worktrees").exists());
    let review = host.call("claim_task", json!({}))?;
    assert_eq!(review["run"], run);
    assert_eq!(review["task"]["id"], ids["review"]);
    host.call(
        "complete_task",
        json!({"id":ids["review"],"token":review["task"]["token"],
            "result":json!({"verdict":"approve","summary":"Reviewed the design","findings":[]}).to_string()}),
    )?;
    assert!(host.call("claim_task", json!({"run":run}))?["task"].is_null());
    let mut other = library_host(tmp.path(), "agy-fe");
    assert!(
        other.call("claim_code", json!({"run":run,"key":"edit","attempt":1}))?["task"].is_null()
    );
    let claimed = host.call("claim_code", json!({"run":run,"key":"edit","attempt":1}))?;
    let tree = Path::new(claimed["worktree"].as_str().context("worktree")?);
    let token = &claimed["task"]["token"];
    let receipt = json!({"run":run,"id":ids["edit"],"attempt":1,"token":token});
    let finish = json!({"run":run,"id":ids["edit"],"attempt":1,"token":token,"summary":"Updated tracked file."});
    let discovery = host.call("list_ready_tasks", json!({}))?;
    assert_eq!(discovery, json!({"tasks":[]}));
    assert!(!discovery.to_string().contains(token.as_str().unwrap()));
    for tool in ["preview_code_diff", "code_status"] {
        rejected(&mut other, tool, receipt.clone());
    }
    rejected(&mut other, "finish_code", finish.clone());
    rejected(
        &mut host,
        "complete_task",
        json!({"run":run,"id":ids["edit"],"token":token,"failed":true,"result":"bypass"}),
    );
    let mut wrong = receipt.clone();
    wrong["token"] = json!("0".repeat(64));
    rejected(&mut host, "preview_code_diff", wrong);
    let mut wrong = receipt.clone();
    wrong["attempt"] = json!(2);
    rejected(&mut host, "preview_code_diff", wrong);
    fs::write(tree.join("already-committed"), "earlier edit\n")?;
    git(tree, &["add", "already-committed"])?;
    git(
        tree,
        &[
            "-c",
            "user.email=test@localhost",
            "-c",
            "user.name=Test",
            "-c",
            "commit.gpgSign=false",
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "-qm",
            "First edit",
        ],
    )?;
    fs::write(tree.join("staged"), "staged edit\n")?;
    git(tree, &["add", "staged"])?;
    fs::write(tree.join("tracked"), "updated\n")?;
    fs::write(tree.join("extra"), "new\n")?;
    let head = git(tree, &["rev-parse", "HEAD"])?;
    let index = git(tree, &["ls-files", "--stage"])?;
    let preview = host.call("preview_code_diff", receipt.clone())?;
    assert!(preview["status"].as_str().unwrap().contains("?? extra"));
    assert!(preview["diffstat"].as_str().unwrap().contains("tracked"));
    assert!(preview["diffstat"].as_str().unwrap().contains("staged"));
    assert!(
        preview["diffstat"]
            .as_str()
            .unwrap()
            .contains("already-committed")
    );
    assert_eq!(head, git(tree, &["rev-parse", "HEAD"])?);
    assert_eq!(index, git(tree, &["ls-files", "--stage"])?);
    host.close();
    let mut host = library_host(tmp.path(), "cursor");
    let delivered = host.call("finish_code", finish.clone())?;
    assert_eq!(host.call("finish_code", finish)?, delivered);
    assert_eq!(
        host.call("code_status", receipt.clone())?["commit"],
        delivered["change"]["commit"]
    );
    rejected(&mut host, "preview_code_diff", receipt);
    assert_eq!(
        host.call("list_ready_tasks", json!({}))?["tasks"][0]["key"],
        "later"
    );
    assert_eq!(fs::read(repo.join("tracked"))?, b"old\n");
    let second = other.call("claim_code", json!({"run":run,"key":"second","attempt":1}))?;
    other.call("finish_code",json!({"run":run,"id":ids["second"],"attempt":1,"token":second["task"]["token"],"failed":true,"summary":"retry this task"}))?;
    request(
        &db,
        json!({"op":"retry","task":ids["second"],"expected_attempt":1}),
    )?;
    assert_eq!(
        other.call("list_ready_tasks", json!({}))?["tasks"][0]["attempt"],
        2
    );
    host.close();
    other.close();
    Ok(())
}

#[test]
fn library_routes_inbox_receipts_across_restarts_and_excludes_unsafe_runs() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let a = tmp.path().join("alpha/run.sqlite");
    let b = tmp.path().join("beta/run.sqlite");
    let secret = "f".repeat(64);
    Inbox::open(&a)?.enqueue("planner", &format!("Review {secret}"))?;
    request(
        &b,
        json!({"op":"submit","request":"plan","pipeline":{"nodes":[
            {"id":"plan","agent":"planner","instruction":"assign work","dispatch":{"agents":["writer"],"max_tasks":2}},
            {"id":"report","agent":"writer","instruction":"report","needs":["plan"]}
        ]}}),
    )?;
    std::os::unix::fs::symlink(b.parent().unwrap(), tmp.path().join("alias"))?;
    let broken = tmp.path().join("broken");
    fs::create_dir(&broken)?;
    fs::set_permissions(&broken, fs::Permissions::from_mode(0o700))?;
    fs::write(broken.join("run.sqlite"), "not a database")?;
    let mut host = library_host(tmp.path(), "planner");
    assert_eq!(
        host.call("list_runs", json!({}))?,
        json!({"runs":[{"run":"alpha"},{"run":"beta"}]})
    );
    let ready = host.call("list_ready_tasks", json!({}))?;
    assert_eq!(ready["tasks"].as_array().unwrap().len(), 2);
    assert!(ready["tasks"][0]["key"].is_null());
    assert!(!ready.to_string().contains(&secret));
    for name in ["../beta", "alias", "missing", "broken"] {
        rejected(&mut host, "list_ready_tasks", json!({"run":name}));
        rejected(&mut host, "claim_task", json!({"run":name}));
    }
    let beta = host.call("claim_task", json!({"run":"beta"}))?;
    let alpha = host.call("claim_task", json!({}))?;
    assert_eq!(beta["run"], "beta");
    assert_eq!(alpha["run"], "alpha");
    assert_eq!(alpha["task"]["id"], beta["task"]["id"]);
    host.close();
    let plan =
        json!({"summary":"write","tasks":[{"agent":"writer","instruction":"draft"}]}).to_string();
    let args = json!({"id":beta["task"]["id"],"token":beta["task"]["token"],"result":plan});
    let mut host = library_host(tmp.path(), "planner");
    let mut wrong = args.clone();
    wrong["run"] = json!("alpha");
    rejected(&mut host, "preview_plan", wrong.clone());
    rejected(&mut host, "complete_task", wrong);
    assert_eq!(host.call("preview_plan", args.clone())?["summary"], "write");
    assert_eq!(
        host.call("complete_task", args.clone())?["status"],
        "completed"
    );
    assert_eq!(host.call("complete_task", args)?["status"], "completed");
    assert_eq!(Inbox::open_read_only(&a)?.get(1)?.status, "claimed");
    host.call(
        "complete_task",
        json!({"run":"alpha","id":1,"token":alpha["task"]["token"],"result":"ready"}),
    )?;
    assert!(host.call("claim_task", json!({}))?["task"].is_null());
    host.close();
    Ok(())
}

#[test]
fn library_and_fixed_sessions_are_counted_once_and_released_after_crashes() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let a = tmp.path().join("alpha/run.sqlite");
    let b = tmp.path().join("beta/run.sqlite");
    Inbox::open(&a)?;
    Inbox::open(&b)?;
    let mut library = library_host(tmp.path(), "agy-be");
    let mut fixed = Host::start_as(&a, "review");
    fixed.initialize("fixed");
    fixed.request("tools/list", json!({}));
    library.request("tools/list", json!({}));
    let registry = tmp.path().join(".qiao-library-sessions");
    assert_eq!(fs::metadata(&registry)?.permissions().mode() & 0o777, 0o700);
    for entry in fs::read_dir(&registry)? {
        assert_eq!(entry?.metadata()?.permissions().mode() & 0o777, 0o600);
    }
    assert_eq!(sessions::list(&a)?.len(), 2);
    let visible = sessions::list(&b)?;
    assert_eq!(visible.len(), 1);
    assert_eq!(visible[0].scope, sessions::SessionScope::Library);
    assert_eq!(sessions::live_count(&a)?, 2);
    let future = tmp.path().join("future/run.sqlite");
    let future_inventory = request(&future, json!({"op":"inventory"}))?;
    assert!(
        future_inventory["agents"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["id"] == "agy-be" && a["sessions"].as_array().unwrap().len() == 1)
    );
    assert!(!future.parent().unwrap().exists());
    let inv = request(&a, json!({"op":"inventory"}))?;
    assert!(
        inv["agents"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["id"] == "agy-be" && a["sessions"].as_array().unwrap().len() == 1)
    );
    for cmd in ["sessions", "inventory"] {
        let out = Command::new(env!("CARGO_BIN_EXE_qiao"))
            .args([cmd, "--library"])
            .arg(tmp.path())
            .output()?;
        ensure!(out.status.success(), "library {cmd} failed");
        let value: Value = serde_json::from_slice(&out.stdout)?;
        if cmd == "sessions" {
            assert_eq!(value.as_array().unwrap().len(), 2);
        } else {
            assert_eq!(
                value["agents"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|a| a["sessions"].as_array().unwrap().len())
                    .sum::<usize>(),
                2
            );
        }
    }
    library.child.kill()?;
    library.child.wait()?;
    assert_eq!(sessions::list(&a)?.len(), 1);
    assert_eq!(fs::read_dir(registry)?.count(), 0);
    fixed.close();
    assert!(sessions::list_library(tmp.path())?.is_empty());
    Ok(())
}

#[test]
fn concurrent_library_workers_claim_each_inbox_item_once() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    for run in ["one", "two"] {
        Inbox::open(&tmp.path().join(run).join("run.sqlite"))?.enqueue("shared", "draft")?;
    }
    let mut workers = [
        library_host(tmp.path(), "shared"),
        library_host(tmp.path(), "shared"),
    ];
    for host in &mut workers {
        host.send(json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"claim_task","arguments":{}}}));
    }
    let mut runs = Vec::new();
    for host in &mut workers {
        let reply = host.receive(Duration::from_secs(5))?;
        let claim = &reply["result"]["structuredContent"];
        runs.push(
            claim["run"]
                .as_str()
                .context("expected a claim")?
                .to_owned(),
        );
        assert_eq!(
            host.call(
                "complete_task",
                json!({"id":claim["task"]["id"],"token":claim["task"]["token"],"result":"done"})
            )?["status"],
            "completed"
        );
    }
    runs.sort();
    assert_eq!(runs, ["one", "two"]);
    for host in workers {
        host.close();
    }
    Ok(())
}

#[test]
fn legacy_coding_library_keeps_its_catalog_and_registers_once_after_handshake() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let mut host = Host::spawn(
        Command::new(env!("CARGO_BIN_EXE_qiao"))
            .args(["mcp", "--agent", "agy", "--coding-library"])
            .arg(tmp.path()),
    );
    let meta = json!({"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{},"io.modelcontextprotocol/clientInfo":{"name":"legacy-config","version":"1"}});
    host.request("server/discover", json!({"_meta":meta}));
    assert!(sessions::list_library(tmp.path())?.is_empty());
    let tools = host.request("tools/list", json!({"_meta":meta}))["result"]["tools"]
        .as_array()
        .unwrap()
        .clone();
    let mut names: Vec<_> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    names.sort();
    assert_eq!(names, ["ask_user", "claim_code", "code_status", "finish_code"]);
    host.request("tools/list", json!({"_meta":meta}));
    let live = sessions::list_library(tmp.path())?;
    assert_eq!(live.len(), 1);
    assert_eq!(live[0].client_name, "legacy-config");
    assert_eq!(live[0].scope, sessions::SessionScope::Library);
    host.close();
    assert!(sessions::list_library(tmp.path())?.is_empty());
    Ok(())
}

#[test]
fn legacy_mcp_host_claims_completes_and_disconnects() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("inbox.sqlite");
    let inbox = Inbox::open(&db).unwrap();
    let expected = inbox.enqueue("agy", "Draft an interface").unwrap();
    let mut host = Host::start(&db);
    let init = host.request("initialize", json!({"protocolVersion":"2025-11-25","clientInfo":{"name":"fixture","version":"1"},"capabilities":{}}));
    assert_eq!(init["result"]["protocolVersion"], "2025-11-25");
    host.send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
    let list = host.request("tools/list", json!({}));
    let mut names: Vec<_> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    names.sort();
    assert_eq!(names, ["ask_user", "claim_task", "complete_task", "preview_plan"]);
    let claim = host.request("tools/call", json!({"name":"claim_task","arguments":{}}));
    let task = &claim["result"]["structuredContent"]["task"];
    assert_eq!(task["id"], expected.id);
    let reject = host.request("tools/call", json!({"name":"complete_task","arguments":{"id":expected.id,"token":"invalid","result":"done"}}));
    assert_eq!(reject["result"]["isError"], true);
    let done = host.request("tools/call", json!({"name":"complete_task","arguments":{"id":expected.id,"token":task["token"],"result":"done"}}));
    assert_eq!(done["result"]["structuredContent"]["status"], "completed");
    host.close();
    assert_eq!(
        inbox.get(expected.id).unwrap().result.as_deref(),
        Some("done")
    );
}

#[test]
fn modern_mcp_host_discovers_and_reads_empty_inbox() {
    let dir = tempfile::tempdir().unwrap();
    let mut host = Host::start(&dir.path().join("inbox.sqlite"));
    let meta = json!({"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{},"io.modelcontextprotocol/clientInfo":{"name":"fixture","version":"1"}});
    let info = host.request("server/discover", json!({"_meta":meta}));
    assert!(
        info["result"]["supportedVersions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "2026-07-28")
    );
    let empty = host.request(
        "tools/call",
        json!({"_meta":meta,"name":"claim_task","arguments":{}}),
    );
    assert_eq!(empty["result"]["structuredContent"], json!({"task":null}));
    host.close();
}

#[test]
fn preview_checks_the_planners_current_receipt_and_keeps_the_graph_unpublished() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = dir.path().join("run.sqlite");
    let ids = request(
        &db,
        json!({"op":"submit","request":"prepare report","pipeline":{"nodes":[
            {"id":"plan","agent":"agy","instruction":"Assign work","dispatch":{"agents":["writer"],"max_tasks":2}},
            {"id":"report","agent":"reviewer","instruction":"Report","needs":["plan"]}
        ]}}),
    )?;
    let mut planner = Host::start(&db);
    planner.initialize("planner");
    let mut writer = Host::start_as(&db, "writer");
    writer.initialize("writer");

    let first = planner.call("claim_task", json!({}))?["task"].clone();
    planner.call(
        "complete_task",
        json!({"id":first["id"],"token":first["token"],"result":"try again","failed":true}),
    )?;
    request(
        &db,
        json!({"op":"retry","task":ids["plan"],"expected_attempt":1}),
    )?;
    let claim = planner.call("claim_task", json!({}))?["task"].clone();
    let original = request(&db, json!({"op":"snapshot"}))?;
    let plan = json!({"summary":"shared context","tasks":[
        {"id":"report","agent":"writer","instruction":"Use the source","needs":["source"]},
        {"id":"source","agent":"writer","instruction":"Prepare data"}
    ]});
    let args = json!({"id":claim["id"],"token":claim["token"],"result":plan.to_string()});
    let mut wrong_receipt = args.clone();
    wrong_receipt["token"] = first["token"].clone();
    let mut cycle = plan.clone();
    cycle["tasks"][1]["needs"] = json!(["report"]);
    let mut bad_graph = args.clone();
    bad_graph["result"] = json!(cycle.to_string());
    for (host, arguments) in [(&mut writer, args.clone()), (&mut planner, wrong_receipt)] {
        let resp = host.request(
            "tools/call",
            json!({"name":"preview_plan","arguments":arguments}),
        );
        assert_eq!(resp["result"]["isError"], true);
        assert!(!resp.to_string().contains(claim["token"].as_str().unwrap()));
        assert!(!resp.to_string().contains(first["token"].as_str().unwrap()));
    }
    let rejected = planner.request(
        "tools/call",
        json!({"name":"preview_plan","arguments":bad_graph}),
    );
    assert_eq!(rejected["result"]["isError"], true);
    let preview = planner.call("preview_plan", args.clone())?;
    assert_eq!(preview["summary"], "shared context");
    assert_eq!(preview["tasks"][0]["stage"], 2);
    assert_eq!(preview["tasks"][1]["stage"], 1);
    assert_eq!(preview["tasks"][0]["needs"], json!(["source"]));
    assert!(
        preview["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .all(|a| a["task_id"].is_null())
    );
    assert!(
        !preview
            .to_string()
            .contains(claim["token"].as_str().unwrap())
    );
    assert_eq!(planner.call("preview_plan", args.clone())?, preview);
    assert_eq!(
        writer.call("claim_task", json!({}))?["task"],
        serde_json::Value::Null
    );
    assert_eq!(request(&db, json!({"op":"snapshot"}))?, original);

    assert_eq!(
        planner.call("complete_task", args.clone())?["status"],
        "completed"
    );
    let published = request(&db, json!({"op":"snapshot"}))?;
    assert_eq!(published["tasks"].as_array().unwrap().len(), 4);
    assert!(planner.call("preview_plan", args.clone()).is_err());
    assert_eq!(planner.call("complete_task", args)?["status"], "completed");
    assert_eq!(request(&db, json!({"op":"snapshot"}))?, published);
    planner.close();
    writer.close();
    Ok(())
}

#[test]
fn operator_sees_negotiated_hosts_and_observes_disconnect_and_crash() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("sessions.sqlite");
    Inbox::open(&db).unwrap();
    let mut planner = Host::start_as(&db, "agy");
    let mut reviewer = Host::start_as(&db, "review");
    assert!(
        reviewer
            .request("tools/list", json!({}))
            .get("error")
            .is_some()
    );
    let meta = json!({"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{},"io.modelcontextprotocol/clientInfo":{"name":"Verifier","version":"1"}});
    reviewer.request("server/discover", json!({"_meta":meta}));
    planner.request("initialize", json!({"protocolVersion":"2025-11-25","clientInfo":{"name":"Planner","version":"1"},"capabilities":{}}));
    assert!(sessions::list(&db).unwrap().is_empty());
    planner.send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
    planner.request("tools/list", json!({}));
    reviewer.request("tools/list", json!({"_meta":meta}));
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    let hosts = loop {
        let live = sessions::list(&db).unwrap();
        if live.len() == 2 {
            break live;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "both initialized hosts must appear: {live:?}"
        );
        std::thread::sleep(Duration::from_millis(15));
    };
    assert!(
        hosts
            .iter()
            .any(|h| h.agent == "agy" && h.client_name == "Planner")
    );
    assert!(
        hosts
            .iter()
            .any(|h| h.agent == "review" && h.client_name == "Verifier")
    );
    assert_ne!(hosts[0].session_id, hosts[1].session_id);
    planner.close();
    let remaining = sessions::list(&db).unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].client_name, "Verifier");
    reviewer.child.kill().unwrap();
    reviewer.child.wait().unwrap();
    assert!(sessions::list(&db).unwrap().is_empty());
}

#[test]
fn planner_dispatches_only_the_selected_worker_and_its_tested_change_can_be_approved() -> Result<()>
{
    let dir = tempfile::tempdir()?;
    let db = dir.path().join("run.sqlite");
    let repo = project(dir.path())?;
    let plan = json!({"id":"plan","agent":"agy","instruction":"Assign this change",
        "dispatch":{"agents":["claude","codex"],"max_tasks":2}});
    // A potential native worker needs a pinned checkout even when all static nodes are external.
    let unbound = json!({"nodes":[plan,{"id":"report","agent":"agy","instruction":"Report","needs":["plan"]}]});
    ensure!(request(&db, json!({"op":"validate","pipeline":unbound}))?["valid"] == true);
    let unbound_error = request(
        &db,
        json!({"op":"submit","pipeline":unbound,"request":"test"}),
    )
    .unwrap_err();
    ensure!(
        unbound_error.to_string().contains("project"),
        "{unbound_error}"
    );

    let ids = request(
        &db,
        json!({"op":"submit","project":repo,"request":"ticket-42","pipeline":{"nodes":[
            plan, {"id":"integrate","agent":"integrator","instruction":"Test","needs":["plan"]},
            {"id":"report","agent":"agy","instruction":"Report","needs":["integrate"]}
        ]}}),
    )?;
    let mut host = Host::start(&db);
    host.initialize("planner-fixture");
    let claim = host.call("claim_task", json!({}))?["task"].clone();
    assert_eq!(claim["id"], ids["plan"]);
    let selection = json!({"summary":"contract-17","tasks":[{"agent":"codex","instruction":"write-status-file"}]});
    let completion =
        json!({"id":claim["id"],"token":claim["token"],"result":selection.to_string()});
    for _ in 0..2 {
        assert_eq!(
            host.call("complete_task", completion.clone())?["status"],
            "completed"
        );
    }
    let graph = request(&db, json!({"op":"snapshot"}))?;
    let workers = graph["tasks"].as_array().context("missing tasks")?;
    assert_eq!(workers.len(), 4);
    assert!(!workers.iter().any(|task| task["agent"] == "claude"));
    let code = &workers
        .iter()
        .find(|task| task["agent"] == "codex")
        .context("missing selected worker")?["id"];
    let edges = graph["edges"].as_array().context("missing edges")?;
    for (from, to) in [
        (&ids["plan"], code),
        (code, &ids["integrate"]),
        (&ids["plan"], &ids["integrate"]),
        (&ids["integrate"], &ids["report"]),
    ] {
        assert!(edges.contains(&json!({ "from":from, "to":to })));
    }
    assert!(host.call("claim_task", json!({}))?["task"].is_null());

    let worker = dir.path().join("codex-fixture");
    fs::write(
        &worker,
        r#"#!/bin/sh
set -eu
if [ "$1" = mcp ]; then echo '[]'; exit 0; fi
input=$(cat)
for term in contract-17 ticket-42 write-status-file; do
    case "$input" in *"$term"*) ;; *) exit 3;; esac
done
echo ok > status
echo '{"type":"item.completed","item":{"type":"agent_message","text":"Wrote status"}}'
echo '{"type":"turn.completed"}'
"#,
    )?;
    fs::set_permissions(&worker, fs::Permissions::from_mode(0o700))?;
    let drive = Command::new(env!("CARGO_BIN_EXE_qiao"))
        .arg("--db")
        .arg(&db)
        .arg("drive")
        .arg("--project")
        .arg(&repo)
        .arg("--work-dir")
        .arg(dir.path().join("trees"))
        .args([
            "--",
            "/bin/sh",
            "-c",
            r#"test "$(cat status)" = ok && echo check-passed"#,
        ])
        .env("QIAO_CODEX_BIN", worker)
        .env("QIAO_CLAUDE_BIN", dir.path().join("absent"))
        .output()?;
    ensure!(
        drive.status.code() == Some(2),
        "driver failed: {}",
        String::from_utf8_lossy(&drive.stderr)
    );
    assert!(!repo.join("status").exists());
    let report = host.call("claim_task", json!({}))?["task"].clone();
    assert_eq!(report["id"], ids["report"]);
    assert_eq!(
        host.call(
            "complete_task",
            json!({"id":report["id"],"token":report["token"],"result":"Ready"})
        )?["status"],
        "completed"
    );
    host.close();
    let review = request(&db, json!({"op":"review","task":ids["integrate"]}))?;
    assert!(
        review["check_log"]
            .as_str()
            .unwrap()
            .contains("check-passed\n")
    );
    assert!(
        review["diff"]
            .as_str()
            .unwrap()
            .contains("diff --git a/status b/status")
    );
    let missing_revision = request(
        &db,
        json!({"op":"approve","project":repo,"task":ids["integrate"],"expect":review["commit"]}),
    )
    .unwrap_err();
    assert!(missing_revision.to_string().contains("invalid_request"));
    assert!(!repo.join("status").exists());
    let receipt = request(
        &db,
        json!({"op":"approve","project":repo,"task":ids["integrate"],"expect":review["commit"],
               "review_revision":review["review_revision"]}),
    )?;
    assert_eq!(receipt["approved"], review["commit"]);
    assert_eq!(receipt["review_revision"], review["review_revision"]);
    assert_eq!(fs::read_to_string(repo.join("status"))?, "ok\n");
    Ok(())
}

#[test]
fn named_backend_task_delivers_a_tested_change_through_the_coding_mcp() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let repo = project(fixture.path())?;
    let original = "def readiness(ready):\n    return 200\n";
    fs::write(repo.join("backend.py"), original)?;
    fs::write(
        repo.join("test_backend.py"),
        "import unittest\nfrom backend import readiness\n\nclass Health(unittest.TestCase):\n    def test_dependency_down(self):\n        self.assertEqual(readiness(False), 503)\n    def test_ready(self):\n        self.assertEqual(readiness(True), 200)\n",
    )?;
    assert!(
        Command::new("git")
            .current_dir(&repo)
            .args(["add", "backend.py", "test_backend.py"])
            .status()?
            .success()
    );
    assert!(
        Command::new("git")
            .current_dir(&repo)
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@localhost",
                "-c",
                "commit.gpgSign=false",
                "-c",
                "core.hooksPath=/dev/null",
                "commit",
                "-qm",
                "Broken readiness handler"
            ])
            .status()?
            .success()
    );

    let check = ["python3", "-B", "-m", "unittest", "-v"];
    let run_tests = |cwd: &std::path::Path| {
        Command::new(check[0])
            .args(&check[1..])
            .current_dir(cwd)
            .output()
    };
    assert!(!run_tests(&repo)?.status.success());
    let run = "backend-demo";
    let run_dir = fixture.path().join(run);
    fs::create_dir(&run_dir)?;
    fs::set_permissions(&run_dir, fs::Permissions::from_mode(0o700))?;
    let db = run_dir.join("run.sqlite");
    let ids = request(
        &db,
        json!({"op":"submit", "project":repo, "request":"Fix the readiness response", "pipeline":{"nodes":[
            {"id":"backend", "agent":"agy", "role":"code", "instruction":"Return HTTP 503 when the dependency is down; keep HTTP 200 when ready."},
            {"id":"verify", "agent":"integrator", "needs":["backend"], "instruction":"Run the backend tests."}
        ]}}),
    )?;
    // The driver is already waiting when the chat claims the task. Delivery alone
    // must wake integration, without another operator command or a second claim.
    let release_check = fixture.path().join("release-check");
    let driver = Command::new(env!("CARGO_BIN_EXE_qiao"))
        .arg("--db")
        .arg(&db)
        .args(["drive", "--wait", "15", "--project"])
        .arg(&repo)
        .arg("--work-dir")
        .arg(run_dir.join("worktrees"))
        .args([
            "--",
            "/bin/sh",
            "-c",
            r#"while [ ! -f "$1" ]; do [ -d "${1%/*}" ] || exit 1; sleep 0.02; done; shift; exec "$@""#,
            "qiao-test-gate",
        ])
        .arg(&release_check)
        .args(check)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()?;
    let start_host = || {
        let mut host = Host::spawn(
            Command::new(env!("CARGO_BIN_EXE_qiao"))
                .args(["mcp", "--agent", "agy", "--coding-library"])
                .arg(fixture.path()),
        );
        host.initialize("desktop-protocol-fixture");
        host
    };
    let mut host = start_host();
    let args = json!({"run":run,"key":"backend","attempt":1});
    let rejected = host.request("tools/call", json!({"name":"claim_code","arguments":{"run":"../backend-demo","key":"backend","attempt":1}}));
    assert_eq!(rejected["result"]["isError"], true);
    let claimed = host.call("claim_code", args.clone())?;
    let task = &claimed["task"];
    assert_eq!(task["id"], ids["backend"]);
    let id = task["id"].as_i64().context("missing task ID")?;
    let tree = Path::new(claimed["worktree"].as_str().context("missing worktree")?);
    assert!(tree.starts_with(run_dir.canonicalize()?.join("worktrees")));
    let attempts = request(&db, json!({"op":"attempts","task":id}))?;
    assert_eq!(attempts[0]["worktree"], claimed["worktree"]);
    assert!(attempts[0]["started_at_ms"].is_i64());
    assert!(attempts[0]["ended_at_ms"].is_null());
    assert!(
        !task["instruction"]
            .as_str()
            .unwrap()
            .contains("Snapshot file:")
    );

    let status = json!({"run":run,"id":id,"attempt":1,"token":task["token"]});
    let mut finish = status.clone();
    finish["summary"] = json!("Fixed readiness; two tests passed.");
    let empty = host.request(
        "tools/call",
        json!({"name":"finish_code","arguments":finish}),
    );
    assert_eq!(
        empty["result"]["isError"], true,
        "an unchanged tree cannot complete a coding task"
    );
    let mut wait = status.clone();
    wait["wait_seconds"] = json!(10);
    assert_eq!(
        host.call("code_status", wait.clone())?,
        json!({"id":id,"attempt":1,"status":"claimed","commit":null,"integrations":[
            {"id":ids["verify"],"attempt":1,"status":"queued","commit":null}
        ]})
    );
    host.close();
    // A reconnect can finish using the original receipt without claiming again.
    fs::write(
        tree.join("backend.py"),
        "def readiness(ready):\n    return 200 if ready else 503\n",
    )?;
    assert!(run_tests(tree)?.status.success());
    let mut host = start_host();
    // Simulate the client losing the reply after the worker result was committed.
    host.send(
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{
            "name":"finish_code","arguments":finish
        }}),
    );
    let inbox = Inbox::open_read_only(&db)?;
    let start = Instant::now();
    let saved = loop {
        let worker = inbox.get(id)?;
        if worker.status == "completed" {
            break worker.result.context("missing worker result")?;
        }
        ensure!(
            start.elapsed() < Duration::from_secs(5),
            "worker did not deliver"
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    drop(host);
    let candidate: Value = serde_json::from_str(&saved)?;
    let candidate_commit = candidate["commit"]
        .as_str()
        .context("missing worker commit")?;
    let mut host = start_host();
    let recovered = host.call("code_status", status.clone())?;
    assert_eq!(recovered["status"], "completed");
    assert_eq!(recovered["commit"], candidate_commit);
    assert_ne!(recovered["integrations"][0]["status"], "completed");
    let mut short_wait = status.clone();
    short_wait["wait_seconds"] = json!(1);
    let still_pending = host.call("code_status", short_wait)?;
    assert_eq!(still_pending["commit"], candidate_commit);
    assert_eq!(still_pending["integrations"][0]["commit"], Value::Null);
    assert!(matches!(
        still_pending["integrations"][0]["status"].as_str(),
        Some("queued" | "claimed")
    ));
    let mut excessive_wait = status.clone();
    excessive_wait["wait_seconds"] = json!(31);
    assert_eq!(
        host.request(
            "tools/call",
            json!({"name":"code_status","arguments":excessive_wait}),
        )["result"]["isError"],
        true
    );
    host.send(
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{
            "name":"code_status","arguments":wait
        }}),
    );
    let before_release = host.receive(Duration::from_millis(200));
    fs::write(&release_check, [])?;
    assert!(matches!(before_release, Err(RecvTimeoutError::Timeout)));
    let waited = host.receive(Duration::from_secs(12))?;
    assert_eq!(waited["id"], 3);

    let driven = driver.wait_with_output()?;
    ensure!(
        driven.status.success(),
        "{}",
        String::from_utf8_lossy(&driven.stderr)
    );
    let reviewed = request(&db, json!({"op":"review","task":ids["verify"]}))?;
    assert!(
        reviewed["diff"]
            .as_str()
            .unwrap_or_default()
            .contains("return 200 if ready else 503")
    );
    let log = reviewed["check_log"].as_str().unwrap_or_default();
    assert!(
        log.contains("test_dependency_down") && log.contains("OK"),
        "{log}"
    );
    let verify_commit = reviewed["commit"]
        .as_str()
        .context("missing integration commit")?;
    let cursor = inbox.latest_event_seq()?;
    let verified = json!({"id":id,"attempt":1,"status":"completed","commit":candidate_commit,"integrations":[
        {"id":ids["verify"],"attempt":1,"status":"completed","commit":verify_commit}
    ]});
    assert_eq!(waited["result"]["structuredContent"], verified);
    assert_eq!(host.call("code_status", status.clone())?, verified);
    assert_eq!(host.call("code_status", status.clone())?, verified);
    for (field, value) in [
        ("token", json!("0".repeat(64))),
        ("attempt", json!(2)),
        ("id", ids["verify"].clone()),
        ("run", json!("missing-run")),
    ] {
        let mut arguments = status.clone();
        arguments[field] = value;
        let rejected = host.request(
            "tools/call",
            json!({"name":"code_status","arguments":arguments}),
        );
        assert_eq!(rejected["result"]["isError"], true);
        assert!(rejected["result"].get("structuredContent").is_none());
        let reply = rejected.to_string();
        assert!(!reply.contains(task["token"].as_str().context("missing receipt")?));
        assert!(!reply.contains(candidate_commit));
        assert!(!reply.contains(verify_commit));
    }
    assert_eq!(
        inbox.latest_event_seq()?,
        cursor,
        "status must not write events"
    );
    let replayed = host.call("finish_code", finish)?;
    assert_eq!(
        replayed,
        json!({"id":id,"status":"completed","change":candidate})
    );
    host.close();

    let events = inbox.events(0, 100)?;
    for status in ["claimed", "completed"] {
        assert_eq!(
            events
                .iter()
                .filter(|event| event.task_id == Some(id)
                    && event.kind == "task_status"
                    && event.status == status)
                .count(),
            1,
            "worker must enter {status} exactly once"
        );
    }
    assert_eq!(fs::read_to_string(repo.join("backend.py"))?, original);
    Ok(())
}

#[test]
fn coding_worktree_and_timestamps_follow_the_attempt_across_host_restarts() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let repo = project(fixture.path())?;
    let db = fixture.path().join("run.sqlite");
    let worktrees = fixture.path().join("worktrees");
    let id = request(
        &db,
        json!({"op":"submit","project":repo,"request":"test attempt tracking",
        "pipeline":{"nodes":[{"id":"edit","agent":"agy","role":"code","instruction":"edit"}]}}),
    )?["edit"]
        .clone();
    let start = || {
        let mut host = Host::spawn(
            Command::new(env!("CARGO_BIN_EXE_qiao"))
                .arg("--db")
                .arg(&db)
                .args(["mcp", "--agent", "agy", "--coding-work-dir"])
                .arg(&worktrees),
        );
        host.initialize("attempt-observer");
        host
    };
    let mut host = start();
    let claimed = host.call("claim_code", json!({"id":id,"attempt":1}))?;
    let first = &request(&db, json!({"op":"attempts","task":id}))?[0];
    assert_eq!(first["worktree"], claimed["worktree"]);
    assert!(first["started_at_ms"].is_number() && first["ended_at_ms"].is_null());
    assert!(
        !claimed["task"]["instruction"]
            .as_str()
            .unwrap()
            .contains("Snapshot file:")
    );
    host.close();
    let mut host = start();
    host.call("finish_code", json!({"id":id,"attempt":1,"token":claimed["task"]["token"],"failed":true,"summary":"fixture failure"}))?;
    request(&db, json!({"op":"retry","task":id,"expected_attempt":1}))?;
    let second = host.call("claim_code", json!({"id":id,"attempt":2}))?;
    let attempts = request(&db, json!({"op":"attempts","task":id}))?;
    assert_eq!(attempts[0]["worktree"], claimed["worktree"]);
    assert_eq!(attempts[1]["worktree"], second["worktree"]);
    assert_ne!(attempts[1]["worktree"], attempts[0]["worktree"]);
    assert!(
        attempts[0]["ended_at_ms"].as_i64().unwrap() >= first["started_at_ms"].as_i64().unwrap()
    );
    assert!(
        !attempts
            .to_string()
            .contains(claimed["task"]["token"].as_str().unwrap())
    );
    host.close();
    Ok(())
}

#[test]
fn auto_and_ai_only_finish_external_changes_with_bound_check_logs() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let repo = project(fixture.path())?;
    for mode in ["auto", "ai_review_only"] {
        let db = fixture.path().join(format!("{mode}.sqlite"));
        let ids = request(
            &db,
            json!({"op":"submit","project":repo,"request":"update report",
            "pipeline":{"nodes":[
                {"id":"edit","agent":"agy","role":"code","instruction":"update report"},
                {"id":"test","agent":"integrator","needs":["edit"],"instruction":"verify"}]}}),
        )?;
        let mut host = Host::spawn(
            Command::new(env!("CARGO_BIN_EXE_qiao"))
                .arg("--db")
                .arg(&db)
                .args(["mcp", "--agent", "agy", "--coding-work-dir"])
                .arg(db.with_extension("trees")),
        );
        host.initialize("check-mode-fixture");
        let claimed = host.call("claim_code", json!({"id":ids["edit"],"attempt":1}))?;
        let tree = Path::new(claimed["worktree"].as_str().context("missing worktree")?);
        fs::write(tree.join("report.txt"), "ready")?;
        if mode == "ai_review_only" {
            fs::write(tree.join("Cargo.toml"), "invalid manifest")?;
        }
        host.call("finish_code", json!({"id":ids["edit"],"attempt":1,"token":claimed["task"]["token"],"summary":"ready"}))?;
        host.close();

        let cli = || {
            let mut cmd = Command::new(env!("CARGO_BIN_EXE_qiao"));
            cmd.arg("--db").arg(&db);
            cmd
        };
        let custom = cli().args(["drive", "--check-mode", "custom"]).output()?;
        assert!(!custom.status.success());
        assert!(String::from_utf8_lossy(&custom.stderr).contains("configured checks"));
        if mode == "auto" {
            assert!(
                cli()
                    .arg("start")
                    .status()?
                    .success()
            );
        } else {
            request(
                &db,
                json!({"op":"start","check_mode":mode,"check":"exit 19"}),
            )?;
        }
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let driver = request(&db, json!({"op":"driver"}))?;
            if driver["state"] == "completed" {
                break;
            }
            ensure!(
                driver["state"] != "failed" && Instant::now() < deadline,
                "{driver}"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(
            request(&db, json!({"op":"run_config"}))?["check_mode"],
            mode
        );
        let review = request(&db, json!({"op":"review","task":ids["test"]}))?;
        let expected = if mode == "auto" {
            "未检测到自动化测试配置"
        } else {
            "已选择仅 AI 审查模式"
        };
        let log = review["check_log"].as_str().context("missing evidence")?;
        assert!(log.contains(expected) && !log.contains("Command "), "{log}");
        assert!(!repo.join("report.txt").exists());
    }
    Ok(())
}

#[test]
fn coding_status_keeps_failed_verification_separate_and_omits_unrelated_nodes() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let repo = project(fixture.path())?;
    let db = fixture.path().join("run.sqlite");
    let worktrees = fixture.path().join("worktrees");
    let ids = request(
        &db,
        json!({"op":"submit","project":repo,"request":"Independent backend and frontend work","pipeline":{"nodes":[
            {"id":"backend","agent":"agy","role":"code","instruction":"Add backend status."},
            {"id":"verify","agent":"integrator","needs":["backend"],"instruction":"Check backend."},
            {"id":"frontend","agent":"agy","role":"code","instruction":"Add frontend status."},
            {"id":"verify-frontend","agent":"integrator","needs":["frontend"],"instruction":"Check frontend."}
        ]}}),
    )?;
    let mut host = Host::spawn(
        Command::new(env!("CARGO_BIN_EXE_qiao"))
            .arg("--db")
            .arg(&db)
            .args(["mcp", "--agent", "agy", "--coding-work-dir"])
            .arg(&worktrees),
    );
    host.initialize("fixed-coding-status-fixture");
    let claimed = host.call("claim_code", json!({"id":ids["backend"],"attempt":1}))?;
    let tree = Path::new(claimed["worktree"].as_str().context("missing worktree")?);
    fs::write(tree.join("status"), "ok\n")?;
    let status = json!({"id":ids["backend"],"attempt":1,"token":claimed["task"]["token"]});
    let mut finish = status.clone();
    finish["summary"] = json!("Added backend status.");
    let delivery = host.call("finish_code", finish)?;
    let worker_commit = delivery["change"]["commit"]
        .as_str()
        .context("missing worker commit")?;
    let failed = Command::new(env!("CARGO_BIN_EXE_qiao"))
        .arg("--db")
        .arg(&db)
        .args(["drive", "--wait", "15", "--project"])
        .arg(&repo)
        .arg("--work-dir")
        .arg(&worktrees)
        .args(["--", "/bin/sh", "-c", r#"test -f status && printf '%06000d\nBearer secret-check-token\nfinal check failed\n' 0 && exit 7"#])
        .output()?;
    assert!(!failed.status.success());
    assert!(String::from_utf8_lossy(&failed.stderr).contains("check failed (exit status: 7)"));
    let mut report = host.call("code_status", status)?;
    let tail = report["integrations"][0]
        .as_object_mut()
        .unwrap()
        .remove("check_log_tail")
        .unwrap();
    let tail = tail.as_str().unwrap();
    assert!(
        tail.len() <= 4096
            && tail.contains("final check failed")
            && tail.contains("exit status: 7")
    );
    assert!(!tail.contains("secret-check-token"));
    assert_eq!(
        report,
        json!({
            "id":ids["backend"],"attempt":1,"status":"completed","commit":worker_commit,"integrations":[
                {"id":ids["verify"],"attempt":1,"status":"failed","commit":null}
            ]
        })
    );
    host.close();
    Ok(())
}

#[test]
fn hybrid_dispatch_reclaims_the_same_dirty_tree_with_a_fresh_receipt() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let repo = project(root)?;
    let db = root.join("run.sqlite");
    let ids = request(
        &db,
        json!({"op":"submit","project":repo,"request":"build","pipeline":{"nodes":[
            {"id":"plan","agent":"agy","instruction":"choose workers","dispatch":{"agents":["agy","agy-cli","codex","claude"],"max_tasks":4}},
            {"id":"verify","agent":"integrator","needs":["plan"],"instruction":"run checks"}
        ]}}),
    )?;
    let host = || {
        let mut h = Host::spawn(
            Command::new(env!("CARGO_BIN_EXE_qiao"))
                .arg("--db")
                .arg(&db)
                .args(["mcp", "--agent", "agy", "--coding-work-dir"])
                .arg(root.join("trees")),
        );
        h.initialize("reconnect");
        h
    };
    let mut planner = Host::start(&db);
    planner.initialize("planner");
    let claim = planner.call("claim_task", json!({}))?["task"].clone();
    let payload =
        |plan: &Value| json!({"id":claim["id"],"token":claim["token"],"result":plan.to_string()});
    let plan = json!({"summary":"split implementation","tasks":[
        {"agent":"agy","role":"code","instruction":"edit offline"},
        {"agent":"codex","role":"code","model":"codex-model","reasoning_effort":"high","instruction":"implement"},
        {"agent":"claude","role":"code","model":"claude-model","instruction":"implement"},
        {"agent":"agy-cli","role":"code","model":"gemini-model","reasoning_effort":"medium","instruction":"implement"}
    ]});
    for (field, value) in [("role", "report"), ("model", "host-cannot-choose")] {
        let mut invalid = plan.clone();
        invalid["tasks"][0][field] = json!(value);
        rejected(&mut planner, "preview_plan", payload(&invalid));
    }
    let mut invalid = plan.clone();
    invalid["tasks"][3]["reasoning_effort"] = json!("ultra");
    rejected(&mut planner, "complete_task", payload(&invalid));
    assert_eq!(Inbox::open_read_only(&db)?.list()?.len(), 2);
    planner.call("preview_plan", payload(&plan))?;
    planner.call("complete_task", payload(&plan))?;
    planner.close();
    let published = request(&db, json!({"op":"dispatch_plan","task":ids["plan"]}))?;
    let workers = published["tasks"].as_array().unwrap();
    let id = workers[0]["task_id"].as_i64().unwrap();
    let inbox = Inbox::open_read_only(&db)?;
    for (i, worker) in workers.iter().enumerate() {
        let task_id = worker["task_id"].as_i64().unwrap();
        assert_eq!(inbox.task_contract(task_id)?.required_role.as_str(), "code");
        let attempts = request(&db, json!({"op":"attempts","task":task_id}))?;
        assert_eq!(attempts[0]["requested_model"], plan["tasks"][i]["model"]);
        assert_eq!(
            attempts[0]["requested_reasoning_effort"],
            plan["tasks"][i]["reasoning_effort"]
        );
    }
    let mut old = host();
    let claimed = old.call("claim_code", json!({"id":id,"attempt":1}))?;
    let path = Path::new(claimed["worktree"].as_str().unwrap());
    fs::write(path.join("staged"), "staged work")?;
    assert!(
        Command::new("git")
            .current_dir(path)
            .args(["add", "staged"])
            .status()?
            .success()
    );
    fs::write(path.join("staged"), "additional unstaged work")?;
    fs::write(path.join("untracked"), "local changes")?;
    old.close();
    request(
        &db,
        json!({"op":"guidance","task":id,"text":"finish this existing work"}),
    )?;
    let moved = root.join("disconnected-tree");
    fs::rename(path, &moved)?;
    assert!(request(&db, json!({"op":"reclaim","task":id,"keep_worktree":true})).is_err());
    assert_eq!(inbox.attempt_number(id)?, 1);
    fs::rename(&moved, path)?;
    let reclaimed = Command::new(env!("CARGO_BIN_EXE_qiao"))
        .arg("--db")
        .arg(&db)
        .args([
            "reclaim",
            &id.to_string(),
            "--keep-worktree",
            "--expected-attempt",
            "1",
        ])
        .output()?;
    ensure!(
        reclaimed.status.success(),
        "{}",
        String::from_utf8_lossy(&reclaimed.stderr)
    );
    let second: Value = serde_json::from_slice(&reclaimed.stdout)?;
    assert!(
        request(
            &db,
            json!({"op":"reclaim","task":id,"keep_worktree":true,"expected_attempt":1})
        )
        .is_err()
    );
    let third = request(
        &db,
        json!({"op":"reclaim","task":id,"keep_worktree":true,"expected_attempt":2}),
    )?;
    assert_eq!(third["task"]["attempt"], 3);
    assert_ne!(second["task"]["token"], claimed["task"]["token"]);
    assert_ne!(second["task"]["token"], third["task"]["token"]);
    assert_eq!(third["task"]["token"].as_str().unwrap().len(), 64);
    assert_eq!(third["worktree"], claimed["worktree"]);
    assert!(
        third["task"]["instruction"]
            .as_str()
            .unwrap()
            .contains("finish this existing work")
    );
    assert_eq!(
        fs::read_to_string(path.join("staged"))?,
        "additional unstaged work"
    );
    assert_eq!(fs::read_to_string(path.join("untracked"))?, "local changes");
    assert_eq!(
        Command::new("git")
            .current_dir(path)
            .args(["show", ":staged"])
            .output()?
            .stdout,
        b"staged work"
    );
    let mut new = host();
    let finish = |task: &Value| json!({"id":id,"attempt":task["attempt"],"token":task["token"],"summary":"delivered"});
    rejected(&mut new, "finish_code", finish(&claimed["task"]));
    rejected(&mut new, "finish_code", finish(&second["task"]));
    assert_eq!(
        new.call("finish_code", finish(&third["task"]))?["status"],
        "completed"
    );
    let history = inbox.attempts(id)?;
    assert_eq!(
        history
            .iter()
            .map(|a| a.status.as_str())
            .collect::<Vec<_>>(),
        ["abandoned", "abandoned", "completed"]
    );
    assert!(history.iter().all(|a| a.worktree.as_deref() == Some(path)));
    new.close();
    Ok(())
}
