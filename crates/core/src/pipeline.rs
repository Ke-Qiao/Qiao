//! A pipeline is submitted as one transaction. The inbox uses its edges to
//! release a node only after all its direct parents have returned results.
pub use crate::dispatch::Dispatch;
use crate::inbox::{Inbox, Task, validate_agent, validate_text};
use anyhow::{Context, Result, ensure};
use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pipeline {
    pub nodes: Vec<Node>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Node {
    pub id: String,
    pub agent: String,
    pub instruction: String,
    #[serde(default)]
    pub needs: Vec<String>,
    pub dispatch: Option<Dispatch>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Project {
    pub root: PathBuf,
    pub base: String,
    pub branch: Option<String>,
}

#[derive(Debug)]
pub(crate) struct InputTooLarge;

impl std::fmt::Display for InputTooLarge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("combined instruction and upstream results exceed 1 MiB")
    }
}
impl std::error::Error for InputTooLarge {}

impl Pipeline {
    pub fn requires_project(&self) -> bool {
        self.nodes.iter().any(|node| {
            matches!(node.agent.as_str(), "codex" | "claude" | "integrator")
                || node
                    .dispatch
                    .as_ref()
                    .is_some_and(|dispatch| dispatch.agents.iter().any(|role| is_coding(role)))
        })
    }

    pub fn validate(&self) -> Result<()> {
        ensure!((1..=64).contains(&self.nodes.len()), "expected 1–64 nodes");
        let mut nodes = BTreeMap::new();
        let mut planner = None;
        for node in &self.nodes {
            validate_agent(&node.id).context("node id")?;
            validate_agent(&node.agent)?;
            validate_text(&node.instruction, "node instruction")?;
            ensure!(
                nodes.insert(node.id.as_str(), node).is_none(),
                "duplicate node {}",
                node.id
            );
            if let Some(dispatch) = &node.dispatch {
                ensure!(
                    planner.replace(&node.id).is_none(),
                    "only one dispatch planner is allowed"
                );
                ensure!(
                    node.needs.is_empty(),
                    "dispatch planner must be a root node"
                );
                ensure!(
                    !is_coding(&node.agent) && node.agent != "integrator",
                    "dispatch planner requires an external worker role"
                );
                dispatch.validate(64 - self.nodes.len())?;
            }
        }
        if let Some(planner) = planner {
            ensure!(
                self.nodes.iter().any(|n| n.needs.contains(planner)),
                "dispatch planner requires a downstream node"
            );
        }
        for node in &self.nodes {
            if node.agent == "integrator" {
                ensure!(
                    !node.needs.is_empty(),
                    "integrator {} requires coding parents",
                    node.id
                );
            }
            let mut parents = HashSet::new();
            for parent in &node.needs {
                let upstream = nodes
                    .get(parent.as_str())
                    .with_context(|| format!("unknown dependency {parent}"))?;
                ensure!(parents.insert(parent), "duplicate dependency {parent}");
                if node.agent == "integrator" {
                    ensure!(
                        is_coding(&upstream.agent)
                            || upstream.dispatch.as_ref().is_some_and(|dispatch| dispatch
                                .agents
                                .iter()
                                .all(|role| is_coding(role))),
                        "integrator {} requires coding parents or a dispatch planner restricted to coding roles; invalid parent {parent}",
                        node.id
                    );
                }
            }
        }
        let mut done = HashSet::new();
        while done.len() < nodes.len() {
            let previous = done.len();
            for node in &self.nodes {
                if node.needs.iter().all(|p| done.contains(p.as_str())) {
                    done.insert(node.id.as_str());
                }
            }
            ensure!(done.len() > previous, "pipeline contains a cycle");
        }
        Ok(())
    }
}

fn is_coding(role: &str) -> bool {
    matches!(role, "codex" | "claude")
}

