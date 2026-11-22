use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::path::Path;
use tokio::process::Command;

pub(super) fn command(binary: &Path, edit: bool, model: Option<&str>) -> Command {
    let mut cmd = Command::new(binary);
    cmd.args([
        "-p",
        "--output-format",
        "stream-json",
        "--verbose",
        "--no-session-persistence",
        "--restricted",
        "--strict-mcp-config",
        "--disallowedTools",
        "mcp__*",
        "--permission-mode",
        if edit { "acceptEdits" } else { "dontAsk" },
        "--tools",
        if edit {
            "Read,Glob,Grep,Edit,Write"
        } else {
            "Read,Glob,Grep"
        },
    ]);
    if let Some(model) = model {
        cmd.args(["--model", model]);
    }
    cmd
}

pub(super) fn result(bytes: &[u8]) -> Result<String> {
    let mut result = None;
    for event in serde_json::Deserializer::from_slice(bytes).into_iter::<Value>() {
        let event = event.context("invalid Claude JSON result")?;
        let kind = event["type"]
            .as_str()
            .context("Claude event missing type")?;
        ensure!(result.is_none(), "unexpected Claude event after result");
        if kind == "result" {
            ensure!(
                event["subtype"] == "success" && event["is_error"] == false,
                "Claude reported an unsuccessful result"
            );
            let text = event["result"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .context("Claude completed without a final message")?;
            result = Some(text.to_owned());
        }
    }
    result.context("Claude completed without a result")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn claude_requires_a_successful_nonempty_result() {
        assert_eq!(
            result(br#"{"type":"result","subtype":"success","is_error":false,"result":"done"}"#)
                .unwrap(),
            "done"
        );
        for invalid in [
            r#"{"type":"result","subtype":"success","is_error":true,"result":"denied"}"#,
            r#"{"type":"result","subtype":"error_max_turns","is_error":false,"result":"partial"}"#,
            r#"{"type":"result","subtype":"success","is_error":false,"result":" "}"#,
            r#"{"type":"result","result":"partial"}"#,
        ] {
            assert!(result(invalid.as_bytes()).is_err());
        }
    }
}
