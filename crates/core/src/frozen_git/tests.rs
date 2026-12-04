use super::*;
use crate::{
    Inbox,
    contracts::builtin_services,
    pipeline::{Pipeline, Project},
    state_machine::{GuidanceEffectMode, GuidanceScope, TakeoverBaseMode},
};
use rusqlite::{Connection, params};
use serde_json::{Value, json};

fn git(root: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new("git")
        .current_dir(root)
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=test@localhost",
            "-c",
            "commit.gpgSign=false",
        ])
        .args(args)
        .output()?;
    ensure!(
        out.status.success(),
        "git {:?}: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?.trim_end().to_owned())
}
struct Fixture {
    temp: tempfile::TempDir,
    project: Project,
    db: PathBuf,
}
impl Fixture {
    fn new() -> Result<Self> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("repo");
        fs::create_dir(&root)?;
        git(&root, &["init", "-q", "-b", "main"])?;
        fs::write(root.join("file.txt"), "red\nmid1\nmid2\nmid3\nmid4\nblue\n")?;
        git(&root, &["add", "file.txt"])?;
        git(&root, &["commit", "-qm", "base"])?;
        let base = git(&root, &["rev-parse", "HEAD"])?;
        let db = temp.path().join("db");
        Ok(Self {
            temp,
            db,
            project: Project {
                workspace_kind: Default::default(),
                shadow_repo: None,
                root,
                base,
                branch: Some("refs/heads/main".into()),
            },
        })
    }
    fn code(&self, side: &str, content: &str) -> Result<String> {
        self.code_from(&self.project.base, side, content)
    }
    fn code_from(&self, base: &str, side: &str, content: &str) -> Result<String> {
        let path = self.temp.path().join(side);
        git(
            &self.project.root,
            &["worktree", "add", "--detach", path.to_str().unwrap(), base],
        )?;
        fs::write(path.join("file.txt"), content)?;
        git(&path, &["add", "file.txt"])?;
        git(&path, &["commit", "-qm", side])?;
        git(&path, &["rev-parse", "HEAD"])
    }
    fn stored(&self, task: i64) -> Result<(String, String, String, Value)> {
        let (base,tree,run,raw):(String,String,String,String)=Connection::open(&self.db)?.query_row("SELECT base_commit_oid,tree_oid,run_uuid,omitted_manifest_json FROM qiao_input_snapshots, qiao_run_meta WHERE task_id=?1 ORDER BY snapshot_id DESC LIMIT 1",[task],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)))?;
        Ok((base, tree, run, serde_json::from_str(&raw)?))
    }
}

