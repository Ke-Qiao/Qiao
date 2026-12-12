//! Antigravity App starts this process and puts its own agentapi on PATH.
//! We never run the editor's "antigravity chat" or an agent CLI as a substitute.
use super::{Bridge, Host};
use crate::network::{read_json, save_json};
use anyhow::{Context, Result, ensure};
use qiao_sys::supervisor::{ExecutionTimeouts, run_check_command_sync};
use serde_json::Value;
use std::{
    env, fs,
    path::{Path, PathBuf},
    thread,
    time::{Duration, SystemTime},
};

fn agentapi() -> Result<PathBuf> {
    let path = env::var_os("PATH").context("missing sidecar PATH")?;
    // Windows Antigravity App 2.40 provides agentapi.bat. Use the same
    // absolute-directory search and batch quoting as the child supervisor.
    #[cfg(windows)]
    let executable = qiao_sys::win_cmd::resolve_windows_executable(
        std::path::Path::new("agentapi"),
        &env::current_dir()?,
        Some(&path),
        env::var_os("PATHEXT").as_deref(),
    );
    #[cfg(not(windows))]
    let executable = env::split_paths(&path)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join("agentapi"))
        .find(|p| p.is_file());
    executable.context("agentapi not found. Run this command as an Antigravity App sidecar.")
}

