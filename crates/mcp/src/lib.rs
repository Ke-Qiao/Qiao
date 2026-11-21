pub mod sessions;
use sessions::{Registration, RunSessions};
use std::{path::Path, sync::Mutex};

use anyhow::{Result, anyhow, ensure};
use qiao_core::inbox::{Inbox, validate_agent};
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
    inbox: Mutex<Inbox>,
    tool_router: ToolRouter<Self>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Claim {}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Completion {
    id: i64,
    token: String,
    result: String,
    #[serde(default)]
    failed: bool,
}

#[tool_router]
impl Worker {
    #[tool(
        description = "Claim the next waiting task for this worker. A null task means there is no work."
    )]
    fn claim_task(&self, Parameters(_args): Parameters<Claim>) -> CallToolResult {
        self.with_inbox(|inbox| Ok(json!({ "task": inbox.claim(&self.agent)? })))
    }

    #[tool(
        description = "Report a claimed task using its id and token. Set failed to true if the task could not be completed."
    )]
    fn complete_task(&self, Parameters(args): Parameters<Completion>) -> CallToolResult {
        self.with_inbox(|inbox| {
            ensure!(
                inbox
                    .get(args.id)
                    .is_ok_and(|task| task.agent == self.agent),
                "Task is not assigned to this worker"
            );
            let task = if args.failed {
                inbox.fail(args.id, &args.token, &args.result)?
            } else {
                inbox.finish(args.id, &args.token, &args.result)?
            };
            Ok(json!({ "id": task.id, "status": task.status }))
        })
    }
}

impl Worker {
    fn with_inbox(&self, action: impl FnOnce(&mut Inbox) -> Result<Value>) -> CallToolResult {
        let result = self
            .inbox
            .lock()
            .map_err(|_| anyhow!("Inbox unavailable"))
            .and_then(|mut inbox| action(&mut inbox));
        match result {
            Ok(value) => CallToolResult::structured(value),
            Err(error) => CallToolResult::error(vec![ContentBlock::text(error.to_string())]),
        }
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for Worker {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("qiao-inbox", env!("CARGO_PKG_VERSION")))
    }
}

// The stdio server is started before its caller identifies itself. Keep discovery
// probes and incomplete legacy handshakes out of the live inventory.
struct Connection {
    worker: Worker,
    run: RunSessions,
    registration: Mutex<Option<Registration>>,
}

impl Connection {
    fn register(&self, name: &str) -> Result<(), ErrorData> {
        let mut slot = self
            .registration
            .lock()
            .map_err(|_| ErrorData::internal_error("registration unavailable", None))?;
        if slot.is_none() {
            *slot = Some(
                self.run
                    .register(&self.worker.agent, name)
                    .map_err(|error| {
                        ErrorData::internal_error(format!("register worker: {error}"), None)
                    })?,
            );
        }
        Ok(())
    }
}

impl Service<RoleServer> for Connection {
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
        ServerHandler::get_info(&self.worker)
    }
}

/// Serve one fixed inbox identity over the host's stdin and stdout until disconnect.
pub fn serve(db: &Path, agent: &str) -> Result<()> {
    validate_agent(agent)?;
    let worker = Worker {
        agent: agent.to_owned(),
        inbox: Mutex::new(Inbox::open(db)?),
        tool_router: Worker::tool_router(),
    };
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()?
        .block_on(async {
            let connection = Connection {
                worker,
                run: RunSessions::for_database(db)?,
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
            inbox: Mutex::new(inbox),
            tool_router: Worker::tool_router(),
        };

        let claim = worker
            .claim_task(Parameters(Claim {}))
            .structured_content
            .unwrap();
        let task = &claim["task"];
        assert_eq!(task["id"], own.id);
        assert_eq!(task["instruction"], own.instruction);
        let empty = worker
            .claim_task(Parameters(Claim {}))
            .structured_content
            .unwrap();
        assert_eq!(empty, json!({ "task": null }));

        let complete = |id, token: &str, failed| {
            worker.complete_task(Parameters(Completion {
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
