//! Per-task placement frozen in the same transaction as the submitted pipeline.
use crate::{Inbox, inbox::has_table, pipeline::Node};
use anyhow::Result;
use qiao_protocol::placement::{Placement, RedispatchPolicy, WorkerPoolPolicy};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use std::collections::BTreeSet;

pub type NodePlacement = (WorkerPoolPolicy, Placement, RedispatchPolicy);

pub(crate) fn store(
    tx: &Transaction<'_>,
    id: i64,
    pool: Option<WorkerPoolPolicy>,
    node: &Node,
) -> Result<()> {
    if pool.is_none() && node.runs_on.is_none() && node.redispatch_policy.is_none() {
        return Ok(());
    }
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS qiao_node_placements (
        task_id INTEGER PRIMARY KEY REFERENCES inbox_tasks(id), worker_pool TEXT NOT NULL,
        runs_on TEXT NOT NULL, redispatch_policy TEXT NOT NULL)",
    )?;
    tx.execute(
        "INSERT INTO qiao_node_placements VALUES (?1,?2,?3,?4)",
        params![
            id,
            serde_json::to_value(pool.unwrap_or_default())?.as_str(),
            serde_json::to_string(&node.runs_on.clone().unwrap_or_default())?,
            serde_json::to_value(node.redispatch_policy.unwrap_or_default())?.as_str(),
        ],
    )?;
    Ok(())
}

pub(crate) fn inherit_pool(tx: &Transaction<'_>, planner: i64, worker: i64) -> Result<()> {
    if has_table(tx, "qiao_node_placements")? {
        tx.execute(
            "INSERT INTO qiao_node_placements SELECT ?2,worker_pool,'{}','fenced_lease'
            FROM qiao_node_placements WHERE task_id=?1 AND worker_pool='auto'",
            params![planner, worker],
        )?;
    }
    Ok(())
}

pub(crate) fn read(conn: &Connection, id: i64) -> Result<NodePlacement> {
    if has_table(conn, "qiao_node_placements")? {
        let row: Option<(String,String,String)> = conn.query_row(
            "SELECT worker_pool,runs_on,redispatch_policy FROM qiao_node_placements WHERE task_id=?1", [id],
            |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?;
        if let Some((pool, runs_on, redispatch)) = row {
            return Ok((
                serde_json::from_value(pool.into())?,
                serde_json::from_str(&runs_on)?,
                serde_json::from_value(redispatch.into())?,
            ));
        }
    }
    Ok(Default::default())
}

impl Inbox {
    pub fn node_placement(&self, task_id: i64) -> Result<NodePlacement> {
        read(&self.conn, task_id)
    }
}

/// A SQL predicate over the bounded set of frozen, numerically identified tasks. Filter
/// before the scheduler's LIMIT so an ineligible first task cannot starve a later one.
pub(crate) fn locally_excluded(conn: &Connection) -> Result<BTreeSet<i64>> {
    if !has_table(conn, "qiao_node_placements")? {
        return Ok(BTreeSet::new());
    }
    let caps = qiao_protocol::hub::host::detect(
        &Default::default(),
        1,
        qiao_protocol::hub::host::basic_native_tool,
    )?;
    let mut stmt = conn.prepare("SELECT task_id,runs_on FROM qiao_node_placements")?;
    let mut rows = stmt.query([])?;
    let mut excluded = BTreeSet::new();
    while let Some(row) = rows.next()? {
        let placement: Placement = serde_json::from_str(&row.get::<_, String>(1)?)?;
        if !placement.matches_candidate(
            WorkerPoolPolicy::LocalOnly,
            true,
            caps.os,
            caps.arch,
            &caps.labels,
            "local",
        ) {
            excluded.insert(row.get::<_, i64>(0)?);
        }
    }
    Ok(excluded)
}

pub(crate) fn local_filter(conn: &Connection) -> Result<String> {
    let excluded = locally_excluded(conn)?;
    Ok(if excluded.is_empty() {
        "1".into()
    } else {
        let ids = excluded
            .iter()
            .map(i64::to_string)
            .collect::<Vec<_>>()
            .join(",");
        format!("t.id NOT IN ({ids})")
    })
}