#[test]
fn coding_status_is_scoped_to_the_current_receipt_and_exact_code_lineage() -> Result<()> {
    let f = Fixture::new()?;
    let p = &f.project;
    let flow: Pipeline = serde_json::from_value(json!({"nodes":[
        {"id":"backend","agent":"agy","role":"code","instruction":"private code instruction"},
        {"id":"next","agent":"codex","instruction":"follow up","needs":["backend"]},
        {"id":"exact","agent":"integrator","instruction":"check both","needs":["backend","next"]},
        {"id":"indirect","agent":"integrator","instruction":"check follow-up","needs":["next"]},
        {"id":"foreign","agent":"agy","role":"code","instruction":"unrelated work"},
        {"id":"unrelated","agent":"integrator","instruction":"other check","needs":["foreign"]}
    ]}))?;
    let mut db = Inbox::open(&f.db)?;
    let ids = db.submit_pipeline(&flow, "private request", Some(p))?;
    let (code, exact, indirect) = (ids["backend"], ids["exact"], ids["indirect"]);
    let token = db.claim_external_code(code, 1)?.unwrap().token.unwrap();
    let reader = Inbox::open_read_only(&f.db)?;
    for (id, attempt, receipt) in [
        (code, 1, "bad"),
        (code, 1, &"0".repeat(64)),
        (code, 2, token.as_str()),
        (ids["next"], 1, token.as_str()),
    ] {
        assert_eq!(
            reader
                .coding_status(id, attempt, receipt)
                .err()
                .unwrap()
                .to_string(),
            "coding attempt or receipt does not match"
        );
    }
    let status = reader.coding_status(code, 1, &token)?;
    assert!(!status.awaiting_integration());
    assert_eq!(
        serde_json::to_value(status)?,
        json!({
            "id":code,"attempt":1,"status":"claimed","commit":null,"integrations":[
                {"id":exact,"attempt":1,"status":"queued","commit":null},
                {"id":indirect,"attempt":1,"status":"queued","commit":null}
            ]
        })
    );

    let (_, credential) = db.issue_service_credential("agy", 100)?;
    let service_claim = db
        .claim_service_task_at(&credential, "other claim", None, || 101, || Ok(()))?
        .unwrap();
    assert_eq!(service_claim.task_id, ids["foreign"]);
    assert_eq!(
        reader
            .coding_status(
                service_claim.task_id,
                service_claim.attempt,
                &service_claim.token
            )
            .err()
            .unwrap()
            .to_string(),
        "coding attempt or receipt does not match"
    );

    let source = f.code("backend", "RED\nmid1\nmid2\nmid3\nmid4\nblue\n")?;
    let tested = f.code_from(&source, "tested", "RED\nmid1\nmid2\nmid3\nmid4\nBLUE\n")?;
    let sibling = f.code("sibling", "red\nmid1\nmid2\nmid3\nmid4\nBLUE\n")?;
    let candidate =
        |commit: &str| json!({"project":p,"commit":commit,"summary":"private output"}).to_string();
    db.finish_external_code(code, 1, &token, &candidate(&source))?;
    assert!(
        reader
            .coding_status(code, 1, &token)?
            .awaiting_integration()
    );
    let next = db.claim("codex")?.unwrap();
    db.finish(next.id, &next.token.unwrap(), &candidate(&sibling))?;
    let check = db.claim("integrator")?.unwrap();
    assert_eq!(check.id, exact);
    db.finish(exact, &check.token.unwrap(), &candidate(&tested))?;
    let check = db.claim("integrator")?.unwrap();
    assert_eq!(check.id, indirect);
    db.finish(indirect, &check.token.unwrap(), &candidate(&sibling))?;
    let status = reader.coding_status(code, 1, &token)?;
    assert!(!status.awaiting_integration());
    assert_eq!(
        serde_json::to_value(status)?,
        json!({
            "id":code,"attempt":1,"status":"completed","commit":source,"integrations":[
                {"id":exact,"attempt":1,"status":"completed","commit":tested},
                {"id":indirect,"attempt":1,"status":"not_included","commit":null}
            ]
        })
    );

    db.revise(code, 1, "revise the backend")?;
    assert!(reader.coding_status(code, 1, &token).is_err());
    let token = db.claim_external_code(code, 2)?.unwrap().token.unwrap();
    assert!(db.cancel_run()?);
    let status = reader.coding_status(code, 2, &token)?;
    assert!(!status.awaiting_integration());
    assert_eq!(
        serde_json::to_value(status)?,
        json!({
            "id":code,"attempt":2,"status":"cancelled","commit":null,"integrations":[
                {"id":exact,"attempt":2,"status":"cancelled","commit":null},
                {"id":indirect,"attempt":2,"status":"cancelled","commit":null}
            ]
        })
    );
    Ok(())
}

