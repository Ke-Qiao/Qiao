mod agy;
mod claude;
mod codex;
mod discovery;
pub mod models;
mod observer;
mod process;

use anyhow::{Context, Result, bail, ensure};
pub use discovery::{Agent, desktop_app, discover, executable};
use qiao_protocol::activity::Observation;
pub use qiao_sys::supervisor::ExecutionTimeouts;
use std::{path::Path, time::Duration};

pub const DEFAULT_AGENT_IDLE_TIMEOUT: Duration = Duration::from_secs(600);
pub const DEFAULT_AGENT_WALL_TIMEOUT: Duration = Duration::from_secs(3600);
pub const DEFAULT_AGENT_TIMEOUTS: ExecutionTimeouts = ExecutionTimeouts {
    idle: Some(DEFAULT_AGENT_IDLE_TIMEOUT),
    wall: DEFAULT_AGENT_WALL_TIMEOUT,
};

#[derive(Clone, Copy, Debug)]
pub struct ExecutionOptions<'a> {
    pub model: Option<&'a str>,
    pub reasoning_effort: Option<&'a str>,
    pub timeouts: ExecutionTimeouts,
    pub codex_cargo_target_dir: Option<&'a Path>,
}

impl Default for ExecutionOptions<'_> {
    fn default() -> Self {
        Self {
            model: None,
            reasoning_effort: None,
            timeouts: DEFAULT_AGENT_TIMEOUTS,
            codex_cargo_target_dir: None,
        }
    }
}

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
    run_observed(
        agent,
        project,
        instruction,
        edit,
        model,
        cancel,
        WorkerHooks {
            on_start,
            on_activity: &|_| Ok(()),
        },
    )
}

pub struct WorkerHooks<'a> {
    pub on_start: &'a dyn Fn(u32) -> Result<()>,
    pub on_activity: &'a dyn Fn(&Observation) -> Result<()>,
}

/// Observe only normalized activity and reported counters from the task CLI.
pub fn run_observed(
    agent: &str,
    project: &Path,
    instruction: &str,
    edit: bool,
    model: Option<&str>,
    cancel: &dyn Fn() -> Result<bool>,
    hooks: WorkerHooks<'_>,
) -> Result<String> {
    run_observed_with_effort(agent, project, instruction, edit, model, None, cancel, hooks)
}

/// Observe normalized activity with optional model and reasoning effort overrides.
#[allow(clippy::too_many_arguments)]
pub fn run_observed_with_effort(
    agent: &str,
    project: &Path,
    instruction: &str,
    edit: bool,
    model: Option<&str>,
    reasoning_effort: Option<&str>,
    cancel: &dyn Fn() -> Result<bool>,
    hooks: WorkerHooks<'_>,
) -> Result<String> {
    run_observed_with_options(
        agent,
        project,
        instruction,
        edit,
        ExecutionOptions {
            model,
            reasoning_effort,
            ..Default::default()
        },
        cancel,
        hooks,
    )
}

/// Observe normalized activity with explicit model, reasoning effort, timeout and sandbox options.
pub fn run_observed_with_options(
    agent: &str,
    project: &Path,
    instruction: &str,
    edit: bool,
    options: ExecutionOptions<'_>,
    cancel: &dyn Fn() -> Result<bool>,
    hooks: WorkerHooks<'_>,
) -> Result<String> {
    process::check_cancel(cancel)?;
    if edit {
        ensure!(
            project.join(".git").is_file(),
            "editing requires a linked Git worktree"
        );
    }
    ensure!(
        qiao_protocol::NATIVE_AGENT_IDS.contains(&agent),
        "unknown native agent: {agent}"
    );
    ensure!(
        project.is_dir(),
        "agent project must be an existing directory"
    );
    ensure!(!instruction.trim().is_empty(), "agent instruction is empty");
    let binary = discovery::executable(agent).with_context(|| {
        let cli = agent.strip_suffix("-cli").unwrap_or(agent).to_uppercase();
        format!("{agent} CLI unavailable; set QIAO_{cli}_BIN to an executable absolute path")
    })?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(execute(
        (agent, &binary),
        project,
        instruction,
        edit,
        options,
        cancel,
        hooks,
    ))
}

