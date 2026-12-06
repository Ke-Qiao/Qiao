//! A native adapter launches this single-tool server with one task receipt.
use super::{Worker, result};
use anyhow::{Context, Result, bail, ensure};
use qiao_core::{
    Inbox,
    questions::{QuestionItem, QuestionPromptInput},
};
use rmcp::{
    RoleServer, ServerHandler, ServiceExt,
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::{CallToolResult, Implementation, ServerCapabilities, ServerConfig},
    schemars,
    service::{QuitReason, RequestContext},
    tool, tool_handler, tool_router,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct AskInput {
    #[schemars(length(min = 1, max = 200))]
    title: String,
    /// Omit to allow the user to skip this card.
    allow_skip: Option<bool>,
    #[schemars(length(min = 1, max = 5))]
    questions: Vec<QuestionItem>,
}

impl From<AskInput> for QuestionPromptInput {
    fn from(input: AskInput) -> Self {
        Self {
            title: input.title,
            allow_skip: input.allow_skip.unwrap_or(true),
            questions: input.questions,
        }
    }
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct ExternalAsk {
    run: Option<String>,
    id: i64,
    token: String,
    #[schemars(length(min = 1, max = 200))]
    title: String,
    /// Omit to allow the user to skip this card.
    allow_skip: Option<bool>,
    #[schemars(length(min = 1, max = 5))]
    questions: Vec<QuestionItem>,
}

struct AskServer {
    db: PathBuf,
    task: i64,
    attempt: u32,
    token: String,
    router: ToolRouter<Self>,
}

#[tool_router(router = ask_tools)]
impl AskServer {
    #[tool(
        description = "Ask the user about a material decision only when the request and repository cannot resolve it. Wait for their choices before continuing. At most two rounds per attempt."
    )]
    async fn ask_user(
        &self,
        Parameters(input): Parameters<AskInput>,
        context: RequestContext<RoleServer>,
    ) -> CallToolResult {
        result(
            ask(
                &self.db,
                self.task,
                self.attempt,
                &self.token,
                input.into(),
                context,
            )
            .await,
        )
    }
}

#[tool_handler(router = self.router)]
impl ServerHandler for AskServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("qiao_ask", env!("CARGO_PKG_VERSION")))
    }
}

#[tool_router(router = question_tools, vis = "pub(super)")]
impl Worker {
    #[tool(
        description = "Ask for a decision on your currently claimed task using its id and token. Name the run when needed. Waits for the user's answers. Use only when the request and repository cannot resolve a material ambiguity."
    )]
    async fn ask_user(
        &self,
        Parameters(args): Parameters<ExternalAsk>,
        context: RequestContext<RoleServer>,
    ) -> CallToolResult {
        result(self.ask_with_receipt(args, context).await)
    }
}

impl Worker {
    async fn ask_with_receipt(
        &self,
        args: ExternalAsk,
        context: RequestContext<RoleServer>,
    ) -> Result<Value> {
        let (db, attempt) =
            self.with_receipt(args.run.as_deref(), args.id, &args.token, true, |inbox| {
                ensure!(
                    inbox.owns_receipt(&self.agent, args.id, &args.token)?,
                    "task or receipt does not match this role"
                );
                Ok((
                    inbox.database_path()?.to_owned(),
                    inbox.claimed_attempt_number(args.id, &args.token)?,
                ))
            })?;
        let input = AskInput {
            title: args.title,
            allow_skip: args.allow_skip,
            questions: args.questions,
        };
        ask(&db, args.id, attempt, &args.token, input.into(), context).await
    }
}

// Dropping an MCP call may leave its task claimed. Retire only this card,
// even if the worker has already started its next question.
struct PendingCall {
    inbox: Inbox,
    id: i64,
    closed: bool,
}

impl Drop for PendingCall {
    fn drop(&mut self) {
        if !self.closed {
            let _ = self.inbox.cancel_pending_question(self.id);
        }
    }
}

async fn ask(
    db: &Path,
    task: i64,
    attempt: u32,
    token: &str,
    input: QuestionPromptInput,
    context: RequestContext<RoleServer>,
) -> Result<Value> {
    let inbox = Inbox::open_existing(db)?;
    let (card, _owner) = inbox.ask_task_question_with_owner(task, attempt, token, input)?;
    let mut pending = PendingCall {
        inbox,
        id: card.id,
        closed: false,
    };
    loop {
        let card = pending.inbox.get_question(pending.id)?;
        pending.closed = matches!(card.status.as_str(), "answered" | "skipped");
        match card.status.as_str() {
            "answered" => {
                let answers = card
                    .answers
                    .context("answered question has no stored answers")?;
                let summary = answers
                    .iter()
                    .map(|answer| {
                        let mut parts = answer.selected_labels.clone();
                        parts.extend(answer.custom_text.iter().cloned());
                        format!("{}: {}", answer.question_id, parts.join(", "))
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                return Ok(
                    json!({"status":"answered","question_id":card.id,"answers":answers,"summary":summary}),
                );
            }
            "skipped" => {
                return Ok(
                    json!({"status":"skipped","question_id":card.id,"message":"User skipped and asked you to proceed using your recommended defaults."}),
                );
            }
            "cancelled" => bail!("question cancelled"),
            "pending" => ensure!(
                !pending.inbox.claim_should_stop(task, token)?,
                "task cancelled"
            ),
            status => bail!("unknown question status {status}"),
        }
        tokio::select! {
            _ = context.ct.cancelled() => bail!("question cancelled"),
            _ = tokio::time::sleep(Duration::from_millis(200)) => {}
        }
    }
}

pub fn serve_ask(db: &Path, task_id: i64, attempt: u32, token: &str) -> Result<()> {
    let server = AskServer {
        db: db.to_owned(),
        task: task_id,
        attempt,
        token: token.to_owned(),
        router: AskServer::ask_tools(),
    };
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()?
        .block_on(async {
            let service = server.serve(rmcp::transport::stdio()).await?;
            if let QuitReason::JoinError(error) = service.waiting().await? {
                return Err(error.into());
            }
            Ok(())
        })
}
