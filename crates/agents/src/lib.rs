mod agy;
mod claude;
mod codex;
mod discovery;
pub mod models;
mod observer;
mod probes;
mod process;
mod proxy;
mod questions;

use anyhow::{Context, Result, bail, ensure};
pub use claude::ClaudeToolsProfile;
pub use discovery::{
    Agent, desktop_app, desktop_app_version, discover, doctor, executable, executable_with_source,
};
pub use probes::{ProbedAgent, agy_version_supported, parse_cli_version, probe_environment};
pub use proxy::{ProxyDiagnostic, WorkerProxy};
use qiao_protocol::activity::Observation;
use qiao_protocol::questions::QuestionPromptInput;
pub use qiao_sys::supervisor::ExecutionTimeouts;
pub use questions::{AskMcpConfig, QuestionResolution};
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
    pub cache_env: &'a [(String, std::path::PathBuf)],
    pub worker_proxy: Option<&'a WorkerProxy>,
    pub claude_tools_profile: Option<ClaudeToolsProfile>,
    pub ask_mcp: Option<&'a AskMcpConfig>,
}

impl Default for ExecutionOptions<'_> {
    fn default() -> Self {
        Self {
            model: None,
            reasoning_effort: None,
            timeouts: DEFAULT_AGENT_TIMEOUTS,
            codex_cargo_target_dir: None,
            cache_env: &[],
            worker_proxy: None,
            claude_tools_profile: None,
            ask_mcp: None,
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
            ..Default::default()
        },
    )
}

pub struct WorkerHooks<'a> {
    pub on_start: &'a dyn Fn(u32) -> Result<()>,
    pub on_activity: &'a dyn Fn(&Observation) -> Result<()>,
    pub is_waiting_for_user: Option<&'a dyn Fn() -> Result<bool>>,
    pub on_question: Option<&'a dyn Fn(QuestionPromptInput) -> Result<i64>>,
    pub poll_question: Option<&'a dyn Fn(i64) -> Result<Option<QuestionResolution>>>,
}