async fn execute(
    (agent, binary): (&str, &Path),
    project: &Path,
    instruction: &str,
    edit: bool,
    options: ExecutionOptions<'_>,
    cancel: &dyn Fn() -> Result<bool>,
    hooks: WorkerHooks<'_>,
) -> Result<String> {
    if let Some(id) = options.model {
        models::validate_model_id(id)?;
    }
    if let Some(effort) = options.reasoning_effort {
        qiao_protocol::validate_agent_reasoning_effort(agent, effort)?;
    }
    let mut cmd = match agent {
        "codex" => {
            codex::command(
                binary,
                project,
                edit,
                options.model,
                options.reasoning_effort,
                options.codex_cargo_target_dir,
                cancel,
            )
            .await?
        }
        "claude" => claude::command(binary, edit, options.model),
        "agy-cli" => {
            agy::command(
                binary,
                project,
                edit,
                options.model,
                options.reasoning_effort,
                cancel,
            )
            .await?
        }
        _ => bail!("unknown native agent: {agent}"),
    };
    let agy_input;
    let input = if agent == "agy-cli" {
        agy_input = agy::prompt(instruction)?;
        &agy_input[..]
    } else {
        instruction.as_bytes()
    };
    let mut observations = observer::Stream::new(agent, hooks.on_activity);
    let output = process::invoke(
        &mut cmd,
        project,
        input,
        options.timeouts,
        cancel,
        Some(hooks.on_start),
        Some(&mut |line| observations.line(line)),
    )
    .await
    .with_context(|| format!("running {agent}"))?;
    if agent == "agy-cli" {
        agy::result(&output)
    } else if agent == "codex" {
        codex::result(&output)
    } else {
        let result = claude::result(&output)?;
        // A legacy CLI can emit one pretty-printed result instead of JSONL.
        if !observations.terminal_seen() {
            observations.line(&output)?;
        }
        Ok(result)
    }
}

#[cfg(all(test, unix))]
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
                ExecutionOptions::default(),
                &|| Ok(tmp.path().join("inventory-started").is_file()),
                WorkerHooks {
                    on_start: &|_| panic!("catalog process must not trigger task start"),
                    on_activity: &|_| panic!("catalog must not emit task activity"),
                },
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
                            ExecutionOptions {
                                model: selected,
                                ..Default::default()
                            },
                            &|| Ok(false),
                            WorkerHooks {
                                on_start: &|pid| {
                                    assert_eq!(reported.replace(Some(pid)), None);
                                    Ok(())
                                },
                                on_activity: &|_| Ok(())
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

    #[test]
    fn streamed_tool_activity_reaches_the_caller_before_the_worker_can_finish() -> Result<()> {
        use qiao_protocol::activity::ActivityKind;
        use std::cell::RefCell;

        let dir = tempfile::tempdir()?;
        let binary = dir.path().join("fixture");
        fs::write(
            &binary,
            r#"#!/bin/sh
set -eu
case "$1" in
  mcp) echo '[]'; exit ;;
  exec) role=codex ;;
  -p) role=claude; case " $* " in *" --output-format stream-json --verbose "*) ;; *) exit 2 ;; esac ;;
esac
cat >/dev/null
case "$role" in
  codex) printf '%s\n' '{"type":"turn.started"}' '{"type":"item.started","item":{"type":"command_execution","command":"private"}}' ;;
  claude) printf '%s\n' '{"type":"system","subtype":"init"}' '{"type":"assistant","message":{"content":[{"type":"thinking","thinking":"private"},{"type":"tool_use","input":{"private":true}}]}}' ;;
esac
n=0
while ! test -f "$role.observed"; do n=$((n+1)); test "$n" -lt 150 || exit 3; sleep 0.02; done
case "$role" in
  codex) printf '%s\n' '{"type":"item.completed","item":{"type":"command_execution"}}' '{"type":"item.completed","item":{"type":"agent_message","text":"finished"}}' '{"type":"turn.completed","usage":{"input_tokens":12,"cached_input_tokens":2,"output_tokens":0}}' ;;
  claude) printf '%s\n' '{"type":"user","message":{"content":[{"type":"tool_result","content":"private"}]}}' '{"type":"assistant","message":{"content":[{"type":"text","text":"private"}]}}' '{"type":"result","subtype":"success","is_error":false,"result":"finished","usage":{"input_tokens":9,"cache_read_input_tokens":2,"cache_creation_input_tokens":1,"output_tokens":0}}' ;;