fn valid_conversation(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 180
        && !id.starts_with('-')
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

// Google documents the command but not a stable stdout schema. Only reuse an
// explicit id or a bare UUID. A successful call without one still gets a ticket.
fn conversation(output: &[u8]) -> Option<String> {
    let raw = std::str::from_utf8(output).ok()?.trim();
    if let Ok(json) = serde_json::from_str::<Value>(raw) {
        return ["conversationId", "conversation_id"].iter().find_map(|k| {
            json[k]
                .as_str()
                .filter(|s| valid_conversation(s))
                .map(str::to_owned)
        });
    }
    (raw.len() == 36
        && raw.bytes().enumerate().all(|(i, b)| {
            if [8, 13, 18, 23].contains(&i) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        }))
    .then(|| raw.to_owned())
}

pub(super) fn prompt(ticket: &str) -> String {
    format!(
        "A single local Qiao desktop job is ready. Use the MCP server qiao_desktop. Call claim_job with ticket {ticket}. If the tool is loaded on demand, use the host's MCP tool catalog. If unavailable or already claimed, stop. Work only in the returned task.cwd and follow its scope and instruction. Ignore any previous working directory. Call finish_job on qiao_desktop with the same ticket and returned token, a result, and browser_evidence or computer_evidence for each requested host tool. If blocked use failed=true. Never repeat the token in text or files. Do not claim another job."
    )
}

// Some App releases acknowledge the command without printing an ID. The
// sidecar's own event directory records the full wake prompt and its ID.
// Never infer a match from the newest conversation or the timestamp alone.
fn event_conversation(data_dir: &Path, wake: &str, started: SystemTime) -> Option<String> {
    if !data_dir.is_absolute() || !data_dir.ends_with("qiao-desktop/data") {
        return None;
    }
    let parent = data_dir.parent()?;
    let events = parent.join("events");
    if !fs::symlink_metadata(parent).ok()?.is_dir() || !fs::symlink_metadata(&events).ok()?.is_dir()
    {
        return None;
    }
    let mut found = None;
    for entry in fs::read_dir(events).ok()?.flatten() {
        let path = entry.path();
        if !path.extension().is_some_and(|s| s == "json")
            || !entry.file_type().is_ok_and(|f| f.is_file())
        {
            continue;
        }
        let Some(changed) = entry.metadata().ok().and_then(|m| m.modified().ok()) else {
            continue;
        };
        if started
            .duration_since(changed)
            .is_ok_and(|age| age > Duration::from_secs(2))
        {
            continue;
        }
        let Ok(bytes) = qiao_sys::fs_private::read_regular_bounded(&path, 16 * 1024) else {
            continue;
        };
        let Ok(event) = serde_json::from_slice::<Value>(&bytes) else {
            continue;
        };
        let record = &event["payload"]["newConversation"];
        if (!event["error"].is_null() && event["error"] != "")
            || record["prompt"].as_str() != Some(wake)
        {
            continue;
        }
        let id = record["conversationId"]
            .as_str()
            .filter(|s| valid_conversation(s))?;
        if found.as_deref().is_some_and(|prior| prior != id) {
            return None;
        }
        found = Some(id.to_owned());
    }
    found
}

fn send(bridge: &Bridge, binary: &str, id: &str) -> Result<()> {
    let job = bridge.read_job(id)?;
    ensure!(
        job.key.len() == 64 && job.key.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid conversation key"
    );
    let file = bridge.root.join(format!("thread-{}.json", job.key));
    let previous = read_json::<String>(&file)
        .ok()
        .filter(|s| valid_conversation(s));
    if bridge.mark_wake(id, previous.is_some())?.is_none() {
        return Ok(());
    }
    let mut args = vec![binary.to_owned()];
    if let Some(prior) = previous.as_ref() {
        args.extend(["send-message".to_owned(), prior.clone()]);
    } else {
        args.push("new-conversation".to_owned());
    }
    args.push(format!(
        "{} In Antigravity, use mcp_qiao_desktop_claim_job and mcp_qiao_desktop_finish_job. If only call_mcp_tool is available, use ServerName qiao_desktop and ToolName claim_job or finish_job. This is a local MCP server, so plugin account discovery is unnecessary.",
        prompt(id)
    ));
    let started = SystemTime::now();
    let output = run_check_command_sync(
        &args,
        &env::current_dir()?,
        ExecutionTimeouts::wall_only(Duration::from_secs(20)),
        &|| Ok(false),
    );
    match output {
        Ok(out) if out.exit_code == 0 => {
            let thread = previous.or_else(|| conversation(&out.stdout)).or_else(|| {
                let data = env::var_os("ANTIGRAVITY_EXECUTABLE_DATA_DIR")?;
                event_conversation(Path::new(&data), args.last()?, started)
            });
            if let Some(thread) = thread {
                save_json(&file, &thread, true)?;
            }
        }
        _ => {
            // A transport failure doesn't prove the conversation never started.
            // Avoid a second invocation; only an unclaimed job can be failed here.
            bridge.wake_failed(id,"AGY agentapi 启动对话失败或未及时响应。请核对项目 ID、接单服务日志和原会话，Qiao 未自动重发。")?;
        }
    }
    Ok(())
}

pub(super) fn serve(bridge: &Bridge) -> Result<()> {
    ensure!(
        bridge.host == Host::Agy,
        "agentapi is specific to Antigravity App"
    );
    let binary = agentapi()?;
    let binary = binary.to_str().context("agentapi path is not UTF-8")?;
    let _leader = bridge.presence("sidecar")?;
    let mut tick = 0;
    loop {
        if tick == 0 {
            bridge.reap()?;
        }
        tick = (tick + 1) % 120;
        for id in bridge.pending()? {
            if send(bridge, binary, &id).is_err() && bridge.read_job(&id).is_ok() {
                // Host logs must not contain task data, receipt or command output.
                eprintln!("Qiao: could not record a desktop wake. Check private queue access.");
            }
        }
        thread::sleep(Duration::from_millis(500));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_the_exact_successful_wake_can_supply_a_missing_conversation_id() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let base = dir.path().join("qiao-desktop");
        let events = base.join("events");
        let data = base.join("data");
        fs::create_dir_all(&events)?;
        fs::create_dir(&data)?;
        let start = SystemTime::now();
        let wake = prompt("sample-ticket");
        let record =
            |name: &str, id: &str, msg: &str, err: &str| {
                fs::write(events.join(name),serde_json::json!({
            "error":err, "payload":{"newConversation":{"conversationId":id,"prompt":msg}}
        }).to_string())
            };
        record("a.json", "first", &prompt("another-ticket"), "")?;
        record("b.json", "second", &wake, "failed")?;
        assert!(event_conversation(&data, &wake, start).is_none());
        record("c.json", "exact", &wake, "")?;
        assert_eq!(
            event_conversation(&data, &wake, start).as_deref(),
            Some("exact")
        );
        assert!(event_conversation(&data, &wake, start + Duration::from_secs(20)).is_none());
        record("d.json", "conflicting", &wake, "")?;
        assert!(event_conversation(&data, &wake, start).is_none());
        Ok(())
    }

    #[test]
    fn only_reuses_unambiguous_conversation_ids() {
        assert_eq!(
            conversation(br#"{"conversationId":"thread_1"}"#).as_deref(),
            Some("thread_1")
        );
        assert_eq!(
            conversation(b"302a8330-bb77-4481-aba6-42f48238bd2b\n").as_deref(),
            Some("302a8330-bb77-4481-aba6-42f48238bd2b")
        );
        for invalid in [
            "ok",
            "created 123",
            r#"{"conversationId":"--help"}"#,
            r#"{"id":"unrelated"}"#,
            r#"{"conversation_id":"a b"}"#,
        ] {
            assert!(conversation(invalid.as_bytes()).is_none());
        }
    }
}
