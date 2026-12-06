use crate::process;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{path::Path, time::Duration};
use tokio::process::Command;
mod interaction;
pub(super) use interaction::interact;

pub(super) async fn command(
    binary: &Path,
    project: &Path,
    edit: bool,
    model: Option<&str>,
    effort: Option<&str>,
    proxy: &crate::WorkerProxy,
    cancel: &dyn Fn() -> Result<bool>,
) -> Result<Command> {
    // 1.5.8 fixed deny rules for eager MCP tools. 1.5.18 fixed file URI permission checks.
    let mut probe = Command::new(binary);
    proxy.apply(&mut probe);
    let version = process::invoke(
        probe.arg("--version"),
        project,
        b"",
        process::ExecutionTimeouts::wall_only(Duration::from_secs(10)),
        cancel,
        None,
        None,
    )
    .await
    .context("checking Antigravity CLI version")?;
    let numbers: Vec<u32> = std::str::from_utf8(&version)?
        .trim()
        .split('.')
        .map(str::parse)
        .collect::<Result<_, _>>()
        .context("expected the official Antigravity CLI version in major.minor.patch form")?;
    ensure!(
        numbers.len() == 3 && numbers[..] >= [1, 5, 18][..],
        "native Antigravity tasks require CLI 1.5.18 or later for file and MCP permission enforcement"
    );

    let mut deny = vec!["command(*)", "mcp(*)", "read_url(*)", "execute_url(*)"];
    if edit {
        deny.extend([
            "write_file(.git)",
            "write_file(.agents)",
            "write_file(.gemini)",
        ]);
    } else {
        deny.push("write_file(*)");
    }
    let settings = json!({
        "toolPermission": "request-review",
        "allowNonWorkspaceAccess": false,
        "permissions": { "allow": [], "ask": [], "deny": deny }
    });
    let mut cmd = Command::new(binary);
    cmd.args([
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--disable-slash-commands",
        "--sandbox",
        "--mode",
        if edit { "accept-edits" } else { "plan" },
        "--settings",
    ])
    .arg(settings.to_string());
    if let Some(model) = model {
        cmd.args(["--model", model]);
    }
    if let Some(effort) = effort {
        cmd.args(["--effort", effort]);
    }
    Ok(cmd)
}

pub(super) fn prompt(instruction: &str) -> Result<Vec<u8>> {
    let mut input = serde_json::to_vec(&json!({"event":"user","message":{"content":instruction}}))?;
    input.push(b'\n');
    Ok(input)
}

