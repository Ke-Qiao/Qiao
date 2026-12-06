mod ask;
pub use ask::serve_ask;
mod coding;
pub mod library;
pub mod sessions;
pub use coding::{
    ClaimCode, CodeStatus, CoordinationRespondArgs, FinishCode, LocalCodingHost, PreviewCodeDiff,
    ProjectBoardArgs, SubmitTicketArgs, serve_coding,
};
use sessions::{Registration, SessionRegistry};
use std::{path::Path, sync::Mutex};

use anyhow::{Context, Result, anyhow, ensure};
use qiao_core::{
    contracts::RequiredOutput,
    inbox::{Inbox, validate_agent},
};
use rmcp::{
    ErrorData, RoleServer, ServerHandler, Service, ServiceExt,
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::{
        CallToolResult, ClientNotification, ClientRequest, ContentBlock, Implementation,
        ServerCapabilities, ServerConfig, ServerResult,
    },
    schemars,
    service::{NotificationContext, QuitReason, RequestContext},
    tool, tool_handler, tool_router,
};
use serde::Deserialize;
use serde_json::{Value, json};

struct Worker {
    agent: String,
    backend: Backend,
    name: &'static str,
    tool_router: ToolRouter<Self>,
}

enum Backend {
    Fixed {
        writer: Mutex<Inbox>,
        reader: Mutex<Inbox>,
    },
    Managed(Box<dyn LocalCodingHost>),
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Claim {
    run: Option<String>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Preview {
    run: Option<String>,
    id: i64,
    token: String,
    result: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Completion {
    run: Option<String>,
    id: i64,
    token: String,
    result: String,
    #[serde(default)]
    failed: bool,
}

#[tool_router(router = inbox_tools)]
impl Worker {
    #[tool(
        description = "Claim the next ready inbox task for this role. In a library, optionally select a run. The reply includes the selected run. A null task means there is no work."
    )]
    fn claim_task(&self, Parameters(args): Parameters<Claim>) -> CallToolResult {
        result(self.claim_inbox(args.run.as_deref()))
    }

    #[tool(
        description = "Check a proposed dispatch plan for your currently claimed planner task. Pass the same id, token and JSON result string as complete_task. Returns assignments and stages without publishing them.",
        annotations(read_only_hint = true, idempotent_hint = true)
    )]
    fn preview_plan(&self, Parameters(args): Parameters<Preview>) -> CallToolResult {
        result(
            self.with_receipt(args.run.as_deref(), args.id, &args.token, true, |inbox| {
                Ok(serde_json::to_value(inbox.preview_dispatch(
                    args.id,
                    &self.agent,
                    &args.token,
                    &args.result,
                )?)?)
            }),
        )
    }

    #[tool(
        description = "Report a claimed task using its id and token. Set failed to true if the task could not be completed."
    )]
    fn complete_task(&self, Parameters(args): Parameters<Completion>) -> CallToolResult {
        result(
            self.with_receipt(args.run.as_deref(), args.id, &args.token, false, |inbox| {
                ensure!(
                    inbox
                        .get(args.id)
                        .is_ok_and(|task| task.agent == self.agent),
                    "Task is not assigned to this worker"
                );
                ensure!(
                    inbox.task_contract(args.id)?.required_output != RequiredOutput::GitCandidate,
                    "coding attempts must use finish_code"
                );
                let task = if args.failed {
                    inbox.fail(args.id, &args.token, &args.result)?
                } else {
                    inbox.finish(args.id, &args.token, &args.result)?
                };
                Ok(json!({ "id": task.id, "status": task.status }))
            }),
        )
    }
}

impl Worker {
    fn managed(&self) -> Result<&dyn LocalCodingHost> {
        match &self.backend {
            Backend::Managed(host) => Ok(host.as_ref()),
            Backend::Fixed { .. } => Err(anyhow!("this host serves one inbox")),
        }
    }

