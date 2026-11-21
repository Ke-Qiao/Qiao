mod claude;
mod codex;
mod discovery;
pub mod models;
mod process;

use anyhow::{Context, Result, bail, ensure};
pub use discovery::{Agent, desktop_app, discover, executable};
use std::{path::Path, time::Duration};

const LIMIT: Duration = Duration::from_secs(300);

/// Run a native CLI's read-only worker. Call on a blocking worker thread.
pub fn run(agent: &str, project: &Path, instruction: &str) -> Result<String> {
    run_cancellable(agent, project, instruction, false, &|| Ok(false))
}

/// Run an editing worker in the linked worktree provisioned by the caller.
pub fn run_in_worktree(agent: &str, project: &Path, instruction: &str) -> Result<String> {
    run_cancellable(agent, project, instruction, true, &|| Ok(false))
}

/// Run a worker until it finishes or its owner withdraws the task.
pub fn run_cancellable(
    agent: &str,
    project: &Path,
    instruction: &str,
    edit: bool,
    cancel: &dyn Fn() -> Result<bool>,
) -> Result<String> {
    run_cancellable_with_model(agent, project, instruction, edit, None, cancel)
}

/// An explicit model is scoped to this invocation. None keeps the host's selection.
pub fn run_cancellable_with_model(
    agent: &str,
    project: &Path,
    instruction: &str,
    edit: bool,
    model: Option<&str>,
    cancel: &dyn Fn() -> Result<bool>,
) -> Result<String> {
    run_cancellable_with_start(
        agent,
        project,
        instruction,
        edit,
        model,
        cancel,
        &|_| Ok(()),
    )
}

/// Report the task CLI's PID (also its initial process group) before sending the instruction.
/// Returning an error from `on_start` stops the process group and fails the invocation.
pub fn run_cancellable_with_start(
    agent: &str,
    project: &Path,
    instruction: &str,
    edit: bool,
    model: Option<&str>,
    cancel: &dyn Fn() -> Result<bool>,
    on_start: &dyn Fn(u32) -> Result<()>,
) -> Result<String> {
    process::check_cancel(cancel)?;
    if edit {
        ensure!(
            project.join(".git").is_file(),
            "editing requires a linked Git worktree"
        );
    }
    ensure!(
        matches!(agent, "codex" | "claude"),
        "unknown native agent: {agent}"
    );
    ensure!(
        project.is_dir(),
        "agent project must be an existing directory"
    );
    ensure!(!instruction.trim().is_empty(), "agent instruction is empty");
    let binary = discovery::executable(agent).with_context(|| {
        format!(
            "{agent} CLI unavailable; set QIAO_{}_BIN to an executable absolute path",
            agent.to_uppercase()
        )
    })?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(execute(
        (agent, &binary),
        project,
        instruction,
        edit,
        model,
        cancel,
        on_start,
    ))
}

async fn execute(
    (agent, binary): (&str, &Path),
    project: &Path,
    instruction: &str,
    edit: bool,
    model: Option<&str>,
    cancel: &dyn Fn() -> Result<bool>,
    on_start: &dyn Fn(u32) -> Result<()>,
) -> Result<String> {
    if let Some(id) = model {
        models::validate_model_id(id)?;
    }
    let mut cmd = match agent {
        "codex" => codex::command(binary, project, edit, model, cancel).await?,
        "claude" => claude::command(binary, edit, model),
        _ => bail!("unknown native agent: {agent}"),
    };
    let output = process::invoke(
        &mut cmd,
        project,
        instruction.as_bytes(),
        LIMIT,
        cancel,
        Some(on_start),
    )
    .await
    .with_context(|| format!("running {agent}"))?;
    if agent == "codex" {
        codex::result(&output)
    } else {
        claude::result(&output)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt};

    #[test]
    fn cancelling_inventory_stops_descendants_and_never_starts_the_model() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let binary = tmp.path().join("codex");
        fs::write(
            &binary,
            r#"#!/bin/sh
if [ "$1" = mcp ]; then
  (sleep 0.7; touch surviving-helper) &
  touch inventory-started
  sleep 2
  printf '[]\n'
else
  touch model-started
fi
"#,
        )?;
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o755))?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let err = runtime
            .block_on(execute(
                ("codex", &binary),
                tmp.path(),
                "inspect",
                false,
                None,
                &|| Ok(tmp.path().join("inventory-started").is_file()),
                &|_| panic!("catalog process must not trigger task start"),
            ))
            .unwrap_err();
        assert!(format!("{err:#}").contains("cancelled"));
        std::thread::sleep(Duration::from_millis(800));
        assert!(!tmp.path().join("surviving-helper").exists());
        assert!(!tmp.path().join("model-started").exists());
        Ok(())
    }

    #[test]
    fn native_commands_pass_stdin_and_enforce_tool_modes() {
        let home = tempfile::tempdir().unwrap();
        let binary = home.path().join("fixture-cli");
        fs::write(
            &binary,
            r#"#!/bin/sh
set -eu
case "$1" in
  mcp) for arg in "$@"; do test "$arg" != "--model"; done
       printf '[{"name":"calendar-demo"}]\n'; exit ;;
  exec) result='{"type":"item.completed","item":{"type":"agent_message","text":"ok"}}
{"type":"turn.completed"}' ;;
  -p) result='{"type":"result","subtype":"success","is_error":false,"result":"ok"}' ;;
  *) exit 91 ;;
esac
printf "%s\n" "$@" > observed
printf "%s\n" "$$" > pid
cat > prompt
printf "%s\n" "$result"
"#,
        )
        .unwrap();
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        for agent in ["codex", "claude"] {
            for edit in [false, true] {
                let prompt = "-h\nDo not treat `quotes` as shell syntax";
                let selected = edit.then_some("test-provider/model:latest");
                let reported = std::cell::Cell::new(None);
                assert_eq!(
                    runtime
                        .block_on(execute(
                            (agent, &binary),
                            home.path(),
                            prompt,
                            edit,
                            selected,
                            &|| Ok(false),
                            &|pid| {
                                assert_eq!(reported.replace(Some(pid)), None);
                                Ok(())
                            },
                        ))
                        .unwrap(),
                    "ok"
                );
                let actual = fs::read_to_string(home.path().join("pid")).unwrap();
                assert_eq!(reported.get(), Some(actual.trim().parse().unwrap()));
                assert_eq!(
                    fs::read_to_string(home.path().join("prompt")).unwrap(),
                    prompt
                );
                let args = fs::read_to_string(home.path().join("observed")).unwrap();
                let args: Vec<_> = args.lines().collect();
                let model_args: Vec<_> = args
                    .windows(2)
                    .filter(|args| args[0] == "--model")
                    .map(|args| args[1])
                    .collect();
                assert_eq!(model_args, selected.as_slice());
                if agent == "codex" {
                    assert_eq!(args.last(), Some(&"-"));
                }
                let required = match (agent, edit) {
                    ("codex", false) => {
                        vec!["read-only", "mcp_servers.calendar-demo.enabled=false"]
                    }
                    ("codex", true) => {
                        vec!["workspace-write", "mcp_servers.calendar-demo.enabled=false"]
                    }
                    ("claude", false) => {
                        vec!["dontAsk", "Read,Glob,Grep", "--restricted", "mcp__*"]
                    }
                    _ => vec![
                        "acceptEdits",
                        "Read,Glob,Grep,Edit,Write",
                        "--restricted",
                        "mcp__*",
                    ],
                };
                for flag in required {
                    assert!(args.contains(&flag), "{flag} not in {args:?}");
                }
            }
        }
    }
}
