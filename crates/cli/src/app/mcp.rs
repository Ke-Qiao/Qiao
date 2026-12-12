//! Minimal host surface. No file access or arbitrary commands, lease
//! manipulation, installation, or cross-agent enumeration over MCP.
use super::{Bridge, Host, queue::Reply, sidecar::prompt};
use anyhow::{Result, ensure};
use rmcp::{
    Peer, RoleServer, ServerHandler, ServiceExt,
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::{
        CallToolResult, ContentBlock, CustomNotification, Implementation, ServerCapabilities,
        ServerConfig, ServerNotification,
    },
    schemars,
    service::QuitReason,
    tool, tool_handler, tool_router,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

struct Server {
    bridge: Bridge,
    channel: bool,
    tools: ToolRouter<Self>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Ticket {
    ticket: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Receipt {
    ticket: String,
    token: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Finish {
    ticket: String,
    token: String,
    /// Final text, exact requested JSON, or a summary of work in the assigned checkout.
    result: String,
    #[serde(default)]
    failed: bool,
    /// Actual browser, URL, steps and observed result. Do not include secrets.
    browser_evidence: Option<String>,
    /// Actual native app, control used and observed result. Do not include secrets.
    computer_evidence: Option<String>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Wait {
    /// Optional bounded wait, in seconds (0 through 30).
    #[serde(default)]
    wait_seconds: u32,
    /// For a Codex MCP Events notification, pass only its opaque data.notice_id.
    notice_id: Option<String>,
}

fn respond(value: Result<Value>) -> CallToolResult {
    match value {
        Ok(v) => CallToolResult::structured(v),
        Err(e) => CallToolResult::error(vec![ContentBlock::text(e.to_string())]),
    }
}

#[tool_router(router=tools)]
impl Server {
    #[tool(
        description = "Claim exactly one Qiao desktop ticket from the wake message. Only use the returned task.cwd. Never share the receipt."
    )]
    fn claim_job(&self, Parameters(args): Parameters<Ticket>) -> CallToolResult {
        respond(self.bridge.claim(&args.ticket))
    }

    #[tool(
        description = "Return the result of a claimed Qiao desktop task. Use failed=true on failure. Retrying the same delivery is safe. Stop editing before calling."
    )]
    fn finish_job(&self, Parameters(args): Parameters<Finish>) -> CallToolResult {
        respond(self.bridge.receipt(
            &args.ticket,
            &args.token,
            Some(Reply {
                result: args.result,
                failed: args.failed,
                browser_evidence: args.browser_evidence,
                computer_evidence: args.computer_evidence,
            }),
        ))
    }

    #[tool(
        description = "Check a previously claimed ticket with its original token. The host must stop when it is no longer active.",
        annotations(read_only_hint = true)
    )]
    fn job_status(&self, Parameters(args): Parameters<Receipt>) -> CallToolResult {
        respond(self.bridge.receipt(&args.ticket, &args.token, None))
    }
}

#[tool_router(router=pickup)]
impl Server {
    #[tool(
        description = "Wait for one pending Qiao job for this desktop host, for 0–30 seconds. Only call from a dedicated Qiao session. Returns ticket=null when idle. Call claim_job separately.",
        annotations(read_only_hint = true)
    )]
    async fn wait_for_job(&self, Parameters(args): Parameters<Wait>) -> CallToolResult {
        respond(
            self.wait(args.wait_seconds, args.notice_id.as_deref())
                .await,
        )
    }
}

impl Server {
    async fn wait(&self, secs: u32, notice: Option<&str>) -> Result<Value> {
        ensure!(secs <= 30, "wait_seconds must be within 0..30");
        ensure!(
            notice.is_none_or(|s| self.bridge.host == Host::Codex && super::events::valid(s)),
            "invalid notice_id"
        );
        let _waiting = self.bridge.presence("waiting")?;
        let start = Instant::now();
        loop {
            if let Some(ticket) = self
                .bridge
                .pending()?
                .iter()
                .find(|ticket| notice.is_none_or(|id| super::events::notice_id(ticket) == id))
            {
                return Ok(json!({"ticket":ticket}));
            }
            if start.elapsed() >= Duration::from_secs(secs.into()) {
                return Ok(json!({"ticket":null}));
            }
            tokio::time::sleep(Duration::from_millis(350)).await;
        }
    }
}

#[tool_handler(router=self.tools)]
impl ServerHandler for Server {
    fn get_info(&self) -> ServerConfig {
        let mut caps = ServerCapabilities::builder().enable_tools().build();
        if self.channel {
            caps.experimental = Some([("claude/channel".to_owned(), Default::default())].into());
        }
        ServerConfig::new(caps)
            .with_server_info(Implementation::new("qiao-desktop", env!("CARGO_PKG_VERSION")))
            .with_instructions("Use only for Qiao tasks. Each notification carries one ticket. Call claim_job once, work only in task.cwd, then call finish_job with the receipt; never print the token. Handle each ticket separately. If blocked, set failed=true.")
    }
}

async fn send_notifications(bridge: &Bridge, peer: &Peer<RoleServer>) -> Result<()> {
    for ticket in bridge.pending()? {
        if bridge.mark_wake(&ticket, false)?.is_none() {
            continue;
        }
        let note = CustomNotification::new(
            "notifications/claude/channel",
            Some(json!({"content":prompt(&ticket),"meta":{"ticket":ticket}})),
        );
        if let Err(e) = peer
            .send_notification(ServerNotification::CustomNotification(note))
            .await
        {
            bridge.wake_failed(&ticket, "Claude Channel 已断开，未确认接单。")?;
            return Err(e.into());
        }
    }
    Ok(())
}

async fn run(server: Server) -> Result<()> {
    let bridge = server.bridge.clone();
    let channel = server.channel;
    let service = server.serve(rmcp::transport::stdio()).await?;
    let _mcp = bridge.presence("mcp")?;
    let waiting = channel.then(|| bridge.presence("waiting")).transpose()?;
    let peer = service.peer().clone();
    let housekeeping = tokio::spawn(async move {
        // The waiting lock describes the notification loop, not just MCP.
        let _waiting = waiting;
        let mut last_cleanup = Instant::now();
        loop {
            if channel && send_notifications(&bridge, &peer).await.is_err() {
                eprintln!("Qiao: desktop notifications stopped. Check the channel and queue.");
                return;
            }
            tokio::time::sleep(if channel {
                Duration::from_millis(500)
            } else {
                Duration::from_secs(60)
            })
            .await;
            if last_cleanup.elapsed() >= Duration::from_secs(60) {
                last_cleanup = Instant::now();
                if bridge.reap().is_err() {
                    eprintln!("Qiao: could not clean expired desktop jobs.");
                }
            }
        }
    });
    let reason = service.waiting().await?;
    housekeeping.abort();
    let _ = housekeeping.await;
    if let QuitReason::JoinError(err) = reason {
        return Err(err.into());
    }
    Ok(())
}

pub(super) fn serve(bridge: Bridge, channel: bool) -> Result<()> {
    ensure!(
        !channel || bridge.host == Host::Claude,
        "--channel requires --host claude"
    );
    bridge.open()?;
    bridge.reap()?;
    let mut tools = Server::tools();
    if bridge.host != Host::Agy && !channel {
        tools = tools + Server::pickup();
    }
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(run(Server {
            bridge,
            channel,
            tools,
        }))
}
