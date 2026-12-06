use crate::{
    Inbox,
    contracts::{RequiredOutput, TaskRole, TransportKind, infer_role_and_output},
    inbox::{validate_agent, validate_text},
    pipeline::{InputTooLarge, append_inputs},
};
use anyhow::{Context, Result, ensure};
use rusqlite::{OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Dispatch {
    pub agents: Vec<String>,
    pub max_tasks: usize,
    #[serde(default)]
    pub worker_allow_takeover: bool,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DispatchPlan {
    pub summary: String,
    pub tasks: Vec<DispatchTask>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DispatchTask {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<TaskRole>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    pub id: Option<String>,
    pub agent: String,
    pub instruction: String,
    #[serde(default)]
    pub needs: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub expected_write_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_write_paths: Vec<String>,
    #[serde(skip_deserializing)]
    pub stage: usize,
    #[serde(skip_deserializing)]
    pub task_id: Option<i64>,
}

impl DispatchTask {
    fn worker_prompt(&self, request: &str) -> String {
        format!("{}\n\nUser request\n{}", self.instruction, request)
    }
}

impl DispatchPlan {
    fn parse(result: &str, dispatch: &Dispatch) -> Result<Self> {
        validate_text(result, "result")?;
        let mut plan: Self = serde_json::from_str(result).context(
            "invalid dispatch result (expected summary and tasks with agent and instruction)",
        )?;
        validate_text(&plan.summary, "dispatch summary")?;
        ensure!(
            (1..=dispatch.max_tasks).contains(&plan.tasks.len()),
            "dispatch requires 1–{} tasks",
            dispatch.max_tasks
        );
        let mut names = HashMap::new();
        for (index, task) in plan.tasks.iter().enumerate() {
            validate_agent(&task.agent)?;
            ensure!(
                dispatch.agents.contains(&task.agent),
                "role {} is not permitted by this dispatch planner",
                task.agent
            );
            validate_text(&task.instruction, "dispatched instruction")?;
            if let Some(name) = &task.id {
                validate_agent(name).context("dispatch task id")?;
                ensure!(
                    names.insert(name.clone(), index).is_none(),
                    "duplicate dispatch task id {name}"
                );
            }
        }
        for task in &plan.tasks {
            let mut seen = HashSet::new();
            for need in &task.needs {
                ensure!(
                    names.contains_key(need),
                    "unknown dispatch dependency {need}"
                );
                ensure!(
                    task.id.as_ref() != Some(need),
                    "dispatch task {need} depends on itself"
                );
                ensure!(seen.insert(need), "duplicate dispatch dependency {need}");
            }
        }
        let mut remaining = plan.tasks.len();
        let mut stage = 1;
        let mut stages = vec![0; remaining];
        while remaining > 0 {
            let before = remaining;
            for (index, task) in plan.tasks.iter().enumerate() {
                if stages[index] == 0
                    && task
                        .needs
                        .iter()
                        .all(|name| (1..stage).contains(&stages[names[name]]))
                {
                    stages[index] = stage;
                    remaining -= 1;
                }
            }
            ensure!(
                remaining < before,
                "dispatch plan contains a dependency cycle"
            );
            stage += 1;
        }
        for (task, stage) in plan.tasks.iter_mut().zip(stages) {
            task.stage = stage;
        }
        Ok(plan)
    }
}

impl Dispatch {
    pub(crate) fn validate(&self, available: usize) -> Result<()> {
        ensure!(
            (1..=available).contains(&self.max_tasks),
            "dispatch max_tasks must be positive and fit within the pipeline's 64-node limit"
        );
        ensure!(
            !self.agents.is_empty(),
            "dispatch requires at least one allowed role"
        );
        let mut seen = HashSet::new();
        for role in &self.agents {
            validate_agent(role)?;
            ensure!(role != "integrator", "integrator cannot be dispatched");
            ensure!(seen.insert(role), "duplicate dispatch role {role}");
        }
        Ok(())
    }

    pub(crate) fn instructions(&self) -> String {
        format!(
            "\n\nDispatch result contract\nReturn one JSON object as the result string: \
             {{\"summary\":\"shared context\",\"tasks\":[{{\"agent\":\"<role>\",\"instruction\":\"specific assignment\"}}]}}. \
             Return 1–{} tasks. Choose each agent from [{}]. Optional role, model, reasoning_effort, expected_write_paths and allowed_write_paths must be valid for that agent. Use role code for MCP coding; workers feeding an integrator must produce Git candidates. Give a task an optional unique id and add needs:[\"id\"] to any task that depends on it. \
             References can point forward or backward in this plan. Independent tasks can run concurrently. \
             Workers receive the summary, the user request, their own assignment and the results of their direct dependencies.\n{}",
            self.max_tasks,
            self.agents.join(", "),
            crate::PLANNING_QUESTION_GUIDANCE
        )
    }

    pub(crate) fn store(&self, tx: &Transaction<'_>, id: i64, request: &str) -> Result<()> {
        tx.execute(
            "INSERT INTO qiao_dispatch(task_id,config,request) VALUES (?1,?2,?3)",
            params![id, serde_json::to_string(self)?, request],
        )?;
        Ok(())
    }
}

pub(crate) fn migrate(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch(
        "CREATE TABLE qiao_dispatch (
            task_id INTEGER PRIMARY KEY REFERENCES inbox_tasks(id),
            config TEXT NOT NULL, request TEXT NOT NULL, summary TEXT
        );
        CREATE TRIGGER qiao_dispatch_completion BEFORE UPDATE OF status ON inbox_tasks
        WHEN NEW.status='completed' AND EXISTS (
            SELECT 1 FROM qiao_dispatch WHERE task_id=NEW.id AND summary IS NULL
        ) BEGIN
            SELECT RAISE(ABORT,'dispatch planner requires a worker that supports runtime dispatch');
        END;
        CREATE TRIGGER qiao_dispatch_claim BEFORE UPDATE OF status ON inbox_tasks
        WHEN OLD.status='queued' AND NEW.status IN ('claimed','failed')
             AND substr(NEW.token,1,1) IS NOT 'D' AND EXISTS (
                 SELECT 1 FROM qiao_deps d JOIN qiao_dispatch plan ON plan.task_id=d.parent_id
                 WHERE d.child_id=NEW.id
             ) BEGIN
            SELECT RAISE(ABORT,'worker must support dispatch summary handoffs');
        END;",
    )?;
    Ok(())
}

struct Planner {
    agent: String,
    config: Dispatch,
    request: String,
}

impl Planner {
    fn live(tx: &Transaction<'_>, id: i64, token: &str) -> Result<Option<Self>> {
        let row = tx.query_row(
            "SELECT t.agent,d.config,d.request FROM qiao_dispatch d JOIN inbox_tasks t ON t.id=d.task_id
             WHERE t.id=?1 AND t.status='claimed' AND t.token=?2 AND d.summary IS NULL",
            params![id, token], |r| Ok((r.get::<_,String>(0)?, r.get::<_,String>(1)?, r.get::<_,String>(2)?)),
        ).optional()?;
        row.map(|(agent, config, request)| {
            Ok(Self {
                agent,
                config: serde_json::from_str(&config)?,
                request,
            })
        })
        .transpose()
    }

    fn prepare(&self, tx: &Transaction, id: i64, result: &str) -> Result<DispatchPlan> {
        let mut plan = DispatchPlan::parse(result, &self.config)?;
        let defaults: (Option<String>, Option<String>) = if crate::inbox::has_table(
            tx,
            "qiao_pipeline_template",
        )? {
            tx.query_row("SELECT json_extract(body,'$.default_model'),json_extract(body,'$.default_effort') FROM qiao_pipeline_template", [], |r| Ok((r.get(0)?, r.get(1)?)))?
        } else {
            (None, None)
        };
        // Future worker results are size-checked at claim time. The planner's
        // known handoff, including JSON escaping, must already fit at publication.
        let handoff = serde_json::json!({"task_id":id,"agent":self.agent,"result":plan.summary});
        let added_bytes = append_inputs("", [Ok(handoff)])?.len();
        let contracts = crate::inbox::has_task_contracts(tx)?;
        let feeds_integrator: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM qiao_deps d JOIN inbox_tasks t ON t.id=d.child_id
                WHERE d.parent_id=?1 AND t.agent='integrator')",
            [id],
            |r| r.get(0),
        )?;
        for task in &mut plan.tasks {
            if contracts {
                // Migrated planners may predate registration of their future workers.
                let registered: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM qiao_run_services WHERE service_id=?1)",
                    [&task.agent],
                    |r| r.get(0),
                )?;
                let svc = if registered {
                    crate::state_machine::load_registered_service_and_latest_grant(tx, &task.agent)?
                        .0
                } else {
                    crate::contracts::resolve_service_or_external_default(
                        &task.agent,
                        &crate::contracts::builtin_services(),
                    )?
                };
                let (role, output) = infer_role_and_output(&svc, task.role, false)?;
                crate::write_scope::validate_node_scopes(
                    &task.expected_write_paths,
                    &task.allowed_write_paths,
                    role,
                )?;
                ensure!(
                    svc.default_grant.allowed_stage_roles.contains(&role),
                    "role {role:?} is not authorized for {}",
                    svc.id
                );
                ensure!(
                    !feeds_integrator || output == RequiredOutput::GitCandidate,
                    "integrator requires coding workers"
                );
                if output == RequiredOutput::GitCandidate
                    && svc.adapter.transport == TransportKind::McpStdio
                {
                    ensure!(
                        crate::state_machine::load_task_contract(tx, id)?
                            .origin_base_commit_oid
                            .is_some(),
                        "MCP coding requires a pinned Git project"
                    );
                }
                if svc.adapter.transport == TransportKind::NativeCli {
                    if task.model.is_none() {
                        task.model.clone_from(&defaults.0);
                    }
                    if task.reasoning_effort.is_none() {
                        task.reasoning_effort.clone_from(&defaults.1);
                    }
                }
                crate::pipeline::validate_worker_choices(
                    &svc,
                    task.model.as_deref(),
                    task.reasoning_effort.as_deref(),
                )?;
            }
            let instruction = task.worker_prompt(&self.request);
            validate_text(&instruction, "combined dispatched instruction")?;
            if instruction.len() + added_bytes > 1024 * 1024 {
                return Err(InputTooLarge.into());
            }
        }
        Ok(plan)
    }
}