impl Default for WorkerHooks<'_> {
    fn default() -> Self {
        Self {
            on_start: &|_| Ok(()),
            on_activity: &|_| Ok(()),
            is_waiting_for_user: None,
            on_question: None,
            poll_question: None,
        }
    }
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
    run_observed_with_effort(
        agent,
        project,
        instruction,
        edit,
        model,
        None,
        cancel,
        hooks,
    )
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
    let env_proxy;
    let proxy = match options.worker_proxy {
        Some(proxy) => proxy,
        None => {
            env_proxy = WorkerProxy::from_env(None, None)?;
            &env_proxy
        }
    };
    // The file guard keeps the per-attempt Claude config alive through child exit.
    let claude_config;
    let mut cmd = match agent {
        "codex" => {
            codex::command(
                binary,
                project,
                edit,
                options.model,
                options.reasoning_effort,
                options.codex_cargo_target_dir,
                options.cache_env,
                options.ask_mcp,
                proxy,
                cancel,
            )
            .await?
        }
        "claude" => {
            claude_config = options
                .ask_mcp
                .map(|ask| claude::ask_config(ask, project))
                .transpose()?;
            let mut cmd = claude::command(
                binary,
                edit,
                options.model,
                options.claude_tools_profile,
                claude_config.as_ref().map(|file| file.path()),
            )?;
            // Older run templates accepted Codex-only effort values for Claude.
            if let Some(effort) = options.reasoning_effort
                && qiao_protocol::CLAUDE_REASONING_EFFORTS.contains(&effort)
            {
                cmd.args(["--effort", effort]);
            }
            cmd
        }
        "agy-cli" => {
            agy::command(
                binary,
                project,
                edit,
                options.model,
                options.reasoning_effort,
                proxy,
                cancel,
            )
            .await?
        }
        _ => bail!("unknown native agent: {agent}"),
    };
    if edit {
        cmd.envs(options.cache_env.iter().map(|(k, v)| (k, v)));
    } else {
        // Inspection must see the pinned objects and need no opportunistic Git index writes.
        cmd.env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_NO_REPLACE_OBJECTS", "1");
    }
    proxy.apply(&mut cmd);
    let agy_input;
    let input = if agent == "agy-cli" {
        agy_input = agy::prompt(instruction)?;
        &agy_input[..]
    } else {
        instruction.as_bytes()
    };
    let mut observations = observer::Stream::new(agent, project, hooks.on_activity);
    if agent == "agy-cli" && (hooks.on_question.is_some() || hooks.poll_question.is_some()) {
        return agy::interact(
            &mut cmd,
            project,
            input,
            options.timeouts,
            cancel,
            hooks,
            observations,
        )
        .await;
    }
    let output = qiao_sys::supervisor::collect_with_hooks(
        &mut cmd,
        project,
        input,
        options.timeouts,
        cancel,
        Some(hooks.on_start),
        Some(&mut |line| observations.line(line)),
        hooks.is_waiting_for_user,
    )
    .await
    .with_context(|| format!("running {agent}"))?;
    if agent == "agy-cli" {
        output.check_result(agy::result(&output.stdout))
    } else if agent == "codex" {
        output.check_result(codex::result(&output.stdout))
    } else {
        let result = output.check_result(claude::result(&output.stdout))?;
        // A legacy CLI can emit one pretty-printed result instead of JSONL.
        if !observations.terminal_seen() {
            observations.line(&output.stdout)?;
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
                    ..Default::default()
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
for proxy in "$HTTP_PROXY" "$HTTPS_PROXY" "$http_proxy" "$https_proxy"; do
  test "$proxy" = socks5h://proxy.example:1234
done
test "$NO_PROXY" = localhost && test "$no_proxy" = localhost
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
        let proxy =
            WorkerProxy::parse(Some("socks5h://proxy.example:1234"), Some("localhost")).unwrap();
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
                                worker_proxy: Some(&proxy),
                                ..Default::default()
                            },
                            &|| Ok(false),
                            WorkerHooks {
                                on_start: &|pid| {
                                    assert_eq!(reported.replace(Some(pid)), None);
                                    Ok(())
                                },
                                on_activity: &|_| Ok(()),
                                ..Default::default()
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
                        vec![
                            "read-only",
                            r#"mcp_servers={"calendar-demo"={enabled=false}}"#,
                        ]
                    }
                    ("codex", true) => {
                        vec![
                            "workspace-write",
                            r#"mcp_servers={"calendar-demo"={enabled=false}}"#,
                        ]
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
                    ..Default::default()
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
    fn claude_profile_environment_and_execution_override_reach_the_worktree() -> Result<()> {
        // Use a child test process so changing the operator environment cannot race other tests.
        if let Some(root) = std::env::var_os("QIAO_PROFILE_TEST_WORKTREE") {
            let root = Path::new(&root);
            let profile = std::env::var_os("QIAO_PROFILE_TEST_OVERRIDE")
                .map(|_| ClaudeToolsProfile::EditOnly);
            let reply = run_observed_with_options(
                "claude",
                root,
                "edit",
                true,
                ExecutionOptions {
                    claude_tools_profile: profile,
                    ..Default::default()
                },
                &|| Ok(false),
                WorkerHooks {
                    on_start: &|_| Ok(()),
                    on_activity: &|_| Ok(()),
                    ..Default::default()
                },
            )?;
            assert_eq!(reply, "done");
            return Ok(());
        }
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        fs::write(root.join(".git"), "gitdir: fixture")?;
        let binary = root.join("claude-fixture");
        fs::write(
            &binary,
            r#"#!/bin/sh
cat >/dev/null
printf '%s\n' "$@" > profile-args
echo '{"type":"result","subtype":"success","is_error":false,"result":"done"}'
"#,
        )?;
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o700))?;
        for (value, override_profile, succeeds, checks) in [
            ("edit_and_test", false, true, true),
            ("edit_only", false, true, false),
            ("invalid", false, false, false),
            ("invalid", true, true, false),
        ] {
            let mut cmd = std::process::Command::new(std::env::current_exe()?);
            cmd.args([
                "--exact",
                "tests::claude_profile_environment_and_execution_override_reach_the_worktree",
            ])
            .env("QIAO_PROFILE_TEST_WORKTREE", root)
            .env("QIAO_CLAUDE_BIN", &binary)
            .env("QIAO_CLAUDE_TOOLS_PROFILE", value)
            .env_remove("QIAO_PROFILE_TEST_OVERRIDE");
            if override_profile {
                cmd.env("QIAO_PROFILE_TEST_OVERRIDE", "1");
            }
            let output = cmd.output()?;
            assert_eq!(
                output.status.success(),
                succeeds,
                "{}",
                String::from_utf8_lossy(&output.stdout)
            );
            if succeeds {
                let args = fs::read_to_string(root.join("profile-args"))?;
                assert_eq!(
                    args.contains("Bash(cargo test --locked --workspace)"),
                    checks
                );
                fs::remove_file(root.join("profile-args"))?;
            } else {
                assert!(!root.join("profile-args").exists());
            }
        }
        Ok(())
    }

    #[test]
    fn codex_disables_quoted_literal_keys_and_rejects_controls_before_exec() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let binary = tmp.path().join("fixture");
        fs::write(&binary, "#!/bin/sh\ncat inventory.json\n")?;
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o700))?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let inventory = tmp.path().join("inventory.json");
        let command = || {
            runtime.block_on(codex::command(
                &binary,
                tmp.path(),
                false,
                None,
                None,
                None,
                &[],
                None,
                &WorkerProxy::default(),
                &|| Ok(false),
            ))
        };
        let names = ["dot.name", "two words", "a\"b\\c", "x=1, extra", "库"];
        fs::write(
            &inventory,
            serde_json::to_vec(&names.map(|name| serde_json::json!({ "name": name })))?,
        )?;
        let cmd = command()?;
        let args: Vec<_> = cmd.as_std().get_args().filter_map(|a| a.to_str()).collect();
        let expected = r#"mcp_servers={"dot.name"={enabled=false},"two words"={enabled=false},"a\"b\\c"={enabled=false},"x=1, extra"={enabled=false},"库"={enabled=false}}"#;
        assert!(args.windows(2).any(|p| p == ["-c", expected]));
        for invalid in ["", "one\ntwo", "x\t", "x\0", "x\u{7f}", "x\u{85}"] {
            fs::write(
                &inventory,
                serde_json::to_vec(&serde_json::json!([{ "name": invalid }]))?,
            )?;
            assert!(
                command()
                    .unwrap_err()
                    .to_string()
                    .contains("invalid Codex MCP server name")
            );
        }
        Ok(())
    }

    #[test]
    fn codex_routing_failure_on_stdout_uses_the_effective_proxy() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let binary = temp.path().join("codex");
        fs::write(
            &binary,
            r#"#!/bin/sh
if test "$1" = mcp; then echo '[]'; exit 0; fi
cat >/dev/null
echo '{"type":"turn.failed","error":{"message":"workspace routing discovery failed"}}'
exit "$(cat code)"
"#,
        )?;
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o700))?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        for (mode, expected) in [
            ("http://private-user:private-password@localhost:8010", true),
            ("direct", false),
        ] {
            let proxy = WorkerProxy::parse(Some(mode), None)?;
            for code in ["0", "1"] {
                fs::write(temp.path().join("code"), code)?;
                let err = runtime
                    .block_on(execute(
                        ("codex", &binary),
                        temp.path(),
                        "test",
                        false,
                        ExecutionOptions {
                            worker_proxy: Some(&proxy),
                            ..Default::default()
                        },
                        &|| Ok(false),
                        WorkerHooks {
                            on_start: &|_| Ok(()),
                            on_activity: &|_| Ok(()),
                            ..Default::default()
                        },
                    ))
                    .unwrap_err();
                let message = format!("{err:#}");
                assert!(message.contains("workspace routing discovery failed"));
                assert_eq!(message.contains("check worker_proxy in ~/.config/qiao/config.toml, QIAO_WORKER_PROXY, or Qiao Settings → 代理与服务 → Worker 代理"), expected, "{message}");
                assert!(!message.contains("private-"));
            }
        }
        Ok(())
    }

    #[test]
    fn native_failures_report_bounded_redacted_stderr_and_structured_details() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let binary = tmp.path().join("fixture");
        fs::write(
            &binary,
            r#"#!/bin/sh
case "$1" in
  mcp) echo '[]'; exit 0;;
  --version) echo '1.5.21'; exit 0;;
