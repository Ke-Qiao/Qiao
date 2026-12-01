use crate::background;
use anyhow::Result;
use qiao_core::{Inbox, contracts::NATIVE_AGENT_IDS, pipeline::Project};
use qiao_mcp::sessions::{self, Session};
use serde::Serialize;
use std::{
    collections::BTreeMap,
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

#[derive(Serialize)]
pub struct Inventory {
    project: Option<Project>,
    driver: Option<Driver>,
    agents: Vec<Agent>,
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

/// Agent IDs on MCP connections are routing roles, not authenticated executable identities.
pub fn inspect(db: &Path) -> Result<Inventory> {
    let mut agents: BTreeMap<String, Agent> = NATIVE_AGENT_IDS
        .into_iter()
        .chain(["agy", "aider"])
        .map(|id| (id.to_owned(), Agent::new(id)))
        .collect();
    let (project, driver) = match fs::symlink_metadata(db) {
        Ok(_) => {
            let inbox = Inbox::open_read_only(db)?;
            let (project, tasks) = inbox.inventory_tasks()?;
            for &id in &NATIVE_AGENT_IDS {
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
            for session in sessions::list(db)? {
                agents
                    .entry(session.agent.clone())
                    .or_insert_with_key(|id| Agent::new(id))
                    .sessions
                    .push(session);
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
        Err(e) if e.kind() == ErrorKind::NotFound => (None, None),
        Err(e) => return Err(e.into()),
    };
    Ok(Inventory {
        project,
        driver,
        agents: agents.into_values().collect(),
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
                ("agy-cli", "native"),
                ("aider", "discovery_only"),
                ("claude", "native"),
                ("codex", "native")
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