esac
"#,
        )?;
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o700))?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        for agent in ["claude", "codex"] {
            let observed = RefCell::new(Vec::new());
            let result = runtime.block_on(execute(
                (agent, &binary),
                dir.path(),
                "private",
                false,
                ExecutionOptions::default(),
                &|| Ok(false),
                WorkerHooks {
                    on_start: &|_| Ok(()),
                    on_activity: &|event| {
                        if matches!(event.kind, ActivityKind::ToolStarted) {
                            fs::write(dir.path().join(format!("{agent}.observed")), [])?;
                        }
                        observed.borrow_mut().push(serde_json::to_value(event)?);
                        Ok(())
                    },
                },
            ))?;
            assert_eq!(result, "finished");
            let events = observed.into_inner();
            assert_eq!(
                events
                    .iter()
                    .map(|ev| ev["kind"].as_str().unwrap())
                    .collect::<Vec<_>>(),
                [
                    "turn_started",
                    "tool_started",
                    "tool_completed",
                    "message",
                    "turn_completed"
                ]
            );
            let usage = &events[4]["usage"];
            assert_eq!(usage["input_tokens"], 12);
            assert_eq!(usage["output_tokens"], 0);
            assert_eq!(usage["cache_read_tokens"], 2);
            assert_eq!(
                usage["cache_write_tokens"].as_u64(),
                (agent == "claude").then_some(1)
            );
            assert!(!serde_json::to_string(&events)?.contains("private"));
        }
        Ok(())
    }

    #[test]
    fn codex_passes_reasoning_effort_and_rejects_invalid_values() -> Result<()> {
        let home = tempfile::tempdir()?;
        let binary = home.path().join("codex-fixture");
        fs::write(
            &binary,
            r#"#!/bin/sh
set -eu
case "$1" in
  mcp)
    for arg in "$@"; do
      test "$arg" != "--model"
      case "$arg" in model_reasoning_effort=*) exit 92 ;; esac
    done
    printf '[{"name":"calendar-demo"}]\n'
    exit 0
    ;;
  exec)
    printf "%s\n" "$@" > observed
    cat >/dev/null
    printf '%s\n' '{"type":"item.completed","item":{"type":"agent_message","text":"ok"}}' '{"type":"turn.completed"}'
    ;;
  *) exit 91 ;;
esac
"#,
        )?;
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o755))?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;

        let reply = runtime.block_on(execute(
            ("codex", &binary),
            home.path(),
            "solve carefully",
            false,
            ExecutionOptions {
                model: Some("gpt-6.2-astra"),
                reasoning_effort: Some("max"),
                ..Default::default()
            },
            &|| Ok(false),
            WorkerHooks {
                on_start: &|_| Ok(()),
                on_activity: &|_| Ok(()),
            },
        ))?;
        assert_eq!(reply, "ok");
        let observed = fs::read_to_string(home.path().join("observed"))?;
        let args: Vec<_> = observed.lines().collect();
        assert!(
            args.windows(2)
                .any(|pair| pair == ["--model", "gpt-6.2-astra"]),
            "missing --model in {args:?}"
        );
        assert!(
            args.windows(2)
                .any(|pair| pair == ["-c", "model_reasoning_effort=\"max\""]),
            "missing -c model_reasoning_effort=\"max\" in {args:?}"
        );
        assert!(args.contains(&"mcp_servers.calendar-demo.enabled=false"));
        assert_eq!(args.last(), Some(&"-"));

        let err = runtime
            .block_on(execute(
                ("codex", &binary),
                home.path(),
                "solve carefully",
                false,
                ExecutionOptions {
                    model: Some("gpt-6.2-astra"),
                    reasoning_effort: Some("max\"; evil=true"),
                    ..Default::default()
                },
                &|| Ok(false),
                WorkerHooks {
                    on_start: &|_| panic!("invalid effort must not launch codex"),
                    on_activity: &|_| Ok(()),
                },
            ))
            .unwrap_err();
        assert!(err.to_string().contains("invalid reasoning effort"));
        Ok(())
    }

    #[test]
    fn codex_opt_in_build_cache_and_timeouts_passthrough() -> Result<()> {
        let home = tempfile::tempdir()?;
        let binary = home.path().join("codex-cache-fixture");
        fs::write(
            &binary,
            r#"#!/bin/sh
set -eu
case "$1" in
  mcp) printf '[]\n'; exit 0 ;;
  exec)
    printf "%s\n" "$@" > observed-args
    printf "%s" "${CARGO_TARGET_DIR:-UNSET}" > observed-target
    cat >/dev/null
    if [ -f sleep-long ]; then
      sleep 5
    fi
    printf '%s\n' '{"type":"item.completed","item":{"type":"agent_message","text":"ok"}}' '{"type":"turn.completed"}'
    ;;
  *) exit 91 ;;
