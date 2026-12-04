//! Review and delivery of a pinned Git candidate.

use crate::{
    Inbox, Task,
    contracts::RequiredOutput,
    inbox::{has_table, task_from_row, validate_text},
    pipeline::Project,
    retry::{ModelChoice, ReasoningEffortChoice},
    state_machine::ApprovalBeginOutcome,
};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum DeliveryMode {
    #[default]
    FfOnly,
    Branch,
    Squash,
    Apply,
    Export,
}

impl std::str::FromStr for DeliveryMode {
    type Err = &'static str;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "ff-only" => Ok(Self::FfOnly),
            "branch" => Ok(Self::Branch),
            "squash" => Ok(Self::Squash),
            "apply" => Ok(Self::Apply),
            "export" => Ok(Self::Export),
            _ => Err("expected ff-only, branch, squash, apply or export"),
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct DeliveryOptions {
    #[serde(default)]
    pub mode: DeliveryMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_dir: Option<std::path::PathBuf>,
    pub target_branch: Option<String>,
    pub message: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct DeliveryReceipt {
    pub mode: DeliveryMode,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub target_branch: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_dir: Option<std::path::PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rollback_dir: Option<std::path::PathBuf>,
    pub delivered_commit: String,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Approval {
    pub task_id: i64,
    pub commit: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review_revision: Option<i64>,
    #[serde(flatten)]
    pub delivery: Option<DeliveryReceipt>,
}

#[derive(Deserialize)]
struct Candidate {
    project: Project,
    commit: String,
}

pub(crate) fn migrate(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch(
        "CREATE TABLE qiao_approval(
             singleton INTEGER PRIMARY KEY CHECK(singleton=1),
             task_id INTEGER NOT NULL REFERENCES inbox_tasks(id),
             commit_oid TEXT NOT NULL
         )",
    )?;
    Ok(())
}

fn receipt(db: &Connection) -> Result<Option<Approval>> {
    let has_state: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('qiao_approval') WHERE name='state')",
        [],
        |r| r.get(0),
    )?;
    if has_state {
        let mut approval = db
            .query_row(
                "SELECT task_id, commit_oid, review_revision
                 FROM qiao_approval WHERE singleton=1 AND state='approved'",
                [],
                |r| {
                    Ok(Approval {
                        task_id: r.get(0)?,
                        commit: r.get(1)?,
                        review_revision: Some(r.get(2)?),
                        delivery: None,
                    })
                },
            )
            .optional()?;
        if let Some(approval) = &mut approval {
            approval.delivery = delivery_receipt(db)?;
        }
        Ok(approval)
    } else {
        Ok(db
            .query_row(
                "SELECT task_id,commit_oid FROM qiao_approval WHERE singleton=1",
                [],
                |r| {
                    Ok(Approval {
                        task_id: r.get(0)?,
                        commit: r.get(1)?,
                        review_revision: None,
                        delivery: None,
                    })
                },
            )
            .optional()?)
    }
}

// Legacy applying/approved rows and default approvals all describe ff-only delivery.
// Only extended approvals need the companion row. Insert it in the same transaction
// as 'applying', so a crash cannot change the delivery requested by the operator.
pub(crate) fn pin_delivery_options(
    tx: &Transaction<'_>,
    options: &DeliveryOptions,
    delivery: Option<&DeliveryReceipt>,
) -> Result<()> {
    if let Some(delivery) = delivery {
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS qiao_approval_delivery (
                 singleton INTEGER PRIMARY KEY REFERENCES qiao_approval(singleton) CHECK(singleton=1),
                 options TEXT NOT NULL, receipt TEXT NOT NULL
             )",
        )?;
        tx.execute(
            "INSERT INTO qiao_approval_delivery(singleton, options, receipt) VALUES (1, ?1, ?2)",
            [
                serde_json::to_string(options)?,
                serde_json::to_string(delivery)?,
            ],
        )?;
    }
    Ok(())
}