#[test]
fn failed_coding_check_returns_only_scrubbed_tail_of_its_bound_log() -> Result<()> {
    use crate::retry::{CheckLogIdentity, NativeLineage, ProcessInstance};
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let f = Fixture::new()?;
    let mut db = Inbox::open(&f.db)?;
    let flow = serde_json::from_value(json!({"nodes":[
        {"id":"work","agent":"agy","role":"code","instruction":"edit"},
        {"id":"test","agent":"integrator","needs":["work"],"instruction":"check"}
    ]}))?;
    let ids = db.submit_pipeline(&flow, "change", Some(&f.project))?;
    let id = ids["work"];
    let token = db.claim_external_code(id, 1)?.unwrap().token.unwrap();
    let commit = f.code("candidate", "changed")?;
    let tree = f.temp.path().join("candidate");
    assert!(
        db.record_external_worktree(id, 1, &"0".repeat(64), &tree)
            .is_err()
    );
    db.record_external_worktree(id, 1, &token, &tree)?;
    db.record_external_worktree(id, 1, &token, &tree)?;
    assert!(
        db.record_external_worktree(id, 1, &token, &tree.join("other"))
            .is_err()
    );
    db.finish_external_code(
        id,
        1,
        &token,
        &json!({"project":f.project,"commit":commit}).to_string(),
    )?;
    let reader = Inbox::open_read_only(&f.db)?;
    let record = &reader.attempts(id)?[0];
    assert_eq!(record.worktree.as_ref(), Some(&tree));
    assert!(record.ended_at_ms.unwrap() >= record.started_at_ms.unwrap());
    let check = db.claim("integrator")?.unwrap();
    let receipt = check.token.unwrap();
    let admin = PathBuf::from(git(&tree, &["rev-parse", "--absolute-git-dir"])?);
    let log = admin.join("qiao-check.log");
    let header = format!("Qiao check {:032x}\n", 42);
    fs::write(
        &log,
        format!(
            "{header}initial output\n{}\n-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----\nAPI_KEY=check-secret\nlast failure\n",
            "长".repeat(1800),
            "private-body\n".repeat(400)
        ),
    )?;
    fs::set_permissions(&log, fs::Permissions::from_mode(0o600))?;
    let meta = fs::metadata(&log)?;
    db.record_tracked_launch_with_log(
        check.id,
        &receipt,
        &tree,
        NativeLineage {
            host: "fixture".into(),
            boot: "fixture".into(),
            observer: "fixture".into(),
            root: ProcessInstance {
                pid: 123,
                generation: 1,
            },
            descendants: vec![],
        },
        Some(&CheckLogIdentity {
            path: log.clone(),
            device: meta.dev(),
            inode: meta.ino(),
            nonce: 42,
        }),
    )?;
    assert!(
        reader.coding_status(id, 1, &token)?.integrations[0]
            .check_log_tail
            .is_none()
    );
    db.fail(check.id, &receipt, "failed")?;
    let tail = reader
        .coding_status(id, 1, &token)?
        .integrations
        .remove(0)
        .check_log_tail
        .unwrap();
    assert!(tail.len() <= 4096 && tail.ends_with("last failure") && tail.contains("[REDACTED:"));
    for private in [
        "initial output",
        "private-body",
        "check-secret",
        "Qiao check",
    ] {
        assert!(!tail.contains(private));
    }
    fs::rename(&log, admin.join("original"))?;
    fs::write(log, format!("{header}replacement\n"))?;
    let status = reader.coding_status(id, 1, &token)?;
    assert_eq!(status.integrations[0].status, "failed");
    assert!(status.integrations[0].check_log_tail.is_none());
    Ok(())
}

