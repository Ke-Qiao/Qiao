//! The JSON backing the queryable conflict columns works on older v5 tables too.
use crate::{Inbox, inbox::has_table, retry::MergeConflict};
use anyhow::{Result, ensure};
use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Default, Deserialize)]
#[serde(default)]
struct Mediation {
    status: Option<String>,
    agent: Option<String>,
    commit: Option<String>,
    diff: Option<String>,
    truncated: bool,
}

#[derive(Deserialize)]
struct Diagnostic {
    #[serde(flatten)]
    conflict: MergeConflict,
    #[serde(default)]
    mediation: Mediation,
}

#[derive(Serialize)]
pub struct ConflictInfo {
    pub task_id: i64,
    pub attempt: u32,
    pub worktree_path: PathBuf,
    pub base_commit: Option<String>,
    pub ours_commit: String,
    pub theirs_commit: String,
    pub conflicted_paths: Vec<String>,
    pub resolution_commit: Option<String>,
    pub resolution_diff_summary: Option<String>,
    pub diff_truncated: bool,
    pub resolver_agent: Option<String>,
    pub status: String,
}

fn info(id: i64, attempt: u32, raw: &str) -> Result<ConflictInfo> {
    let Diagnostic {
        conflict,
        mediation,
    } = serde_json::from_str(raw)?;
    let [ours_commit, theirs_commit] = conflict.parent_commits;
    Ok(ConflictInfo {
        task_id: id,
        attempt,
        worktree_path: conflict.worktree,
        base_commit: conflict.merge_bases.into_iter().next(),
        ours_commit,
        theirs_commit,
        conflicted_paths: conflict.conflicted_files,
        resolution_commit: mediation.commit,
        resolution_diff_summary: mediation.diff,
        diff_truncated: mediation.truncated,
        resolver_agent: mediation.agent,
        status: mediation.status.unwrap_or_else(|| "conflicted".into()),
    })
}

#[derive(Serialize)]
pub struct ConflictReview {
    #[serde(flatten)]
    latest: ConflictInfo,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    previous: Vec<ConflictInfo>,
}

pub(crate) fn record_resolution_failure(tx: &Transaction<'_>, id: i64, attempt: u32) -> Result<()> {
    if has_table(tx, "qiao_conflict_resolutions")? {
        // A failed retry retains a new working directory. Carry its agent and, when
        // the deterministic check failed, the already captured merge and patch.
        tx.execute("UPDATE qiao_merge_conflicts AS current SET diagnostic=json_set(current.diagnostic,
            '$.mediation',json_set(coalesce(json_extract(source.diagnostic,'$.mediation'),'{}'),
            '$.status',CASE WHEN json_extract(source.diagnostic,'$.mediation.commit') IS NULL
            THEN 'resolution_failed' ELSE 'check_failed' END))
            FROM qiao_conflict_resolutions r JOIN qiao_merge_conflicts source
            ON source.task_id=r.task_id AND source.attempt=r.source_attempt
            WHERE current.task_id=?1 AND current.attempt=?2 AND r.task_id=?1 AND r.attempt=?2
            AND json_extract(source.diagnostic,'$.parent_commits')=json_extract(current.diagnostic,'$.parent_commits')",
            params![id,attempt])?;
        tx.execute(
            "UPDATE qiao_merge_conflicts SET diagnostic=json_set(diagnostic,
            '$.mediation.status','resolution_failed') WHERE task_id=?1 AND attempt=(
            SELECT source_attempt FROM qiao_conflict_resolutions WHERE task_id=?1 AND attempt=?2)
            AND json_extract(diagnostic,'$.mediation.status')='resolving'",
            params![id, attempt],
        )?;
    }
    Ok(())
}

// An ordinary retry or revision starts a new chain, even if it produces the same commit.
const CHAIN: &str = "WITH RECURSIVE chain(attempt) AS (VALUES(?2) UNION ALL
    SELECT r.source_attempt FROM chain JOIN qiao_conflict_resolutions r
    ON r.task_id=?1 AND r.attempt=chain.attempt)";

