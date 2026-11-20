//! A pipeline is submitted as one transaction. The inbox uses its edges to
//! release a node only after all its direct parents have returned results.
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
    pub fn validate(&self) -> Result<()> {
        ensure!((1..=64).contains(&self.nodes.len()), "expected 1–64 nodes");
        let mut roles = BTreeMap::new();
        for node in &self.nodes {
            validate_agent(&node.id).context("node id")?;
            validate_agent(&node.agent)?;
            validate_text(&node.instruction, "node instruction")?;
            ensure!(
                roles
                    .insert(node.id.as_str(), node.agent.as_str())
                    .is_none(),
                "duplicate node {}",
                node.id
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
                let role = roles
                    .get(parent.as_str())
                    .with_context(|| format!("unknown dependency {parent}"))?;
                ensure!(parents.insert(parent), "duplicate dependency {parent}");
                if node.agent == "integrator" {
                    ensure!(
                        matches!(*role, "codex" | "claude"),
                        "integrator {} requires a Codex or Claude coding task as parent; {parent} uses {role}",
                        node.id
                    );
                }
            }
        }
        let mut done = HashSet::new();
        while done.len() < roles.len() {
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
            let prompt = format!(
                "Task [{}]\n{}\n\nUser request\n{}",
                node.id, node.instruction, request
            );
            validate_text(&prompt, "combined instruction")?;
            tx.execute(
                "INSERT INTO inbox_tasks(agent,instruction) VALUES (?1,?2)",
                params![node.agent, prompt],
            )?;
            ids.insert(node.id.clone(), tx.last_insert_rowid());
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

    pub fn project(&self) -> Result<Option<Project>> {
        let exists: bool = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='qiao_project' AND type='table')",
            [],
            |r| r.get(0),
        )?;
        if !exists {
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
}

pub(crate) fn with_inputs(tx: &Transaction<'_>, id: i64, instruction: &str) -> Result<String> {
    let mut stmt = tx.prepare("SELECT p.id,p.agent,p.result FROM inbox_tasks p JOIN qiao_deps d ON p.id=d.parent_id WHERE d.child_id=?1 ORDER BY p.id")?;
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
        db.submit_pipeline(&graph, "plan service", None)?;
        drop(db);
        let db = Inbox::open(&path)?;
        assert!(db.project()?.is_none());
        assert!(db.enqueue("codex", "unrelated work").is_err());
        assert_eq!(db.list()?.len(), 1);
        Ok(())
    }
}