impl Inbox {
    /// Validate a draft against this role's current planner receipt without publishing work.
    pub fn preview_dispatch(
        &self,
        task: i64,
        agent: &str,
        token: &str,
        result: &str,
    ) -> Result<DispatchPlan> {
        let tx = self.conn.unchecked_transaction()?;
        let planner = Planner::live(&tx, task, token)?
            .filter(|p| p.agent == agent)
            .context("no active dispatch claim matches the task, role and receipt")?;
        let plan = planner.prepare(&tx, task, result)?;
        tx.commit()?;
        Ok(plan)
    }

    /// Old executors persisted the accepted plan without explicit worker bindings.
    pub fn dispatch_plan(&self, task: i64) -> Result<Option<DispatchPlan>> {
        ensure!(task > 0, "task id must be positive");
        let tx = self.conn.unchecked_transaction()?;
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM inbox_tasks WHERE id=?1)",
            [task],
            |r| r.get(0),
        )?;
        ensure!(exists, "unknown task id");
        let (dispatch, bindings): (bool, bool) = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='qiao_dispatch'),
                    EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='qiao_dispatch_workers')",
            [], |r| Ok((r.get(0)?, r.get(1)?))
        )?;
        if !dispatch {
            return Ok(None);
        }
        let accepted = tx
            .query_row(
                "SELECT d.config,t.result FROM qiao_dispatch d JOIN inbox_tasks t ON t.id=d.task_id
             WHERE t.id=?1 AND t.status='completed' AND d.summary IS NOT NULL",
                [task],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?;
        let Some((config, result)) = accepted else {
            return Ok(None);
        };
        let mut plan = DispatchPlan::parse(&result, &serde_json::from_str(&config)?)?;
        if bindings {
            let mut stmt = tx.prepare("SELECT position,worker FROM qiao_dispatch_workers WHERE planner=?1 ORDER BY position")?;
            let mut bound = 0;
            let mut rows = stmt.query([task])?;
            while let Some(r) = rows.next()? {
                ensure!(
                    r.get::<_, usize>(0)? == bound && bound < plan.tasks.len(),
                    "invalid dispatch binding"
                );
                plan.tasks[bound].task_id = Some(r.get(1)?);
                bound += 1;
            }
            ensure!(bound == plan.tasks.len(), "incomplete dispatch bindings");
        }
        tx.commit()?;
        Ok(Some(plan))
    }
}