impl Inbox {
    pub fn conflict_info(&self, id: i64) -> Result<Option<ConflictInfo>> {
        self.get(id)?;
        if !has_table(&self.conn, "qiao_merge_conflicts")? {
            return Ok(None);
        }
        let row: Option<(u32,String)> = self.conn.query_row(
            "SELECT attempt,diagnostic FROM qiao_merge_conflicts WHERE task_id=?1 ORDER BY attempt DESC LIMIT 1",
            [id], |r| Ok((r.get(0)?,r.get(1)?))).optional()?;
        row.map(|(attempt, raw)| info(id, attempt, &raw))
            .transpose()
    }

    pub fn conflict_review(&self, id: i64, attempt: u32) -> Result<Option<ConflictReview>> {
        if !has_table(&self.conn, "qiao_conflict_resolutions")? {
            return Ok(None);
        }
        let mut stmt = self.conn.prepare(&format!(
            "{CHAIN} SELECT c.attempt,c.diagnostic FROM chain
            JOIN qiao_merge_conflicts c USING(attempt) WHERE c.task_id=?1
            AND json_extract(c.diagnostic,'$.mediation.commit') IS NOT NULL ORDER BY c.attempt"
        ))?;
        let mut records: Vec<ConflictInfo> = Vec::new();
        for row in stmt.query_map(params![id, attempt], |r| {
            Ok((r.get::<_, u32>(0)?, r.get::<_, String>(1)?))
        })? {
            let (n, raw) = row?;
            let mut record = info(id, n, &raw)?;
            if records
                .last()
                .is_some_and(|r| r.resolution_commit == record.resolution_commit)
                && let Some(previous) = records.pop()
            {
                record.resolver_agent = record.resolver_agent.or(previous.resolver_agent);
            }
            records.push(record);
        }
        Ok(records.pop().map(|latest| ConflictReview {
            latest,
            previous: records,
        }))
    }

    pub fn resolution_attempts_used(
        &self,
        id: i64,
        attempt: u32,
        conflict: &MergeConflict,
    ) -> Result<u32> {
        if !has_table(&self.conn, "qiao_conflict_resolutions")? {
            return Ok(0);
        }
        Ok(self.conn.query_row(
            &format!(
                "{CHAIN} SELECT count(*) FROM chain
            JOIN qiao_conflict_resolutions r USING(attempt) JOIN qiao_merge_conflicts c
            ON c.task_id=r.task_id AND c.attempt=r.source_attempt WHERE r.task_id=?1
            AND json_extract(r.resolution,'$.mode')='agent'
            AND json_extract(c.diagnostic,'$.parent_commits')=?3"
            ),
            params![
                id,
                attempt,
                serde_json::to_string(&conflict.parent_commits)?
            ],
            |r| r.get(0),
        )?)
    }

