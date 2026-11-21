use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::path::Path;
use tokio::process::Command;

pub(super) fn command(binary: &Path, edit: bool, model: Option<&str>) -> Command {
    let mut cmd = Command::new(binary);
    cmd.args([
        "-p",
        "--output-format",
        "json",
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
    #[derive(Deserialize)]
    struct Report {
        #[serde(rename = "type")]
        kind: String,
        subtype: String,
        is_error: bool,
        result: Option<String>,
    }
    let report: Report = serde_json::from_slice(bytes).context("invalid Claude JSON result")?;
    ensure!(
        report.kind == "result",
        "Claude returned a non-result event"
    );
    ensure!(
        report.subtype == "success" && !report.is_error,
        "Claude reported an unsuccessful result"
    );
    report
        .result
        .filter(|text| !text.trim().is_empty())
        .context("Claude completed without a final message")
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