/// Expand only a live claim under the same write lock as its completion.
pub(crate) fn expand(tx: &Transaction<'_>, id: i64, token: &str, result: &str) -> Result<()> {
    let Some(planner) = Planner::live(tx, id, token)? else {
        return Ok(());
    };
    let plan = planner.prepare(tx, id, result)?;
    // Capture original successors before adding edges back to the planner.
    let successors = tx
        .prepare("SELECT child_id FROM qiao_deps WHERE parent_id=?1")?
        .query_map([id], |r| r.get::<_, i64>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    tx.execute(
        "UPDATE qiao_dispatch SET summary=?2 WHERE task_id=?1",
        params![id, plan.summary],
    )?;
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS qiao_dispatch_workers (
             planner INTEGER NOT NULL REFERENCES qiao_dispatch(task_id),
             position INTEGER NOT NULL,
             worker INTEGER NOT NULL UNIQUE REFERENCES inbox_tasks(id),
             PRIMARY KEY(planner,position)
         )",
    )?;
    let has_contracts: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='qiao_task_contracts')",
        [],
        |r| r.get(0),
    )?;
    let origin_base: Option<String> = if has_contracts {
        tx.query_row(
            "SELECT origin_base_commit_oid FROM qiao_task_contracts WHERE task_id=?1",
            [id],
            |r| r.get(0),
        )
        .optional()?
        .flatten()
    } else {
        None
    };
    let mut workers = Vec::with_capacity(plan.tasks.len());
    let mut named = HashMap::new();
    for (index, task) in plan.tasks.iter().enumerate() {
        tx.execute(
            "INSERT INTO inbox_tasks(agent,instruction) VALUES (?1,?2)",
            params![task.agent, task.worker_prompt(&planner.request)],
        )?;
        let worker = tx.last_insert_rowid();
        crate::node_placement::inherit_pool(tx, id, worker)?;
        crate::write_scope::store_in_tx(
            tx,
            worker,
            &task.expected_write_paths,
            &task.allowed_write_paths,
        )?;
        if has_contracts {
            crate::state_machine::ensure_default_service_and_contract_in_tx(
                tx,
                worker,
                task.id.as_deref(),
                &task.agent,
                task.role,
                false,
                planner.config.worker_allow_takeover,
                origin_base.as_deref(),
            )?;
            let (svc, _, _) =
                crate::state_machine::load_registered_service_and_latest_grant(tx, &task.agent)?;
            if let Some(model) = task
                .model
                .as_deref()
                .or_else(|| svc.adapter.default_requested_model())
            {
                crate::models::write_choice(tx, worker, 1, Some(model))?;
            }
            if let Some(effort) = task.reasoning_effort.as_deref() {
                crate::models::write_reasoning_effort(tx, worker, 1, Some(effort))?;
            }
        }
        workers.push(worker);
        if let Some(name) = &task.id {
            named.insert(name, worker);
        }
        tx.execute(
            "INSERT INTO qiao_dispatch_workers(planner,position,worker) VALUES (?1,?2,?3)",
            params![id, index, worker],
        )?;
    }
    let mut edge = tx.prepare("INSERT INTO qiao_deps(parent_id,child_id) VALUES (?1,?2)")?;
    for (task, worker) in plan.tasks.iter().zip(workers) {
        edge.execute([id, worker])?;
        for parent in &task.needs {
            edge.execute([named[parent], worker])?;
        }
        for successor in &successors {
            edge.execute([worker, *successor])?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Inbox, pipeline::Pipeline};
    use serde_json::{Value, json};

    const V2_SCHEMA: &str =
        "DROP TRIGGER qiao_dispatch_completion; DROP TRIGGER qiao_dispatch_claim;
        DROP TABLE qiao_dispatch; PRAGMA user_version=2";

    fn template() -> Value {
        json!({"nodes":[
            {"id":"plan","agent":"agy","instruction":"Divide work","dispatch":{"agents":["writer"],"max_tasks":2}},
            {"id":"join","agent":"review","instruction":"Review","needs":["plan"]},
            {"id":"notify","agent":"report","instruction":"Report","needs":["plan"]}
        ]})
    }

    fn result() -> String {
        json!({"summary":"shared rationale","tasks":[
            {"agent":"writer","instruction":"assignment-A"},
            {"agent":"writer","instruction":"assignment-B"}
        ]})
        .to_string()
    }

    #[test]
    fn authorizes_expansion_only_for_bounded_root_planners() -> Result<()> {
        let valid =
            |value: Value| -> Result<()> { serde_json::from_value::<Pipeline>(value)?.validate() };
        for (field, value) in [
            ("max_tasks", json!(0)),
            ("max_tasks", json!(62)),
            ("agents", json!([])),
            ("agents", json!(["wrong role"])),
            ("agents", json!(["integrator"])),
            ("agents", json!(["writer", "writer"])),
            ("other", json!(true)),
        ] {
            let mut flow = template();
            flow["nodes"][0]["dispatch"][field] = value;
            assert!(valid(flow).is_err());
        }
        let mut builtin_check = template();
        builtin_check["nodes"][0]["agent"] = json!("integrator");
        assert!(valid(builtin_check).is_err());
        let mut leaf = template();
        leaf["nodes"].as_array_mut().unwrap().truncate(1);
        assert!(valid(leaf).is_err());
        let mut nonroot = template();
        nonroot["nodes"][2]["needs"] = json!([]);
        nonroot["nodes"][0]["needs"] = json!(["notify"]);
        assert!(valid(nonroot).is_err());
        let mut two = template();
        let mut planner = two["nodes"][0].clone();
        planner["id"] = json!("another");
        two["nodes"].as_array_mut().unwrap().push(planner);
        two["nodes"][1]["needs"] = json!(["plan", "another"]);
        assert!(valid(two).is_err());
        let mut flow = template();
        assert!(!serde_json::from_value::<Pipeline>(flow.clone())?.requires_project());
        flow["nodes"][0]["dispatch"]["agents"] = json!(["codex", "writer"]);
        assert!(serde_json::from_value::<Pipeline>(flow.clone())?.requires_project());
        flow["nodes"][1]["agent"] = json!("integrator");
        valid(flow.clone())?; // The MCP writer can be assigned an explicit code role.
        flow["nodes"][0]["dispatch"]["agents"] = json!(["codex", "chatgpt-web"]);
        assert!(valid(flow.clone()).is_err());
        flow["nodes"][0]["dispatch"]["agents"] = json!(["codex", "claude"]);
        valid(flow)
    }

    #[test]
    fn every_native_agent_can_plan_code_and_report() -> Result<()> {
        use crate::activity::{ActivityKind, Observation, TokenUsage};
        use crate::contracts::{NATIVE_AGENT_IDS, RequiredOutput};

        for agent in NATIVE_AGENT_IDS {
            let tmp = tempfile::tempdir()?;
            let path = tmp.path().join("run.sqlite");
            let mut db = Inbox::open(&path)?;
            let graph = serde_json::from_value(json!({"nodes":[
                {"id":"plan","agent":agent,"instruction":"Plan","dispatch":{"agents":[agent],"max_tasks":1}},
                {"id":"report","agent":agent,"role":"report","instruction":"Summarize","needs":["plan"]}
            ]}))?;
            let ids = db.submit_pipeline(&graph, "feature", None)?;
            db.set_model_policy(true)?;
            assert!(db.ready_attempt(agent)?.is_none());
            db.select_model(ids["plan"], 1, Some("chosen-model"))?;
            let plan = db.claim_attempt(agent, ids["plan"], 1)?.unwrap();
            assert_eq!(
                db.task_contract(plan.id)?.required_output,
                RequiredOutput::DispatchPlan
            );
            let receipt = plan.token.unwrap();
            assert_eq!(
                db.claimed_model(plan.id, &receipt)?.as_deref(),
                Some("chosen-model")
            );
            assert!(db.claim("agy")?.is_none());
            db.record_activity(
                plan.id,
                &receipt,
                &Observation {
                    kind: ActivityKind::TurnCompleted,
                    tool_name: None,
                    detail: None,
                    usage: Some(TokenUsage {
                        output_tokens: Some(4),
                        ..Default::default()
                    }),
                },
            )?;
            assert!(db.finish(plan.id, &receipt, "plain text").is_err());
            let result = json!({"summary":"shared plan","tasks":[{"agent":agent,"instruction":"Implement it"}]});
            db.finish(plan.id, &receipt, &result.to_string())?;
            let worker = db.dispatch_plan(plan.id)?.unwrap().tasks[0]
                .task_id
                .unwrap();
            assert_eq!(
                db.task_contract(worker)?.required_output,
                RequiredOutput::GitCandidate
            );
            db.select_model(worker, 1, None)?;
            let task = db.claim_attempt(agent, worker, 1)?.unwrap();
            assert!(task.instruction.contains("shared plan"));
            db.finish(worker, task.token.as_deref().unwrap(), "candidate")?;
            db.select_model(ids["report"], 1, None)?;
            let report = db.claim_attempt(agent, ids["report"], 1)?.unwrap();
            assert_eq!(
                db.task_contract(report.id)?.required_output,
                RequiredOutput::Text
            );
            db.finish(report.id, report.token.as_deref().unwrap(), "done")?;
            let usage = Inbox::open_read_only(&path)?.usage()?;
            assert_eq!(usage.agents.len(), 1);
            assert_eq!(usage.agents[0].agent, agent);
            assert_eq!(usage.agents[0].attempts, 3);
            assert_eq!(usage.agents[0].tokens.output_tokens, Some(4));
        }
        Ok(())
    }

    #[test]
    fn replayed_plan_fans_out_once_and_joins_all_workers_after_restart() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("db");
        let mut db = Inbox::open(&path)?;
        let ids = db.submit_pipeline(
            &serde_json::from_value(template())?,
            "operator request",
            None,
        )?;
        let planner = db.claim("agy")?.unwrap();
        assert!(planner.instruction.contains("1–2") && planner.instruction.contains("[writer]"));
        let token = planner.token.unwrap();
        let plan = result();
        let mut concurrent = Inbox::open(&path)?;
        std::thread::scope(|scope| -> Result<()> {
            let other = scope.spawn(|| concurrent.finish(planner.id, &token, &plan).map(|_| ()));
            db.finish(planner.id, &token, &plan)?;
            other.join().unwrap()
        })?;
        let mut db = Inbox::open(&path)?;
        let view = db.snapshot()?;
        assert_eq!((view.tasks.len(), view.edges.len()), (5, 8));
        let cursor = view.cursor;
        assert_eq!(
            db.finish(planner.id, &token, &plan)?.result.as_deref(),
            Some(plan.as_str())
        );
        assert_eq!(db.latest_event_seq()?, cursor);
        assert!(
            db.finish(planner.id, &token, &plan.replace("assignment-A", "other"))
                .is_err()
        );
        for (own, sibling) in [
            ("assignment-A", "assignment-B"),
            ("assignment-B", "assignment-A"),
        ] {
            assert!(db.claim("review")?.is_none() && db.claim("report")?.is_none());
            let worker = db.claim("writer")?.unwrap();
            assert_eq!(db.parents(worker.id)?[0].id, planner.id);
            for expected in [own, "operator request", "shared rationale"] {
                assert!(worker.instruction.contains(expected));
            }
            assert!(!worker.instruction.contains(sibling));
            db.finish(
                worker.id,
                &worker.token.unwrap(),
                &format!("finished {own}"),
            )?;
        }
        for (key, role) in [("join", "review"), ("notify", "report")] {
            let join = db.claim(role)?.unwrap();
            assert_eq!(join.id, ids[key]);
            for input in [
                "finished assignment-A",
                "finished assignment-B",
                "shared rationale",
            ] {
                assert!(join.instruction.contains(input));
            }
        }
        Ok(())
    }

    #[test]
    fn invalid_result_leaves_claim_graph_and_journal_intact() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let mut db = Inbox::open(&tmp.path().join("db"))?;
        let ids = db.submit_pipeline(&serde_json::from_value(template())?, "request", None)?;
        let planner = db.claim("agy")?.unwrap();
        let token = planner.token.unwrap();
        let cursor = db.latest_event_seq()?;
        let plan = result();
        for bad in ["broken".into(), plan.replace("shared rationale"," "),
            plan.replace("\"tasks\":[","\"tasks\":[],\"extra\":["),
            plan.replace("assignment-B"," "), plan.replace("\"writer\"","\"codex\""),
            plan.replace("\"instruction\"","\"command\""),
            json!({"summary":"plan","tasks":[]}).to_string(),
            json!({"summary":"plan","tasks":vec![json!({"agent":"writer","instruction":"work"});3]}).to_string(),
        ] {
            assert!(db.finish(planner.id, &token, &bad).is_err());
            assert_eq!(db.latest_event_seq()?, cursor);
            assert_eq!(db.snapshot()?.tasks.len(), 3);
            assert_eq!(db.get(planner.id)?.status, "claimed");
            assert!(db.claim("writer")?.is_none());
        }
        db.fail(planner.id, &token, "could not plan")?;
        assert_eq!(db.get(ids["join"])?.status, "blocked");
        db.retry(planner.id, false)?;
        let new = db.claim("agy")?.unwrap().token.unwrap();
        assert!(db.finish(planner.id, &token, &plan).is_err());
        db.cancel_run()?;
        assert!(db.finish(planner.id, &new, &plan).is_err());
        assert_eq!(db.list()?.len(), 3);
        Ok(())
    }

    #[test]
    fn a_retried_planner_can_correct_an_oversize_handoff_with_the_same_receipt() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let mut db = Inbox::open(&tmp.path().join("db"))?;
        let request = "r".repeat(600_000);
        db.submit_pipeline(&serde_json::from_value(template())?, &request, None)?;
        let planner = db.claim("agy")?.unwrap();
        db.fail(
            planner.id,
            &planner.token.unwrap(),
            "temporarily unavailable",
        )?;
        db.retry(planner.id, false)?;
        let token = db.claim("agy")?.unwrap().token.unwrap();
        let cursor = db.latest_event_seq()?;
        let oversized = json!({"summary":"s".repeat(500_000),
            "tasks":[{"agent":"writer","instruction":"work"}]})
        .to_string();
        let error = db.finish(planner.id, &token, &oversized).err().unwrap();
        assert!(error.is::<crate::pipeline::InputTooLarge>());
        assert_eq!(db.latest_event_seq()?, cursor);
        let result = result();
        db.finish(planner.id, &token, &result)?;
        let cursor = db.latest_event_seq()?;
        db.finish(planner.id, &token, &result)?;
        assert_eq!(db.latest_event_seq()?, cursor);
        assert_eq!(db.list()?.len(), 5);
        assert_eq!(db.attempt_number(planner.id)?, 2);
        Ok(())
    }

    #[test]
    fn legacy_writer_cannot_bypass_dispatch_or_hand_out_siblings_instructions() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("db");
        let db = Inbox::open(&path)?;
        db.conn.execute_batch(crate::models::V3_SCHEMA)?;
        db.conn.execute_batch(V2_SCHEMA)?;
        // This connection remains open through the migration, as a v2 MCP server could.
        let legacy = db.conn;
        let mut db = Inbox::open(&path)?;
        let mut flow = template();
        flow["nodes"].as_array_mut().unwrap().push(json!({
            "id":"independent","agent":"observer","instruction":"Read only"
        }));
        let ids = db.submit_pipeline(&serde_json::from_value(flow)?, "request", None)?;
        let token = "a".repeat(64);
        let claim_v2 = |id: i64| {
            legacy.execute(
                "UPDATE inbox_tasks SET status='claimed',token=?2 WHERE id=?1",
                params![id, token],
            )
        };
        let finish_v2 = |id: i64, token: &str, result: &str| {
            legacy.query_row(
                "UPDATE inbox_tasks SET status=?4,result=?3
                 WHERE id=?1 AND token=?2 AND (status='claimed' OR (status=?4 AND result=?3))
                 RETURNING id,agent,instruction,status,NULL,result",
                params![id, token, result, "completed"],
                crate::inbox::task_from_row,
            )
        };
        claim_v2(ids["independent"])?;
        assert_eq!(
            finish_v2(ids["independent"], &token, "observed")?.status,
            "completed"
        );
        let planner = ids["plan"];
        claim_v2(planner)?;
        let plan = result();
        let cursor = db.latest_event_seq()?;
        assert!(
            finish_v2(planner, &token, &plan)
                .err()
                .unwrap()
                .to_string()
                .contains("runtime dispatch")
        );
        assert!(db.finish(planner, &"0".repeat(64), &plan).is_err());
        let snapshot = db.snapshot()?;
        assert_eq!(
            (snapshot.cursor, snapshot.tasks.len(), snapshot.edges.len()),
            (cursor, 4, 2)
        );
        assert_eq!(db.get(planner)?.status, "claimed");
        db.finish(planner, &token, &plan)?;
        let workers: Vec<_> = db
            .list()?
            .into_iter()
            .filter(|t| t.agent == "writer")
            .collect();
        assert_eq!(workers.len(), 2);
        let before = db.latest_event_seq()?;
        assert!(
            claim_v2(workers[0].id)
                .unwrap_err()
                .to_string()
                .contains("summary handoffs")
        );
        assert!(
            legacy
                .execute(
                    "UPDATE inbox_tasks SET status='failed',result=?2 WHERE id=?1",
                    params![
                        workers[0].id,
                        "combined instruction and upstream results exceed 1 MiB"
                    ]
                )
                .is_err()
        );
        assert_eq!(db.latest_event_seq()?, before);
        assert!(db.claim("review")?.is_none());
        let a = db.claim("writer")?.unwrap();
        assert!(a.instruction.contains("assignment-A") && !a.instruction.contains("assignment-B"));
        db.finish(a.id, &a.token.unwrap(), &"r".repeat(1024 * 1024))?;
        let b = db.claim("writer")?.unwrap();
        db.finish(b.id, &b.token.unwrap(), "finished")?;
        assert!(claim_v2(ids["join"]).is_err());
        // A real v3 handoff can still report that the two worker results overflowed.
        assert!(db.claim("review")?.is_none());
        assert_eq!(db.get(ids["join"])?.status, "failed");
        Ok(())
    }

    #[test]
    fn schema_two_preserves_active_receipts_and_journal_on_upgrade() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("legacy");
        let db = Inbox::open(&path)?;
        let pending = db.enqueue("agy", "static planning")?;
        db.conn.execute_batch(crate::models::V3_SCHEMA)?;
        db.conn.execute_batch(V2_SCHEMA)?;
        let receipt = "b".repeat(64);
        db.conn.execute(
            "UPDATE inbox_tasks SET status='claimed',token=?2 WHERE id=?1",
            params![pending.id, receipt],
        )?;
        let cursor = db.latest_event_seq()?;
        drop(db);
        let reader = Inbox::open_read_only(&path)?;
        assert_eq!(reader.snapshot()?.cursor, cursor);
        assert_eq!(
            reader
                .conn
                .pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))?,
            2
        );
        let mut db = Inbox::open(&path)?;
        db.finish(pending.id, &receipt, "plain text")?;
        assert_eq!(reader.snapshot()?.cursor, cursor + 1);
        Ok(())
    }
}