pub(crate) fn delivery_options(db: &Connection) -> Result<DeliveryOptions> {
    if !has_table(db, "qiao_approval_delivery")? {
        return Ok(DeliveryOptions::default());
    }
    let raw: String = db.query_row(
        "SELECT options FROM qiao_approval_delivery WHERE singleton=1",
        [],
        |r| r.get(0),
    )?;
    Ok(serde_json::from_str(&raw)?)
}

fn delivery_receipt(db: &Connection) -> Result<Option<DeliveryReceipt>> {
    if !has_table(db, "qiao_approval_delivery")? {
        return Ok(None);
    }
    let raw: String = db.query_row(
        "SELECT receipt FROM qiao_approval_delivery WHERE singleton=1",
        [],
        |r| r.get(0),
    )?;
    Ok(Some(serde_json::from_str(&raw)?))
}

fn task(tx: &Transaction<'_>, id: i64) -> Result<Task> {
    Ok(tx.query_row(
        "SELECT id,agent,instruction,status,NULL,result FROM inbox_tasks WHERE id=?1",
        [id],
        task_from_row,
    )?)
}

fn full_oid(s: &str) -> bool {
    matches!(s.len(), 40 | 64)
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(crate) fn checked_commit_pub(item: &Task, project: &Project) -> Result<String> {
    checked_commit(item, project)
}

fn checked_commit(item: &Task, project: &Project) -> Result<String> {
    checked_commit_result(item.result.as_deref(), project)
}

pub fn checked_commit_result(result: Option<&str>, project: &Project) -> Result<String> {
    let result = result.context("task has no Git candidate")?;
    let c: Candidate = serde_json::from_str(result).context("invalid Git candidate")?;
    ensure!(
        project.root.is_absolute()
            && project
                .branch
                .as_ref()
                .is_none_or(|b| b.starts_with("refs/heads/"))
            && full_oid(&project.base)
            && c.project == *project
            && c.commit.len() == project.base.len()
            && full_oid(&c.commit),
        "candidate does not match the pinned Git project and baseline"
    );
    Ok(c.commit)
}

pub(crate) fn revise_in_tx(
    tx: &Transaction<'_>,
    project: &Project,
    id: i64,
    expected_attempt: u32,
    feedback: &str,
    choice: ModelChoice<'_>,
    effort: ReasoningEffortChoice<'_>,
    invalidated: &mut std::collections::BTreeSet<i64>,
    preflight: impl FnOnce(&Project, &str) -> Result<()>,
) -> Result<Task> {
    ensure!(
        !crate::state_machine::has_approval_or_applying(tx)?,
        "run is entering or has completed approval"
    );
    let cancelled: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM qiao_events WHERE kind='run_cancelled')",
        [],
        |r| r.get(0),
    )?;
    ensure!(!cancelled, "run is cancelled");
    let item = task(tx, id)?;
    if let ReasoningEffortChoice::Set(value) = effort {
        qiao_protocol::validate_agent_reasoning_effort(&item.agent, value)?;
    }
    let contract = crate::state_machine::load_task_contract(tx, id)?;
    ensure!(
        contract.required_role == crate::contracts::TaskRole::Code && item.status == "completed",
        "choose a completed coding task"
    );
    if !matches!(choice, ModelChoice::Inherit)
        || !matches!(effort, ReasoningEffortChoice::Inherit)
    {
        let supports_choice: bool = tx.query_row(
            "SELECT COALESCE(
                (SELECT supports_model_choice FROM qiao_run_services WHERE service_id=?1),
                ?2
             )",
            params![item.agent, matches!(item.agent.as_str(), "claude" | "codex")],
            |r| r.get(0),
        )?;
        ensure!(
            supports_choice,
            "model or reasoning effort selection requires a task whose service supports model choice"
        );
    }
    // Reopening coding work restores the base shared by its existing worker worktrees.
    // The archived delivery attempts retain their own bases and evidence.
    let original = crate::review_evidence::coding_project(tx, project)?;
    if original.base != project.base {
        tx.execute(
            "UPDATE qiao_project SET base=?1 WHERE base<>?1",
            [&original.base],
        )?;
    }
    let project = &original;
    let attempt: u32 = tx.query_row(
        "SELECT COUNT(*)+1 FROM qiao_attempts WHERE task_id=?1",
        [id],
        |r| r.get(0),
    )?;
    ensure!(
        attempt == expected_attempt,
        "review refers to a stale attempt"
    );
    // Authenticated Git-patch submissions may keep the OID only in their attempt receipt.
    let receipt: Option<String> = tx
        .query_row(
            "SELECT candidate_commit_oid FROM qiao_submissions
        WHERE task_id=?1 AND attempt=?2 AND state='committed' AND candidate_commit_oid IS NOT NULL",
            params![id, attempt],
            |r| r.get(0),
        )
        .optional()?;
    let commit = if let Some(oid) = receipt {
        ensure!(
            full_oid(&oid) && oid.len() == project.base.len(),
            "invalid candidate receipt"
        );
        if item
            .result
            .as_deref()
            .and_then(|r| serde_json::from_str::<Candidate>(r).ok())
            .is_some()
        {
            ensure!(
                checked_commit(&item, project)? == oid,
                "candidate differs from its committed receipt"
            );
        }
        oid
    } else {
        checked_commit(&item, project)?
    };
    let instruction = format!(
        "{}\n\nOperator feedback after attempt {attempt}\n{feedback}",
        item.instruction
    );
    validate_text(&instruction, "revised instruction")?;
    crate::pipeline::with_inputs(tx, id, &instruction)?;

    let affected = {
        let mut s = tx.prepare(
            "WITH RECURSIVE affected(id) AS (
                 SELECT ?1 UNION SELECT d.child_id FROM qiao_deps d JOIN affected a ON a.id=d.parent_id
             ) SELECT t.id,c.required_role,t.status FROM inbox_tasks t JOIN affected a ON a.id=t.id
             JOIN qiao_task_contracts c ON c.task_id=t.id ORDER BY t.id",
        )?;
        s.query_map([id], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?
    };
    ensure!(
        affected
            .iter()
            .any(|(_, role, _)| matches!(role.as_str(), "integrate" | "review")),
        "coding task does not feed an integration check or review"
    );
    ensure!(
        affected.iter().all(|(_, _, s)| s != "claimed"),
        "an affected task is still claimed"
    );
    preflight(project, &commit)?;
    tx.execute(
        "INSERT INTO qiao_events(task_id,kind,status) VALUES (?1,'review_requested','queued')",
        [id],
    )?;
    tx.execute(
        "UPDATE inbox_tasks SET instruction=?2 WHERE id=?1",
        params![id, instruction],
    )?;
    let has_contracts: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='qiao_task_contracts')",
        [],
        |r| r.get(0),
    )?;
    for (affected_id, _, status) in &affected {
        if !invalidated.insert(*affected_id) {
            continue;
        }
        if has_contracts {
            tx.execute(
                "UPDATE qiao_task_contracts
                 SET current_input_version = current_input_version + 1,
                     task_rev = task_rev + 1
                 WHERE task_id=?1",
                [affected_id],
            )?;
            tx.execute(
                "UPDATE qiao_claim_leases SET active=0 WHERE task_id=?1 AND active=1",
                [affected_id],
            )?;
        }
        if status == "queued" {
            continue;
        }
        tx.execute(
            "INSERT INTO qiao_attempts(task_id,number,status,result)
             SELECT id,(SELECT COUNT(*)+1 FROM qiao_attempts WHERE task_id=?1),status,result
             FROM inbox_tasks WHERE id=?1",
            [affected_id],
        )?;
        if status != "blocked" {
            tx.execute(
                "UPDATE inbox_tasks SET status='queued',token=NULL,result=NULL WHERE id=?1",
                [affected_id],
            )?;
        }
    }
    if has_contracts {
        crate::state_machine::invalidate_review_candidates_in_tx(tx, id)?;
    }
    choice.apply(tx, id, attempt + 1)?;
    effort.apply(tx, id, attempt + 1)?;
    crate::retry::refresh_blocked(tx, id)?;
    task(tx, id)
}

