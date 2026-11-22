use crate::{Inbox, Task, pipeline::Project};
use anyhow::Result;
use serde::Serialize;
use std::collections::BTreeMap;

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

fn run_status<'a>(
    cancelled: bool,
    mut states: impl Iterator<Item = &'a str> + Clone,
) -> &'static str {
    if cancelled {
        "cancelled"
    } else if states.clone().next().is_none() {
        "empty"
    } else if states.clone().any(|s| matches!(s, "failed" | "blocked")) {
        "failed"
    } else if states.clone().all(|s| s == "completed") {
        "completed"
    } else if states.any(|s| s == "claimed") {
        "running"
    } else {
        "pending"
    }
}

impl Inbox {
    /// Aggregate status and counts in one read transaction without fetching task contents.
    pub fn task_counts(&self) -> Result<(&'static str, BTreeMap<String, u64>)> {
        let tx = self.conn.unchecked_transaction()?;
        let counts = tx
            .prepare("SELECT status,COUNT(*) FROM inbox_tasks GROUP BY status")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<BTreeMap<String, u64>>>()?;
        let status = run_status(self.is_cancelled()?, counts.keys().map(String::as_str));
        tx.commit()?;
        Ok((status, counts))
    }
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
        let status = run_status(
            self.is_cancelled()?,
            tasks.iter().map(|t| t.status.as_str()),
        );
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
