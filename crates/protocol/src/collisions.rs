//! Collision radar wire types for the operator CLI and IPC.
use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize)]
pub struct CollisionReport {
    pub checked_at: String,
    pub parallel_tasks: Vec<i64>,
    pub unreadable_tasks: Vec<i64>,
    pub overlaps: Vec<Overlap>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Overlap {
    pub path: String,
    pub severity: Severity,
    pub tasks: Vec<CollisionTask>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    High,
    Warning,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct CollisionTask {
    pub task_id: i64,
    pub attempt: u32,
    pub agent: String,
    pub status: String,
    pub touch: Touch,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Touch {
    Dirty,
    Committed,
    Both,
}