#[test]
fn agy_code_claim_is_exact_and_revision_keeps_the_frozen_prior_change() -> Result<()> {
    let f = Fixture::new()?;
    let p = &f.project;
    let flow: Pipeline = serde_json::from_value(json!({"nodes":[
        {"id":"older","agent":"agy","role":"code","instruction":"Independent work"},
        {"id":"plan","agent":"agy","instruction":"Plan only"},
        {"id":"seed","agent":"agy","role":"code","instruction":"Edit the first line"},
        {"id":"code","agent":"agy","role":"code","instruction":"Edit the last line","needs":["seed","plan"]},
        {"id":"check","agent":"integrator","instruction":"Check","needs":["code"]}
    ]}))?;
    let mut db = Inbox::open(&f.db)?;
    assert!(flow.requires_project());
    assert!(db.submit_pipeline(&flow, "test", None).is_err());
    let ids = db.submit_pipeline(&flow, "test", Some(p))?;
    let (older, seed, code) = (ids["older"], ids["seed"], ids["code"]);
    let read = Inbox::open_read_only(&f.db)?;
    assert_eq!(read.task_id_for_key("code")?, code);
    let snapshot = read.snapshot()?;
    assert_eq!(
        snapshot.tasks[0].role,
        Some(crate::contracts::TaskRole::Code)
    );
    assert_eq!(snapshot.tasks[0].node_key.as_deref(), Some("older"));
    assert_eq!(
        snapshot.tasks[1].role,
        Some(crate::contracts::TaskRole::Plan)
    );
    assert!(db.claim_external_code(ids["plan"], 1)?.is_none());
    assert!(db.claim_external_code(code, 1)?.is_none());
    assert_eq!(db.ready_external_code_attempt(older)?, Some(1));
    let plan = db.claim("agy")?.context("legacy plan was skipped")?;
    assert_eq!(plan.id, ids["plan"]);
    assert!(db.claim("agy")?.is_none());
    db.finish(plan.id, &plan.token.unwrap(), "No change from the planner")?;

    assert!(db.claim_external_code(seed, 2)?.is_none());
    let barrier = std::sync::Barrier::new(2);
    // Both contenders open a separate connection and attempt the same exact claim.
    let run = || -> Result<Option<crate::Task>> {
        barrier.wait();
        let mut db = Inbox::open(&f.db)?;
        db.claim_external_code(seed, 1)
    };
    let attempts = thread::scope(|scope| {
        let (a, b) = (scope.spawn(&run), scope.spawn(&run));
        Ok::<_, anyhow::Error>([a.join().unwrap()?, b.join().unwrap()?])
    })?;
    assert_eq!(attempts.iter().flatten().count(), 1);
    let token = attempts
        .into_iter()
        .flatten()
        .next()
        .unwrap()
        .token
        .unwrap();
    assert!(read.get(seed)?.token.is_none());
    assert_eq!(read.get(older)?.status, "queued");
    assert_eq!(db.claimed_external_code_base(seed, 1, &token)?, p.base);
    assert!(db.claimed_external_code_base(older, 1, &token).is_err());
    assert!(db.finish(seed, &token, "not a Git candidate").is_err());
    let seed_commit = f.code("seed", "RED\nmid1\nmid2\nmid3\nmid4\nblue\n")?;
    let seed_result = json!({"project":p,"commit":seed_commit,"summary":"seed"}).to_string();
    assert!(
        db.finish_external_code(seed, 2, &token, &seed_result)
            .is_err()
    );
    db.finish_external_code(seed, 1, &token, &seed_result)?;

    let failed = db.claim_external_code(code, 1)?.unwrap().token.unwrap();
    let base = db.claimed_external_code_base(code, 1, &failed)?;
    assert!(ancestor(&p.root, &seed_commit, &base)?);
    db.fail(code, &failed, "no change")?;
    db.retry(code, false)?;
    assert_eq!(db.ready_external_code_attempt(code)?, Some(2));
    assert!(db.claim_external_code(code, 1)?.is_none());
    assert!(db.claimed_external_code_base(code, 1, &failed).is_err());
    let current = db.claim_external_code(code, 2)?.unwrap().token.unwrap();
    let base = db.claimed_external_code_base(code, 2, &current)?;
    let candidate = f.code_from(&base, "candidate", "RED\nmid1\nmid2\nmid3\nmid4\nBLUE\n")?;
    let result = json!({"project":p,"commit":candidate,"summary":"changed"}).to_string();
    db.finish_external_code(code, 2, &current, &result)?;
    db.finish_external_code(code, 2, &current, &result)?;
    assert!(db.claimed_external_code_base(code, 2, &current).is_err());
    assert_eq!(
        db.coding_ancestors(ids["check"])?
            .iter()
            .map(|t| t.id)
            .collect::<Vec<_>>(),
        [seed, code]
    );
    db.revise(code, 2, "Keep both edits and add a test")?;
    assert!(db.finish_external_code(code, 2, &current, &result).is_err());
    let revised = db.claim_external_code(code, 3)?.unwrap();
    assert!(
        revised
            .instruction
            .contains("Keep both edits and add a test")
    );
    let revised_base = db.claimed_external_code_base(code, 3, &revised.token.unwrap())?;
    assert!(ancestor(&p.root, &candidate, &revised_base)?);
    assert!(ancestor(&p.root, &seed_commit, &revised_base)?);
    assert_eq!(git(&p.root, &["rev-parse", "HEAD"])?, p.base);
    Ok(())
}

