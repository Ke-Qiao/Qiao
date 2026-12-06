use super::{Backend, Worker, result, serve_worker, sessions::SessionRegistry};
use anyhow::{Result, ensure};
use qiao_core::{Inbox, inbox::validate_agent, view::CodingStatus};
use rmcp::{
    handler::server::wrapper::Parameters, model::CallToolResult, schemars, tool, tool_router,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{path::PathBuf, time::Duration};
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
    /// IDs previously returned in pending_guidance that this worker has received.
    #[serde(default)]
    pub ack_guidance: Vec<i64>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PreviewCodeDiff {
    pub run: Option<String>,
    pub id: i64,
    pub attempt: u32,
    pub token: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProjectBoardArgs {
    /// Optional run name in this library used to resolve the target Git project.
    pub run: Option<String>,
    /// Optional absolute path to a Git repository when `run` is omitted.
    pub project: Option<String>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SubmitTicketArgs {
    pub run: Option<String>,
    pub project: Option<String>,
    pub title: Option<String>,
    pub request: String,
    #[serde(default)]
    pub expected_paths: Vec<String>,
    #[serde(default)]
    pub allowed_paths: Vec<String>,
    #[serde(default)]
    pub exclusive_resources: Vec<String>,
    #[serde(default)]
    pub depends_on: Vec<String>,
    pub priority: Option<String>,
    pub triage_mode: Option<String>,
    #[serde(default)]
    pub dry_run: bool,
    #[serde(default)]
    pub no_start: bool,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CoordinationRespondArgs {
    pub run: Option<String>,
    pub project: Option<String>,
    pub request_id: String,
    /// Decision: "accepted", "cannot_avoid", or "deferred".
    pub decision: String,
    #[serde(default)]
    pub revised_write_paths: Vec<String>,
    pub reason: Option<String>,
}

/// The CLI host owns run resolution and Git. Tool arguments never supply a filesystem path.
pub trait LocalCodingHost: Send + Sync + 'static {
    fn databases(&self, run: Option<&str>) -> Result<Vec<(String, PathBuf)>>;
    fn preview_diff(&self, agent: &str, args: PreviewCodeDiff) -> Result<Value>;
    fn claim(&self, agent: &str, args: ClaimCode) -> Result<Value>;
    fn finish(&self, agent: &str, args: FinishCode) -> Result<Value>;
    fn status(&self, agent: &str, args: &CodeStatus) -> Result<CodingStatus>;
    fn project_board(&self, _agent: &str, _args: ProjectBoardArgs) -> Result<Value> {
        anyhow::bail!("project coordination board is unavailable on this host")
    }
    fn submit_ticket(&self, _agent: &str, _args: SubmitTicketArgs) -> Result<Value> {
        anyhow::bail!("project coordination ticket submission is unavailable on this host")
    }
    fn respond_coordination(&self, _agent: &str, _args: CoordinationRespondArgs) -> Result<Value> {
        anyhow::bail!("project coordination response is unavailable on this host")
    }
}

#[tool_router(router = coding_tools)]
impl Worker {
    #[tool(
        description = "Claim exactly one ready coding attempt for this role by id or key and attempt number. In library mode, also name the run. Edit and test exclusively in the returned absolute worktree. A null task means this attempt was not available."
    )]
    fn claim_code(&self, Parameters(args): Parameters<ClaimCode>) -> CallToolResult {
        result(self.managed().and_then(|h| h.claim(&self.agent, args)))
    }

    #[tool(
        description = "Submit actual Git changes from the worktree returned by claim_code. Pass its id, attempt and token, and the same run when using library mode. Give a concise summary, or set failed=true and describe what prevented delivery. Do not supply a path, a commit id or a patch."
    )]
    fn finish_code(&self, Parameters(args): Parameters<FinishCode>) -> CallToolResult {
        result(self.managed().and_then(|h| h.finish(&self.agent, args)))
    }

    #[tool(
        description = "Check a coding attempt with its original receipt and run, including after a lost finish_code reply. A completed integration with a commit confirms Qiao tested a candidate containing the delivered commit. Read pending_guidance during work and pass received IDs in ack_guidance. Set wait_seconds (0–30) to wait for pending checks after delivery.",
        annotations(idempotent_hint = true)
    )]
    async fn code_status(&self, Parameters(args): Parameters<CodeStatus>) -> CallToolResult {
        result(self.wait_for_status(&args).await)
    }
}

