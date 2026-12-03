use crate::process;
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::Value;
use std::{path::Path, time::Duration};
use tokio::process::Command;

fn format_writable_roots_config(roots: &[&Path]) -> Result<String> {
    let items: Vec<String> = roots
        .iter()
        .map(|p| {
            let s = p
                .to_str()
                .context("Codex writable root path must be valid UTF-8")?;
            Ok(serde_json::to_string(s)?)
        })
        .collect::<Result<_>>()?;
    Ok(format!(
        "sandbox_workspace_write.writable_roots=[{}]",
        items.join(",")
    ))
}

fn format_reasoning_effort_config(effort: &str) -> Result<String> {
    crate::models::validate_reasoning_effort(effort)?;
    Ok(format!("model_reasoning_effort=\"{effort}\""))
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn command(
    binary: &Path,
    project: &Path,
    edit: bool,
    model: Option<&str>,
    reasoning_effort: Option<&str>,
    cargo_target_dir: Option<&Path>,
    cache_env: &[(String, std::path::PathBuf)],
    proxy: &crate::WorkerProxy,
    cancel: &dyn Fn() -> Result<bool>,
) -> Result<Command> {
    // External MCP tools run outside the model's shell sandbox. Disable each configured name.
    let mut list = Command::new(binary);
    proxy.apply(&mut list);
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
        process::ExecutionTimeouts::wall_only(Duration::from_secs(10)),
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
        "sandbox_workspace_write.network_access=false",
    ]);

    let shared_target = if edit {
        if let Some(dir) = cargo_target_dir {
            ensure!(
                dir.is_absolute(),
                "Codex shared Cargo target dir must be an absolute path"
            );
            qiao_sys::fs_private::create_private_dir_all(dir)?;
            Some(dir)
        } else {
            None
        }
    } else {
        None
    };

    let mut cache_roots = Vec::new();
    if edit {
        for (_, dir) in cache_env {
            ensure!(dir.is_absolute(), "expected an absolute cache directory");
            qiao_sys::fs_private::create_private_dir_all(dir)?;
            cache_roots.push(dir.as_path());
        }
        if let Some(dir) = shared_target {
            cache_roots.push(dir);
            cmd.env("CARGO_TARGET_DIR", dir);
        }
        cache_roots.sort();
        cache_roots.dedup();
    }
    #[cfg(unix)]
    {
        if !cache_roots.is_empty() {
            let roots_cfg = format_writable_roots_config(&cache_roots)?;
            cmd.args(["-c", &roots_cfg]);
        } else {
            cmd.args(["-c", "sandbox_workspace_write.writable_roots=[]"]);
        }
        cmd.args([
            "-c",
            "sandbox_workspace_write.exclude_slash_tmp=true",
            "-c",
            "sandbox_workspace_write.exclude_tmpdir_env_var=true",
        ]);
    }

    #[cfg(windows)]
    {
        // MSVC link.exe, rustc and PowerShell require a writable TEMP/TMP directory.
        // Provision an attempt-isolated sibling scratch folder outside the Git worktree
        // so compiler temporaries work without polluting `git status` or system `%TEMP%`.
        if edit {
            let parent = project.parent().unwrap_or_else(|| Path::new("."));
            let stem = project
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("work");
            let scratch_tmp = parent.join(format!(".qiao-codex-tmp-{stem}"));
            qiao_sys::fs_private::create_private_dir_all(&scratch_tmp)?;
            cache_roots.push(scratch_tmp.as_path());
            let roots_cfg = format_writable_roots_config(&cache_roots)?;
            cmd.env("TEMP", &scratch_tmp)
                .env("TMP", &scratch_tmp)
                .args(["-c", &roots_cfg]);
        } else {
            cmd.args(["-c", "sandbox_workspace_write.writable_roots=[]"]);
        }
    }

    cmd.args(features);
    // Codex splits override paths at every dot, even inside quotes. Put the names in
    // the TOML value, where its parser preserves quoted keys and merges the table.
    let mut disabled = Vec::new();
    for server in servers {
        ensure!(
            !server.name.is_empty() && !server.name.chars().any(char::is_control),
            "cannot safely disable an invalid Codex MCP server name"
        );
        disabled.push(format!(
            "{}={{enabled=false}}",
            serde_json::to_string(&server.name)?
        ));
    }
    if !disabled.is_empty() {
        cmd.arg("-c")
            .arg(format!("mcp_servers={{{}}}", disabled.join(",")));
    }
    if let Some(model) = model {
        cmd.args(["--model", model]);
    }
    if let Some(effort) = reasoning_effort {
        let cfg = format_reasoning_effort_config(effort)?;
        cmd.args(["-c", &cfg]);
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
            "turn.failed" => {
                let message = event["error"]["message"]
                    .as_str()
                    .or_else(|| event["error"].as_str())
                    .or_else(|| event["message"].as_str())
                    .unwrap_or("");
                return Err(qiao_sys::supervisor::reported_error(
                    "Codex reported a failed turn",
                    message,
                ));
            }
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

    #[test]
    fn writable_roots_escapes_windows_backslashes_cleanly() -> Result<()> {
        let cfg = format_writable_roots_config(&[Path::new(r"C:\Temp\qiao-1")])?;
        assert_eq!(
            cfg,
            r#"sandbox_workspace_write.writable_roots=["C:\\Temp\\qiao-1"]"#
        );
        Ok(())
    }

    #[test]
    fn reasoning_effort_config_allows_only_known_levels() -> Result<()> {
        for effort in crate::models::VALID_REASONING_EFFORTS {
            assert_eq!(
                format_reasoning_effort_config(effort)?,
                format!("model_reasoning_effort=\"{effort}\"")
            );
        }
        for invalid in [
            "",
            "MAX",
            "extreme",
            "max\"; approval_policy=\"on-request",
            "high\nfoo=bar",
            "high ",
            "--model",
        ] {
            assert!(format_reasoning_effort_config(invalid).is_err());
        }
        Ok(())
    }
}
