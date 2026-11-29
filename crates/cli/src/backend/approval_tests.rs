//! F6 uses a real target branch, detached candidates, check evidence and a persistent run.
use super::{approve, retry, review};
use crate::git::{self, Change};
use crate::{background, runner};
use anyhow::{Context, Result, ensure};
use qiao_core::{
    Inbox,
    pipeline::Project,
    state_machine::{ApprovalBeginOutcome, acquire_approve_lock},
};
use serde_json::json;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

fn git_at(path: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new("git")
        .current_dir(path)
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "commit.gpgSign=false",
            "-c",
            "user.name=Qiao Test",
            "-c",
            "user.email=test@localhost",
        ])
        .args(args)
        .output()?;
    ensure!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?.trim().into())
}

#[test]
fn agy_code_reaches_integration_and_approval_without_including_its_planner() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("repo");
    fs::create_dir(&root)?;
    git_at(&root, &["init", "-b", "main"])?;
    git_at(&root, &["commit", "--allow-empty", "-m", "baseline"])?;
    let project = git::project(&root)?;
    let db = tmp.path().join("run.sqlite");
    let mut inbox = Inbox::open(&db)?;
    let flow = serde_json::from_value(json!({"nodes":[
        {"id":"code","agent":"agy","role":"code","instruction":"Edit A"},
        {"id":"plan","agent":"agy","instruction":"Dispatch B","dispatch":{"agents":["codex"],"max_tasks":1}},
        {"id":"check","agent":"integrator","instruction":"Check both","needs":["plan","code"]}
    ]}))?;
    let ids = inbox.submit_pipeline(&flow, "test", Some(&project))?;
    let plan = inbox.claim("agy")?.unwrap();
    assert_eq!(plan.id, ids["plan"]);
    inbox.finish(
        plan.id,
        &plan.token.unwrap(),
        &json!({"summary":"Plan only","tasks":[{"id":"code","agent":"codex","instruction":"Edit B"}]}).to_string(),
    )?;
    assert!(inbox.task_id_for_key("code").is_err());
    let agy = inbox.claim_external_code(ids["code"], 1)?.unwrap();
    let token = agy.token.unwrap();
    let guard = background::try_task_guard(&db, agy.id)?.unwrap();
    assert!(retry(&db, agy.id, true, Some(1), None, false, None, false).is_err());
    assert_eq!(inbox.get(agy.id)?.status, "claimed");
    let agy_tree = git::worktree(&project, &tmp.path().join("agy"))?;
    fs::write(agy_tree.join("a"), "from AGY\n")?;
    let agy_change = git::capture(&project, &agy_tree, "wrote A")?;
    inbox.finish_external_code(agy.id, 1, &token, &serde_json::to_string(&agy_change)?)?;
    drop(guard);
    let native = inbox.claim("codex")?.unwrap();
    let native_tree = git::worktree(&project, &tmp.path().join("native"))?;
    fs::write(native_tree.join("b"), "from native\n")?;
    let native_change = git::capture(&project, &native_tree, "wrote B")?;
    inbox.finish(
        native.id,
        &native.token.unwrap(),
        &serde_json::to_string(&native_change)?,
    )?;

    let integrated = runner::integrate(
        &db,
        &mut inbox,
        &project,
        |_, _| tmp.path().join("integration"),
        &[
            "/bin/sh".into(),
            "-c".into(),
            "test -f a && test -f b".into(),
        ],
    )?
    .context("no integration claim")?;
    assert_eq!(integrated.id, ids["check"]);
    let evidence = review(&db, integrated.id)?;
    assert_eq!(git_at(&root, &["rev-parse", "HEAD"])?, project.base);
    approve(
        &db,
        &root,
        integrated.id,
        &evidence.commit,
        evidence
            .review_revision
            .context("missing review revision")?,
    )?;
    assert_eq!(fs::read_to_string(root.join("a"))?, "from AGY\n");
    assert_eq!(fs::read_to_string(root.join("b"))?, "from native\n");
    assert_eq!(git_at(&root, &["rev-parse", "HEAD"])?, evidence.commit);
    Ok(())
}

struct Run {
    tmp: tempfile::TempDir,
    db: PathBuf,
    project: Project,
    worker: Change,
    integration: Change,
    code: i64,
    task: i64,
}