impl Worker {
    async fn wait_for_status(&self, args: &CodeStatus) -> Result<Value> {
        ensure!(
            args.wait_seconds <= 30,
            "wait_seconds must be between 0 and 30"
        );
        let deadline = Instant::now() + Duration::from_secs(u64::from(args.wait_seconds));
        loop {
            let status = self.managed()?.status(&self.agent, args)?;
            let now = Instant::now();
            if !status.awaiting_integration() || now >= deadline {
                return Ok(serde_json::to_value(status)?);
            }
            sleep_until(deadline.min(now + Duration::from_secs(1))).await;
        }
    }
}

#[tool_router(router = discovery_tools)]
impl Worker {
    #[tool(
        description = "List the names of accessible runs in this library.",
        annotations(read_only_hint = true, idempotent_hint = true)
    )]
    fn list_runs(&self) -> CallToolResult {
        result(self.managed().and_then(|h| {
            let runs: Vec<_> = h
                .databases(None)?
                .into_iter()
                .map(|(run, _)| json!({"run":run}))
                .collect();
            Ok(json!({"runs":runs}))
        }))
    }

    #[tool(
        description = "List ready tasks for this role, optionally in one run. Includes the claim tool, key, ID, attempt and a short summary.",
        annotations(read_only_hint = true, idempotent_hint = true)
    )]
    fn list_ready_tasks(&self, Parameters(args): Parameters<super::Claim>) -> CallToolResult {
        result(self.managed().and_then(|h| {
            let mut tasks = Vec::new();
            for (run, db) in h.databases(args.run.as_deref())? {
                for ready in Inbox::open_read_only(&db)?.ready_mcp_tasks(&self.agent)? {
                    let mut row = serde_json::to_value(ready)?;
                    row["run"] = json!(run);
                    tasks.push(row);
                }
            }
            Ok(json!({"tasks":tasks}))
        }))
    }

    #[tool(
        description = "Preview git status and tracked diffstat against the frozen input for your currently claimed worktree. Pass the original receipt.",
        annotations(read_only_hint = true, idempotent_hint = true)
    )]
    fn preview_code_diff(&self, Parameters(args): Parameters<PreviewCodeDiff>) -> CallToolResult {
        result(
            self.managed()
                .and_then(|h| h.preview_diff(&self.agent, args)),
        )
    }
}

#[tool_router(router = coord_tools)]
impl Worker {
    #[tool(
        description = "Read the project's Active Project Board (active runs, unlanded runs, pending tickets, landed contracts, and open collisions) before drafting a ticket or editing shared files.",
        annotations(read_only_hint = true, idempotent_hint = true)
    )]
    fn get_project_board(&self, Parameters(args): Parameters<ProjectBoardArgs>) -> CallToolResult {
        result(
            self.managed()
                .and_then(|h| h.project_board(&self.agent, args)),
        )
    }

    #[tool(
        description = "Submit a coordinated task ticket to Qiao's admission triage and scheduling pool. Supports dry_run=true to preview the triage decision without creating a ticket."
    )]
    fn submit_ticket(&self, Parameters(args): Parameters<SubmitTicketArgs>) -> CallToolResult {
        result(
            self.managed()
                .and_then(|h| h.submit_ticket(&self.agent, args)),
        )
    }

    #[tool(
        description = "Respond to a structured coordination request surfaced in code_status (pending_coordination_requests) with decision accepted, cannot_avoid, or deferred and optional revised_write_paths."
    )]
    fn coordination_respond(
        &self,
        Parameters(args): Parameters<CoordinationRespondArgs>,
    ) -> CallToolResult {
        result(
            self.managed()
                .and_then(|h| h.respond_coordination(&self.agent, args)),
        )
    }
}

pub fn serve_coding(
    agent: &str,
    host: impl LocalCodingHost,
    registry: SessionRegistry,
    unified: bool,
) -> Result<()> {
    validate_agent(agent)?;
    let mut tool_router = Worker::coding_tools() + Worker::question_tools();
    if unified {
        tool_router += Worker::inbox_tools() + Worker::discovery_tools() + Worker::coord_tools();
    }
    serve_worker(
        Worker {
            agent: agent.to_owned(),
            backend: Backend::Managed(Box::new(host)),
            tool_router,
            name: if unified {
                "qiao-library"
            } else {
                "qiao-coding"
            },
        },
        agent,
        registry,
    )
}
