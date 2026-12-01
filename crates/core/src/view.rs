use crate::{Inbox, Task, contracts::TaskRole, inbox::has_task_contracts, pipeline::Project};
use anyhow::{Context, Result, anyhow, ensure};
use rusqlite::{OptionalExtension, params};
use serde::Serialize;
use std::collections::{BTreeMap, HashSet};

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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_review_revision: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_review_task_id: Option<i64>,
    pub can_enqueue: bool,
}

#[derive(Serialize)]
pub struct Readiness {
    pub status: &'static str,
    pub tasks: Vec<TaskReadiness>,
}

#[derive(Serialize)]
pub struct TaskReadiness {
    pub id: i64,
    pub agent: String,
    pub status: String,
    pub waiting_on: Vec<i64>,
    pub awaiting_model: bool,
    pub requested_model: Option<String>,
    pub model_selected: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub requested_reasoning_effort: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reasoning_effort_selected: bool,
    pub next_for_role: bool,
}

#[derive(Serialize)]
pub struct CodingStatus {
    #[serde(flatten)]
    pub task: CodingAttemptStatus,
    pub integrations: Vec<CodingAttemptStatus>,
}

impl CodingStatus {
    pub fn awaiting_integration(&self) -> bool {
        self.task.status == "completed"
            && self
                .integrations
                .iter()
                .any(|check| matches!(check.status.as_str(), "queued" | "claimed"))
    }
}

#[derive(Serialize)]
pub struct CodingAttemptStatus {
    pub id: i64,
    pub attempt: u32,
    pub status: String,
    pub commit: Option<String>,
}

impl CodingAttemptStatus {
    fn from_row(
        row: (i64, u32, String, Option<String>),
        project: &Project,
        cancelled: bool,
    ) -> Result<Self> {
        let (id, attempt, mut status, result) = row;
        let commit = if status == "completed" {
            Some(
                crate::review::checked_commit_result(result.as_deref(), project)
                    .map_err(|_| anyhow!("recorded Git candidate could not be verified"))?,
            )
        } else {
            None
        };
        if cancelled && status == "blocked" {
            status = "cancelled".into();
        }
        Ok(Self {
            id,
            attempt,
            status,
            commit,
        })
    }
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