esac
"#,
        )?;
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o755))?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;

        // Default edit mode keeps writable_roots=[] and does not inject CARGO_TARGET_DIR.
        let reply = runtime.block_on(execute(
            ("codex", &binary),
            home.path(),
            "work",
            true,
            ExecutionOptions::default(),
            &|| Ok(false),
            WorkerHooks {
                on_start: &|_| Ok(()),
                on_activity: &|_| Ok(()),
            },
        ))?;
        assert_eq!(reply, "ok");
        let args = fs::read_to_string(home.path().join("observed-args"))?;
        assert!(args.contains("sandbox_workspace_write.writable_roots=[]"));

        // Opt-in edit mode opens ONLY the private managed cache dir and injects CARGO_TARGET_DIR.
        let cache_dir = home.path().join("managed-cache").join("cargo-target");
        let reply = runtime.block_on(execute(
            ("codex", &binary),
            home.path(),
            "work",
            true,
            ExecutionOptions {
                codex_cargo_target_dir: Some(&cache_dir),
                ..Default::default()
            },
            &|| Ok(false),
            WorkerHooks {
                on_start: &|_| Ok(()),
                on_activity: &|_| Ok(()),
            },
        ))?;
        assert_eq!(reply, "ok");
        assert_eq!(fs::metadata(&cache_dir)?.permissions().mode() & 0o777, 0o700);
        let args = fs::read_to_string(home.path().join("observed-args"))?;
        let expected_root = format!(
            "sandbox_workspace_write.writable_roots=[{}]",
            serde_json::to_string(cache_dir.to_str().unwrap())?
        );
        assert!(args.contains(&expected_root), "args: {args}");
        assert_eq!(
            fs::read_to_string(home.path().join("observed-target"))?,
            cache_dir.to_str().unwrap()
        );

        // Read-only mode never opens writable_roots even if codex_cargo_target_dir is supplied.
        let reply = runtime.block_on(execute(
            ("codex", &binary),
            home.path(),
            "review",
            false,
            ExecutionOptions {
                codex_cargo_target_dir: Some(&cache_dir),
                ..Default::default()
            },
            &|| Ok(false),
            WorkerHooks {
                on_start: &|_| Ok(()),
                on_activity: &|_| Ok(()),
            },
        ))?;
        assert_eq!(reply, "ok");
        let args = fs::read_to_string(home.path().join("observed-args"))?;
        assert!(args.contains("sandbox_workspace_write.writable_roots=[]"));

        // Custom idle timeout passes through to qiao_sys::supervisor.
        fs::write(home.path().join("sleep-long"), b"")?;
        let err = runtime
            .block_on(execute(
                ("codex", &binary),
                home.path(),
                "work",
                false,
                ExecutionOptions {
                    timeouts: ExecutionTimeouts {
                        idle: Some(Duration::from_millis(180)),
                        wall: Duration::from_secs(5),
                    },
                    ..Default::default()
                },
                &|| Ok(false),
                WorkerHooks {
                    on_start: &|_| Ok(()),
                    on_activity: &|_| Ok(()),
                },
            ))
            .unwrap_err();
        assert!(format!("{err:#}").contains("idle limit"), "got: {err:#}");
        Ok(())
    }
}