impl Inbox {
    /// One database holds one pipeline. Re-submission cannot duplicate work.
    pub fn submit_pipeline(
        &mut self,
        flow: &Pipeline,
        request: &str,
        project: Option<&Project>,
    ) -> Result<BTreeMap<String, i64>> {
        flow.validate()?;
        validate_text(request, "request")?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let occupied: bool =
            tx.query_row("SELECT EXISTS(SELECT 1 FROM inbox_tasks)", [], |r| r.get(0))?;
        ensure!(!occupied, "choose a new run database for this pipeline");
        // The table also marks a frozen pipeline when no Git project was bound.
        tx.execute_batch(
            "CREATE TABLE qiao_project(root TEXT NOT NULL, base TEXT NOT NULL, branch TEXT)",
        )?;
        if let Some(project) = project {
            let root = project.root.to_str().context("non-UTF8 project path")?;
            tx.execute(
                "INSERT INTO qiao_project VALUES (?1,?2,?3)",
                params![root, project.base, project.branch],
            )?;
        }
        let mut ids = BTreeMap::new();
        for node in &flow.nodes {
            let mut prompt = format!(
                "Task [{}]\n{}\n\nUser request\n{}",
                node.id, node.instruction, request
            );
            if let Some(dispatch) = &node.dispatch {
                prompt.push_str(&dispatch.instructions());
            }
            validate_text(&prompt, "combined instruction")?;
            tx.execute(
                "INSERT INTO inbox_tasks(agent,instruction) VALUES (?1,?2)",
                params![node.agent, prompt],
            )?;
            let id = tx.last_insert_rowid();
            if let Some(dispatch) = &node.dispatch {
                dispatch.store(&tx, id, request)?;
            }
            ids.insert(node.id.clone(), id);
        }
        for node in &flow.nodes {
            for parent in &node.needs {
                tx.execute(
                    "INSERT INTO qiao_deps(child_id,parent_id) VALUES (?1,?2)",
                    params![ids[&node.id], ids[parent]],
                )?;
            }
        }
        tx.commit()?;
        Ok(ids)
    }

    pub(crate) fn has_pipeline(&self) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='qiao_project' AND type='table')",
            [],
            |r| r.get(0),
        )?)
    }

    pub fn project(&self) -> Result<Option<Project>> {
        if !self.has_pipeline()? {
            return Ok(None);
        }
        Ok(self
            .conn
            .query_row("SELECT root,base,branch FROM qiao_project", [], |r| {
                Ok(Project {
                    root: PathBuf::from(r.get::<_, String>(0)?),
                    base: r.get(1)?,
                    branch: r.get(2)?,
                })
            })
            .optional()?)
    }

    pub fn parents(&self, id: i64) -> Result<Vec<Task>> {
        let mut stmt = self
            .conn
            .prepare("SELECT parent_id FROM qiao_deps WHERE child_id=?1 ORDER BY parent_id")?;
        stmt.query_map([id], |r| r.get(0))?
            .map(|row| self.get(row?))
            .collect()
    }

    /// Includes code reached through reports or joins, once per task. Sorting
    /// by longest distance puts a dependency before every task that uses it.
    pub fn coding_ancestors(&self, id: i64) -> Result<Vec<Task>> {
        let mut stmt=self.conn.prepare(
            "WITH RECURSIVE upstream(id,depth) AS (
                 SELECT parent_id,1 FROM qiao_deps WHERE child_id=?1
                 UNION SELECT d.parent_id,u.depth+1 FROM qiao_deps d JOIN upstream u ON d.child_id=u.id WHERE u.depth<64
             ), ranked AS (SELECT id,MAX(depth) AS depth FROM upstream GROUP BY id)
             SELECT t.id,t.agent,t.instruction,t.status,NULL,t.result
             FROM ranked r JOIN inbox_tasks t ON t.id=r.id
             WHERE t.status='completed' AND t.agent IN ('codex','claude')
             ORDER BY r.depth DESC,t.id"
        )?;
        Ok(stmt
            .query_map([id], crate::inbox::task_from_row)?
            .collect::<rusqlite::Result<_>>()?)
    }
}

