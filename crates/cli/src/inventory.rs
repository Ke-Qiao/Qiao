use crate::{background, setup};
use anyhow::{Result, ensure};
use clap::ValueEnum;
use qiao_core::{Inbox, contracts::NATIVE_AGENT_IDS, pipeline::Project};
use qiao_mcp::sessions::{self, Session};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    path::{Path, PathBuf},
};

#[derive(Serialize)]
pub struct Inventory {
    project: Option<Project>,
    driver: Option<Driver>,
    agents: Vec<Agent>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    workers: Vec<qiao_protocol::hub::HubNode>,
}

#[derive(Serialize)]
struct Driver {
    state: String,
    mode: Option<String>,
    pid: Option<u32>,
}

#[derive(Serialize)]
struct Agent {
    id: String,
    adapter: &'static str,
    executable: Option<PathBuf>,
    desktop_app: Option<PathBuf>,
    tasks: Vec<Assignment>,
    sessions: Vec<Session>,
}

#[derive(Serialize)]
struct Assignment {
    id: i64,
    status: String,
}

impl Agent {
    fn new(id: &str) -> Self {
        Self {
            id: id.to_owned(),
            adapter: match id {
                id if NATIVE_AGENT_IDS.contains(&id) => "native",
                id if qiao_protocol::DESKTOP_AGENT_IDS.contains(&id) => "desktop_app",
                "integrator" => "builtin",
                "aider" => "discovery_only",
                _ => "mcp",
            },
            executable: qiao_agents::executable(id),
            desktop_app: qiao_agents::desktop_app(id),
            tasks: Vec::new(),
            sessions: Vec::new(),
        }
    }
}

fn visible_sessions(db: Option<&Path>, library: Option<&Path>) -> Result<Vec<Session>> {
    let mut live = db.map(sessions::list).transpose()?.unwrap_or_default();
    if let Some(root) = library {
        live.extend(sessions::list_library(root)?);
        if db.is_some() {
            let mut seen = HashSet::new();
            live.retain(|session| seen.insert(session.session_id.clone()));
            live.sort_by(|a, b| {
                (a.connected_at_ms, &a.session_id).cmp(&(b.connected_at_ms, &b.session_id))
            });
        }
    }
    Ok(live)
}

pub(crate) fn cli_sessions(
    db: &Path,
    explicit_db: bool,
    library: Option<&Path>,
) -> Result<Vec<Session>> {
    if let Some(root) = library {
        return visible_sessions(None, Some(root));
    }
    if !explicit_db {
        let root = setup::default_library()?;
        if root.try_exists()? {
            return visible_sessions(Some(db), Some(&root));
        }
    }
    visible_sessions(Some(db), None)
}

pub(crate) fn agent_environment(
    db: Option<&Path>,
    library: Option<&Path>,
    check_auth: bool,
) -> Result<Value> {
    let library = crate::library_or_default(library.map(Path::to_path_buf))?;
    ensure!(
        library.is_absolute(),
        "expected an absolute --library directory"
    );
    let db = match db {
        Some(db) if db.try_exists()? => Some(db),
        _ => None,
    };
    let live = visible_sessions(db, library.try_exists()?.then_some(library.as_path()))?;
    let mut agents = Vec::new();
    for agent in qiao_agents::probe_environment(check_auth)? {
        let mut matched = Vec::new();
        let setup = if let Some(name) = agent.mcp_host {
            let host = setup::Host::from_str(name, false).map_err(anyhow::Error::msg)?;
            let status = setup::inspect(host, &library)?;
            matched.extend(live.iter().filter(|s| {
                s.agent == status.default_role
                    || Some(s.agent.as_str()) == status.configured_role.as_deref()
            }));
            Some(status)
        } else {
            None
        };
        let mut row = serde_json::to_value(agent)?;
        row["mcp_setup"] = serde_json::to_value(setup)?;
        row["sessions"] = serde_json::to_value(matched)?;
        agents.push(row);
    }
    Ok(json!({ "runs": setup::library_diagnostic(&library), "agents": agents }))
}

/// Agent IDs on MCP connections are routing roles, not authenticated executable identities.
pub fn inspect(db: &Path) -> Result<Inventory> {
    with_sessions(Some(db), visible_sessions(Some(db), None)?)
}