#[test]
fn snapshot_synthesizes_both_sides_outside_the_source_checkout_and_pins_every_claim_form()
-> Result<()> {
    let f = Fixture::new()?;
    let p = &f.project;
    let left = f.code("left", "RED\nmid1\nmid2\nmid3\nmid4\nblue\n")?;
    let right = f.code("right", "red\nmid1\nmid2\nmid3\nmid4\nBLUE\n")?;
    fs::write(p.root.join("file.txt"), "unsaved source edit\n")?;
    let mut db = Inbox::open(&f.db)?;
    let flow: Pipeline = serde_json::from_value(
        json!({"attachments":[{"service":"dot","modes":["takeover"],"takeover_targets":{"scope":"all_allowing"},"intervention_budget":{"max_takeovers":1,"cooldown_secs":15}}],"nodes":[
            {"id":"l","agent":"codex","instruction":"left"},{"id":"r","agent":"claude","instruction":"right"},
            {"id":"report","agent":"chatgpt-web","instruction":"summarize both","needs":["l","r"],"allow_takeover":true}
        ]}),
    )?;
    let ids = db.submit_pipeline(&flow, "report", Some(p))?;
    for (agent, id) in [("codex", &left), ("claude", &right)] {
        let t = db.claim(agent)?.unwrap();
        let (base, tree, run, _) = f.stored(t.id)?;
        assert_eq!(base, p.base);
        assert_eq!(tree, tree_of(&p.root, &p.base)?);
        assert_eq!(
            git(
                &p.root,
                &[
                    "rev-parse",
                    &format!("refs/qiao/runs/{run}/snapshots/{}/1-v1", t.id)
                ]
            )?,
            base
        );
        db.finish(
            t.id,
            &t.token.unwrap(),
            &json!({"project":p,"commit":id,"summary":"tested"}).to_string(),
        )?;
    }
    let (_, svc) = db.issue_service_credential("chatgpt-web", 100)?;
    let (_, dot) = db.issue_service_credential("dot", 100)?;
    let claim = db
        .claim_service_task_at(&svc, "claim", None, || 101, || Ok(()))?
        .unwrap();
    let (base, tree, run, _) = f.stored(claim.task_id)?;
    assert!(ancestor(&p.root, &left, &base)? && ancestor(&p.root, &right, &base)?);
    assert_eq!(
        git(
            &p.root,
            &[
                "rev-parse",
                &format!("refs/qiao/runs/{run}/snapshots/{}/1-v1", claim.task_id)
            ]
        )?,
        base
    );
    let e = entries(&p.root, &tree)?.pop().unwrap();
    assert_eq!(
        blob(&p.root, &e, 1024)?,
        b"RED\nmid1\nmid2\nmid3\nmid4\nBLUE\n"
    );
    let rev = db.task_contract(ids["report"])?.task_rev;
    let next = db.takeover_task_at(
        &dot,
        "take",
        ids["report"],
        1,
        rev,
        TakeoverBaseMode::CleanBaseline,
        "take over",
        || claim.expires_at_ms.unwrap() + 1,
        |_| panic!(),
    )?;
    let (again, same, _, _) = f.stored(next.task_id)?;
    assert_ne!(claim.snapshot_id, next.snapshot_id);
    assert_eq!(again, base);
    assert_eq!(tree, same);
    assert_eq!(
        git(
            &p.root,
            &[
                "rev-parse",
                &format!("refs/qiao/runs/{run}/snapshots/{}/2-v1", next.task_id)
            ]
        )?,
        base
    );
    assert_eq!(git(&p.root, &["rev-parse", "HEAD"])?, p.base);
    assert_eq!(fs::read(p.root.join("file.txt"))?, b"unsaved source edit\n");
    Ok(())
}

#[test]
fn snapshot_revision_uses_last_completed_coding_commit_not_checkout_or_abandoned_files()
-> Result<()> {
    let f = Fixture::new()?;
    let old = f.code("worker", "previous accepted code\n")?;
    let mut db = Inbox::open(&f.db)?;
    let flow = serde_json::from_value(json!({"nodes":[
        {"id":"code","agent":"codex","instruction":"implement"},
        {"id":"test","agent":"integrator","instruction":"verify","needs":["code"]}
    ]}))?;
    let ids = db.submit_pipeline(&flow, "update", Some(&f.project))?;
    for role in ["codex", "integrator"] {
        let t = db.claim(role)?.unwrap();
        db.finish(
            t.id,
            &t.token.unwrap(),
            &json!({"project":f.project,"commit":old}).to_string(),
        )?;
    }
    db.revise(ids["code"], 1, "preserve accepted code")?;
    fs::write(
        f.temp.path().join("worker/file.txt"),
        "unsaved worker bytes",
    )?;
    let t = db.claim("codex")?.unwrap();
    let (base, tree, run, _) = f.stored(t.id)?;
    assert!(ancestor(&f.project.root, &old, &base)?);
    assert_eq!(tree, tree_of(&f.project.root, &old)?);
    assert_eq!(
        git(
            &f.project.root,
            &[
                "rev-parse",
                &format!("refs/qiao/runs/{run}/snapshots/{}/2-v2", t.id)
            ]
        )?,
        base
    );
    Ok(())
}

