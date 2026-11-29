use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Child, Command, Stdio},
    sync::mpsc::{Receiver, RecvTimeoutError, channel},
    time::Duration,
};

// Exercise the same binary and stdio framing as an external MCP host.
pub(super) struct Host {
    pub(super) child: Child,
    replies: Receiver<Value>,
}

impl Host {
    pub(super) fn start(path: &Path) -> Self {
        Self::start_as(path, "agy")
    }

    pub(super) fn start_as(path: &Path, agent: &str) -> Self {
        Self::spawn(
            Command::new(env!("CARGO_BIN_EXE_qiao"))
                .arg("--db")
                .arg(path)
                .args(["mcp", "--agent", agent]),
        )
    }

    pub(super) fn spawn(command: &mut Command) -> Self {
        let mut child = command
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

    pub(super) fn send(&mut self, frame: Value) {
        let input = self.child.stdin.as_mut().unwrap();
        writeln!(input, "{frame}").unwrap();
        input.flush().unwrap();
    }

    pub(super) fn request(&mut self, method: &str, params: Value) -> Value {
        self.send(json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}));
        let response = self.receive(Duration::from_secs(5)).expect("MCP response");
        assert_eq!(response["id"], 1);
        response
    }

    pub(super) fn receive(&self, timeout: Duration) -> Result<Value, RecvTimeoutError> {
        self.replies.recv_timeout(timeout)
    }

    pub(super) fn initialize(&mut self, name: &str) {
        let reply = self.request("initialize", json!({"protocolVersion":"2025-11-25","clientInfo":{"name":name,"version":"1"},"capabilities":{}}));
        assert_eq!(reply["result"]["protocolVersion"], "2025-11-25");
        self.send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
    }

    pub(super) fn call(&mut self, name: &str, args: Value) -> Result<Value> {
        let reply = self.request("tools/call", json!({"name":name,"arguments":args}));
        reply["result"]
            .get("structuredContent")
            .cloned()
            .with_context(|| format!("{name}: {reply}"))
    }

    pub(super) fn close(mut self) {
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