esac
if test "$(cat exit-code)" = 0; then cat >/dev/null; else exec 0<&-; fi
echo 'HTTP CONNECT failed at http://private-user:private-password@proxy.test with HTTP 407' >&2
printf '%06000d\nAPI_KEY=private-stderr\nlast stderr line\n' 0 >&2
case "$1" in
  exec) echo '{"type":"turn.failed","error":{"message":"Bearer private-turn denied by provider"}}';;
  -p) echo '{"type":"result","subtype":"error_during_execution","is_error":true,"errors":["Bearer private-turn denied by provider"]}';;
  --input-format) echo '{"event":"result","result":{"status":"ERROR","error":{"message":"Bearer private-turn denied by provider"}}}';;
esac
exit "$(cat exit-code)"
"#,
        )?;
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o700))?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        for code in ["0", "7"] {
            fs::write(tmp.path().join("exit-code"), code)?;
            for agent in qiao_protocol::NATIVE_AGENT_IDS {
                let error = runtime
                    .block_on(execute(
                        (agent, &binary),
                        tmp.path(),
                        &"task".repeat(100_000),
                        false,
                        ExecutionOptions::default(),
                        &|| Ok(false),
                        WorkerHooks {
                            on_start: &|_| Ok(()),
                            on_activity: &|_| Ok(()),
                            ..Default::default()
                        },
                    ))
                    .unwrap_err()
                    .to_string();
                assert!(
                    error.contains("denied by provider") && error.contains("last stderr line"),
                    "{error}"
                );
                assert!(
                    error.contains("HTTP CONNECT failed") && error.contains("HTTP 407"),
                    "{error}"
                );
                assert!(
                    error.contains("worker_proxy") && error.contains("Settings"),
                    "{error}"
                );
                assert!(error.contains("[REDACTED:") && !error.contains("private-"));
                assert!(error.split_once('\n').unwrap().1.len() <= 2048);
            }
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
                ..Default::default()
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
        assert!(args.contains(&r#"mcp_servers={"calendar-demo"={enabled=false}}"#));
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
                    ..Default::default()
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
                ..Default::default()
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
                ..Default::default()
            },
        ))?;
        assert_eq!(reply, "ok");
        assert_eq!(
            fs::metadata(&cache_dir)?.permissions().mode() & 0o777,
            0o700
        );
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
                ..Default::default()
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
                    ..Default::default()
                },
            ))
            .unwrap_err();
        assert!(format!("{err:#}").contains("idle limit"), "got: {err:#}");
        Ok(())
    }
}
