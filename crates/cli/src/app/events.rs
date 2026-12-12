//! Private, one-way IPC for the optional MCP Events publisher. Even the queue
//! ticket stays on this machine. On publisher restart a notice may be repeated
//! with the same event id. Claiming a ticket is still an atomic operation.
use super::{Bridge, Host};
use anyhow::{Result, ensure};
use qiao_protocol::crypto::sha256_hex;
use std::{
    collections::HashSet,
    io::{self, Read, Write},
    sync::mpsc,
    thread,
    time::Duration,
};

pub(super) fn notice_id(ticket: &str) -> String {
    sha256_hex(format!("qiao-codex-event-v1/{ticket}").as_bytes())
}

pub(super) fn valid(id: &str) -> bool {
    id.len() == 64
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(super) fn serve(bridge: &Bridge) -> Result<()> {
    ensure!(bridge.host == Host::Codex, "events requires --host codex");
    let _owner = bridge.presence("events")?;
    let (done, stop) = mpsc::channel();
    thread::spawn(move || {
        // EOF or any byte means the local publisher has stopped.
        let _ = io::stdin().read(&mut [0]);
        let _ = done.send(());
    });
    let mut announced = HashSet::new();
    let mut tick = 0;
    loop {
        if tick == 0 {
            bridge.reap()?;
        }
        tick = (tick + 1) % 120;
        let current: HashSet<_> = bridge.pending()?.into_iter().collect();
        for ticket in current.difference(&announced) {
            if let Ok(job) = bridge.read_job(ticket) {
                let notice =
                    serde_json::json!({"notice_id":notice_id(ticket),"created_ms":job.created_ms});
                let mut out = io::stdout().lock();
                writeln!(out, "{notice}")?;
                out.flush()?;
            }
        }
        announced = current;
        if stop.recv_timeout(Duration::from_millis(500)).is_ok() {
            return Ok(());
        }
    }
}