#[test]
fn snapshot_materialization_for_each_entry_point_precedes_sqlite_writer() -> Result<()> {
    use std::time::{Duration, Instant};
    for which in ["direct", "service", "takeover"] {
        let f = Fixture::new()?;
        let direct = which == "direct";
        let flow = serde_json::from_value(
            json!({"attachments":[{"service":"dot","modes":["takeover"],"takeover_targets":{"scope":"all_allowing"},"intervention_budget":{"max_takeovers":1,"cooldown_secs":15}}],"nodes":[
                {"id":"job","agent":if direct {"codex"} else {"chatgpt-web"},"instruction":"job","allow_takeover":true}
            ]}),
        )?;
        let mut db = Inbox::open(&f.db)?;
        let id = db.submit_pipeline(&flow, "request", Some(&f.project))?["job"];
        let rev = db.task_contract(id)?.task_rev;
        let (_, token) = db.issue_service_credential(
            if which == "takeover" {
                "dot"
            } else if direct {
                "codex"
            } else {
                "chatgpt-web"
            },
            100,
        )?;
        let run: String = db
            .conn
            .query_row("SELECT run_uuid FROM qiao_run_meta", [], |r| r.get(0))?;
        let writer = Connection::open(&f.db)?;
        writer.execute_batch("BEGIN IMMEDIATE")?;
        let join = thread::spawn(move || -> Result<()> {
            match which {
                "direct" => {
                    db.claim("codex")?.context("no direct claim")?;
                }
                "service" => {
                    db.claim_service_task_at(&token, "claim", None, || 101, || Ok(()))?
                        .context("no claim")?;
                }
                _ => {
                    db.takeover_task_at(
                        &token,
                        "take",
                        id,
                        1,
                        rev,
                        TakeoverBaseMode::CleanBaseline,
                        "replace",
                        || 101,
                        |_| panic!(),
                    )?;
                }
            }
            Ok(())
        });
        let reference = f
            .project
            .root
            .join(format!(".git/refs/qiao/runs/{run}/snapshots/{id}/1-v1"));
        let end = Instant::now() + Duration::from_secs(3);
        while !reference.is_file() && !join.is_finished() && Instant::now() < end {
            thread::sleep(Duration::from_millis(5));
        }
        let before_write = fs::read_to_string(reference).ok();
        assert_eq!(
            writer.query_row("SELECT COUNT(*) FROM qiao_input_snapshots", [], |r| r
                .get::<_, i64>(0))?,
            0
        );
        writer.execute_batch("ROLLBACK")?;
        join.join().unwrap()?;
        assert_eq!(
            before_write.as_deref().map(str::trim_end),
            Some(f.project.base.as_str()),
            "{which}: no frozen ref while another SQLite connection held the writer"
        );
    }
    Ok(())
}

#[test]
fn snapshot_uses_authenticated_service_candidate_oid_not_arbitrary_summary_text() -> Result<()> {
    use crate::{contracts::OutputFormat, state_machine::MaterializedCandidate};
    let f = Fixture::new()?;
    let changed = f.code("worker", "materialized service code\n")?;
    let mut db = Inbox::open(&f.db)?;
    let flow = serde_json::from_value(
        json!({"auto_heal":{"max_revisions":1,"on_review_reject":true},"nodes":[
            {"id":"code","agent":"dot","role":"code","instruction":"implement"},
            {"id":"review","agent":"chatgpt-web","role":"review","instruction":"inspect","needs":["code"]}
        ]}),
    )?;
    db.submit_pipeline(&flow, "request", Some(&f.project))?;
    let (_, writer) = db.issue_service_credential("dot", 100)?;
    let (_, reader) = db.issue_service_credential("chatgpt-web", 100)?;
    let work = db
        .claim_service_task_at(&writer, "claim", None, || 101, || Ok(()))?
        .unwrap();
    db.submit_with_recovery(
        &f.db,
        &writer,
        work.task_id,
        work.claim_seq,
        &work.token,
        "sub",
        OutputFormat::GitPatch,
        b"fixture payload",
        || 102,
        |_, _, _| {
            Ok(Ok(MaterializedCandidate {
                candidate_commit_oid: Some(changed.clone()),
                result_text: json!({"summary":"service summary", "check_log":"/private/fixture-only-file", "worktree":"/private/fixture-worker"}).to_string(),
            }))
        },
    )?;
    let review = db
        .claim_service_task_at(&reader, "review", None, || 103, || Ok(()))?
        .unwrap();
    assert!(review.instruction.contains("service summary"));
    assert!(!review.instruction.contains("/private/fixture"));
    let (base, tree, _, _) = f.stored(review.task_id)?;
    assert!(ancestor(&f.project.root, &changed, &base)?);
    assert_eq!(tree, tree_of(&f.project.root, &changed)?);
    let reject = json!({"verdict":"changes_requested","summary":"Check a case","findings":[
        {"severity":"major","file":"file.txt","line":1,"comment":"Cover this case"}]})
    .to_string();
    for (nonce, result) in [("bad", "free text"), ("valid", reject.as_str())] {
        let outcome = db.submit_with_recovery(
            &f.db,
            &reader,
            review.task_id,
            review.claim_seq,
            &review.token,
            nonce,
            OutputFormat::Text,
            result.as_bytes(),
            || 104,
            |_, _, _| {
                Ok(Ok(MaterializedCandidate {
                    candidate_commit_oid: None,
                    result_text: result.into(),
                }))
            },
        )?;
        assert_eq!(
            matches!(
                outcome,
                crate::state_machine::SubmissionResult::Rejected { .. }
            ),
            nonce == "bad"
        );
    }
    assert!(db.advance_auto_heal(|p, oid| {
        assert_eq!(p, &f.project);
        assert_eq!(oid, changed);
        Ok(())
    })?);
    assert_eq!(db.review_verdicts()?.len(), 1);
    assert_eq!(db.attempt_number(work.task_id)?, 2);
    Ok(())
}