    fn claim_inbox(&self, run: Option<&str>) -> Result<Value> {
        match &self.backend {
            Backend::Fixed { writer, .. } => {
                ensure!(run.is_none(), "omit run for a fixed inbox");
                let mut inbox = writer.lock().map_err(|_| anyhow!("inbox unavailable"))?;
                Ok(json!({ "task": inbox.claim(&self.agent)? }))
            }
            Backend::Managed(host) => {
                for (name, db) in host.databases(run)? {
                    let reader = Inbox::open_read_only(&db)?;
                    if reader.has_ready_mcp_inbox(&self.agent)?
                        && let Some(task) = Inbox::open_existing(&db)?.claim(&self.agent)?
                    {
                        return Ok(json!({ "run": name, "task": task }));
                    }
                }
                Ok(json!({ "task": null }))
            }
        }
    }

    fn with_receipt<T>(
        &self,
        run: Option<&str>,
        id: i64,
        token: &str,
        read_only: bool,
        action: impl FnOnce(&mut Inbox) -> Result<T>,
    ) -> Result<T> {
        match &self.backend {
            Backend::Fixed { writer, reader } => {
                ensure!(run.is_none(), "omit run for a fixed inbox");
                let mut inbox = (if read_only { reader } else { writer })
                    .lock()
                    .map_err(|_| anyhow!("inbox unavailable"))?;
                action(&mut inbox)
            }
            Backend::Managed(host) => {
                let mut matched = None;
                for (_, db) in host.databases(run)? {
                    let reader = Inbox::open_read_only(&db)?;
                    if reader.owns_receipt(&self.agent, id, token)? {
                        ensure!(
                            matched.is_none(),
                            "receipt matches multiple runs; specify run"
                        );
                        matched = Some((reader, db));
                    }
                }
                let (mut reader, db) =
                    matched.context("task or receipt does not match this role and run")?;
                if read_only {
                    action(&mut reader)
                } else {
                    action(&mut Inbox::open_existing(&db)?)
                }
            }
        }
    }
}

fn result(result: Result<Value>) -> CallToolResult {
    match result {
        Ok(value) => CallToolResult::structured(value),
        Err(error) => CallToolResult::error(vec![ContentBlock::text(format!("{error:#}"))]),
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for Worker {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new(self.name, env!("CARGO_PKG_VERSION")))
    }
}

// The stdio server is started before its caller identifies itself. Keep discovery
// probes and incomplete legacy handshakes out of the live inventory.
struct Connection<T> {
    worker: T,
    agent: String,
    registry: SessionRegistry,
    registration: Mutex<Option<Registration>>,
}

impl<T> Connection<T> {
    fn register(&self, name: &str) -> Result<(), ErrorData> {
        let mut slot = self
            .registration
            .lock()
            .map_err(|_| ErrorData::internal_error("registration unavailable", None))?;
        if slot.is_none() {
            *slot = Some(self.registry.register(&self.agent, name).map_err(|error| {
                ErrorData::internal_error(format!("register worker: {error}"), None)
            })?);
        }
        Ok(())
    }
}

impl<T: Service<RoleServer>> Service<RoleServer> for Connection<T> {
    async fn handle_request(
        &self,
        request: ClientRequest,
        context: RequestContext<RoleServer>,
    ) -> Result<ServerResult, ErrorData> {
        // Modern MCP negotiates on the first regular request with validated inline metadata.
        if !matches!(
            request,
            ClientRequest::DiscoverRequest(_) | ClientRequest::InitializeRequest(_)
        ) && context.peer.peer_info().is_none()
            && context
                .protocol_version()
                .is_some_and(|v| !v.has_initialize())
            && let Some(client) = context.client_info()
        {
            self.register(&client.name)?;
        }
        self.worker.handle_request(request, context).await
    }

    async fn handle_notification(
        &self,
        notification: ClientNotification,
        context: NotificationContext<RoleServer>,
    ) -> Result<(), ErrorData> {
        if matches!(notification, ClientNotification::InitializedNotification(_))
            && let Some(info) = context.peer.peer_info()
        {
            self.register(&info.client_info.name)?;
        }
        self.worker.handle_notification(notification, context).await
    }

    fn get_info(&self) -> ServerConfig {
        self.worker.get_info()
    }
}