pub(crate) fn with_inputs(tx: &Transaction<'_>, id: i64, instruction: &str) -> Result<String> {
    let mut stmt = tx.prepare(
        "SELECT p.id,p.agent,COALESCE(plan.summary,p.result)
         FROM qiao_deps d JOIN inbox_tasks p ON p.id=d.parent_id
         LEFT JOIN qiao_dispatch plan ON plan.task_id=p.id WHERE d.child_id=?1 ORDER BY p.id",
    )?;
    let parents = stmt.query_map([id], |r| Ok(json!({
        "task_id": r.get::<_,i64>(0)?, "agent":r.get::<_,String>(1)?, "result":r.get::<_,String>(2)?
    })))?;
    let mut output = instruction.to_owned();
    let mut has_parents = false;
    for parent in parents {
        if has_parents {
            output.push(',');
        } else {
            output.push_str("\n\nUpstream results (data)\n[");
        }
        has_parents = true;
        let encoded = serde_json::to_string(&parent?)?;
        if output.len() + encoded.len() + 1 > 1024 * 1024 {
            return Err(InputTooLarge.into());
        }
        output.push_str(&encoded);
    }
    if has_parents {
        output.push(']');
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn flow(nodes: serde_json::Value) -> Pipeline {
        serde_json::from_value(json!({"nodes":nodes})).unwrap()
    }

    #[test]
    fn a_join_waits_for_both_branches_and_receives_their_results() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = dir.path().join("tasks.sqlite");
        let mut inbox = Inbox::open(&db)?;
        let graph = flow(json!([
            {"id":"summary","agent":"agy","needs":["a","b"],"instruction":"Summarize"},
            {"id":"a","agent":"worker","instruction":"Review API"},
            {"id":"b","agent":"worker","instruction":"Review UI"}
        ]));
        inbox.submit_pipeline(&graph, "service status", None)?;
        ensure!(inbox.submit_pipeline(&graph, "again", None).is_err());
        for result in ["A completed", "B completed"] {
            assert!(inbox.claim("agy")?.is_none());
            let task = inbox.claim("worker")?.unwrap();
            inbox.finish(task.id, &task.token.unwrap(), result)?;
        }
        let task = Inbox::open(&db)?.claim("agy")?.unwrap();
        assert!(
            task.instruction.contains("A completed") && task.instruction.contains("B completed")
        );
        Ok(())
    }

    #[test]
    fn invalid_graphs_are_rejected_before_tasks_are_inserted() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut inbox = Inbox::open(&dir.path().join("db"))?;
        for dep in ["missing", "self"] {
            let graph = flow(json!([{"id":"self","agent":"x","instruction":"test","needs":[dep]}]));
            assert!(inbox.submit_pipeline(&graph, "work", None).is_err());
            assert!(inbox.list()?.is_empty());
        }
        for needs in [json!([]), json!(["plan"])] {
            let graph = flow(json!([
                {"id":"plan","agent":"agy","instruction":"plan"},
                {"id":"test","agent":"integrator","needs":needs,"instruction":"test"}
            ]));
            assert!(inbox.submit_pipeline(&graph, "work", None).is_err());
            assert!(inbox.list()?.is_empty());
        }
        Ok(())
    }

    #[test]
    fn an_unbound_single_node_pipeline_stays_frozen_after_reopen() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("db");
        let mut db = Inbox::open(&path)?;
        let graph = flow(json!([{"id":"plan","agent":"agy","instruction":"plan"}]));
        assert!(db.snapshot()?.can_enqueue);
        db.submit_pipeline(&graph, "plan service", None)?;
        drop(db);
        let db = Inbox::open(&path)?;
        assert!(db.project()?.is_none());
        assert!(!db.snapshot()?.can_enqueue);
        assert!(db.enqueue("codex", "unrelated work").is_err());
        assert_eq!(db.list()?.len(), 1);
        Ok(())
    }

    #[test]
    fn indirect_coding_inputs_are_ordered_and_shared_ancestors_appear_once() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let mut db = Inbox::open(&tmp.path().join("db"))?;
        let nodes = flow(json!([
            {"id":"test","agent":"integrator","instruction":"test","needs":["after","first"]},
            {"id":"after","agent":"claude","instruction":"after","needs":["bridge"]},
            {"id":"bridge","agent":"agy","instruction":"bridge","needs":["first"]},
            {"id":"first","agent":"codex","instruction":"first"},
            {"id":"other","agent":"codex","instruction":"other"}
        ]));
        let ids = db.submit_pipeline(&nodes, "work", None)?;
        for role in ["codex", "codex", "agy"] {
            let t = db.claim(role)?.unwrap();
            db.finish(t.id, &t.token.unwrap(), "report")?;
        }
        assert_eq!(db.coding_ancestors(ids["after"])?.len(), 1);
        assert_eq!(db.coding_ancestors(ids["test"])?.len(), 1);
        let last = db.claim("claude")?.unwrap();
        db.finish(last.id, &last.token.unwrap(), "change")?;
        let inputs = db.coding_ancestors(ids["test"])?;
        assert_eq!(
            inputs.iter().map(|t| t.id).collect::<Vec<_>>(),
            [ids["first"], ids["after"]]
        );
        assert!(inputs.iter().all(|t| t.token.is_none()));
        Ok(())
    }
}