impl Run {
    fn new() -> Result<Self> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().join("repo");
        fs::create_dir(&root)?;
        git_at(&root, &["init", "-b", "main"])?;
        git_at(&root, &["commit", "--allow-empty", "-m", "baseline"])?;
        let project = git::project(&root)?;
        let db = tmp.path().join("run.sqlite");
        let mut inbox = Inbox::open(&db)?;
        let flow = serde_json::from_value(json!({"nodes":[
            {"id":"code","agent":"codex","instruction":"write file"},
            {"id":"check","agent":"integrator","instruction":"test file","needs":["code"]}
        ]}))?;
        let ids = inbox.submit_pipeline(&flow, "test", Some(&project))?;
        let path = git::worktree(&project, &tmp.path().join("worker"))?;
        fs::write(path.join("file"), "tested\n")?;
        let worker = git::capture(&project, &path, "wrote file")?;
        let integration = git::integrate(
            &project,
            &tmp.path().join("check"),
            std::slice::from_ref(&worker),
            &["test".into(), "-f".into(), "file".into()],
        )?;
        let run = Self {
            tmp,
            db,
            project,
            worker,
            integration,
            code: ids["code"],
            task: ids["check"],
        };
        run.deliver()?;
        assert_ne!(run.project.base, run.integration.commit);
        Ok(run)
    }

    fn deliver(&self) -> Result<()> {
        let mut db = Inbox::open(&self.db)?;
        for (agent, change) in [("codex", &self.worker), ("integrator", &self.integration)] {
            let claim = db.claim(agent)?.context("no ready task")?;
            db.finish(
                claim.id,
                &claim.token.unwrap(),
                &serde_json::to_string(&change)?,
            )?;
        }
        Ok(())
    }

    fn revision(&self) -> Result<i64> {
        let evidence = review(&self.db, self.task)?;
        assert_eq!(evidence.commit, self.integration.commit);
        evidence
            .review_revision
            .context("missing revision in review")
    }

    fn begin_then_stop(&self, revision: i64) -> Result<()> {
        let mut db = Inbox::open(&self.db)?;
        let _lock = acquire_approve_lock(&self.db)?;
        assert!(matches!(
            db.begin_approval_in_db(self.task, &self.integration.commit, revision)?,
            ApprovalBeginOutcome::Proceed {
                was_applying: false,
                ..
            }
        ));
        self.assert_state("applying", revision)
    }

    fn approve(&self, rev: i64) -> Result<()> {
        approve(
            &self.db,
            &self.project.root,
            self.task,
            &self.integration.commit,
            rev,
        )
    }

    fn head(&self) -> Result<String> {
        git_at(&self.project.root, &["rev-parse", "HEAD"])
    }

    fn assert_state(&self, state: &str, rev: i64) -> Result<()> {
        let db = Inbox::open_read_only(&self.db)?;
        assert_eq!(
            db.approval_state()?,
            Some((
                state.into(),
                rev,
                self.task,
                self.integration.commit.clone()
            ))
        );
        assert_eq!(
            db.events(0, 100)?
                .iter()
                .filter(|e| e.kind == "review_approved")
                .count(),
            usize::from(state == "approved")
        );
        Ok(())
    }
}

#[test]
fn snapshot_identifies_the_published_integration_when_checks_finish_out_of_id_order() -> Result<()> {
    let run = Run::new()?;
    let path = run.tmp.path().join("two-checks.sqlite");
    let mut db = Inbox::open(&path)?;
    let graph = serde_json::from_value(json!({"nodes":[
        {"id":"first","agent":"codex","instruction":"write file"},
        {"id":"late","agent":"claude","instruction":"check file"},
        {"id":"last_check","agent":"integrator","instruction":"last check","needs":["first","late"]},
        {"id":"first_check","agent":"integrator","instruction":"first check","needs":["first"]}
    ]}))?;
    let ids = db.submit_pipeline(&graph, "two checks", Some(&run.project))?;
    assert!(ids["last_check"] < ids["first_check"]);
    for (node, agent, result) in [
        ("first", "codex", &run.worker),
        ("first_check", "integrator", &run.integration),
        ("late", "claude", &run.worker),
        ("last_check", "integrator", &run.integration),
    ] {
        let task = db.claim(agent)?.context("missing task")?;
        assert_eq!(task.id, ids[node]);
        db.finish(
            task.id,
            &task.token.unwrap(),
            &serde_json::to_string(result)?,
        )?;
    }
    let snapshot = db.snapshot()?;
    let target = snapshot.active_review_task_id.context("missing candidate")?;
    assert_eq!(target, ids["last_check"]);
    assert!(review(&path, ids["first_check"])?.review_revision.is_none());
    let reviewed = review(&path, target)?;
    assert_eq!(snapshot.active_review_revision, reviewed.review_revision);
    approve(
        &path,
        &run.project.root,
        target,
        &reviewed.commit,
        reviewed.review_revision.unwrap(),
    )?;
    assert_eq!(
        git_at(&run.project.root, &["rev-parse", "HEAD"])?,
        reviewed.commit
    );
    Ok(())
}

