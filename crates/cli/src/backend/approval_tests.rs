//! F6 uses a real target branch, detached candidates, check evidence and a persistent run.
use super::{approve, retry, review};
use crate::git::{self, Change};
use crate::{background, runner};
use anyhow::{Context, Result, ensure};
use qiao_core::{
    Inbox,
    pipeline::Project,
    review::{DeliveryMode, DeliveryOptions},
    state_machine::{ApprovalBeginOutcome, acquire_approve_lock},
};
use serde_json::{Value, json};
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
    assert!(retry(&db, agy.id, true, Some(1), None, false, None, false, None).is_err());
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
        Default::default(),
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
        Self::with_worker(|_, _| Ok(()))
    }

    fn with_worker(edit: impl FnOnce(&Project, &Path) -> Result<()>) -> Result<Self> {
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
        edit(&project, &path)?;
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
            Default::default(),
        )
        .map(|_| ())
    }

    fn head(&self) -> Result<String> {
        git_at(&self.project.root, &["rev-parse", "HEAD"])
    }

    fn api(&self, request: Value) -> Result<Value> {
        crate::api::dispatch(&self.db, serde_json::from_value(request)?)
    }

    fn approve_request(&self, options: Value) -> Result<Value> {
        let mut request = json!({"op":"approve","project":self.project.root,"task":self.task,
            "expect":self.integration.commit,"review_revision":self.revision()?});
        request
            .as_object_mut()
            .unwrap()
            .extend(options.as_object().unwrap().clone());
        Ok(request)
    }

    fn hotfix_and_edit(&self) -> Result<(String, Vec<u8>)> {
        let root = &self.project.root;
        fs::write(root.join("hotfix"), "urgent fix\n")?;
        git_at(root, &["add", "hotfix"])?;
        git_at(root, &["commit", "-m", "hotfix on main"])?;
        git_at(root, &["switch", "-c", "support"])?;
        fs::write(root.join("hotfix"), "staged edit\n")?;
        git_at(root, &["add", "hotfix"])?;
        fs::write(root.join("hotfix"), "working edit\n")?;
        fs::write(root.join("file"), "my untracked file\n")?;
        Ok((self.head()?, fs::read(root.join(".git/index"))?))
    }

    fn assert_edits(&self, saved: &(String, Vec<u8>)) -> Result<()> {
        let root = &self.project.root;
        assert_eq!(
            git_at(root, &["symbolic-ref", "--short", "HEAD"])?,
            "support"
        );
        assert_eq!(self.head()?, saved.0);
        assert_eq!(git_at(root, &["rev-parse", "main"])?, saved.0);
        assert_eq!(fs::read(root.join(".git/index"))?, saved.1);
        assert_eq!(fs::read_to_string(root.join("hotfix"))?, "working edit\n");
        assert_eq!(
            fs::read_to_string(root.join("file"))?,
            "my untracked file\n"
        );
        Ok(())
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
        Default::default(),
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

#[test]
fn n3_revise_keeps_the_previous_candidate_and_base_after_main_changes() -> Result<()> {
    let r = Run::new()?;
    let saved = r.hotfix_and_edit()?;
    let request =
        json!({"op":"revise","task":r.code,"expected_attempt":1,"feedback":"add a second file"});
    r.api(request.clone())?;
    assert!(r.api(request).is_err());
    let inbox = Inbox::open(&r.db)?;
    let attempts = inbox.attempts(r.code)?;
    let prior: Change = serde_json::from_str(attempts[0].result.as_deref().unwrap())?;
    assert_eq!(prior.commit, r.worker.commit);
    let pinned = crate::project_for(&inbox, &r.project.root)?;
    assert_eq!(pinned, r.project);
    let revised =
        git::worktree_with_inputs(&pinned, &r.tmp.path().join("revision"), Some(&prior), &[])?;
    assert_eq!(git_at(&revised, &["rev-parse", "HEAD"])?, prior.commit);
    assert_eq!(fs::read_to_string(revised.join("file"))?, "tested\n");
    assert!(!revised.join("hotfix").exists());
    fs::write(revised.join("second"), "revision\n")?;
    let new = git::capture(&pinned, &revised, "revised")?;
    assert_eq!(git_at(&revised, &["rev-parse", "HEAD^"])?, prior.commit);
    assert_eq!(new.project.base, r.project.base);
    assert!(r.api(json!({"op":"export_patch","task":r.task})).is_err());
    r.assert_edits(&saved)
}

#[test]
fn n3_branch_updates_existing_ref_with_dirty_switched_advanced_main() -> Result<()> {
    let r = Run::new()?;
    let saved = r.hotfix_and_edit()?;
    let rev = r.revision()?;
    assert!(
        r.api(r.approve_request(json!({"mode":"ff-only"}))?)
            .is_err()
    );
    git_at(
        &r.project.root,
        &["branch", "delivery/feature", &r.project.base],
    )?;
    let request = r.approve_request(json!({"mode":"branch","target_branch":"delivery/feature"}))?;
    let result = r.api(request.clone())?;
    assert_eq!(result["approved"], r.integration.commit);
    assert_eq!(result["delivered_commit"], r.integration.commit);
    assert_eq!(result["target_branch"], "delivery/feature");
    assert_eq!(
        git_at(&r.project.root, &["rev-parse", "delivery/feature"])?,
        r.integration.commit
    );
    assert_eq!(r.api(request)?, result);
    assert!(r.approve(rev).is_err());
    r.assert_state("approved", rev)?;
    r.assert_edits(&saved)
}

#[test]
fn n3_branch_default_is_stable_and_works_from_a_detached_checkout() -> Result<()> {
    let r = Run::new()?;
    git_at(&r.project.root, &["switch", "--detach"])?;
    let request = r.approve_request(json!({"mode":"branch"}))?;
    let result = r.api(request.clone())?;
    let target = result["target_branch"].as_str().unwrap();
    assert!(target.starts_with("qiao/") && target.len() == 17);
    assert_eq!(
        git_at(&r.project.root, &["rev-parse", target])?,
        r.integration.commit
    );
    assert_eq!(r.api(request)?, result);
    assert_eq!(r.head()?, r.project.base);
    assert!(!r.project.root.join("file").exists());
    Ok(())
}

#[test]
fn n3_branch_respects_filesystem_aliases_and_a_rebase_in_a_linked_worktree() -> Result<()> {
    let r = Run::new()?;
    let root = &r.project.root;
    let other = r.tmp.path().join("rebasing");
    git_at(
        root,
        &["worktree", "add", "-b", "topic", other.to_str().unwrap()],
    )?;
    // Pause a real rebase while the branch tip is still an ancestor of our delivery.
    assert!(git_at(&other, &["rebase", "--root", "--exec", "false"]).is_err());
    assert_eq!(
        git_at(&other, &["rev-parse", "--abbrev-ref", "HEAD"])?,
        "HEAD"
    );
    let request = r.approve_request(json!({"mode":"branch","target_branch":"topic"}))?;
    assert!(r.api(request).is_err());
    assert_eq!(git_at(root, &["rev-parse", "topic"])?, r.project.base);
    git_at(&other, &["rebase", "--abort"])?;
    if root.join(".git/refs/heads/MAIN").exists() {
        git_at(root, &["switch", "--orphan", "scratch"])?;
        let alias = r.approve_request(json!({"mode":"branch","target_branch":"SCRATCH"}))?;
        assert!(r.api(alias).is_err());
        assert!(git_at(root, &["rev-parse", "--verify", "HEAD"]).is_err());
        git_at(root, &["switch", "main"])?;
    }
    let different_case = r.approve_request(json!({"mode":"branch","target_branch":"MAIN"}))?;
    if root.join(".git/refs/heads/MAIN").exists() {
        assert!(r.api(different_case).is_err());
        assert!(Inbox::open_read_only(&r.db)?.approval_state()?.is_none());
    } else {
        assert_eq!(
            r.api(different_case)?["delivered_commit"],
            r.integration.commit
        );
    }
    assert_eq!(r.head()?, r.project.base);
    Ok(())
}

#[test]
fn n3_rejects_invalid_options_occupied_targets_and_divergent_history() -> Result<()> {
    let r = Run::new()?;
    let root = &r.project.root;
    let occupied = r.tmp.path().join("other-tree");
    git_at(
        root,
        &[
            "worktree",
            "add",
            "-b",
            "reviewing",
            occupied.to_str().unwrap(),
        ],
    )?;
    let saved = r.hotfix_and_edit()?;
    for options in [
        json!({"mode":"branch","target_branch":"bad..name"}),
        json!({"mode":"branch","target_branch":"@{-1}"}),
        json!({"mode":"branch","target_branch":"support"}),
        json!({"mode":"branch","target_branch":"reviewing"}),
        json!({"mode":"branch","target_branch":"main"}),
        json!({"mode":"squash","target_branch":"main"}),
        json!({"mode":"squash"}),
        json!({"mode":"ff-only","target_branch":"elsewhere"}),
        json!({"mode":"branch","message":"unused"}),
        json!({"mode":"squash","message":" "}),
    ] {
        assert!(
            r.api(r.approve_request(options.clone())?).is_err(),
            "{options}"
        );
    }
    assert_eq!(git_at(&occupied, &["rev-parse", "HEAD"])?, r.project.base);
    assert!(Inbox::open_read_only(&r.db)?.approval_state()?.is_none());
    r.assert_edits(&saved)
}

#[test]
fn n3_squash_on_a_clean_current_branch_uses_local_author_and_one_parent() -> Result<()> {
    let r = Run::with_worker(|project, worker| {
        git_at(
            &project.root,
            &["config", "--local", "user.name", "Local Developer"],
        )?;
        git_at(
            &project.root,
            &["config", "--local", "user.email", "local@example.test"],
        )?;
        git::capture(project, worker, "first commit")?;
        fs::write(worker.join("second"), "second commit\n")?;
        Ok(())
    })?;
    let root = &r.project.root;
    let author = |commit: &str| {
        git_at(
            root,
            &["show", "-s", "--format=%an <%ae>|%cn <%ce>", commit],
        )
    };
    let identity = "Local Developer <local@example.test>|Local Developer <local@example.test>";
    assert_eq!(author(&r.worker.commit)?, identity);
    git_at(root, &["switch", "-c", "release"])?;
    fs::write(root.join("mine"), "pending")?;
    let message = "Release notes\n\n保留第二段。";
    let request = r.approve_request(json!({"mode":"squash","message":message}))?;
    assert!(r.api(request.clone()).is_err());
    assert_eq!(r.head()?, r.project.base);
    fs::remove_file(root.join("mine"))?;
    let result = r.api(request.clone())?;
    let squash = r.head()?;
    assert_ne!(squash, r.integration.commit);
    assert_eq!(result["approved"], r.integration.commit);
    assert_eq!(result["delivered_commit"], squash);
    assert_eq!(result["target_branch"], "release");
    assert_eq!(
        git_at(root, &["show", "-s", "--format=%P", &squash])?,
        r.project.base
    );
    assert_eq!(
        git_at(root, &["show", "-s", "--format=%B", &squash])?,
        message
    );
    assert_eq!(author(&squash)?, identity);
    assert_eq!(
        git_at(root, &["rev-parse", "HEAD^{tree}"])?,
        git_at(
            root,
            &["rev-parse", &format!("{}^{{tree}}", r.integration.commit)]
        )?
    );
    assert_eq!(git_at(root, &["rev-parse", "main"])?, r.project.base);
    assert_eq!(fs::read_to_string(root.join("second"))?, "second commit\n");
    assert_eq!(git_at(root, &["status", "--porcelain"])?, "");
    assert_eq!(r.api(request)?, result);
    let receipt = r.api(json!({"op":"snapshot"}))?;
    assert_eq!(receipt["approval"]["commit"], r.integration.commit);
    assert_eq!(receipt["approval"]["delivered_commit"], squash);
    Ok(())
}

#[test]
fn n3_squash_to_named_branch_recovers_its_exact_commit_and_message_once() -> Result<()> {
    let r = Run::with_worker(|project, _| {
        // Empty local identity also isolates this fixture from a developer's global Git config.
        for key in ["user.name", "user.email"] {
            git_at(&project.root, &["config", "--local", key, ""])?;
        }
        Ok(())
    })?;
    assert_eq!(
        git_at(
            &r.project.root,
            &["show", "-s", "--format=%an <%ae>", &r.worker.commit]
        )?,
        "Qiao <qiao@localhost>"
    );
    let saved = r.hotfix_and_edit()?;
    let rev = r.revision()?;
    let target = "delivery/recovered";
    git_at(&r.project.root, &["branch", target, &r.project.base])?;
    let request = r.approve_request(json!({"mode":"squash","target_branch":target}))?;
    let options = DeliveryOptions {
        mode: DeliveryMode::Squash,
        target_dir: None,
        target_branch: Some(target.into()),
        message: None,
    };
    let stopped = Inbox::open(&r.db)?.approve_with_delivery(
        r.task,
        &r.integration.commit,
        rev,
        &options,
        |_| git::prepare_delivery(&r.project, &r.integration, &r.integration.commit, &options),
        |_, receipt, recovering| {
            git::deliver(
                &r.project,
                &r.integration,
                &r.integration.commit,
                &options,
                receipt,
                recovering,
            )?;
            anyhow::bail!("stop before receipt")
        },
    );
    assert_eq!(stopped.unwrap_err().to_string(), "stop before receipt");
    r.assert_state("applying", rev)?;
    let squash = git_at(&r.project.root, &["rev-parse", target])?;
    assert_eq!(
        git_at(&r.project.root, &["show", "-s", "--format=%P", target])?,
        r.project.base
    );
    assert_eq!(
        git_at(
            &r.project.root,
            &["show", "-s", "--format=%an <%ae>", target]
        )?,
        "Qiao <qiao@localhost>"
    );
    git_at(
        &r.project.root,
        &["config", "--local", "user.name", "Changed identity"],
    )?;
    fs::rename(&r.integration.worktree, r.tmp.path().join("retired"))?;
    for (key, value) in [
        ("message", "substitute"),
        ("mode", "branch"),
        ("target_branch", "other"),
    ] {
        let mut different = request.clone();
        different[key] = json!(value);
        assert!(r.api(different).is_err());
    }
    assert_eq!(r.api(request.clone())?["delivered_commit"], squash);
    assert_eq!(r.api(request)?["delivered_commit"], squash);
    r.assert_state("approved", rev)?;
    r.assert_edits(&saved)
}

#[test]
fn n3_export_patch_round_trips_the_entire_tested_tree() -> Result<()> {
    let r = Run::with_worker(|_, worker| {
        fs::write(worker.join("large text"), "a full line\n".repeat(32 * 1024))?;
        fs::write(worker.join("image.bin"), [0, 255, 1, 0, 2, 0, 3])?;
        fs::write(worker.join("no newline"), "最后一行")?;
        Ok(())
    })?;
    let root = &r.project.root;
    let saved = r.hotfix_and_edit()?;
    git_at(root, &["config", "diff.noprefix", "true"])?;
    fs::write(
        r.integration.worktree.join("untracked-check-output"),
        "runtime only",
    )?;
    let preview = review(&r.db, r.task)?;
    assert!(preview.artifacts.diff_truncated);
    let export = r.api(json!({"op":"export_patch","task":r.task}))?;
    assert_eq!(export["commit"], preview.commit);
    assert_eq!(export["base"], r.project.base);
    assert_eq!(export["review_revision"], preview.review_revision.unwrap());
    let patch = export["patch"].as_str().unwrap();
    assert!(
        patch.len() > 256 * 1024 && patch.ends_with('\n') && patch.contains("GIT binary patch")
    );
    assert!(!patch.contains("untracked-check-output"));
    let input = r.tmp.path().join("candidate.patch");
    fs::write(&input, patch)?;
    let fresh = git::worktree(&r.project, &r.tmp.path().join("apply-here"))?;
    git_at(&fresh, &["apply", "--index", input.to_str().unwrap()])?;
    assert_eq!(
        git_at(&fresh, &["write-tree"])?,
        git_at(
            root,
            &["rev-parse", &format!("{}^{{tree}}", preview.commit)]
        )?
    );
    assert!(r.api(json!({"op":"export_patch","task":r.code})).is_err());
    fs::remove_file(r.integration.check_log.as_deref().unwrap())?;
    assert!(r.api(json!({"op":"export_patch","task":r.task})).is_err());
    assert!(Inbox::open_read_only(&r.db)?.approval_state()?.is_none());
    r.assert_edits(&saved)
}

#[test]
fn n3_export_patch_preserves_non_utf8_text_and_default_ff_reply() -> Result<()> {
    let r = Run::with_worker(|_, worker| {
        fs::write(worker.join("latin1"), b"caf\xe9\n")?;
        Ok(())
    })?;
    let mut bytes = Vec::new();
    super::export_patch(&r.db, r.task, &mut bytes)?;
    let wire = r.api(json!({"op":"export_patch","task":r.task}))?;
    assert!(wire["patch"].is_null());
    assert_eq!(
        serde_json::from_value::<Vec<u8>>(wire["patch_bytes"].clone())?,
        bytes
    );
    assert!(bytes.windows(5).any(|w| w == b"caf\xe9\n"));
    let rev = r.revision()?;
    let result = r.api(r.approve_request(json!({}))?)?;
    assert_eq!(
        result,
        json!({"approved":r.integration.commit,"review_revision":rev})
    );
    assert_eq!(r.head()?, r.integration.commit);
    r.assert_state("approved", rev)
}
