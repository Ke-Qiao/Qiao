//! A task belongs to a live Qiao attempt. Desktop tools only see the attempt
//! explicitly addressed to their host. No database path or shell command goes
//! into the wake message.
mod config;
mod events;
mod mcp;
mod probe;
mod queue;
mod sidecar;
#[cfg(test)]
mod tests;

use crate::network::{private_directory, state_dir};
use anyhow::{Result, bail, ensure};
use clap::{Args, Subcommand, ValueEnum};
use qiao_protocol::crypto::sha256_hex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    env, fs,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum Host {
    Agy,
    Codex,
    Claude,
}

impl Host {
    pub fn for_agent(agent: &str) -> Option<Self> {
        match agent {
            "agy-app" => Some(Self::Agy),
            "codex-app" => Some(Self::Codex),
            "claude-app" => Some(Self::Claude),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Agy => "agy",
            Self::Codex => "codex",
            Self::Claude => "claude",
        }
    }
}

#[derive(Args)]
pub struct Options {
    #[arg(long, value_enum, default_value = "agy")]
    host: Host,
    /// Parent of the host-specific state directories, shared by all participants.
    #[arg(long)]
    state_dir: Option<PathBuf>,
    #[command(subcommand)]
    action: Action,
}

#[derive(Subcommand)]
enum Action {
    /// Show connection information without making a model request.
    Status,
    /// Preview the desktop configuration. Writes only with --write or --remove.
    Setup(config::Setup),
    /// Check the two AGY project permissions. Only --grant or --revoke writes.
    Access(config::Access),
    /// List Antigravity App projects and existing sidecar bindings.
    Projects {
        #[arg(long)]
        config_dir: Option<PathBuf>,
        /// Include display names for the local project picker.
        #[arg(long)]
        with_names: bool,
    },
    /// Run inside the Antigravity App sidecar environment.
    Sidecar,
    /// Stream opaque job notices to a local Codex MCP Events adapter until stdin closes.
    Events,
    /// Serve the desktop job tools over MCP stdio.
    Mcp {
        /// Advertise the Claude Code channel extension and push job notifications.
        #[arg(long)]
        channel: bool,
    },
    /// Submit an explicit acceptance task to a connected desktop host.
    Probe {
        /// Require a code displayed by a fresh loopback test page after a click.
        #[arg(long)]
        browser: bool,
        #[arg(long, default_value_t = 300, value_parser = clap::value_parser!(u64).range(5..=3600))]
        timeout_secs: u64,
    },
}

impl Options {
    pub fn run(self) -> Result<()> {
        let bridge = Bridge::at(self.host, self.state_dir.as_deref())?;
        let value = match self.action {
            Action::Status => bridge.status()?,
            Action::Setup(options) => config::setup(&bridge, &options)?,
            Action::Access(options) => config::access(&bridge, &options)?,
            Action::Projects {
                config_dir,
                with_names,
            } => bridge.projects(config_dir.as_deref(), with_names)?,
            Action::Sidecar => return sidecar::serve(&bridge),
            Action::Events => return events::serve(&bridge),
            Action::Mcp { channel } => return mcp::serve(bridge, channel),
            Action::Probe {
                browser,
                timeout_secs,
            } => bridge.probe(
                browser,
                Duration::from_secs(timeout_secs),
                &|| Ok(false),
                &|msg| {
                    eprintln!("{}", msg.message());
                    Ok(())
                },
            )?,
        };
        println!("{}", serde_json::to_string_pretty(&value)?);
        Ok(())
    }
}

#[derive(Clone)]
pub struct Bridge {
    host: Host,
    root: PathBuf,
}

#[derive(Serialize, Deserialize)]
pub struct Assignment {
    pub cwd: PathBuf,
    pub instruction: String,
    pub edit: bool,
    #[serde(default)]
    pub require_browser: bool,
    #[serde(default)]
    pub require_computer_use: bool,
}

pub struct Dispatch<'a> {
    /// Stable within a single logical step, including revisions. Never a prompt.
    pub thread_key: &'a str,
    pub assignment: Assignment,
    pub timeout: Duration,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Progress {
    Offered,
    Notifying,
    Continuing,
    Claimed,
    Received,
    Disconnected,
    Reconnected,
}

