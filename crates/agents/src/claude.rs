use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use std::path::Path;
use tokio::process::Command;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ClaudeToolsProfile {
    #[default]
    EditOnly,
    EditAndTest,
}

impl std::str::FromStr for ClaudeToolsProfile {
    type Err = anyhow::Error;
    fn from_str(profile: &str) -> Result<Self> {
        match profile {
            "edit_only" => Ok(Self::EditOnly),
            "edit_and_test" => Ok(Self::EditAndTest),
            _ => bail!("QIAO_CLAUDE_TOOLS_PROFILE must be edit_only or edit_and_test"),
        }
    }
}

impl ClaudeToolsProfile {
    fn configured(explicit: Option<Self>) -> Result<Self> {
        if let Some(profile) = explicit {
            return Ok(profile);
        }
        match std::env::var("QIAO_CLAUDE_TOOLS_PROFILE") {
            Ok(value) => value.parse(),
            Err(std::env::VarError::NotPresent) => Ok(Self::default()),
            Err(error) => Err(error).context("QIAO_CLAUDE_TOOLS_PROFILE must be valid UTF-8"),
        }
    }
}

pub(super) fn command(
    binary: &Path,
    edit: bool,
    model: Option<&str>,
    profile: Option<ClaudeToolsProfile>,
) -> Result<Command> {
    let checks =
        edit && ClaudeToolsProfile::configured(profile)? == ClaudeToolsProfile::EditAndTest;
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
        if edit && !checks {
            "acceptEdits"
        } else {
            "dontAsk"
        },
        "--tools",
        if checks {
            "Read,Glob,Grep,Edit,Write,Bash"
        } else if edit {
            "Read,Glob,Grep,Edit,Write"
        } else {
            "Read,Glob,Grep"
        },
    ]);
    if checks {
        cmd.args([
            "--settings",
            r#"{"sandbox":{"enabled":true,"failIfUnavailable":true,"autoAllowBashIfSandboxed":false,"allowUnsandboxedCommands":false}}"#,
            "--allowedTools", "Edit(./**)", "Bash(cargo check)", "Bash(cargo test)",
            "Bash(cargo check --locked --workspace)", "Bash(cargo test --locked --workspace)", "Bash(npm test)",
        ]);
    }
    if let Some(model) = model {
        cmd.args(["--model", model]);
    }
    Ok(cmd)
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
            if event["subtype"] != "success" || event["is_error"] != false {
                let messages = event["errors"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|e| e.as_str().or_else(|| e["message"].as_str()))
                    .chain(
                        event["result"]
                            .as_str()
                            .filter(|_| event["is_error"] == true),
                    )
                    .collect::<Vec<_>>()
                    .join("\n");
                let detail = if messages.is_empty() {
                    event["subtype"].as_str().unwrap_or("")
                } else {
                    &messages
                };
                return Err(qiao_sys::supervisor::reported_error(
                    "Claude reported an unsuccessful result",
                    detail,
                ));
            }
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
    fn tool_profile_only_permits_named_checks_when_editing() -> Result<()> {
        use ClaudeToolsProfile::*;
        assert_eq!(ClaudeToolsProfile::default(), EditOnly);
        assert_eq!("edit_only".parse::<ClaudeToolsProfile>()?, EditOnly);
        assert_eq!("edit_and_test".parse::<ClaudeToolsProfile>()?, EditAndTest);
        for invalid in ["", "bash", "edit_and_test ", "*"] {
            assert!(invalid.parse::<ClaudeToolsProfile>().is_err());
        }
        for (edit, profile) in [(false, EditAndTest), (true, EditOnly), (true, EditAndTest)] {
            let cmd = command(Path::new("claude"), edit, None, Some(profile))?;
            let args: Vec<_> = cmd
                .as_std()
                .get_args()
                .map(|a| a.to_str().unwrap())
                .collect();
            let checks = edit && profile == EditAndTest;
            assert_eq!(args.contains(&"--allowedTools"), checks);
            assert_eq!(args.iter().any(|arg| arg.contains("Bash")), checks);
            assert!(
                args.contains(&"--restricted")
                    && args.contains(&"--strict-mcp-config")
                    && args.contains(&"mcp__*")
            );
            if checks {
                assert!(args.contains(&"dontAsk") && args.contains(&"Edit(./**)"));
                assert!(args.contains(&"Bash(cargo test --locked --workspace)"));
                assert!(
                    !args
                        .iter()
                        .any(|a| a == &"Bash" || (a.starts_with("Bash(") && a.contains('*')))
                );
                let settings: Value = serde_json::from_str(
                    args[args.iter().position(|a| *a == "--settings").unwrap() + 1],
                )?;
                assert_eq!(settings["sandbox"]["allowUnsandboxedCommands"], false);
                assert_eq!(settings["sandbox"]["autoAllowBashIfSandboxed"], false);
                assert_eq!(settings["sandbox"]["failIfUnavailable"], true);
            }
        }
        Ok(())
    }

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
