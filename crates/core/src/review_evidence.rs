//! Attempt-scoped operator evidence. Optional tables are created only by writers.
use crate::{
    Inbox,
    inbox::{has_table, validate_text},
    pipeline::Project,
    retry::{CheckLogIdentity, ModelChoice, ReasoningEffortChoice},
    review::{checked_commit_result, revise_in_tx},
    state_machine::{
        collect_upstream_summary_json, has_approval_or_applying,
        maybe_publish_review_candidate_in_tx, now_epoch_ms,
    },
};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct VisualPair {
    pub name: String,
    pub baseline_path: Option<PathBuf>,
    pub candidate_path: Option<PathBuf>,
    pub baseline_sha256: Option<String>,
    pub candidate_sha256: Option<String>,
    pub baseline_width: Option<u32>,
    pub baseline_height: Option<u32>,
    pub candidate_width: Option<u32>,
    pub candidate_height: Option<u32>,
    pub changed: bool,
    pub status: String,
}

#[derive(Debug)]
pub struct Verification {
    pub recipe: String,
    pub log: CheckLogIdentity,
    pub sha256: String,
    pub pairs: Vec<VisualPair>,
}

impl Verification {
    pub(crate) fn record_completion(&self, tx: &Transaction<'_>, task: &crate::Task) -> Result<()> {
        ensure!(
            task.agent == "integrator",
            "verification evidence requires the integrator receipt"
        );
        let attempt = tx.query_row(
            "SELECT COUNT(*)+1 FROM qiao_attempts WHERE task_id=?1",
            [task.id],
            |r| r.get(0),
        )?;
        #[derive(Deserialize)]
        struct Candidate {
            commit: String,
        }
        let candidate: Candidate = serde_json::from_str(
            task.result
                .as_deref()
                .context("missing integration result")?,
        )?;
        save_evidence(tx, task.id, attempt, &candidate.commit, self)
    }
}

fn read_pairs(conn: &Connection, task: i64, attempt: u32) -> Result<Vec<VisualPair>> {
    if !has_table(conn, "qiao_visual_artifacts")? {
        return Ok(Vec::new());
    }
    let mut stmt = conn.prepare(
        "WITH completed AS (
            SELECT result FROM inbox_tasks WHERE id=?1 AND status='completed'
            AND ?2=(SELECT COUNT(*)+1 FROM qiao_attempts WHERE task_id=?1)
            UNION ALL SELECT result FROM qiao_attempts WHERE task_id=?1 AND number=?2 AND status='completed'
         )
         SELECT v.pair_json FROM qiao_visual_artifacts v JOIN qiao_review_checks c USING(task_id,attempt)
         JOIN completed ON json_extract(completed.result,'$.commit')=c.commit_oid
         WHERE v.task_id=?1 AND v.attempt=?2 ORDER BY v.name",
    )?;
    let rows = stmt.query_map(params![task, attempt], |r| r.get::<_, String>(0))?;
    rows.map(|raw| Ok(serde_json::from_str(&raw?)?)).collect()
}

fn save_evidence(
    tx: &Transaction<'_>,
    id: i64,
    attempt: u32,
    commit: &str,
    v: &Verification,
) -> Result<()> {
    tx.execute_batch("CREATE TABLE IF NOT EXISTS qiao_review_checks(
        task_id INTEGER NOT NULL REFERENCES inbox_tasks(id), attempt INTEGER NOT NULL,
        commit_oid TEXT NOT NULL, recipe TEXT NOT NULL, log_identity TEXT NOT NULL, sha256 TEXT NOT NULL,
        PRIMARY KEY(task_id,attempt))")?;
    let identity = serde_json::to_string(&v.log)?;
    let fields = params![id, attempt, commit, v.recipe, identity, v.sha256];
    let added = tx.execute(
        "INSERT INTO qiao_review_checks(task_id,attempt,commit_oid,recipe,log_identity,sha256)
         VALUES(?1,?2,?3,?4,?5,?6) ON CONFLICT(task_id,attempt) DO NOTHING",
        fields,
    )?;
    if added == 0 {
        let same: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM qiao_review_checks WHERE task_id=?1 AND attempt=?2
             AND commit_oid=?3 AND recipe=?4 AND log_identity=?5 AND sha256=?6)",
            fields,
            |r| r.get(0),
        )?;
        let stored = read_pairs(tx, id, attempt)?;
        let mut requested: Vec<_> = v.pairs.iter().collect();
        requested.sort_by_key(|pair| &pair.name);
        ensure!(
            same && stored.iter().eq(requested),
            "attempt already has different verification evidence"
        );
        return Ok(());
    }
    if !v.pairs.is_empty() {
        tx.execute_batch("CREATE TABLE IF NOT EXISTS qiao_visual_artifacts(
            task_id INTEGER NOT NULL, attempt INTEGER NOT NULL, name TEXT NOT NULL, pair_json TEXT NOT NULL,
            PRIMARY KEY(task_id,attempt,name), FOREIGN KEY(task_id,attempt) REFERENCES qiao_review_checks(task_id,attempt))")?;
        let mut insert = tx.prepare("INSERT INTO qiao_visual_artifacts VALUES(?1,?2,?3,?4)")?;
        for pair in &v.pairs {
            insert.execute(params![
                id,
                attempt,
                pair.name,
                serde_json::to_string(pair)?
            ])?;
        }
    }
    Ok(())
}