pub(crate) fn with_sessions(db: Option<&Path>, live: Vec<Session>) -> Result<Inventory> {
    let mut agents: BTreeMap<String, Agent> = NATIVE_AGENT_IDS
        .into_iter()
        .chain(qiao_protocol::DESKTOP_AGENT_IDS)
        .chain(["agy", "aider"])
        .map(|id| (id.to_owned(), Agent::new(id)))
        .collect();
    let (project, driver) = match db.map(std::fs::symlink_metadata) {
        Some(Ok(_)) => {
            let db = db.unwrap();
            let inbox = Inbox::open_read_only(db)?;
            let (project, tasks) = inbox.inventory_tasks()?;
            for id in NATIVE_AGENT_IDS.into_iter().chain(qiao_protocol::DESKTOP_AGENT_IDS) {
                if !crate::backend::is_local(Some(&inbox), id)? {
                    agents.get_mut(id).unwrap().adapter = "mcp";
                }
            }
            for task in tasks {
                agents
                    .entry(task.agent)
                    .or_insert_with_key(|id| Agent::new(id))
                    .tasks
                    .push(Assignment {
                        id: task.id,
                        status: task.status,
                    });
            }
            let driver = background::status(db)?;
            (
                project,
                Some(Driver {
                    state: driver.state,
                    mode: driver.mode,
                    pid: driver.pid,
                }),
            )
        }
        None => (None, None),
        Some(Err(e)) if e.kind() == std::io::ErrorKind::NotFound => (None, None),
        Some(Err(e)) => return Err(e.into()),
    };
    for session in live {
        agents
            .entry(session.agent.clone())
            .or_insert_with_key(|id| Agent::new(id))
            .sessions
            .push(session);
    }
    let workers = qiao::network::state_dir(None, "Hub")
        .ok()
        .and_then(|dir| qiao_core::hub_store::HubStore::inspect(&dir, qiao::network::now_ms()).ok())
        .unwrap_or_default();
    Ok(Inventory {
        project,
        driver,
        agents: agents.into_values().collect(),
        workers,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use qiao_core::pipeline::Pipeline;
    use serde_json::json;

    #[test]
    fn discovery_before_submission_does_not_create_run_files() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = temp.path().join("future");
        let data = inspect(&dir.join("db"))?;
        assert!(data.project.is_none() && data.driver.is_none());
        assert!(!dir.exists());
        let adapters: Vec<_> = data
            .agents
            .iter()
            .map(|a| (a.id.as_str(), a.adapter))
            .collect();
        assert_eq!(
            adapters,
            [
                ("agy", "mcp"),
                ("agy-app", "desktop_app"),
                ("agy-cli", "native"),
                ("aider", "discovery_only"),
                ("claude", "native"),
                ("claude-app", "desktop_app"),
                ("codex", "native"),
                ("codex-app", "desktop_app")
            ]
        );
        Ok(())
    }

    #[test]
    fn bound_run_reports_claims_even_without_a_live_worker_and_excludes_other_runs() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let db = temp.path().join("first.sqlite");
        let other = temp.path().join("other.sqlite");
        let project = Project {
            workspace_kind: Default::default(),
            shadow_repo: None,
            root: temp.path().to_owned(),
            base: "0".repeat(40),
            branch: Some("main".into()),
        };
        let graph: Pipeline = serde_json::from_value(json!({"nodes":[
            {"id":"planner","agent":"coordinator","instruction":"private planning prompt"}
        ]}))?;
        let mut inbox = Inbox::open(&db)?;
        inbox.submit_pipeline(&graph, "private user request", Some(&project))?;
        let task = inbox.claim("coordinator")?.unwrap();
        Inbox::open(&other)?.enqueue("unrelated", "different request")?;
        let data = inspect(&db)?;
        assert_eq!(data.project.as_ref(), Some(&project));
        assert_eq!(data.driver.as_ref().unwrap().state, "idle");
        let role = data.agents.iter().find(|a| a.id == "coordinator").unwrap();
        assert_eq!(role.adapter, "mcp");
        assert!(role.sessions.is_empty());
        assert_eq!(role.tasks[0].id, task.id);
        assert_eq!(role.tasks[0].status, "claimed");
        assert!(data.agents.iter().all(|a| a.id != "unrelated"));
        let json = serde_json::to_string(&data)?;
        assert!(
            !json.contains("private user request") && !json.contains("private planning prompt")
        );
        assert!(!json.contains(&task.token.unwrap()));
        let guard = background::foreground_guard(&db)?;
        assert_eq!(inspect(&db)?.driver.unwrap().state, "running");
        drop(guard);
        assert_eq!(inspect(&db)?.driver.unwrap().state, "released");
        Ok(())
    }
}