impl Inbox {
    pub fn default_delivery_branch(&self) -> Result<String> {
        Ok(self.conn.query_row(
            "SELECT 'qiao/' || substr(replace(run_uuid, '-', ''), 1, 12)
             FROM qiao_run_meta WHERE singleton=1",
            [],
            |r| r.get(0),
        )?)
    }

    /// Pins the evidence, its attempt number and active `review_revision` to the same read transaction.
    pub fn review_candidate(&self, id: i64) -> Result<(Project, Task, u32)> {
        let (project, record, attempt, _) = self.review_candidate_with_revision(id)?;
        Ok((project, record, attempt))
    }

    pub fn review_candidate_with_revision(
        &self,
        id: i64,
    ) -> Result<(Project, Task, u32, Option<i64>)> {
        let (project, task, attempt, revision, _) = self.review_candidate_with_gate(id)?;
        Ok((project, task, attempt, revision))
    }

    pub fn review_candidate_with_gate(
        &self,
        id: i64,
    ) -> Result<(Project, Task, u32, Option<i64>, bool)> {
        let tx = self.conn.unchecked_transaction()?;
        let project = self
            .project()?
            .context("review requires a pinned Git pipeline")?;
        let record = task(&tx, id)?;
        let contract = crate::state_machine::load_task_contract(&tx, id)?;
        ensure!(
            record.status == "completed" && contract.required_output == RequiredOutput::GitCandidate,
            "expected a completed Git task"
        );
        let attempt = self.attempt_number(id)?;
        let project = self.attempt_project(&project, id, attempt)?;
        let commit = checked_commit(&record, &project)?;
        let gate_passed = crate::review_loop::review_gate_passed(&tx)?;
        let rev = if record.agent == "integrator" && gate_passed {
            self.active_review_candidate()?
                .filter(|c| {
                    c.integrator_task_id == id
                        && c.integrator_attempt == attempt
                        && c.commit_oid == commit
                })
                .map(|c| c.review_revision)
        } else {
            None
        };
        tx.commit()?;
        Ok((project, record, attempt, rev, gate_passed))
    }