pub struct ReviewPin<'a> {
    pub task: i64,
    pub commit: &'a str,
    pub revision: i64,
}

fn check_pin(tx: &Connection, pin: &ReviewPin<'_>) -> Result<(u32, i64)> {
    ensure!(
        !has_approval_or_applying(tx)?,
        "run is entering or has completed approval"
    );
    tx.query_row(
        "SELECT integrator_attempt,snapshot_id FROM qiao_review_candidates
        WHERE active=1 AND review_revision=?1 AND integrator_task_id=?2 AND commit_oid=?3",
        params![pin.revision, pin.task, pin.commit],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .optional()?
    .context("stale review_revision or candidate")
}

/// Coding worktrees keep their submitted base through delivery-only replays.
pub(crate) fn coding_project(conn: &Connection, project: &Project) -> Result<Project> {
    let mut original = project.clone();
    if has_table(conn, "qiao_verified_rebases")?
        && let Some(base) = conn
            .query_row(
                "SELECT old_base FROM qiao_verified_rebases ORDER BY review_revision LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()?
    {
        original.base = base;
    }
    Ok(original)
}

pub struct RoutedRevision<'a> {
    pub task: i64,
    pub attempt: u32,
    pub feedback: String,
    pub model: ModelChoice<'a>,
}

impl Inbox {
    /// Inspect the same SQLite approval conditions as branch delivery without pinning an approval.
    pub fn preview_delivery(
        &self,
        pin: &ReviewPin<'_>,
        options: &crate::review::DeliveryOptions,
    ) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        if let Some((_, revision, task, commit)) = self.approval_state()? {
            ensure!(
                revision == pin.revision
                    && task == pin.task
                    && commit == pin.commit
                    && crate::review::delivery_options(&tx)? == *options,
                "approval already pinned to different delivery options or review"
            );
        } else {
            let project = self.project()?.context("missing project")?;
            Self::validate_delivery_candidate(&tx, pin.task, pin.commit, pin.revision, &project)?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn verification(
        &self,
        id: i64,
        attempt: u32,
        commit: &str,
    ) -> Result<Option<(String, CheckLogIdentity, String)>> {
        if !has_table(&self.conn, "qiao_review_checks")? {
            return Ok(None);
        }
        let row: Option<(String, String, String, String)> = self.conn.query_row(
            "SELECT commit_oid,recipe,log_identity,sha256 FROM qiao_review_checks WHERE task_id=?1 AND attempt=?2",
            params![id, attempt], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        ).optional()?;
        row.map(|(oid, recipe, log, hash)| {
            ensure!(
                oid == commit,
                "check evidence belongs to a different candidate"
            );
            Ok((recipe, serde_json::from_str(&log)?, hash))
        })
        .transpose()
    }

    pub fn visual_pairs(&self, task: i64, attempt: Option<u32>) -> Result<Vec<VisualPair>> {
        let tx = self.conn.unchecked_transaction()?;
        ensure!(
            self.get(task)?.agent == "integrator",
            "select an integration task"
        );
        let current = if has_table(&tx, "qiao_attempts")? {
            self.attempt_number(task)?
        } else {
            1
        };
        let n = attempt.unwrap_or(current);
        ensure!(n > 0 && n <= current, "unknown integration attempt");
        // Writers publish the successful result and its images in the same transaction.
        read_pairs(&tx, task, n)
    }

    pub fn coding_baseline(&self, project: &Project) -> Result<Project> {
        coding_project(&self.conn, project)
    }

    pub fn attempt_project(&self, project: &Project, task: i64, attempt: u32) -> Result<Project> {
        if !has_table(&self.conn, "qiao_verified_rebases")? {
            return Ok(project.clone());
        }
        let base = self
            .conn
            .query_row(
                "SELECT new_base FROM qiao_verified_rebases WHERE task_id=?1 AND attempt=?2",
                params![task, attempt],
                |r| r.get(0),
            )
            .optional()?;
        match base {
            Some(base) => Ok(Project {
                base,
                ..project.clone()
            }),
            None => self.coding_baseline(project),
        }
    }

    /// A replay has one new Git parent. Its archived original integration proves worker inclusion.
    pub fn inclusion_commit(&self, task: i64, commit: &str) -> Result<String> {
        if !has_table(&self.conn, "qiao_verified_rebases")? {
            return Ok(commit.to_owned());
        }
        let source = self
            .conn
            .query_row(
                "SELECT inclusion_oid FROM qiao_verified_rebases WHERE task_id=?1 AND commit_oid=?2
             ORDER BY review_revision DESC LIMIT 1",
                params![task, commit],
                |r| r.get(0),
            )
            .optional()?;
        Ok(source.unwrap_or_else(|| commit.to_owned()))
    }

    pub fn revise_group(
        &mut self,
        task: i64,
        attempt: u32,
        commit: &str,
        groups: &[RoutedRevision<'_>],
        effort: ReasoningEffortChoice<'_>,
        preflight: impl Fn(&Project, &str) -> Result<()>,
    ) -> Result<()> {
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        ensure!(
            !has_approval_or_applying(&tx)?,
            "run is entering or has completed approval"
        );
        let record = self.get(task)?;
        let project = self.project()?.context("missing project")?;
        let pinned = self.attempt_project(&project, task, attempt)?;
        ensure!(
            record.agent == "integrator"
                && record.status == "completed"
                && self.attempt_number(task)? == attempt
                && checked_commit_result(record.result.as_deref(), &pinned)? == commit,
            "stale integration attempt"
        );
        let ancestors = self.coding_ancestors(task)?;
        let mut invalidated = std::collections::BTreeSet::new();
        for group in groups {
            ensure!(
                ancestors.iter().any(|a| a.id == group.task),
                "comment target is not a coding ancestor"
            );
            validate_text(&group.feedback, "review feedback")?;
            revise_in_tx(
                &tx,
                &project,
                group.task,
                group.attempt,
                &group.feedback,
                group.model,
                effort,
                &mut invalidated,
                &preflight,
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Publish the new base, input snapshot, evidence and review together after the detached check.
    #[allow(clippy::too_many_arguments)]
    pub fn publish_rebase(
        &mut self,
        pin: &ReviewPin<'_>,
        before: &Project,
        after: &Project,
        result: &str,
        worktree: &Path,
        started: i64,
        evidence: &Verification,
    ) -> Result<(u32, i64)> {
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        let (attempt, snapshot) = check_pin(&tx, pin)?;
        ensure!(
            self.project()?.as_ref() == Some(before)
                && before.root == after.root
                && before.workspace_kind == after.workspace_kind
                && before.git_root()? == after.git_root()?
                && before.branch == after.branch,
            "project changed during verification"
        );
        let id = pin.task;
        let commit = checked_commit_result(Some(result), after)?;
        let source = self.inclusion_commit(id, pin.commit)?;
        let upstream = collect_upstream_summary_json(&tx, id)?;
        let archived = tx.execute(
            "INSERT INTO qiao_attempts(task_id,number,status,result)
             SELECT id,?2,status,result FROM inbox_tasks WHERE id=?1 AND agent='integrator'
             AND status='completed' AND json_extract(result,'$.commit')=?3",
            params![id, attempt, pin.commit],
        )?;
        ensure!(archived == 1, "integration attempt changed");
        let next = attempt + 1;
        tx.execute("UPDATE qiao_project SET base=?1", [&after.base])?;
        tx.execute(
            "UPDATE inbox_tasks SET result=?2,token=NULL WHERE id=?1",
            params![id, result],
        )?;
        tx.execute(
            "UPDATE qiao_task_contracts SET current_input_version=current_input_version+1,
             task_rev=task_rev+1 WHERE task_id=?1",
            [id],
        )?;
        // No service claimed or exported this detached replay. Preserve its pinned input
        // lineage without copying an old tree's export/redaction manifest to a new tree.
        let copied = tx.execute(
            "INSERT INTO qiao_input_snapshots(task_id,attempt,input_version,origin_base_commit_oid,base_commit_oid,tree_oid,
            upstream_json,redacted_paths_json,omitted_manifest_json,export_policy_id)
            SELECT task_id,?2,(SELECT current_input_version FROM qiao_task_contracts WHERE task_id=?1),origin_base_commit_oid,?3,NULL,
                upstream_json,'[]','[]',export_policy_id FROM qiao_input_snapshots
            WHERE snapshot_id=?4 AND task_id=?1 AND upstream_json=?5",
            params![id, next, after.base, snapshot, upstream],
        )?;
        ensure!(copied == 1, "upstream evidence changed");
        let path = worktree.to_str().context("invalid worktree path")?;
        tx.execute(
            "INSERT INTO qiao_attempt_details(task_id,attempt,worktree,started_at_ms,ended_at_ms)
             VALUES(?1,?2,?3,?4,?5)",
            params![id, next, path, started, now_epoch_ms()],
        )?;
        save_evidence(&tx, id, next, &commit, evidence)?;
        let rev = maybe_publish_review_candidate_in_tx(&tx, id, result, now_epoch_ms(), true)?
            .context("integration is no longer reviewable")?;
        tx.execute_batch("CREATE TABLE IF NOT EXISTS qiao_verified_rebases(
            review_revision INTEGER PRIMARY KEY REFERENCES qiao_review_candidates(review_revision),
            task_id INTEGER NOT NULL, attempt INTEGER NOT NULL, old_revision INTEGER NOT NULL,
            old_base TEXT NOT NULL,new_base TEXT NOT NULL,commit_oid TEXT NOT NULL,inclusion_oid TEXT NOT NULL,UNIQUE(task_id,attempt))")?;
        tx.execute(
            "INSERT INTO qiao_verified_rebases VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
            params![
                rev,
                id,
                next,
                pin.revision,
                before.base,
                after.base,
                commit,
                source
            ],
        )?;
        tx.commit()?;
        Ok((next, rev))
    }
}
