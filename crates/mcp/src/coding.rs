use super::serve_worker;
use anyhow::{Result, ensure};
use qiao_core::view::CodingStatus;
use rmcp::{
    ServerHandler,
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::{CallToolResult, ContentBlock, Implementation, ServerCapabilities, ServerConfig},
    schemars, tool, tool_handler, tool_router,
};
use serde::Deserialize;
use serde_json::Value;
use std::{path::Path, time::Duration};
use tokio::time::{Instant, sleep_until};

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ClaimCode {
    pub run: Option<String>,
    pub id: Option<i64>,
    pub key: Option<String>,
    pub attempt: u32,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FinishCode {
    pub run: Option<String>,
    pub id: i64,
    pub attempt: u32,
    pub token: String,
    pub summary: String,
    #[serde(default)]
    pub failed: bool,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CodeStatus {
    pub run: Option<String>,
    pub id: i64,
    pub attempt: u32,
    pub token: String,
    /// Wait for downstream checks only after delivery. Zero returns immediately.
    #[serde(default)]
    #[schemars(range(max = 30))]
    pub wait_seconds: u8,
}

/// The CLI host owns run resolution and Git. Tool arguments never supply a filesystem path.
pub trait LocalCodingHost: Send + Sync + 'static {
    fn claim(&self, args: ClaimCode) -> Result<Value>;
    fn finish(&self, args: FinishCode) -> Result<Value>;
    fn status(&self, args: &CodeStatus) -> Result<CodingStatus>;
}

struct CodingWorker {
    host: Box<dyn LocalCodingHost>,
    tool_router: ToolRouter<Self>,
}

#[tool_router]
impl CodingWorker {
    #[tool(
        description = "Claim exactly one ready AGY coding attempt by id or key and attempt number. In library mode, also name the run. Edit and test exclusively in the returned absolute worktree. A null task means this attempt was not available."
    )]
    fn claim_code(&self, Parameters(args): Parameters<ClaimCode>) -> CallToolResult {
        result(self.host.claim(args))
    }

    #[tool(
        description = "Submit actual Git changes from the worktree returned by claim_code. Pass its id, attempt and token, and the same run when using library mode. Give a concise summary, or set failed=true and describe what prevented delivery. Do not supply a path, a commit id or a patch."
    )]
    fn finish_code(&self, Parameters(args): Parameters<FinishCode>) -> CallToolResult {
        result(self.host.finish(args))
    }

    #[tool(
        description = "Check a coding attempt with its original receipt and run, including after a lost finish_code reply. A completed integration with a commit confirms Qiao tested a candidate containing the delivered commit. Set wait_seconds (0–30) to wait for pending checks after delivery.",
        annotations(read_only_hint = true, idempotent_hint = true)
    )]
    async fn code_status(&self, Parameters(args): Parameters<CodeStatus>) -> CallToolResult {
        result(self.wait_for_status(&args).await)
    }
}

impl CodingWorker {
    async fn wait_for_status(&self, args: &CodeStatus) -> Result<Value> {
        ensure!(
            args.wait_seconds <= 30,
            "wait_seconds must be between 0 and 30"
        );
        let deadline = Instant::now() + Duration::from_secs(u64::from(args.wait_seconds));
        loop {
            let status = self.host.status(args)?;
            let now = Instant::now();
            if !status.awaiting_integration() || now >= deadline {
                return Ok(serde_json::to_value(status)?);
            }
            sleep_until(deadline.min(now + Duration::from_secs(1))).await;
        }
    }
}

fn result(value: Result<Value>) -> CallToolResult {
    match value {
        Ok(value) => CallToolResult::structured(value),
        Err(error) => CallToolResult::error(vec![ContentBlock::text(format!("{error:#}"))]),
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for CodingWorker {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build()).with_server_info(
            Implementation::new("qiao-coding", env!("CARGO_PKG_VERSION")),
        )
    }
}

pub fn serve_coding(db: Option<&Path>, host: impl LocalCodingHost) -> Result<()> {
    serve_worker(
        CodingWorker {
            host: Box::new(host),
            tool_router: CodingWorker::tool_router(),
        },
        "agy",
        db,
    )
}
