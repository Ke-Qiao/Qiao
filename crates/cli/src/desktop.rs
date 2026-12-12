//! Single-use Windows desktop bridge. No listener or shell, and no secrets on argv.
//! The parent keeps stdin open while a task is active. EOF also covers a crashed UI.
use anyhow::{Context, Result, ensure};
use qiao::app::{Assignment, Bridge, Dispatch, Host};
use qiao_agents::{WorkerHooks, run_observed};
use qiao_sys::supervisor::{ExecutionTimeouts, run_check_command_sync};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    io::{self, BufRead, Read, Write},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Inventory,
    AppProjects {
        #[serde(default)]
        with_names: bool,
    },
    AppSetup {
        agent: String,
        project_id: Option<String>,
        remove: bool,
    },
    AppAccess {
        project_id: String,
        #[serde(default)]
        grant: bool,
        #[serde(default)]
        revoke: bool,
    },
    AppProbe {
        agent: String,
        browser: bool,
    },
    Agent {
        agent: String,
        cwd: PathBuf,
        instruction: String,
        edit: bool,
        model: Option<String>,
        thread_key: Option<String>,
        #[serde(default)]
        require_browser: bool,
        #[serde(default)]
        require_computer_use: bool,
    },
    Check {
        cwd: PathBuf,
        argv: Vec<String>,
    },
    Pair {
        uri: String,
        name: String,
    },
}

fn emit(value: Value) -> Result<()> {
    let mut out = io::stdout().lock();
    serde_json::to_writer(&mut out, &value)?;
    out.write_all(b"\n")?;
    out.flush()?;
    Ok(())
}

fn execute(request: Request, cancelled: &AtomicBool) -> Result<Value> {
    let cancel = || Ok(cancelled.load(Ordering::Acquire));
    let app = |agent: &str| Bridge::new(Host::for_agent(agent).context("unknown desktop agent")?);
    let report = |step: qiao::app::Progress| emit(json!({"activity":{"kind":"desktop","detail":step.message()}}));
    match request {
        Request::Inventory => Ok(json!({
            "version": env!("CARGO_PKG_VERSION"),
            "worker_paired": qiao::network::state_dir(None, "Worker")
                .is_ok_and(|dir| dir.join("worker.json").is_file()),
            "agents": qiao_agents::doctor(false)?,
            "desktop_agents": qiao_protocol::DESKTOP_AGENT_IDS.map(|id| {
                let mut row = app(id).and_then(|b| b.status())
                    .unwrap_or_else(|_|json!({"ready":false, "error":"无法读取接单状态"}));
                row["id"]=json!(id);
                row
            }),
        })),
        Request::AppProjects { with_names } => Bridge::new(Host::Agy)?.projects(None, with_names),
        Request::AppSetup { agent, project_id, remove } => app(&agent)?.configure(project_id, remove),
        Request::AppAccess { project_id, grant, revoke } =>
            Bridge::new(Host::Agy)?.pickup_access(project_id, grant, revoke),
        Request::AppProbe { agent, browser } => app(&agent)?.probe(
            browser, Duration::from_secs(300), &cancel, &report,
        ),
        Request::Agent { agent, cwd, instruction, edit, model, thread_key, require_browser, require_computer_use } => {
            ensure!(cwd.is_absolute(), "absolute project path required");
            if let Some(host) = Host::for_agent(&agent) {
                ensure!(model.is_none(), "桌面助手的模型由宿主控制。");
                let answer = Bridge::new(host)?.dispatch(Dispatch {
                    thread_key: thread_key.as_deref().context("desktop step key required")?,
                    assignment: Assignment { cwd, instruction, edit, require_browser, require_computer_use },
                    timeout: Duration::from_secs(3600),
                }, &cancel, &report)?;
                return Ok(json!({"answer":answer}));
            }
            ensure!(!require_browser && !require_computer_use, "原生工具验收需要选择桌面助手。");
            let answer = run_observed(
                &agent, &cwd, &instruction, edit, model.as_deref(), &cancel,
                WorkerHooks {
                    on_activity: &|event| emit(json!({"activity":event})),
                    ..Default::default()
                },
            )?;
            Ok(json!({"answer":answer}))
        }
        Request::Check { cwd, argv } => {
            ensure!(cwd.is_absolute() && cwd.join(".git").is_file(), "expected isolated copy");
            let result = run_check_command_sync(
                &argv, &cwd, ExecutionTimeouts::wall_only(Duration::from_secs(1800)), &cancel,
            )?;
            let tail = |bytes: &[u8]| {
                String::from_utf8_lossy(&bytes[bytes.len().saturating_sub(65536)..]).into_owned()
            };
            Ok(json!({
                "code": result.exit_code,
                "stdout": tail(&result.stdout),
                "stderr": tail(&result.stderr),
            }))
        }
        Request::Pair { uri, name } => qiao::worker::CommandLine::Pair {
            pairing_uri: uri,
            name: (!name.is_empty()).then_some(name),
            labels: Vec::new(),
            max_concurrency: 1,
            state_dir: None,
        }.run(),
    }
}

pub fn serve() -> Result<()> {
    let mut line = String::new();
    io::stdin().lock().take(1024 * 1024).read_line(&mut line)?;
    ensure!(line.ends_with('\n'), "missing or oversized desktop request");
    let request = serde_json::from_str(&line).context("invalid desktop request")?;
    let cancelled = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&cancelled);
    std::thread::spawn(move || {
        let _ = io::stdin().read(&mut [0; 1]);
        flag.store(true, Ordering::Release);
    });
    match execute(request, &cancelled) {
        Ok(value) => emit(json!({"result":value})),
        Err(error) => emit(json!({"error":format!("{error:#}")})),
    }
}
