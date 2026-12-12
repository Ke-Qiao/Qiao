use crate::{Inbox, Task, contracts::TaskRole, inbox::has_task_contracts, pipeline::Project};
use anyhow::{Context, Result, anyhow, ensure};
use rusqlite::{OptionalExtension, params};
use serde::Serialize;
use std::collections::{BTreeMap, HashSet};

#[derive(serde::Deserialize, Serialize)]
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
    #[serde(default)]
    pub can_continue_conversation: bool,
    pub review_gate_passed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_retry_at_ms: Option<i64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub agent_cooldowns: Vec<AgentCooldown>,
    #[serde(default)]
    pub pending_questions: Vec<crate::questions::TaskQuestionCard>,
}

#[derive(Serialize)]
pub struct AgentCooldown {
    pub agent: String,
    pub ready_at_ms: i64,
    pub error_class: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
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
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub pending_guidance: Vec<crate::state_machine::InFlightGuidanceItem>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_coordination_requests: Vec<serde_json::Value>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_log_tail: Option<String>,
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
            check_log_tail: None,
        })
    }
}

pub struct TaskState {
    pub id: i64,
    pub agent: String,
    pub status: String,
}

#[derive(Serialize)]
pub struct ProjectRunMetadata {
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default)]
    pub latest_activity: Option<String>,
    #[serde(default)]
    pub request_summary: Option<String>,
    #[serde(default)]
    pub approved: bool,
}

pub fn request_summary(request: &str) -> String {
    let clean = qiao_protocol::redaction::scrub_diagnostic(request);
    let line = clean.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = line.chars();
    let mut summary: String = chars.by_ref().take(160).collect();
    if chars.next().is_some() {
        summary.pop();
        summary.push('…');
    }
    summary
}

