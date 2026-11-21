use qiao_core::Inbox;
use qiao_mcp::sessions;
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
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
