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
}

impl Inbox {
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
        tx.commit()?;
        Ok(Snapshot {
            project,
            tasks,
            edges,
            status,
            cursor,
            approval,
        })
    }
}