impl Progress {
    pub fn message(self) -> &'static str {
        match self {
            Self::Offered => "已派发，等待桌面助手领取",
            Self::Notifying => "正在通知桌面会话",
            Self::Continuing => "正在通知原对话",
            Self::Claimed => "桌面助手已领取",
            Self::Received => "已收到桌面助手回执",
            Self::Disconnected => "接单连接中断，结果尚未确认。仍等待原回执，不会自动重发。",
            Self::Reconnected => "接单连接已恢复，仍等待原任务的回执。",
        }
    }
}

impl Bridge {
    pub fn new(host: Host) -> Result<Self> {
        Self::at(host, None)
    }

    pub fn projects(&self, config_dir: Option<&Path>, with_names: bool) -> Result<Value> {
        ensure!(
            self.host == Host::Agy,
            "project discovery requires --host agy"
        );
        config::projects(config_dir, with_names)
    }

    pub fn configure(&self, project_id: Option<String>, remove: bool) -> Result<Value> {
        config::setup(
            self,
            &config::Setup {
                write: !remove,
                remove,
                project_id,
                ..Default::default()
            },
        )
    }

    pub fn pickup_access(&self, project_id: String, grant: bool, revoke: bool) -> Result<Value> {
        config::access(
            self,
            &config::Access {
                project_id,
                grant,
                revoke,
                config_dir: None,
            },
        )
    }

    fn at(host: Host, parent: Option<&Path>) -> Result<Self> {
        let from_env = env::var_os("QIAO_APP_HOME")
            .filter(|p| !p.is_empty())
            .map(PathBuf::from);
        let parent = state_dir(parent.or(from_env.as_deref()), "DesktopAgents")?;
        ensure!(
            parent.is_absolute(),
            "expected an absolute app state directory"
        );
        Ok(Self {
            host,
            root: parent.join(host.name()),
        })
    }

    fn open(&self) -> Result<()> {
        private_directory(&self.root)
    }

    pub fn status(&self) -> Result<Value> {
        let exists = self.root.try_exists()?;
        let mut mcp = false;
        let mut waiting = false;
        let mut events = false;
        let mut sidecar = false;
        if exists {
            ensure!(
                fs::symlink_metadata(&self.root)?.is_dir(),
                "invalid desktop queue"
            );
            for file in fs::read_dir(&self.root)? {
                let file = file?;
                let name = file.file_name();
                let name = name.to_string_lossy();
                if name == "sidecar.lock" {
                    sidecar = queue::held(&file.path())?;
                } else if name == "events.lock" {
                    events = queue::held(&file.path())?;
                } else if name.starts_with("mcp-") && name.ends_with(".lock") {
                    mcp |= queue::held(&file.path())?;
                } else if name.starts_with("waiting-") && name.ends_with(".lock") {
                    waiting |= queue::held(&file.path())?;
                }
            }
        }
        let ready = if self.host == Host::Agy {
            sidecar
        } else {
            waiting || events
        };
        Ok(json!({
            "host": self.host.name(), "ready":ready, "sidecar":sidecar, "mcp":mcp, "waiting":waiting,
            "state_dir":self.root,"events":events,
            "wake": if self.host == Host::Agy { "agentapi" } else if events { "mcp_events" } else { "mcp_wait" },
        }))
    }