    pub fn approval(&self) -> Result<Option<Approval>> {
        let exists: bool = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='qiao_approval' AND type='table')",
            [],
            |r| r.get(0),
        )?;
        if !exists {
            return Ok(None);
        }
        receipt(&self.conn)
    }

    /// Reopens a completed coding node and invalidates results that relied on
    /// it. No active claim can be silently taken away by a review.
    pub fn revise(&mut self, id: i64, expected_attempt: u32, feedback: &str) -> Result<Task> {
        self.revise_checked(id, expected_attempt, feedback, |_| Ok(()))
    }

    pub fn revise_checked(
        &mut self,
        id: i64,
        expected_attempt: u32,
        feedback: &str,
        preflight: impl FnOnce(&Project) -> Result<()>,
    ) -> Result<Task> {
        self.revise_with_model(
            id,
            expected_attempt,
            feedback,
            ModelChoice::Inherit,
            preflight,
        )
    }

    pub fn revise_with_model(
        &mut self,
        id: i64,
        expected_attempt: u32,
        feedback: &str,
        choice: ModelChoice<'_>,
        preflight: impl FnOnce(&Project) -> Result<()>,
    ) -> Result<Task> {
        self.revise_with_choices(
            id,
            expected_attempt,
            feedback,
            choice,
            ReasoningEffortChoice::Inherit,
            preflight,
        )
    }

    pub fn revise_with_choices(
        &mut self,
        id: i64,
        expected_attempt: u32,
        feedback: &str,
        choice: ModelChoice<'_>,
        effort: ReasoningEffortChoice<'_>,
        preflight: impl FnOnce(&Project) -> Result<()>,
    ) -> Result<Task> {
        self.revise_git_candidate(
            id,
            expected_attempt,
            feedback,
            choice,
            effort,
            |project, _| preflight(project),
        )
    }

    /// Check the previous attempt's pinned commit before invalidating any results.
    pub fn revise_git_candidate(
        &mut self,
        id: i64,
        expected_attempt: u32,
        feedback: &str,
        choice: ModelChoice<'_>,
        effort: ReasoningEffortChoice<'_>,
        preflight: impl FnOnce(&Project, &str) -> Result<()>,
    ) -> Result<Task> {
        validate_text(feedback, "review feedback")?;
        let project = self
            .project()?
            .context("revision requires a pinned Git pipeline")?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let reopened = revise_in_tx(
            &tx,
            &project,
            id,
            expected_attempt,
            feedback,
            choice,
            effort,
            &mut Default::default(),
            preflight,
        )?;
        tx.commit()?;
        Ok(reopened)
    }

    /// Own `approve.lock` across both short SQLite transactions and the Git operation
    /// between them. Opening/migrating the database must precede taking this lock.
    pub fn approve_review_revision(
        &mut self,
        id: i64,
        expect: &str,
        review_revision: i64,
        apply: impl FnOnce(&Task, bool) -> Result<()>,
    ) -> Result<()> {
        self.approve_with_delivery(
            id,
            expect,
            review_revision,
            &DeliveryOptions::default(),
            |_| Ok(None),
            |task, _, was_applying| apply(task, was_applying),
        )
        .map(|_| ())
    }

    pub fn approve_with_delivery(
        &mut self,
        id: i64,
        expect: &str,
        review_revision: i64,
        options: &DeliveryOptions,
        prepare: impl FnOnce(&Task) -> Result<Option<DeliveryReceipt>>,
        apply: impl FnOnce(&Task, Option<&DeliveryReceipt>, bool) -> Result<()>,
    ) -> Result<Option<DeliveryReceipt>> {
        let path = self
            .conn
            .path()
            .context("approval needs a file-backed inbox")?;
        let _approve_lock = crate::state_machine::acquire_approve_lock(std::path::Path::new(path))?;
        let delivery = if self.approval_state()?.is_some() {
            delivery_receipt(&self.conn)?
        } else {
            let (project, task, _, revision, gate) = self.review_candidate_with_gate(id)?;
            ensure!(
                gate,
                "model review requires a current approval; inspect review-verdicts and heal-status"
            );
            ensure!(
                revision == Some(review_revision),
                "stale review_revision {review_revision}"
            );
            ensure!(
                checked_commit(&task, &project)? == expect,
                "expected commit differs from the tested candidate"
            );
            // Before pinning the request, let the operator choose another destination if
            // the checkout is dirty or a target has diverged. Preparation can create an
            // unreferenced squash object, but cannot move a ref or alter a checkout.
            let prepared = prepare(&task)?;
            ensure!(
                match &prepared {
                    None => options.mode == DeliveryMode::FfOnly,
                    Some(r) =>
                        r.mode == options.mode
                            && options.mode != DeliveryMode::FfOnly
                            && full_oid(&r.delivered_commit),
                },
                "invalid Git delivery target"
            );
            prepared
        };
        let begin =
            self.begin_delivery_in_db(id, expect, review_revision, options, delivery.as_ref())?;
        if let ApprovalBeginOutcome::Proceed { was_applying, .. } = begin {
            apply(&self.get(id)?, delivery.as_ref(), was_applying)?;
            self.finalize_approval_in_db(id, expect, review_revision)?;
        }
        Ok(delivery)
    }

    /// Convenience wrapper for unit tests that resolves the single unrevised candidate (`review_revision = 1`);
    /// refuses if multiple candidate revisions exist so revised runs must pass an explicit `review_revision`.
    #[cfg(test)]
    fn approve_review(
        &mut self,
        id: i64,
        expect: &str,
        apply: impl FnOnce(&Task) -> Result<()>,
    ) -> Result<()> {
        let rev: i64 = match self.approval_state()? {
            Some((_, stored_rev, _, _)) => stored_rev,
            None => {
                let total: i64 = self.conn.query_row(
                    "SELECT COUNT(*) FROM qiao_review_candidates",
                    [],
                    |r| r.get(0),
                )?;
                ensure!(
                    total <= 1,
                    "run has multiple candidate revisions; call approve_review_revision with explicit review_revision"
                );
                self.active_review_candidate()?
                    .map(|c| c.review_revision)
                    .unwrap_or(1)
            }
        };
        self.approve_review_revision(id, expect, rev, |task, _| apply(task))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pipeline::Pipeline;
    use anyhow::bail;
    use serde_json::json;
    use std::{
        path::PathBuf,
        sync::{Arc, Barrier},
        thread,
    };

    fn fixture() -> Result<(tempfile::TempDir, Inbox, String)> {
        let tmp = tempfile::tempdir()?;
        let mut db = Inbox::open(&tmp.path().join("db"))?;
        let p = Project {
            workspace_kind: Default::default(),
            shadow_repo: None,
            root: PathBuf::from("/test/repo"),
            base: "1".repeat(40),
            branch: Some("refs/heads/main".into()),
        };
        let flow: Pipeline = serde_json::from_value(json!({"nodes":[
            {"id":"ui","agent":"claude","instruction":"build UI"},
            {"id":"api","agent":"codex","instruction":"build API"},
            {"id":"test","agent":"integrator","instruction":"check","needs":["ui","api"]},
            {"id":"report","agent":"agy","instruction":"report","needs":["test"]}
        ]}))?;
        db.submit_pipeline(&flow, "service", Some(&p))?;
        let change = serde_json::to_string(&json!({"project":p,"commit":"2".repeat(40)}))?;
        for agent in ["claude", "codex", "integrator", "agy"] {
            let t = db.claim(agent)?.unwrap();
            db.finish(t.id, &t.token.unwrap(), &change)?;
        }
        Ok((tmp, db, change))
    }

    #[test]
    fn revision_preserves_unrelated_work_and_retires_old_results() -> Result<()> {
        let (_tmp, mut db, change) = fixture()?;
        assert!(db.revise(1, 2, "stale").is_err());
        assert!(db.revise(1, 1, &"x".repeat(1024 * 1024)).is_err());
        db.revise(1, 1, "make button blue")?;
        assert_eq!(db.get(2)?.status, "completed");
        assert_eq!(db.attempt_number(2)?, 1);
        for id in [1, 3, 4] {
            let a = db.attempts(id)?;
            assert_eq!(
                (a[0].status.as_str(), a[0].result.as_deref()),
                ("completed", Some(change.as_str()))
            );
            assert_eq!(a[1].status, "queued");
        }
        assert!(db.claim("integrator")?.is_none());
        let ui = db.claim("claude")?.unwrap();
        assert!(ui.instruction.contains("make button blue"));
        db.finish(ui.id, &ui.token.unwrap(), &change)?;
        let check = db.claim("integrator")?.unwrap();
        assert!(db.revise(1, 2, "do not abandon the live check").is_err());
        db.finish(check.id, &check.token.unwrap(), &change)?;
        let report = db.claim("agy")?.unwrap();
        db.finish(report.id, &report.token.unwrap(), "ready")?;
        assert!(db.revise(1, 1, "late feedback").is_err());
        assert!(!serde_json::to_string(&db.events(0, 1000)?)?.contains("make button blue"));
        Ok(())
    }

    #[test]
    fn approval_receipt_replays_only_the_exact_successful_operation() -> Result<()> {
        let (tmp, mut db, _) = fixture()?;
        let hash = "2".repeat(40);
        assert!(db.approve_review(3, &"f".repeat(40), |_| panic!()).is_err());
        assert!(
            db.approve_review_revision(3, &hash, 1, |_, _| bail!("Git rejected"))
                .is_err()
        );
        assert!(db.approval()?.is_none());
        assert!(!db.project_run_metadata()?.approved);
        db.approve_review_revision(3, &hash, 1, |task, was_applying| {
            assert_eq!(task.id, 3);
            assert!(was_applying);
            let lock = std::fs::File::open(tmp.path().join("db.driver/approve.lock"))?;
            assert!(matches!(
                lock.try_lock(),
                Err(std::fs::TryLockError::WouldBlock)
            ));
            // Competing Git callers are excluded, but SQLite is free during Git I/O.
            let mut observer = Connection::open(tmp.path().join("db"))?;
            observer.busy_timeout(std::time::Duration::ZERO)?;
            observer
                .transaction_with_behavior(TransactionBehavior::Immediate)?
                .rollback()?;
            Ok(())
        })?;
        let mut db = Inbox::open(&tmp.path().join("db"))?;
        db.approve_review_revision(3, &hash, 1, |_, _| panic!("already applied"))?;
        assert_eq!(db.approval()?.unwrap().commit, hash);
        assert!(db.project_run_metadata()?.approved);
        assert!(
            db.approve_review_revision(1, &hash, 1, |_, _| panic!())
                .is_err()
        );
        assert!(db.revise(1, 1, "late").is_err());
        assert!(db.cancel_run().is_err());
        assert_eq!(
            db.events(0, 1000)?
                .iter()
                .filter(|e| e.kind == "review_approved")
                .count(),
            1
        );
        Ok(())
    }

    #[test]
    fn simultaneous_revision_and_approval_have_one_winner() -> Result<()> {
        let (tmp, mut db, _) = fixture()?;
        let mut other = Inbox::open(&tmp.path().join("db"))?;
        let barrier = Arc::new(Barrier::new(2));
        let b = barrier.clone();
        let reviewer = thread::spawn(move || {
            b.wait();
            other
                .approve_review_revision(3, &"2".repeat(40), 1, |_, _| Ok(()))
                .is_ok()
        });
        barrier.wait();
        let revised = db.revise(1, 1, "revise").is_ok();
        assert_ne!(revised, reviewer.join().unwrap());
        assert_ne!(revised, db.approval()?.is_some());
        Ok(())
    }

    #[test]
    fn migration_keeps_the_existing_journal_and_never_invents_an_approval() -> Result<()> {
        let (tmp, db, _) = fixture()?;
        let previous = db.latest_event_seq()?;
        db.conn.execute_batch(crate::models::V3_SCHEMA)?;
        db.conn.execute_batch(
            "DROP TRIGGER qiao_dispatch_claim; DROP TRIGGER qiao_dispatch_completion;
             DROP TABLE qiao_dispatch; DROP TABLE qiao_approval; PRAGMA user_version=1;",
        )?;
        drop(db);
        let path = tmp.path().join("db");
        let view = Inbox::open_read_only(&path)?;
        assert!(view.approval()?.is_none());
        let mut db = Inbox::open(&path)?;
        assert_eq!(db.latest_event_seq()?, previous);
        db.approve_review(3, &"2".repeat(40), |_| Ok(()))?;
        assert_eq!(view.approval()?.unwrap().task_id, 3);
        assert_eq!(db.latest_event_seq()?, previous + 1);
        Ok(())
    }

    #[test]
    fn a_failed_join_and_its_blocked_report_are_reopened_together() -> Result<()> {
        let (_tmp, mut db, change) = fixture()?;
        db.revise(1, 1, "first change")?;
        let ui = db.claim("claude")?.unwrap();
        db.finish(ui.id, &ui.token.unwrap(), &change)?;
        let check = db.claim("integrator")?.unwrap();
        db.fail(check.id, &check.token.unwrap(), "integration failed")?;
        assert_eq!(db.get(4)?.status, "blocked");
        db.revise(1, 2, "correct the failing integration")?;
        assert_eq!(db.get(3)?.status, "queued");
        assert_eq!(db.get(4)?.status, "queued");
        assert_eq!(
            db.attempts(3)?[1].result.as_deref(),
            Some("integration failed")
        );
        assert_eq!(db.attempts(4)?[1].status, "blocked");
        assert_eq!(db.attempt_number(2)?, 1);
        assert!(db.claim("integrator")?.is_none());
        db.cancel_run()?;
        assert!(db.revise(2, 1, "after cancellation").is_err());
        Ok(())
    }

    #[test]
    fn revision_choice_can_be_inherited_or_explicitly_reset_to_default() -> Result<()> {
        let (_tmp, mut db, change) = fixture()?;
        let before = serde_json::to_value(db.snapshot()?)?;
        assert!(
            db.revise_with_model(1, 1, "fix", ModelChoice::Set("--invalid"), |_| Ok(()))
                .is_err()
        );
        assert_eq!(serde_json::to_value(db.snapshot()?)?, before);
        for (attempt, choice, expected) in [
            (1, ModelChoice::Set("named"), Some("named")),
            (2, ModelChoice::Inherit, Some("named")),
            (3, ModelChoice::Default, None),
        ] {
            db.revise_with_model(1, attempt, "adjust", choice, |_| Ok(()))?;
            let task = db.claim("claude")?.unwrap();
            let token = task.token.unwrap();
            assert_eq!(db.claimed_model(task.id, &token)?.as_deref(), expected);
            assert!(db.attempts(task.id)?.last().unwrap().model_selected);
            db.finish(task.id, &token, &change)?;
        }
        Ok(())
    }

    #[test]
    fn review_pins_attempt_and_rechecks_git_under_the_approval_lock() -> Result<()> {
        let (tmp, mut db, change) = fixture()?;
        let (p, record, attempt) = db.review_candidate(1)?;
        assert_eq!(record.result.as_deref(), Some(change.as_str()));
        assert_eq!(attempt, 1);
        let mut observer = Inbox::open(&tmp.path().join("db"))?;
        observer.conn.busy_timeout(std::time::Duration::ZERO)?;
        let result = db.revise_checked(1, attempt, "review", |pinned| {
            assert_eq!(&p, pinned);
            assert!(
                observer
                    .conn
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .is_err()
            );
            bail!("Git already advanced")
        });
        assert!(result.is_err());
        assert_eq!(db.review_candidate(1)?.2, 1);
        db.revise_checked(1, 1, "review", |_| Ok(()))?;
        assert!(db.review_candidate(1).is_err());
        let t = db.claim("claude")?.unwrap();
        db.finish(t.id, &t.token.unwrap(), &change)?;
        assert_eq!(db.review_candidate(1)?.2, 2);
        Ok(())
    }

    #[test]
    fn partial_integration_cannot_approve_a_whole_run() -> Result<()> {
        let (_tmp, mut db, _) = fixture()?;
        db.conn
            .execute("DELETE FROM qiao_deps WHERE child_id=3 AND parent_id=2", [])?;
        let err = db
            .approve_review(3, &"2".repeat(40), |_| panic!("untested branch"))
            .unwrap_err();
        assert!(err.to_string().contains("does not cover every coding task"));
        assert!(db.approval()?.is_none());
        Ok(())
    }
}