    pub fn record_resolved_merge(
        &self,
        id: i64,
        token: &str,
        commit: &str,
        diff: &str,
        truncated: bool,
    ) -> Result<()> {
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        let attempt = self.claimed_attempt_number(id, token)?;
        let prior_agent: Option<String> = tx.query_row(&format!("{CHAIN}
            SELECT json_extract(diagnostic,'$.mediation.agent') FROM qiao_merge_conflicts c JOIN chain USING(attempt)
            WHERE c.task_id=?1 AND json_extract(diagnostic,'$.mediation.commit')=?3
            AND json_extract(diagnostic,'$.mediation.agent') IS NOT NULL ORDER BY attempt DESC LIMIT 1"),
            params![id,attempt,commit], |r|r.get(0)).optional()?;
        ensure!(
            tx.execute(
                "UPDATE qiao_merge_conflicts SET diagnostic=json_set(diagnostic,
            '$.mediation.status','resolved','$.mediation.commit',?3,'$.mediation.diff',?4,
            '$.mediation.agent',coalesce(json_extract(diagnostic,'$.mediation.agent'),?6),
            '$.mediation.truncated',json(?5)) WHERE task_id=?1 AND attempt=(
            SELECT source_attempt FROM qiao_conflict_resolutions WHERE task_id=?1 AND attempt=?2)
            AND json_extract(diagnostic,'$.mediation.commit') IS NULL",
                params![
                    id,
                    attempt,
                    commit,
                    diff,
                    if truncated { "true" } else { "false" },
                    prior_agent
                ]
            )? == 1,
            "resolution evidence missing or already recorded"
        );
        tx.execute(
            "INSERT INTO qiao_events(task_id,kind,status) VALUES(?1,'conflict_resolved','claimed')",
            [id],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn conflict_plans(&self, id: i64) -> Result<Vec<serde_json::Value>> {
        let mut stmt = self.conn.prepare(
            "WITH RECURSIVE upstream(id) AS (
            SELECT parent_id FROM qiao_deps WHERE child_id=?1 UNION
            SELECT d.parent_id FROM qiao_deps d JOIN upstream u ON d.child_id=u.id)
            SELECT t.id,t.instruction,t.result FROM upstream u JOIN inbox_tasks t USING(id)
            JOIN qiao_task_contracts c ON c.task_id=t.id WHERE t.status='completed'
            AND (c.required_role='plan' OR c.node_slug='plan') ORDER BY t.id",
        )?;
        Ok(stmt.query_map([id], |r| Ok(serde_json::json!({
            "task_id":r.get::<_,i64>(0)?, "instruction":r.get::<_,String>(1)?, "result":r.get::<_,String>(2)?
        })))?.collect::<rusqlite::Result<_>>()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_only_queries_and_legacy_conflict_table_keep_schema_v5() -> Result<()> {
        for legacy in [false, true] {
            let temp = tempfile::tempdir()?;
            let path = temp.path().join("run.sqlite");
            let mut db = Inbox::open(&path)?;
            let id = db.enqueue("codex", "test conflict")?.id;
            let reader = Inbox::open_read_only(&path)?;
            assert!(reader.conflict_info(id)?.is_none());
            assert!(reader.contract_locks()?.locks.is_empty());
            for table in [
                "qiao_merge_conflicts",
                "qiao_contract_locks",
                "qiao_contract_violations",
                "qiao_contract_captures",
            ] {
                assert!(!has_table(&reader.conn, table)?);
            }
            if legacy {
                db.conn.execute_batch("CREATE TABLE qiao_merge_conflicts(task_id INTEGER,attempt INTEGER,
                    diagnostic TEXT NOT NULL,checks TEXT,PRIMARY KEY(task_id,attempt)) WITHOUT ROWID")?;
            }
            let task = db.claim("codex")?.unwrap();
            let diagnostic = MergeConflict {
                worktree: temp.path().join("tree"),
                conflicted_files: vec!["with space".into()],
                parent_commits: ["1".repeat(40), "2".repeat(40)],
                merge_bases: vec!["3".repeat(40)],
                summary: "one conflict".into(),
            };
            db.fail_merge_conflict(
                id,
                &task.token.unwrap(),
                "cannot merge",
                &diagnostic,
                None,
                None,
            )?;
            let info = reader.conflict_info(id)?.unwrap();
            assert_eq!(info.conflicted_paths, diagnostic.conflicted_files);
            assert_eq!(info.ours_commit, diagnostic.parent_commits[0]);
            if !legacy {
                let (paths, status): (String,String) = reader.conn.query_row(
                    "SELECT conflicted_paths_json,status FROM qiao_merge_conflicts WHERE task_id=?1
                     AND worktree_path=?2 AND base_commit=?3 AND ours_commit=?4 AND theirs_commit=?5
                     AND resolution_commit IS NULL AND resolution_diff_summary IS NULL AND resolver_agent IS NULL",
                    params![id,diagnostic.worktree.to_str(),diagnostic.merge_bases[0],info.ours_commit,info.theirs_commit],
                    |r| Ok((r.get(0)?,r.get(1)?)))?;
                assert_eq!(paths, r#"["with space"]"#);
                assert_eq!(status, "conflicted");
            }
            assert_eq!(
                reader
                    .conn
                    .query_row("PRAGMA user_version", [], |r| r.get::<_, u32>(0))?,
                5
            );
        }
        Ok(())
    }
}