#[test]
fn worktrees_keep_the_handoff_while_snapshot_clients_reuse_policy_bound_classification()
-> Result<()> {
    let mut f = Fixture::new()?;
    for path in ["one.txt", "duplicate.txt"] {
        fs::write(f.project.root.join(path), "Bearer snapshot-test-secret")?;
    }
    fs::write(f.project.root.join("binary.dat"), [0, 10, 255])?;
    git(&f.project.root, &["add", "."])?;
    git(&f.project.root, &["commit", "-qm", "classified files"])?;
    f.project.base = git(&f.project.root, &["rev-parse", "HEAD"])?;
    let mut db = Inbox::open(&f.db)?;
    let flow = serde_json::from_value(json!({"nodes":[
        {"id":"code","agent":"agy","role":"code","instruction":"edit"},
        {"id":"local","agent":"codex","instruction":"continue","needs":["code"]},
        {"id":"remote","agent":"chatgpt-web","instruction":"inspect"},
        {"id":"second","agent":"claude","instruction":"edit again"},
        {"id":"third","agent":"agy-cli","role":"plan","instruction":"plan locally"}
    ]}))?;
    let ids = db.submit_pipeline(&flow, "goal", Some(&f.project))?;
    let code = db.claim_external_code(ids["code"], 1)?.unwrap();
    assert!(!code.instruction.contains("Snapshot file:"));
    let flags: String = db
        .conn
        .query_row("SELECT flags FROM qiao_manifest_cache", [], |r| r.get(0))?;
    let flags: Value = serde_json::from_str(&flags)?;
    assert_eq!(flags["redacted"].as_array().unwrap().len(), 1);
    assert_eq!(flags["binary"].as_array().unwrap().len(), 1);
    let (_, _, _, omissions) = f.stored(code.id)?;
    assert!(
        omissions
            .as_array()
            .unwrap()
            .iter()
            .any(|o| o["path"] == "binary.dat" && o["reason"] == "binary_blob")
    );
    let changed = f.code("candidate", "new code")?;
    db.finish_external_code(
        code.id,
        1,
        &code.token.unwrap(),
        &json!({"project":f.project,"commit":changed,"summary":"upstream finding"}).to_string(),
    )?;
    drop(db);
    let mut db = Inbox::open(&f.db)?;
    // A second process can render a different prompt without rebuilding or publishing the same flags.
    db.conn.execute_batch(
        "CREATE TRIGGER guard_cache_hit BEFORE INSERT ON qiao_manifest_cache BEGIN
        SELECT RAISE(ABORT,'unexpected cache miss'); END;",
    )?;
    let (_, token) = db.issue_service_credential("chatgpt-web", 100)?;
    let remote = db
        .claim_service_task_at(&token, "remote", None, || 101, || Ok(()))?
        .unwrap();
    assert!(remote.instruction.contains("Snapshot file:"));
    assert!(
        remote.instruction.contains("duplicate.txt")
            && !remote.instruction.contains("snapshot-test-secret")
    );
    assert!(!remote.instruction.contains("binary.dat"));
    db.conn.execute_batch("DROP TRIGGER guard_cache_hit")?;
    let local = db.claim("codex")?.unwrap();
    assert!(
        local.instruction.contains("upstream finding")
            && local.instruction.contains("Snapshot diffstat:")
    );
    assert!(!local.instruction.contains("Snapshot file:"));
    let policy = crate::state_machine::DEFAULT_EXPORT_POLICY_TOML.replace("\"bearer_token\", ", "");
    db.conn.execute("INSERT INTO qiao_export_policies(scrubber_version,policy_toml,policy_digest) VALUES(1,?1,?2)",
        params![policy, crate::crypto::sha256_hex(policy.as_bytes())])?;
    let second = db.claim("claude")?.unwrap();
    assert!(!second.instruction.contains("Snapshot file:"));
    let third = db.claim("agy-cli")?.unwrap();
    assert!(!third.instruction.contains("Snapshot file:"));
    let redacted: String = db.conn.query_row(
        "SELECT redacted_paths_json FROM qiao_input_snapshots WHERE task_id=?1",
        [second.id],
        |r| r.get(0),
    )?;
    assert_eq!(redacted, "[]");
    let count: i64 = db
        .conn
        .query_row("SELECT count(*) FROM qiao_manifest_cache", [], |r| r.get(0))?;
    assert_eq!(count, 3);
    Ok(())
}

