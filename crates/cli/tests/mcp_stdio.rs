#[path = "support/control.rs"]
mod control;

use anyhow::{Context, Result, ensure};
use control::{project, request};
use qiao_core::Inbox;
use qiao_mcp::sessions;
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Child, Command, Stdio},
    sync::mpsc::{Receiver, channel},
    time::Duration,
};

// Exercise the same binary and stdio framing as an external MCP host.
struct Host {
    child: Child,
    replies: Receiver<Value>,
}

impl Host {
    fn start(path: &Path) -> Self {
        Self::start_as(path, "agy")
    }

    fn start_as(path: &Path, agent: &str) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_qiao"))
            .arg("--db")
            .arg(path)
            .args(["mcp", "--agent", agent])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let (send, replies) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let reply = serde_json::from_str(&line.unwrap())
                    .expect("stdout must only contain MCP frames");
                if send.send(reply).is_err() {
                    break;
                }
            }
        });
        Self { child, replies }
    }

    fn send(&mut self, frame: Value) {
        let input = self.child.stdin.as_mut().unwrap();
        writeln!(input, "{frame}").unwrap();
        input.flush().unwrap();
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.send(json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}));
        let response = self
            .replies
            .recv_timeout(Duration::from_secs(5))
            .expect("MCP response");
        assert_eq!(response["id"], 1);
        response
    }

    fn close(mut self) {
        drop(self.child.stdin.take());
        assert!(matches!(
            self.replies.recv_timeout(Duration::from_secs(5)),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
        ));
        assert!(self.child.wait().unwrap().success());
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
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
    assert_eq!(names, ["claim_task", "complete_task"]);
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
    host.request("initialize", json!({"protocolVersion":"2025-11-25","clientInfo":{"name":"planner-fixture","version":"1"},"capabilities":{}}));
    host.send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
    let mut call = |name: &str, args: Value| -> Result<Value> {
        let reply = host.request("tools/call", json!({"name":name,"arguments":args}));
        reply["result"]
            .get("structuredContent")
            .cloned()
            .with_context(|| format!("{name}: {reply}"))
    };
    let claim = call("claim_task", json!({}))?["task"].clone();
    assert_eq!(claim["id"], ids["plan"]);
    let selection = json!({"summary":"contract-17","tasks":[{"agent":"codex","instruction":"write-status-file"}]});
    let completion =
        json!({"id":claim["id"],"token":claim["token"],"result":selection.to_string()});
    for _ in 0..2 {
        assert_eq!(
            call("complete_task", completion.clone())?["status"],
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
    assert!(call("claim_task", json!({}))?["task"].is_null());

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
    let report = call("claim_task", json!({}))?["task"].clone();
    assert_eq!(report["id"], ids["report"]);
    assert_eq!(
        call(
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
    let receipt = request(
        &db,
        json!({"op":"approve","project":repo,"task":ids["integrate"],"expect":review["commit"]}),
    )?;
    assert_eq!(receipt["approved"], review["commit"]);
    assert_eq!(fs::read_to_string(repo.join("status"))?, "ok\n");
    Ok(())
}