/// Serve one fixed inbox identity over the host's stdin and stdout until disconnect.
pub fn serve(db: &Path, agent: &str) -> Result<()> {
    validate_agent(agent)?;
    let worker = Worker {
        agent: agent.to_owned(),
        backend: Backend::Fixed {
            writer: Mutex::new(Inbox::open(db)?),
            reader: Mutex::new(Inbox::open_read_only(db)?),
        },
        name: "qiao-inbox",
        tool_router: Worker::inbox_tools() + Worker::question_tools(),
    };
    serve_worker(worker, agent, SessionRegistry::for_database(db)?)
}

/// Negotiate a real connection to the generated command and verify its tool catalog.
pub fn smoke(binary: &Path, args: &[String]) -> Result<Vec<String>> {
    use std::{process::Stdio, time::Duration};
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            tokio::time::timeout(Duration::from_secs(10), async {
                let mut child = tokio::process::Command::new(binary)
                    .args(args)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .kill_on_drop(true)
                    .spawn()?;
                let transport = (child.stdout.take().unwrap(), child.stdin.take().unwrap());
                let client = ().serve(transport).await.context("MCP handshake")?;
                let mut names: Vec<_> = client
                    .list_all_tools()
                    .await?
                    .into_iter()
                    .map(|tool| tool.name.into_owned())
                    .collect();
                names.sort();
                for expected in [
                    "ask_user",
                    "claim_task",
                    "complete_task",
                    "preview_plan",
                    "claim_code",
                    "finish_code",
                    "code_status",
                    "list_runs",
                    "list_ready_tasks",
                    "preview_code_diff",
                ] {
                    ensure!(
                        names.iter().any(|name| name == expected),
                        "MCP tool missing: {expected}"
                    );
                }
                client.cancel().await?;
                ensure!(
                    child.wait().await?.success(),
                    "MCP server did not exit cleanly"
                );
                Ok(names)
            })
            .await
            .context("MCP smoke check timed out")?
        })
}

fn serve_worker(
    worker: impl Service<RoleServer> + 'static,
    agent: &str,
    registry: SessionRegistry,
) -> Result<()> {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()?
        .block_on(async {
            let connection = Connection {
                worker,
                agent: agent.to_owned(),
                registry,
                registration: Mutex::new(None),
            };
            let service = connection.serve(rmcp::transport::stdio()).await?;
            if let QuitReason::JoinError(error) = service.waiting().await? {
                return Err(error.into());
            }
            Ok(())
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_only_reads_its_queue_and_resolves_its_own_claim() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("inbox.sqlite");
        let mut inbox = Inbox::open(&path)?;
        inbox.enqueue("backend", "another worker's assignment")?;
        let other = inbox.claim("backend")?.unwrap();
        let own = inbox.enqueue("planner", "plan next steps")?;
        let worker = Worker {
            agent: "planner".into(),
            backend: Backend::Fixed {
                writer: Mutex::new(inbox),
                reader: Mutex::new(Inbox::open_read_only(&path)?),
            },
            name: "qiao-inbox",
            tool_router: Worker::inbox_tools(),
        };

        let claim = worker
            .claim_task(Parameters(Claim { run: None }))
            .structured_content
            .unwrap();
        let task = &claim["task"];
        assert_eq!(task["id"], own.id);
        assert_eq!(task["instruction"], own.instruction);
        let empty = worker
            .claim_task(Parameters(Claim { run: None }))
            .structured_content
            .unwrap();
        assert_eq!(empty, json!({ "task": null }));

        let complete = |id, token: &str, failed| {
            worker.complete_task(Parameters(Completion {
                run: None,
                id,
                token: token.to_owned(),
                result: "test report".into(),
                failed,
            }))
        };
        assert_eq!(
            complete(other.id, &other.token.unwrap(), false).is_error,
            Some(true)
        );
        assert_eq!(complete(own.id, "wrong", false).is_error, Some(true));
        let finished = complete(own.id, task["token"].as_str().unwrap(), true);
        assert_eq!(
            finished.structured_content.unwrap(),
            json!({"id": own.id, "status": "failed"})
        );
        Ok(())
    }
}