    pub fn dispatch(
        &self,
        request: Dispatch<'_>,
        cancelled: &dyn Fn() -> Result<bool>,
        report: &dyn Fn(Progress) -> Result<()>,
    ) -> Result<String> {
        let assignment = &request.assignment;
        ensure!(
            assignment.cwd.is_absolute() && assignment.cwd.is_dir(),
            "expected an existing absolute desktop workspace"
        );
        ensure!(
            !assignment.edit || assignment.cwd.join(".git").is_file(),
            "desktop edits require an isolated worktree"
        );
        ensure!(
            !assignment.instruction.trim().is_empty()
                && assignment.instruction.len() <= 1024 * 1024,
            "invalid desktop instruction length"
        );
        ensure!(
            !request.thread_key.is_empty() && request.thread_key.len() <= 512,
            "invalid desktop step key"
        );
        ensure!(!cancelled()?, "desktop task cancelled");
        self.open()?;
        if self.host == Host::Agy {
            ensure!(
                queue::held(&self.root.join("sidecar.lock"))?,
                "AGY 桌面接单未连接。请在设置中配置 Qiao 接单服务，并保持 Antigravity App 打开。"
            );
        }
        let start = Instant::now();
        let timeout = request.timeout;
        let claim_timeout = timeout.min(Duration::from_secs(if self.host == Host::Agy {
            180
        } else {
            900
        }));
        let key = sha256_hex(request.thread_key.as_bytes());
        let live = self.offer(&key, assignment, claim_timeout, timeout)?;
        report(Progress::Offered)?;
        let mut claimed = false;
        let mut notified = false;
        let mut disconnected = false;
        let mut health_check = start;
        loop {
            ensure!(!cancelled()?, "desktop task cancelled");
            let state = self.read_job(&live.id)?;
            if !notified && state.sent {
                report(if state.continued {
                    Progress::Continuing
                } else {
                    Progress::Notifying
                })?;
                notified = true;
            }
            if !claimed && state.claim.is_some() {
                report(Progress::Claimed)?;
                claimed = true;
            }
            if let Some(message) = state.wake_error {
                bail!("{message}");
            }
            if state.completed {
                let result = live.accept()?;
                ensure!(!cancelled()?, "desktop task cancelled");
                ensure!(!result.failed, "桌面助手执行失败：{}", result.result);
                report(Progress::Received)?;
                return Ok(result.render());
            }
            if !claimed && start.elapsed() >= claim_timeout {
                bail!("桌面助手未在规定时间内领取。请检查接单程序、MCP 和宿主授权。");
            }
            if start.elapsed() >= timeout {
                bail!("桌面任务已超时，回执已失效。请先核对原会话和副本，再决定是否重试。");
            }
            // A host may restart its MCP server on demand. Keep the original
            // ticket valid until the attempt ends, without sending a second wake.
            if health_check.elapsed() >= Duration::from_secs(2) {
                health_check = Instant::now();
                let offline = if claimed {
                    self.status()?["mcp"] != true
                } else {
                    self.host == Host::Agy && !queue::held(&self.root.join("sidecar.lock"))?
                };
                if offline != disconnected {
                    disconnected = offline;
                    report(if offline {
                        Progress::Disconnected
                    } else {
                        Progress::Reconnected
                    })?;
                }
            }
            thread::sleep(Duration::from_millis(200));
        }
    }

    pub fn probe(
        &self,
        browser: bool,
        timeout: Duration,
        cancelled: &dyn Fn() -> Result<bool>,
        report: &dyn Fn(Progress) -> Result<()>,
    ) -> Result<Value> {
        let page = browser.then(probe::Page::start).transpose()?;
        let scratch = tempfile::tempdir()?;
        let nonce = qiao_protocol::crypto::random_hex(8)?;
        let instruction = match &page {
            Some(page) => format!(
                "使用宿主原生浏览器打开 {}，点击“显示验收码”，将完整验收码作为 finish_job 的 result，并在 browser_evidence 中说明所用浏览器、网址和观察结果。禁止用脚本、命令、网络请求或文件读取替代浏览器。无法操作时如实报告失败。",
                page.url()
            ),
            None => format!(
                "This is a Qiao delivery test. Return exactly {nonce} as the result. Do not use other tools."
            ),
        };
        let result = self.dispatch(
            Dispatch {
                thread_key: &nonce,
                assignment: Assignment {
                    cwd: scratch.path().to_owned(),
                    instruction,
                    edit: false,
                    require_browser: browser,
                    require_computer_use: false,
                },
                timeout,
            },
            cancelled,
            report,
        )?;
        let expected = page.as_ref().map_or(nonce.as_str(), |p| p.code.as_str());
        ensure!(
            result.lines().next().map(str::trim) == Some(expected),
            "验收码不匹配，未通过检查"
        );
        if let Some(page) = &page {
            ensure!(page.clicked(), "未收到验收页面的点击请求");
        }
        Ok(
            json!({"ok":true, "host":self.host.name(), "browser":browser,
            "message":if browser {"验收页交互和回传成功。请在宿主活动记录中核对实际浏览器。"} else {"自动接单和回传成功。"}}),
        )
    }
}