fn stored_request_summary(conn: &rusqlite::Connection) -> Result<Option<String>> {
    use crate::inbox::has_table;
    if has_table(conn, "qiao_request_summary")? {
        return Ok(conn
            .query_row("SELECT summary FROM qiao_request_summary", [], |r| r.get(0))
            .optional()?);
    }
    if has_table(conn, "qiao_dispatch")?
        && let Some(request) = conn
            .query_row(
                "SELECT request FROM qiao_dispatch ORDER BY task_id LIMIT 1",
                [],
                |r| r.get::<_, String>(0),
            )
            .optional()?
    {
        return Ok(Some(request_summary(&request)));
    }
    let instruction: Option<String> = conn
        .query_row(
            "SELECT instruction FROM inbox_tasks ORDER BY id LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()?;
    let Some(instruction) = instruction else {
        return Ok(None);
    };
    // Prefer the template's exact prefix: a node's own instruction may contain "User request".
    let request = match initial_request_prefix(conn)? {
        Some(prefix) => instruction.strip_prefix(&prefix),
        None => instruction
            .split_once("\n\nUser request\n")
            .map(|(_, text)| text),
    };
    Ok(request.map(|text| {
        request_summary(
            text.split("\n\nOperator feedback after attempt ")
                .next()
                .unwrap_or(text),
        )
    }))
}

pub(crate) fn initial_request_prefix(conn: &rusqlite::Connection) -> Result<Option<String>> {
    if !crate::inbox::has_table(conn, "qiao_pipeline_template")? {
        return Ok(None);
    }
    Ok(conn
        .query_row(
            "SELECT json_extract(body,'$.nodes[0].id'),json_extract(body,'$.nodes[0].instruction')
             FROM qiao_pipeline_template LIMIT 1",
            [],
            |r| {
                Ok(format!(
                    "Task [{}]\n{}\n\nUser request\n",
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?
                ))
            },
        )
        .optional()?)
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
    fn agent_cooldowns(&self) -> Result<Vec<AgentCooldown>> {
        if !crate::inbox::has_table(&self.conn, "qiao_agent_cooldowns")? {
            return Ok(Vec::new());
        }
        Ok(self
            .conn
            .prepare(
                "SELECT agent,ready_at_ms,error_class,reason FROM qiao_agent_cooldowns
             WHERE ready_at_ms>?1 ORDER BY ready_at_ms,agent",
            )?
            .query_map([crate::state_machine::now_epoch_ms()], |r| {
                Ok(AgentCooldown {
                    agent: r.get(0)?,
                    ready_at_ms: r.get(1)?,
                    error_class: r.get(2)?,
                    reason: r.get(3)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Compose independently transactional read APIs on this connection. A
    /// concurrent commit (even activity with no journal event) invalidates the sample.
    pub fn consistent_read<T>(&self, read: impl Fn() -> Result<T>) -> Result<T> {
        let version = || {
            self.conn
                .query_row("PRAGMA data_version", [], |r| r.get::<_, i64>(0))
        };
        for _ in 0..3 {
            let before = version()?;
            let result = read();
            if before == version()? {
                return result;
            }
        }
        anyhow::bail!("run changed during replay; retry the read")
    }

    pub(crate) fn status_tasks(&self, id: Option<i64>) -> Result<Vec<Task>> {
        let (diagnostic, join) = if crate::inbox::has_table(&self.conn, "qiao_merge_conflicts")? {
            (
                "c.diagnostic",
                "LEFT JOIN qiao_merge_conflicts c ON t.id=c.task_id AND t.status='failed'
             AND c.attempt=(SELECT COUNT(*)+1 FROM qiao_attempts a WHERE a.task_id=t.id)",
            )
        } else {
            ("NULL", "")
        };
        let selection = if id.is_some() { "WHERE t.id=?1" } else { "" };
        let deadline = crate::retry::deadline_expr(&self.conn)?;
        // Run databases from before auto-retry have neither optional table.
        let (retry_join, retry_fields) = if crate::inbox::has_table(
            &self.conn,
            "qiao_auto_retries",
        )? {
            ("LEFT JOIN qiao_auto_retries r ON t.status='queued' AND r.task_id=t.id
              AND r.failed_attempt=(SELECT MAX(number) FROM qiao_attempts WHERE task_id=t.id)
              LEFT JOIN qiao_attempts a ON a.task_id=r.task_id AND a.number=r.failed_attempt",
             "r.ready_at_ms AS own_due,r.error_class AS own_class,a.result AS own_reason,
              (SELECT COUNT(*) FROM qiao_auto_retries used WHERE used.task_id=t.id) AS retries_used")
        } else {
            (
                "",
                "NULL AS own_due,NULL AS own_class,NULL AS own_reason,0 AS retries_used",
            )
        };
        let (cooldown_join, cooldown_fields) = if crate::inbox::has_table(
            &self.conn,
            "qiao_agent_cooldowns",
        )? {
            (
                "LEFT JOIN qiao_agent_cooldowns cdown ON cdown.agent=t.agent AND t.status='queued'",
                "cdown.error_class AS agent_class,cdown.reason AS agent_reason",
            )
        } else {
            ("", "NULL AS agent_class,NULL AS agent_reason")
        };
        let sql = format!(
            "SELECT t.id,t.agent,t.instruction,t.status,NULL,t.result,{diagnostic},
                    CASE WHEN t.status='queued' THEN {deadline} ELSE 0 END AS retry_due,
                    {retry_fields},{cooldown_fields}
             FROM inbox_tasks t {join} {retry_join} {cooldown_join} {selection} ORDER BY t.id"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let mut rows = stmt.query(rusqlite::params_from_iter(id))?;
        let now = crate::state_machine::now_epoch_ms();
        let mut tasks = Vec::new();
        while let Some(row) = rows.next()? {
            let mut task = crate::inbox::task_from_row(row)?;
            task.conflict = row
                .get::<_, Option<String>>(6)?
                .map(|raw| serde_json::from_str(&raw))
                .transpose()?;
            let due: i64 = row.get("retry_due")?;
            if due > now {
                task.retry_after_ms = Some(due);
                let own_due: Option<i64> = row.get("own_due")?;
                let agent_class: Option<String> = row.get("agent_class")?;
                if own_due == Some(due) || agent_class.is_none() {
                    task.retry_error_class = row.get("own_class")?;
                    task.retry_reason = row
                        .get::<_, Option<String>>("own_reason")?
                        .as_deref()
                        .map(crate::retry::short_reason);
                } else {
                    task.retry_error_class = agent_class;
                    task.retry_reason = row.get("agent_reason")?;
                }
                task.auto_retries_used = Some(row.get("retries_used")?);
                task.auto_retries_max = Some(self.effective_retry_policy(task.id)?.max_retries);
            }
            task.remote_worker = Inbox::latest_remote_attempt_in(&self.conn, task.id)?;
            tasks.push(task);
        }
        Ok(tasks)
    }

    pub fn project_run_metadata(&self) -> Result<ProjectRunMetadata> {
        use crate::inbox::has_table;
        let tx = self.conn.unchecked_transaction()?;
        let created_at: Option<String> = if has_table(&tx, "qiao_run_meta")? {
            tx.query_row(
                "SELECT created_at FROM qiao_run_meta WHERE singleton=1",
                [],
                |r| r.get(0),
            )
            .optional()?
        } else {
            None
        };
        let (first, last): (Option<String>, Option<String>) = if has_table(&tx, "qiao_events")? {
            tx.query_row(
                "SELECT MIN(timestamp),MAX(timestamp) FROM qiao_events",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?
        } else {
            (None, None)
        };
        let tool_activity: Option<String> = if has_table(&tx, "qiao_activity")? {
            tx.query_row("SELECT MAX(timestamp) FROM qiao_activity", [], |r| r.get(0))?
        } else {
            None
        };
        let heartbeat: Option<String> =
            if has_table(&tx, "qiao_claim_leases")? {
                tx.query_row(
                "SELECT strftime('%Y-%m-%dT%H:%M:%fZ', MAX(heartbeat_at_ms)/1000.0, 'unixepoch')
                 FROM qiao_claim_leases", [], |r| r.get(0))?
            } else {
                None
            };
        let created_at = created_at.or(first);
        let latest_activity = last
            .max(tool_activity)
            .max(heartbeat)
            .max(created_at.clone());
        let summary = stored_request_summary(&tx)?;
        let approved = self.approval()?.is_some();
        tx.commit()?;
        Ok(ProjectRunMetadata {
            created_at,
            latest_activity,
            request_summary: summary,
            approved,
        })
    }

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

        let offers: HashSet<i64> = crate::inbox::local_offers(&tx)?
            .into_iter()
            .map(|(id, _, _)| id)
            .collect();
        let excluded = crate::node_placement::locally_excluded(&tx)?;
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

            let local = if has_contracts {
                crate::state_machine::service_uses_local_worker(&tx, &agent)?
            } else {
                matches!(agent.as_str(), "codex" | "claude" | "integrator")
            };
            let next_for_role = !cancelled
                && task_status == "queued"
                && waiting_on.is_empty()
                && !awaiting_model
                && if local {
                    offers.contains(&id)
                } else {
                    !excluded.contains(&id) && assigned_next.insert(agent.clone())
                };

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
        let review_gate_passed = self.review_gate_passed()?;
        let agent_cooldowns = self.agent_cooldowns()?;
        let next_retry_at_ms = self.retry_wakeup_ms()?;
        let can_enqueue = status != "cancelled"
            && project.is_none()
            && edges.is_empty()
            && !self.has_pipeline()?;
        let can_continue_conversation = status != "cancelled"
            && project.is_none()
            && crate::conversation::latest_text_turn(&tx)?.is_some();
        let pending_questions = self.pending_questions()?;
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
            can_continue_conversation,
            review_gate_passed,
            next_retry_at_ms,
            agent_cooldowns,
            pending_questions,
        })
    }

    /// The original AGY-only receipt query.
    pub fn coding_status(&self, id: i64, attempt: u32, token: &str) -> Result<CodingStatus> {
        self.coding_status_for("agy", id, attempt, token)
    }

    /// Shows the current direct MCP coding attempt and its downstream builtin checks, not approval.
    /// A retired lease can still read its current attempt after delivery or cancellation.
    pub fn coding_status_for(
        &self,
        agent: &str,
        id: i64,
        attempt: u32,
        token: &str,
    ) -> Result<CodingStatus> {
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
            &format!("SELECT t.id, l.attempt, t.status, CASE WHEN t.status='completed' THEN t.result END
             FROM inbox_tasks t JOIN qiao_claim_leases l ON l.task_id=t.id
             WHERE t.id=?1 AND l.attempt=?2 AND l.token_hash=?3
               AND l.attempt=(SELECT COUNT(*)+1 FROM qiao_attempts a WHERE a.task_id=t.id)
               AND t.agent=?4 AND l.executor_service=t.agent AND {}
               AND NOT EXISTS(SELECT 1 FROM qiao_idempotency_keys k
                              WHERE k.claim_seq_ref=l.claim_seq AND k.op_kind IN ('claim','takeover'))", crate::inbox::managed_code_predicate(&tx)?),
            params![id, attempt, crate::crypto::sha256_hex(token.as_bytes()), agent],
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
        let pending_guidance = if task.2 == "claimed" && !cancelled {
            crate::operator_steering::pending_for_status(&tx, id, token)?
        } else {
            Vec::new()
        };
        tx.commit()?;

        let coding = self.coding_baseline(&project)?;
        let task = CodingAttemptStatus::from_row(task, &coding, cancelled)?;
        if let Some(commit) = &task.commit {
            ensure!(
                crate::frozen_git::ancestor(coding.git_root()?, &coding.base, commit)?,
                "coding candidate does not descend from the pinned baseline"
            );
        }
        let integrations = integrations
            .into_iter()
            .map(|row| {
                let project = self.attempt_project(&project, row.0, row.1)?;
                let mut check = CodingAttemptStatus::from_row(row, &project, cancelled)?;
                if check.status == "failed"
                    && let Some(log) = self.check_log_attempt(check.id, check.attempt)?.log
                    && let Ok(contents) = crate::snapshot_read::read_bound_check_log(&project, &log)
                {
                    // The bound file's first line is the private identity nonce.
                    let body = contents.split_once('\n').map_or("", |(_, body)| body);
                    let body = if body.starts_with("Command ") {
                        body.split_once('\n').map_or("", |(_, output)| output)
                    } else {
                        body
                    };
                    let tail = qiao_protocol::redaction::diagnostic_tail(body, 4096);
                    check.check_log_tail = (!tail.is_empty()).then_some(tail);
                }
                if let Some(commit) = &check.commit {
                    // A graph dependency alone does not prove this exact revision was tested.
                    let included = match &task.commit {
                        Some(code) => crate::frozen_git::ancestor(
                            project.git_root()?,
                            code,
                            &self.inclusion_commit(check.id, commit)?,
                        )?,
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
        Ok(CodingStatus {
            task,
            integrations,
            pending_guidance,
            pending_coordination_requests: Vec::new(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_only_v5_task_retry_does_not_require_a_cooldown_table() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("run.sqlite");
        let mut db = Inbox::open(&path)?;
        let flow = serde_json::from_value(serde_json::json!({"nodes":[
            {"id":"report","agent":"codex","role":"report","instruction":"report"}
        ]}))?;
        let id = db.submit_pipeline(&flow, "report", None)?["report"];
        let claim = db.claim("codex")?.unwrap();
        db.fail_transient(
            id,
            claim.token.as_deref().unwrap(),
            "connection reset by peer",
            crate::pipeline::TransientClass::TransientNetwork,
        )?;
        let due = crate::state_machine::now_epoch_ms() + 60_000;
        // The original v5 auto-retry table had exactly four columns.
        db.conn.execute_batch(
            "DROP TABLE qiao_auto_retries;
            CREATE TABLE qiao_auto_retries(task_id INTEGER,failed_attempt INTEGER,error_class TEXT,
                ready_at_ms INTEGER,PRIMARY KEY(task_id,failed_attempt))",
        )?;
        db.conn.execute(
            "INSERT INTO qiao_auto_retries VALUES(?1,1,'transient_network',?2)",
            params![id, due],
        )?;
        drop(db);
        let reader = Inbox::open_read_only(&path)?;
        let snapshot = serde_json::to_value(reader.snapshot()?)?;
        assert_eq!(snapshot["next_retry_at_ms"], due);
        let task = &snapshot["tasks"][0];
        assert_eq!(task["retry_after_ms"], due);
        assert_eq!(task["retry_error_class"], "transient_network");
        assert_eq!(task["retry_reason"], "connection reset by peer");
        assert_eq!(task["auto_retries_used"], 1);
        assert_eq!(
            task["auto_retries_max"],
            crate::pipeline::DEFAULT_TRANSIENT_MAX_RETRIES
        );
        assert!(snapshot.get("agent_cooldowns").is_none());
        assert!(!crate::inbox::has_table(
            &reader.conn,
            "qiao_agent_cooldowns"
        )?);
        Ok(())
    }

    #[test]
    fn legacy_project_summary_reads_only_the_original_request() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("run.sqlite");
        let mut db = Inbox::open(&path)?;
        let flow = serde_json::from_value(serde_json::json!({"nodes":[
            {"id":"plan","agent":"agy","instruction":"Plan\n\nUser request\nprivate node directions"}
        ]}))?;
        db.submit_pipeline(&flow, "用户目标\nBearer private-token", None)?;
        let meta = db.project_run_metadata()?;
        db.conn.execute_batch("DROP TABLE qiao_request_summary")?;
        let legacy = Inbox::open_read_only(&path)?.project_run_metadata()?;
        assert_eq!(meta.request_summary, legacy.request_summary);
        assert_eq!(
            legacy.request_summary.as_deref(),
            Some("用户目标 Bearer [REDACTED:bearer_token]")
        );
        assert!(legacy.created_at.is_some() && legacy.latest_activity >= legacy.created_at);
        Ok(())
    }
}
