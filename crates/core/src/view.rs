use crate::{Inbox, Task, pipeline::Project};
use anyhow::Result;
use serde::Serialize;

#[derive(Serialize)]
pub struct Edge {
    pub from: i64,
    pub to: i64,
}

/// The graph and its event cursor come from the same SQLite read transaction.
#[derive(Serialize)]
pub struct Snapshot {
    pub project: Option<Project>,
    pub tasks: Vec<Task>,
    pub edges: Vec<Edge>,
    pub status: &'static str,
    pub cursor: i64,
    pub approval: Option<crate::review::Approval>,
    pub can_enqueue: bool,
}

pub struct TaskState {
    pub id: i64,
    pub agent: String,
    pub status: String,
}

impl Inbox {
    /// Inventory polling should never load prompts, model output, or claim receipts.
    pub fn inventory_tasks(&self) -> Result<(Option<Project>, Vec<TaskState>)> {
        let tx = self.conn.unchecked_transaction()?;
        let project = self.project()?;
        let tasks = tx
            .prepare("SELECT id,agent,status FROM inbox_tasks ORDER BY id")?
            .query_map([], |row| {
                Ok(TaskState {
                    id: row.get(0)?,
                    agent: row.get(1)?,
                    status: row.get(2)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        tx.commit()?;
        Ok((project, tasks))
    }

    pub fn snapshot(&self) -> Result<Snapshot> {
        let tx = self.conn.unchecked_transaction()?;
        let cursor = self.latest_event_seq()?;
        let tasks = self.list()?;
        let edges = tx
            .prepare("SELECT parent_id,child_id FROM qiao_deps ORDER BY parent_id,child_id")?
            .query_map([], |row| {
                Ok(Edge {
                    from: row.get(0)?,
                    to: row.get(1)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let status = if self.is_cancelled()? {
            "cancelled"
        } else if tasks.is_empty() {
            "empty"
        } else if tasks
            .iter()
            .any(|t| matches!(t.status.as_str(), "failed" | "blocked"))
        {
            "failed"
        } else if tasks.iter().all(|t| t.status == "completed") {
            "completed"
        } else if tasks.iter().any(|t| t.status == "claimed") {
            "running"
        } else {
            "pending"
        };
        let project = self.project()?;
        let approval = self.approval()?;
        let can_enqueue = status != "cancelled"
            && project.is_none()
            && edges.is_empty()
            && !self.has_pipeline()?;
        tx.commit()?;
        Ok(Snapshot {
            project,
            tasks,
            edges,
            status,
            cursor,
            approval,
            can_enqueue,
        })
    }
}