#[test]
fn f6_same_commit_retested_under_another_revision_requires_a_new_review() -> Result<()> {
    let mut r = Run::new()?;
    let old = r.revision()?;
    Inbox::open(&r.db)?.revise(r.code, 1, "please run the check again")?;
    let retested = git::integrate(
        &r.project,
        &r.tmp.path().join("recheck"),
        std::slice::from_ref(&r.worker),
        &["test".into(), "-f".into(), "file".into()],
    )?;
    assert_eq!(retested.commit, r.integration.commit);
    r.integration = retested;
    r.deliver()?;
    let current = r.revision()?;
    assert!(current > old);
    assert!(
        r.approve(old)
            .unwrap_err()
            .to_string()
            .contains("stale review_revision")
    );
    assert!(Inbox::open_read_only(&r.db)?.approval_state()?.is_none());
    assert_eq!(r.head()?, r.project.base);
    r.approve(current)?;
    r.assert_state("approved", current)
}

#[test]
fn f6_recover_at_base_validates_evidence_and_fast_forwards_only_a_clean_target() -> Result<()> {
    let r = Run::new()?;
    let rev = r.revision()?;
    r.begin_then_stop(rev)?;
    let pending = r.project.root.join("local-notes");
    fs::write(&pending, "mine")?;
    assert!(
        r.approve(rev)
            .unwrap_err()
            .to_string()
            .contains("pending changes")
    );
    assert_eq!(r.head()?, r.project.base);
    r.assert_state("applying", rev)?;
    assert_eq!(fs::read_to_string(&pending)?, "mine");
    fs::remove_file(pending)?;
    r.approve(rev)?;
    assert_eq!(r.head()?, r.integration.commit);
    r.approve(rev)?;
    r.assert_state("approved", rev)
}

#[test]
fn f6_recover_at_candidate_repairs_only_the_receipt_on_the_pinned_branch() -> Result<()> {
    let r = Run::new()?;
    let rev = r.revision()?;
    r.begin_then_stop(rev)?;
    git::approve(&r.project, &r.integration, &r.integration.commit)?; // stop after FF, before SQLite finalize
    git_at(&r.project.root, &["switch", "-c", "other"])?;
    assert!(
        r.approve(rev).is_err(),
        "same HEAD on a different branch is not a witness"
    );
    r.assert_state("applying", rev)?;
    git_at(&r.project.root, &["switch", "main"])?;
    fs::rename(&r.integration.worktree, r.tmp.path().join("retired"))?;
    fs::write(r.project.root.join("file"), "uncommitted after merge")?;
    r.approve(rev)?;
    r.approve(rev)?;
    assert_eq!(r.head()?, r.integration.commit);
    assert_eq!(
        fs::read_to_string(r.project.root.join("file"))?,
        "uncommitted after merge"
    );
    r.assert_state("approved", rev)
}

#[test]
fn f6_unexpected_target_head_preserves_applying_and_the_operators_commit() -> Result<()> {
    let r = Run::new()?;
    let rev = r.revision()?;
    r.begin_then_stop(rev)?;
    git_at(
        &r.project.root,
        &["commit", "--allow-empty", "-m", "independent change"],
    )?;
    let other = r.head()?;
    assert_ne!(other, r.integration.commit);
    assert!(
        r.approve(rev)
            .unwrap_err()
            .to_string()
            .contains("paused in applying")
    );
    assert!(r.approve(rev + 1).is_err());
    assert_eq!(r.head()?, other);
    r.assert_state("applying", rev)
}