    pub fn readiness(&self) -> Result<Readiness> {
        let tx = self.conn.unchecked_transaction()?;
        let cancelled = self.is_cancelled()?;
        let rows: Vec<(i64, String, String)> = tx
            .prepare("SELECT id, agent, status FROM inbox_tasks ORDER BY id")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let status = run_status(cancelled, rows.iter().map(|(_, _, s)| s.as_str()));

        let has_choices = crate::models::has_choices(&tx)?;
        let has_efforts = crate::models::has_reasoning_efforts(&tx)?;
        let has_contracts = crate::inbox::has_task_contracts(&tx)?;
        let awaiting_set: HashSet<i64> = if has_choices {
            tx.prepare("SELECT task_id FROM qiao_awaiting_model")?
                .query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?
        } else {
            HashSet::new()
        };

        let claimed_roles: HashSet<String> = rows
            .iter()
            .filter(|(_, _, s)| s == "claimed")
            .map(|(_, a, _)| a.clone())
            .collect();

        let mut assigned_next: HashSet<String> = HashSet::new();
        let mut tasks = Vec::with_capacity(rows.len());
        for (id, agent, task_status) in rows {
            let waiting_on: Vec<i64> = tx
                .prepare(
                    "SELECT d.parent_id FROM qiao_deps d JOIN inbox_tasks p ON p.id=d.parent_id
                     WHERE d.child_id=?1 AND p.status<>'completed' ORDER BY d.parent_id",
                )?
                .query_map([id], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            let awaiting_model = awaiting_set.contains(&id);
            let (requested_model, model_selected): (Option<String>, bool) = if has_choices {
                tx.query_row(
                    "SELECT model, 1 FROM qiao_model_choices
                     WHERE task_id=?1 AND attempt=(SELECT COUNT(*)+1 FROM qiao_attempts WHERE task_id=?1)",
                    [id],
                    |r| Ok((r.get(0)?, r.get::<_, i64>(1)? != 0)),
                )
                .optional()?
                .unwrap_or((None, false))
            } else {
                (None, false)
            };

            let (requested_reasoning_effort, reasoning_effort_selected): (Option<String>, bool) =
                if has_efforts {
                    tx.query_row(
                        "SELECT reasoning_effort, 1 FROM qiao_reasoning_efforts
                         WHERE task_id=?1 AND attempt=(SELECT COUNT(*)+1 FROM qiao_attempts WHERE task_id=?1)",
                        [id],
                        |r| Ok((r.get(0)?, r.get::<_, i64>(1)? != 0)),
                    )
                    .optional()?
                    .unwrap_or((None, false))
                } else {
                    (None, false)
                };

            let blocked_by_active = claimed_roles.contains(&agent) && if has_contracts {
                crate::state_machine::service_uses_local_worker(&tx, &agent)?
            } else {
                matches!(agent.as_str(), "codex" | "claude" | "integrator")
            };
            let next_for_role = !cancelled
                && task_status == "queued"
                && waiting_on.is_empty()
                && !awaiting_model
                && !blocked_by_active
                && assigned_next.insert(agent.clone());

            tasks.push(TaskReadiness {
                id,
                agent,
                status: task_status,
                waiting_on,
                awaiting_model,
                requested_model,
                model_selected,
                requested_reasoning_effort,
                reasoning_effort_selected,
                next_for_role,
            });
        }
        tx.commit()?;
        Ok(Readiness { status, tasks })
    }

    pub fn snapshot(&self) -> Result<Snapshot> {
        let tx = self.conn.unchecked_transaction()?;
        let cursor = self.latest_event_seq()?;
        let mut tasks = self.list()?;
        if has_task_contracts(&tx)? {
            let mut contracts = tx
                .prepare("SELECT task_id, required_role, node_slug FROM qiao_task_contracts")?
                .query_map([], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        (r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?),
                    ))
                })?
                .collect::<rusqlite::Result<BTreeMap<_, _>>>()?;
            for task in &mut tasks {
                if let Some((role, key)) = contracts.remove(&task.id) {
                    task.role = Some(TaskRole::from_db(&role)?);
                    task.node_key = key;
                }
            }
        }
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
        let candidate = self.active_review_candidate()?;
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
            active_review_revision: candidate.as_ref().map(|c| c.review_revision),
            active_review_task_id: candidate.map(|c| c.integrator_task_id),
            can_enqueue,
        })
    }

    /// Shows the current direct AGY attempt and its downstream builtin checks, not approval.
    /// A retired lease can still read its current attempt after delivery or cancellation.
    pub fn coding_status(&self, id: i64, attempt: u32, token: &str) -> Result<CodingStatus> {
        const UNAVAILABLE: &str = "coding attempt or receipt does not match";
        ensure!(
            id > 0
                && attempt > 0
                && token.len() == 64
                && token.bytes().all(|b| b.is_ascii_hexdigit()),
            "{UNAVAILABLE}"
        );
        let tx = self.conn.unchecked_transaction()?;
        ensure!(has_task_contracts(&tx)?, "{UNAVAILABLE}");
        let row = |r: &rusqlite::Row<'_>| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?));
        let task = tx.query_row(
            "SELECT t.id, l.attempt, t.status, CASE WHEN t.status='completed' THEN t.result END
             FROM inbox_tasks t JOIN qiao_task_contracts c ON c.task_id=t.id
             JOIN qiao_claim_leases l ON l.task_id=t.id
             WHERE t.id=?1 AND l.attempt=?2 AND l.token_hash=?3
               AND l.attempt=(SELECT COUNT(*)+1 FROM qiao_attempts a WHERE a.task_id=t.id)
               AND t.agent='agy' AND c.original_agent='agy' AND l.executor_service='agy'
               AND c.node_slug IS NOT NULL AND c.required_role='code' AND c.required_output='git_candidate'
               AND NOT EXISTS(SELECT 1 FROM qiao_idempotency_keys k
                              WHERE k.claim_seq_ref=l.claim_seq AND k.op_kind IN ('claim','takeover'))",
            params![id, attempt, crate::crypto::sha256_hex(token.as_bytes())],
            row,
        ).optional()?.context(UNAVAILABLE)?;
        let integrations = tx.prepare(
            "WITH RECURSIVE downstream(id) AS (
                 SELECT child_id FROM qiao_deps WHERE parent_id=?1
                 UNION SELECT d.child_id FROM qiao_deps d JOIN downstream ON d.parent_id=downstream.id
             ) SELECT t.id, (SELECT COUNT(*)+1 FROM qiao_attempts a WHERE a.task_id=t.id),
                      t.status, CASE WHEN t.status='completed' THEN t.result END
               FROM downstream JOIN inbox_tasks t ON t.id=downstream.id
               JOIN qiao_task_contracts c ON c.task_id=t.id
               WHERE t.agent='integrator' AND c.original_agent='integrator'
                 AND c.required_role='integrate' AND c.required_output='git_candidate'
               ORDER BY t.id",
        )?.query_map([id], row)?.collect::<rusqlite::Result<Vec<_>>>()?;
        let project = self
            .project()?
            .context("coding status requires a pinned Git project")?;
        let cancelled = self.is_cancelled()?;
        tx.commit()?;

        let task = CodingAttemptStatus::from_row(task, &project, cancelled)?;
        if let Some(commit) = &task.commit {
            ensure!(
                crate::frozen_git::ancestor(&project.root, &project.base, commit)?,
                "coding candidate does not descend from the pinned baseline"
            );
        }
        let integrations = integrations
            .into_iter()
            .map(|row| {
                let mut check = CodingAttemptStatus::from_row(row, &project, cancelled)?;
                if let Some(commit) = &check.commit {
                    // A graph dependency alone does not prove this exact revision was tested.
                    let included = match &task.commit {
                        Some(code) => crate::frozen_git::ancestor(&project.root, code, commit)?,
                        None => false,
                    };
                    if !included {
                        check.status = "not_included".into();
                        check.commit = None;
                    }
                }
                Ok(check)
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(CodingStatus { task, integrations })
    }
}
