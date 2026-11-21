use crate::{
    inbox::{validate_agent, validate_text},
    pipeline::with_inputs,
};
use anyhow::{Result, anyhow, ensure};
use rusqlite::{OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Dispatch {
    pub agents: Vec<String>,
    pub max_tasks: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    summary: String,
    tasks: Vec<Assignment>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Assignment {
    agent: String,
    instruction: String,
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
             Return 1–{} tasks. Choose each role from [{}]. Workers receive the summary, the user request and their own assignment.",
            self.max_tasks,
            self.agents.join(", ")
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

/// Expand only a live claim under the same write lock as its completion.
pub(crate) fn expand(tx: &Transaction<'_>, id: i64, token: &str, result: &str) -> Result<()> {
    let config: Option<(String, String)> = tx
        .query_row(
            "SELECT d.config,d.request FROM qiao_dispatch d JOIN inbox_tasks t ON t.id=d.task_id
             WHERE t.id=?1 AND t.status='claimed' AND t.token=?2 AND d.summary IS NULL",
            params![id, token],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((config, request)) = config else {
        return Ok(());
    };
    let dispatch: Dispatch = serde_json::from_str(&config)?;
    let plan: Plan = serde_json::from_str(result).map_err(|err| {
        anyhow!(
            "invalid dispatch result (expected summary and tasks with agent and instruction): {err}"
        )
    })?;
    validate_text(&plan.summary, "dispatch summary")?;
    ensure!(
        (1..=dispatch.max_tasks).contains(&plan.tasks.len()),
        "dispatch requires 1–{} tasks",
        dispatch.max_tasks
    );
    // Capture original successors before adding edges back to the planner.
    let successors = tx
        .prepare("SELECT child_id FROM qiao_deps WHERE parent_id=?1")?
        .query_map([id], |r| r.get::<_, i64>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    tx.execute(
        "UPDATE qiao_dispatch SET summary=?2 WHERE task_id=?1",
        params![id, plan.summary],
    )?;
    for assignment in plan.tasks {
        validate_agent(&assignment.agent)?;
        ensure!(
            dispatch.agents.contains(&assignment.agent),
            "role {} is not permitted by this dispatch planner",
            assignment.agent
        );
        validate_text(&assignment.instruction, "dispatched instruction")?;
        let instruction = format!("{}\n\nUser request\n{}", assignment.instruction, request);
        validate_text(&instruction, "combined dispatched instruction")?;
        tx.execute(
            "INSERT INTO inbox_tasks(agent,instruction) VALUES (?1,?2)",
            params![assignment.agent, instruction],
        )?;
        let worker = tx.last_insert_rowid();
        tx.execute(
            "INSERT INTO qiao_deps(parent_id,child_id) VALUES (?1,?2)",
            [id, worker],
        )?;
        with_inputs(tx, worker, &instruction)?;
        for successor in &successors {
            tx.execute(
                "INSERT INTO qiao_deps(parent_id,child_id) VALUES (?1,?2)",
                [worker, *successor],
            )?;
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
        for role in ["codex", "claude", "integrator"] {
            let mut flow = template();
            flow["nodes"][0]["agent"] = json!(role);
            assert!(valid(flow).is_err());
        }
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
        assert!(valid(flow.clone()).is_err());
        flow["nodes"][0]["dispatch"]["agents"] = json!(["codex", "claude"]);
        valid(flow)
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