pub(super) fn result(bytes: &[u8]) -> Result<String> {
    let mut result = None;
    for event in serde_json::Deserializer::from_slice(bytes).into_iter::<Value>() {
        let event = event.context("invalid Antigravity JSON event")?;
        let kind = event["event"]
            .as_str()
            .context("Antigravity event missing event type")?;
        ensure!(
            result.is_none(),
            "unexpected Antigravity event after result"
        );
        if kind == "result" {
            let terminal = &event["result"];
            if terminal["status"] != "SUCCESS" {
                let detail = terminal["error"]["message"]
                    .as_str()
                    .or_else(|| terminal["error"].as_str())
                    .or_else(|| terminal["message"].as_str())
                    .or_else(|| {
                        terminal["response"]
                            .as_str()
                            .filter(|s| terminal["status"] == "ERROR" && !s.trim().is_empty())
                    })
                    .or_else(|| terminal["status"].as_str())
                    .unwrap_or("");
                return Err(qiao_sys::supervisor::reported_error(
                    "Antigravity reported an unsuccessful result",
                    detail,
                ));
            }
            let text = terminal["response"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .context("Antigravity completed without a final message")?;
            result = Some(text.to_owned());
        }
    }
    result.context("Antigravity completed without a result")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requires_one_successful_nonempty_final_result() {
        let success = br#"{"event":"result","result":{"status":"SUCCESS","response":"done"}}"#;
        assert_eq!(result(success).unwrap(), "done");
        assert!(result(&[success.as_slice(), success.as_slice()].concat()).is_err());
        for invalid in [
            r#"{"event":"init"}"#,
            r#"{"event":"result","result":{"status":"ERROR","response":"partial"}}"#,
            r#"{"event":"result","result":{"status":"WAITING","response":"partial"}}"#,
            r#"{"event":"result","result":{"status":"SUCCESS","response":""}}"#,
        ] {
            assert!(result(invalid.as_bytes()).is_err());
        }
    }

    #[cfg(unix)]
    #[test]
    fn enforces_tool_policy_and_preserves_a_single_stdin_turn() -> Result<()> {
        use crate::{ExecutionOptions, WorkerHooks, execute};
        use qiao_protocol::activity::ActivityKind;
        use std::{cell::RefCell, fs, os::unix::fs::PermissionsExt};

        let dir = tempfile::tempdir()?;
        let binary = dir.path().join("fixture-agy");
        fs::write(
            &binary,
            r#"#!/bin/sh
set -eu
test "$HTTP_PROXY" = https://proxy.example:8888
if [ "$1" = --version ]; then cat version; exit; fi
printf '%s\n' "$@" > args
cat > prompt
printf '%s\n' '{"event":"init"}' '{"event":"step_update","step_update":{"step_type":"tool","state":"ACTIVE"}}' '{"event":"step_update","step_update":{"step_type":"tool","state":"DONE"}}' '{"event":"result","result":{"status":"SUCCESS","response":"done","usage":{"input_tokens":31577,"output_tokens":1749,"cache_read_tokens":91161}}}'
"#,
        )?;
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o700))?;
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let prompt = "--model\n\"hello\"\n{\"event\":\"user\"}";
        let proxy = crate::WorkerProxy::parse(Some("https://proxy.example:8888"), None)?;
        let run = |edit, observe: &dyn Fn(&qiao_protocol::activity::Observation) -> Result<()>| {
            rt.block_on(execute(
                ("agy-cli", &binary),
                dir.path(),
                prompt,
                edit,
                ExecutionOptions {
                    model: Some("official-model"),
                    worker_proxy: Some(&proxy),
                    reasoning_effort: Some("high"),
                    ..Default::default()
                },
                &|| Ok(false),
                WorkerHooks {
                    on_start: &|_| Ok(()),
                    on_activity: observe,
                    ..Default::default()
                },
            ))
        };
        fs::write(dir.path().join("version"), "1.5.1\n")?;
        assert!(
            run(true, &|_| Ok(()))
                .unwrap_err()
                .to_string()
                .contains("1.5.18")
        );
        assert!(!dir.path().join("args").exists());
        fs::write(dir.path().join("version"), "1.5.21\n")?;
        for edit in [false, true] {
            let events = RefCell::new(Vec::new());
            assert_eq!(
                run(edit, &|event| {
                    events.borrow_mut().push(event.clone());
                    Ok(())
                })?,
                "done"
            );
            let events = events.into_inner();
            assert_eq!(
                events.iter().map(|event| event.kind).collect::<Vec<_>>(),
                [
                    ActivityKind::TurnStarted,
                    ActivityKind::ToolStarted,
                    ActivityKind::ToolCompleted,
                    ActivityKind::TurnCompleted,
                ]
            );
            let usage = events.last().unwrap().usage.unwrap();
            assert_eq!(
                (
                    usage.input_tokens,
                    usage.output_tokens,
                    usage.cache_read_tokens
                ),
                (Some(122_738), Some(1_749), Some(91_161))
            );
            let args = fs::read_to_string(dir.path().join("args"))?;
            assert!(!args.contains(prompt) && !args.contains("--dangerously-skip-permissions"));
            let args: Vec<_> = args.lines().collect();
            let value = |flag| args.windows(2).find(|w| w[0] == flag).unwrap()[1];
            assert_eq!(value("--mode"), if edit { "accept-edits" } else { "plan" });
            assert_eq!(value("--model"), "official-model");
            assert_eq!(value("--effort"), "high");
            let policy: Value = serde_json::from_str(value("--settings"))?;
            assert_eq!(policy["allowNonWorkspaceAccess"], false);
            let deny = policy["permissions"]["deny"].as_array().unwrap();
            assert!(deny.contains(&json!("mcp(*)")) && deny.contains(&json!("command(*)")));
            assert_eq!(deny.contains(&json!("write_file(*)")), !edit);
            let input = fs::read_to_string(dir.path().join("prompt"))?;
            assert_eq!(input.lines().count(), 1);
            assert_eq!(
                serde_json::from_str::<Value>(&input)?,
                json!({"event":"user","message":{"content":prompt}})
            );
        }
        Ok(())
    }
}
