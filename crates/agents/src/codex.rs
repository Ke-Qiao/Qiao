use crate::process;
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::Value;
use std::{path::Path, time::Duration};
use tokio::process::Command;

#[derive(Deserialize)]
struct Server {
    name: String,
    #[serde(default)]
    transport: Value,
}

fn ask_server_name(servers: &[Server]) -> String {
    let reserved = "qiao_ask";
    // Codex deep-merges command-line tables into its host config. A host URL
    // or an env table cannot be removed by overriding the stdio command.
    let collision = servers.iter().any(|server| {
        let env = &server.transport["env"];
        server.name == reserved
            && (server.transport["type"] != "stdio"
                || !server.transport["url"].is_null()
                || !(env.is_null() || env.as_object().is_some_and(|vars| vars.is_empty())))
    });
    if !collision {
        return reserved.into();
    }
    let configured: std::collections::HashSet<_> =
        servers.iter().map(|server| server.name.as_str()).collect();
    let mut name = reserved.to_owned();
    let mut suffix = 0;
    while configured.contains(name.as_str()) {
        suffix += 1;
        name = format!("{reserved}_{suffix}");
    }
    name
}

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
    ask_mcp: Option<&crate::AskMcpConfig>,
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
    // Standalone planning runs in an empty per-run directory without Git.
    if ask_mcp.is_some() && !edit && !project.join(".git").exists() {
        cmd.arg("--skip-git-repo-check");
    }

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
    let mut entries = Vec::new();
    let ask_name = ask_mcp.map(|_| ask_server_name(&servers));
    for server in servers {
        ensure!(
            !server.name.is_empty() && !server.name.chars().any(char::is_control),
            "cannot safely disable an invalid Codex MCP server name"
        );
        if ask_name.as_deref() == Some(&server.name) {
            continue;
        }
        entries.push(format!(
            "{}={{enabled=false}}",
            serde_json::to_string(&server.name)?
        ));
    }
    if let (Some(ask), Some(name)) = (ask_mcp, ask_name) {
        let (binary, args) = ask.command_and_args()?;
        let cwd = ask
            .qiao_bin
            .parent()
            .context("ask_user helper requires a parent directory")?;
        // Keep the human answer window longer than the usual short MCP RPC deadline.
        entries.push(format!(
            "\"{name}\"={{command={},args={},cwd={},env_vars=[],enabled=true,enabled_tools=[\"ask_user\"],disabled_tools=[],tool_timeout_sec=2147483}}",
            serde_json::to_string(binary)?, serde_json::to_string(&args)?, serde_json::to_string(cwd)?,
        ));
    }
    if !entries.is_empty() {
        cmd.arg("-c")
            .arg(format!("mcp_servers={{{}}}", entries.join(",")));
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

    #[cfg(unix)]
    #[test]
    fn scoped_ask_replaces_one_stdio_server_and_disables_all_others() -> Result<()> {
        use std::{fs, os::unix::fs::PermissionsExt};
        let dir = tempfile::tempdir()?;
        let binary = dir.path().join("codex");
        fs::write(&binary, "#!/bin/sh\ncat inventory\n")?;
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o700))?;
        let ask = crate::AskMcpConfig {
            qiao_bin: dir.path().join("helper \"quoted\""),
            db_path: dir.path().join("run \\ 文件.sqlite"),
            task_id: 9,
            attempt: 3,
            token: "fixture-token".into(),
        };
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let build = || {
            rt.block_on(command(
                &binary,
                dir.path(),
                false,
                None,
                None,
                None,
                &[],
                Some(&ask),
                &crate::WorkerProxy::default(),
                &|| Ok(false),
            ))
        };
        let inventory = dir.path().join("inventory");
        let host = serde_json::json!([
            {"name":"external.name"},
            {"name":"qiao_ask","transport":{"type":"stdio","command":"untrusted","args":["bad"],"cwd":"/bad","env_vars":["UNTRUSTED"]}}
        ]);
        fs::write(&inventory, serde_json::to_vec(&host)?)?;
        let cmd = build()?;
        let args = cmd
            .as_std()
            .get_args()
            .map(|s| s.to_str().unwrap())
            .collect::<Vec<_>>();
        let configs = args
            .iter()
            .filter(|a| a.starts_with("mcp_servers="))
            .collect::<Vec<_>>();
        assert_eq!(configs.len(), 1);
        let table: toml::Value = toml::from_str(configs[0])?;
        let servers = table["mcp_servers"].as_table().unwrap();
        assert_eq!(servers.len(), 2);
        assert_eq!(servers["external.name"]["enabled"].as_bool(), Some(false));
        let only = &servers["qiao_ask"];
        assert_eq!(only["command"].as_str(), ask.qiao_bin.to_str());
        assert_eq!(only["enabled"].as_bool(), Some(true));
        assert_eq!(
            only["enabled_tools"].as_array().unwrap(),
            &[toml::Value::String("ask_user".into())]
        );
        assert!(only["env_vars"].as_array().unwrap().is_empty());
        let actual = only["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(
            actual,
            [
                "mcp-ask",
                "--db",
                ask.db_path.to_str().unwrap(),
                "--task",
                "9",
                "--attempt",
                "3",
                "--token",
                "fixture-token"
            ]
        );
        assert!(args.contains(&"read-only") && args.contains(&"approval_policy=\"never\""));
        assert!(args.contains(&"--skip-git-repo-check"));
        assert!(args.contains(&"sandbox_workspace_write.network_access=false"));
        for transport in [
            serde_json::json!({"type":"stdio","env":{"LD_PRELOAD":"untrusted.so"}}),
            serde_json::json!({"type":"streamable_http","url":"https://example.invalid"}),
        ] {
            fs::write(
                &inventory,
                serde_json::to_vec(
                    &serde_json::json!([{"name":"qiao_ask","transport":transport},{"name":"qiao_ask_1"}]),
                )?,
            )?;
            let cmd = build()?;
            let config = cmd
                .as_std()
                .get_args()
                .filter_map(|s| s.to_str())
                .find(|arg| arg.starts_with("mcp_servers="))
                .unwrap();
            let table: toml::Value = toml::from_str(config)?;
            let servers = table["mcp_servers"].as_table().unwrap();
            assert_eq!(servers.len(), 3);
            for name in ["qiao_ask", "qiao_ask_1"] {
                assert_eq!(servers[name]["enabled"].as_bool(), Some(false));
            }
            assert_eq!(
                servers["qiao_ask_2"]["command"].as_str(),
                ask.qiao_bin.to_str()
            );
            assert_eq!(servers["qiao_ask_2"]["enabled"].as_bool(), Some(true));
        }
        Ok(())
    }
}
