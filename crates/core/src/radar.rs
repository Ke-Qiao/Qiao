//! Take a consistent read of the graph and its current Git inputs before probing disk.
use crate::{
    Inbox,
    inbox::{current_attempt_expr, has_table},
};
use anyhow::Result;
use std::{collections::BTreeSet, path::PathBuf};

pub struct RadarTask {
    pub id: i64,
    pub agent: String,
    pub attempt: u32,
    pub status: String,
    pub commit: Option<String>,
    pub worktree: Option<PathBuf>,
    pub native_cwd: Option<PathBuf>,
}

pub struct RadarInputs {
    pub tasks: Vec<RadarTask>,
    /// Ordered (ancestor, descendant) pairs, including paths through non-coding tasks.
    pub dependencies: BTreeSet<(i64, i64)>,
}

impl Inbox {
    pub fn radar_inputs(&self) -> Result<RadarInputs> {
        let tx = self.conn.unchecked_transaction()?;
        let current = current_attempt_expr(&tx)?;
        let coding = if has_table(&tx, "qiao_task_contracts")? {
            "COALESCE((SELECT required_role='code' FROM qiao_task_contracts WHERE task_id=t.id),
                      t.agent IN ('codex','claude','agy-cli'))"
        } else {
            "t.agent IN ('codex','claude')"
        };
        let details = if has_table(&tx, "qiao_attempt_details")? {
            "(SELECT worktree FROM qiao_attempt_details WHERE task_id=c.id AND attempt=c.n)"
        } else {
            "NULL"
        };
        let cwd = if has_table(&tx, "qiao_native_processes")? {
            "(SELECT cwd FROM qiao_native_processes WHERE task_id=c.id AND attempt=c.n)"
        } else {
            "NULL"
        };
        let receipt = if has_table(&tx, "qiao_submissions")? {
            "(SELECT candidate_commit_oid FROM qiao_submissions WHERE task_id=c.id AND attempt=c.n AND state='committed')"
        } else {
            "NULL"
        };
        let sql = format!(
            "WITH coding AS (SELECT t.id,t.agent,t.status,t.result,{current} AS n
             FROM inbox_tasks t WHERE {coding})
             SELECT id,agent,n,status,COALESCE({receipt},CASE WHEN json_valid(result) THEN CAST(json_extract(result,'$.commit') AS TEXT) END),
                    {details},{cwd} FROM coding c
             WHERE status IN ('claimed','completed') OR {cwd} IS NOT NULL ORDER BY id"
        );
        let tasks = tx
            .prepare(&sql)?
            .query_map([], |row| {
                Ok(RadarTask {
                    id: row.get(0)?,
                    agent: row.get(1)?,
                    attempt: row.get(2)?,
                    status: row.get(3)?,
                    commit: row.get(4)?,
                    worktree: row.get::<_, Option<String>>(5)?.map(PathBuf::from),
                    native_cwd: row.get::<_, Option<String>>(6)?.map(PathBuf::from),
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        let dependencies = if has_table(&tx, "qiao_deps")? {
            tx.prepare(
                "WITH RECURSIVE reach(a,b) AS (SELECT parent_id,child_id FROM qiao_deps
                UNION SELECT reach.a,d.child_id FROM reach JOIN qiao_deps d ON d.parent_id=reach.b)
                SELECT a,b FROM reach",
            )?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?
        } else {
            BTreeSet::new()
        };
        tx.commit()?;
        Ok(RadarInputs {
            tasks,
            dependencies,
        })
    }
}
