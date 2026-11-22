use crate::process;
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::Value;
use std::{path::Path, time::Duration};
use tokio::process::Command;

pub(super) async fn command(
    binary: &Path,
    project: &Path,
    edit: bool,
    model: Option<&str>,
    cancel: &dyn Fn() -> Result<bool>,
) -> Result<Command> {
    // External MCP tools run outside the model's shell sandbox. Disable each configured name.
    let mut list = Command::new(binary);
    let features = [
        "--disable",
        "apps",
        "--disable",
        "plugins",
        "--disable",
        "hooks",
    ];
    list.args(["mcp", "list", "--json"]).args(features);
    let inventory = process::invoke(
        &mut list,
        project,
        b"",
        Duration::from_secs(10),
        cancel,
        None,
        None,
    )
    .await
    .context("listing Codex MCP servers")?;
    #[derive(Deserialize)]
    struct Server {
        name: String,
    }
    let servers: Vec<Server> =
        serde_json::from_slice(&inventory).context("invalid Codex MCP inventory")?;
    let mut cmd = Command::new(binary);
    cmd.args([
        "exec",
        "--json",
        "--ephemeral",
        "--sandbox",
        if edit { "workspace-write" } else { "read-only" },
        "-c",
        "approval_policy=\"never\"",
        "-c",
        "sandbox_workspace_write.writable_roots=[]",
        "-c",
        "sandbox_workspace_write.network_access=false",
        "-c",
        "sandbox_workspace_write.exclude_slash_tmp=true",
        "-c",
        "sandbox_workspace_write.exclude_tmpdir_env_var=true",
    ])
    .args(features);
    for server in servers {
        ensure!(
            !server.name.is_empty()
                && server
                    .name
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-'),
            "cannot safely disable an invalid Codex MCP server name"
        );
        cmd.args(["-c", &format!("mcp_servers.{}.enabled=false", server.name)]);
    }
    if let Some(model) = model {
        cmd.args(["--model", model]);
    }
    cmd.arg("-");
    Ok(cmd)
}

pub(super) fn result(bytes: &[u8]) -> Result<String> {
    let mut reply = None;
    let mut complete = false;
    for line in std::str::from_utf8(bytes)?
        .lines()
        .filter(|s| !s.trim().is_empty())
    {
        let event: Value = serde_json::from_str(line).context("invalid Codex JSONL event")?;
        let kind = event["type"].as_str().context("Codex event missing type")?;
        ensure!(!complete, "unexpected Codex event after turn.completed");
        match kind {
            "item.completed"
                if event["item"]["type"] == "agent_message"
                    && event["item"]["phase"] != "commentary" =>
            {
                reply = Some(
                    event["item"]["text"]
                        .as_str()
                        .context("Codex agent message missing text")?
                        .to_owned(),
                );
            }
            "turn.failed" => bail!("Codex reported a failed turn"),
            "turn.completed" => complete = true,
            _ => {}
        }
    }
    ensure!(complete, "Codex exited without turn.completed");
    reply
        .filter(|text| !text.trim().is_empty())
        .context("Codex completed without a final agent message")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn codex_requires_message_and_completed_turn() {
        let message = r#"{"type":"item.completed","item":{"type":"agent_message","text":"done"}}"#;
        let complete = r#"{"type":"turn.completed","usage":{}}"#;
        let commentary = r#"{"type":"item.completed","item":{"type":"agent_message","phase":"commentary","text":"working"}}"#;
        assert_eq!(
            result(format!("{commentary}\n{message}\n{complete}").as_bytes()).unwrap(),
            "done"
        );
        for invalid in [
            message.to_owned(),
            complete.to_owned(),
            format!("{commentary}\n{complete}"),
            format!("{message}\n{{\"type\":\"turn.failed\"}}"),
            format!("{complete}\n{message}"),
            "not-json".into(),
        ] {
            assert!(result(invalid.as_bytes()).is_err());
        }
    }
}