#[test]
fn snapshot_conflicting_commits_are_not_silently_selected() -> Result<()> {
    let f = Fixture::new()?;
    let left = f.code("left", "different one\n")?;
    let right = f.code("right", "different two\n")?;
    assert!(
        synthesis(&f.project.root, &f.project.base, &[left, right])
            .unwrap_err()
            .to_string()
            .contains("conflict")
    );
    assert_eq!(git(&f.project.root, &["status", "--porcelain"])?, "");
    Ok(())
}

#[test]
fn snapshot_cas_rebuilds_after_guidance_changes_without_truncating_required_context() -> Result<()>
{
    let f = Fixture::new()?;
    for i in 0..290 {
        fs::write(
            f.project
                .root
                .join(format!("long-snapshot-directory-item-{i:04}.rs")),
            "fn f(){}",
        )?;
    }
    git(&f.project.root, &["add", "."])?;
    git(&f.project.root, &["commit", "-qm", "large directory"])?;
    let p = Project {
        base: git(&f.project.root, &["rev-parse", "HEAD"])?,
        ..f.project.clone()
    };
    let mut registry = builtin_services();
    registry
        .get_mut("chatgpt-web")
        .unwrap()
        .adapter
        .max_initial_input_bytes = 16384;
    let mut db = Inbox::open(&f.db)?;
    let flow: Pipeline = serde_json::from_value(
        json!({"attachments":[{"service":"dot","modes":["inject_context"],"visible_scope":{"scope":"all"}}],"nodes":[{"id":"task","agent":"chatgpt-web","instruction":"original acceptance criterion"}]}),
    )?;
    let ids =
        db.submit_pipeline_with_registry(&flow, "do not drop the goal", Some(&p), &registry)?;
    let (_, token) = db.issue_service_credential("chatgpt-web", 100)?;
    let (_, dot) = db.issue_service_credential("dot", 100)?;
    let mut other = Inbox::open(&f.db)?;
    other.conn.busy_timeout(std::time::Duration::ZERO)?;
    let mut calls = 0;
    let view = db
        .claim_service_task_at(
            &token,
            "claim",
            None,
            || 102,
            || {
                calls += 1;
                if calls == 1 {
                    other.inject_guidance_at(
                        &dot,
                        "change",
                        ids["task"],
                        GuidanceScope::Persistent,
                        GuidanceEffectMode::NextAttempt,
                        None,
                        None,
                        false,
                        "late acceptance amendment",
                        || 101,
                    )?;
                }
                Ok(())
            },
        )?
        .unwrap();
    assert_eq!(calls, 2);
    assert_eq!(view.input_version, 2);
    assert!(view.instruction.len() <= 16384);
    for required in [
        "original acceptance criterion",
        "do not drop the goal",
        "late acceptance amendment",
    ] {
        assert!(view.instruction.contains(required));
    }
    let (_, tree, _, omitted) = f.stored(view.task_id)?;
    let dirs = entries(&p.root, &tree)?;
    let omitted = omitted.as_array().unwrap();
    assert!(!omitted.is_empty());
    for e in dirs {
        assert!(
            view.instruction.contains(&e.path)
                || omitted
                    .iter()
                    .any(|v| v["path"] == e.path && v["reason"] == "initial_context_budget")
        );
    }
    let n: i64 = db.conn.query_row(
        "SELECT COUNT(*) FROM qiao_input_snapshots WHERE task_id=?1",
        params![view.task_id],
        |r| r.get(0),
    )?;
    assert_eq!(n, 1);
    Ok(())
}
