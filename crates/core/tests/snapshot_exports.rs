//! F9: actual Git objects, symlinks, gitlinks, real service credentials and independently reopened SQLite handles.
use anyhow::{Result, ensure};
use qiao_core::{
    Inbox,
    export::{ExportPolicy, validate_unified_diff_against_snapshot},
    pipeline::Project,
    snapshot_read::{ArtifactKind, SnapshotReadAuth},
    state_machine::{ClaimedLeaseView, DEFAULT_EXPORT_POLICY_TOML, now_epoch_ms},
};
use rusqlite::{Connection, params};
use serde_json::json;
use std::{
    fs,
    os::unix::fs::symlink,
    path::{Path, PathBuf},
    process::Command,
};

const AUTH: &str = "fn before() {}\n-----BEGIN RSA PRIVATE KEY-----\nfixtureAAA\nfixtureBBB\nfixtureCCC\nfixtureDDD\nfixtureEEE\nfixtureFFF\n-----END RSA PRIVATE KEY-----\nfn public_fn() {} // Bearer secret_live_tok_999\n";
const DENIED: &str = "NOT_FOR_EXPORT_0721";
fn git(p: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new("git")
        .current_dir(p)
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "commit.gpgSign=false",
            "-c",
            "user.name=Tests",
            "-c",
            "user.email=test@localhost",
        ])
        .args(args)
        .output()?;
    ensure!(
        out.status.success(),
        "git {}: {}",
        args[0],
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?.trim().into())
}
fn observer(token: &str) -> SnapshotReadAuth {
    SnapshotReadAuth::Observer {
        service_token: token.into(),
    }
}
fn lease(token: &str, l: &ClaimedLeaseView) -> SnapshotReadAuth {
    SnapshotReadAuth::Lease {
        service_token: token.into(),
        claim_seq: l.claim_seq,
        task_id: l.task_id,
        claim_token: l.token.clone(),
    }
}
struct Run {
    _tmp: tempfile::TempDir,
    project: Project,
    db: PathBuf,
    owner: String,
    watch: String,
    credential: i64,
    plan: ClaimedLeaseView,
    backend: ClaimedLeaseView,
    code: String,
    policy: String,
}
impl Run {
    fn new() -> Result<Self> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().canonicalize()?.join("repo");
        fs::create_dir(&root)?;
        git(&root, &["init", "-b", "main"])?;
        git(&root, &["commit", "--allow-empty", "-m", "initial"])?;
        let sub = git(&root, &["rev-parse", "HEAD"])?;
        for d in ["src", "certs", "config"] {
            fs::create_dir(root.join(d))?;
        }
        fs::write(root.join(".gitignore"), ".env*\n")?;
        for p in [
            ".env.production",
            "certs/id_rsa",
            "config/credentials.json",
            "extra.private",
        ] {
            fs::write(root.join(p), DENIED)?;
        }
        fs::write(root.join("src/auth.rs"), AUTH)?;
        fs::write(root.join("src/lib.rs"), "original stable text\n")?;
        fs::write(root.join("image.bin"), [0xff, 0, 0xfd])?;
        fs::write(root.join("large.txt"), vec![b'A'; 1025])?;
        symlink(tmp.path().join("not-in-tree"), root.join("link"))?;
        git(&root, &["add", "."])?;
        git(&root, &["add", "-f", ".env.production"])?;
        git(
            &root,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("160000,{sub},component"),
            ],
        )?;
        git(&root, &["commit", "-m", "snapshot baseline"])?;
        let project = Project {
            workspace_kind: Default::default(),
            shadow_repo: None,
            base: git(&root, &["rev-parse", "HEAD"])?,
            branch: Some("refs/heads/main".into()),
            root,
        };
        let db = tmp.path().join("inbox.db");
        let mut inbox = Inbox::open(&db)?;
        let policy = DEFAULT_EXPORT_POLICY_TOML
            .replace("\"id_rsa*\"", "\"id_rsa*\", \"*.private\"")
            + "max_blob_bytes=1024\n";
        let flow = serde_json::from_value(json!({"export_policy_toml":policy,"nodes":[
            {"id":"plan","agent":"agy","instruction":"check fixture"},{"id":"backend","agent":"codex","instruction":"write code"},
            {"id":"check","agent":"integrator","needs":["backend"],"instruction":"run check"},
            {"id":"report","agent":"chatgpt-web","needs":["backend"],"instruction":"review upstream result"}],
            "attachments":[{"service":"dot","modes":["follow_up"],"visible_scope":{"scope":"node_slugs","targets":["plan"]}}]}))?;
        inbox.submit_pipeline(&flow, "read-only acceptance", Some(&project))?;
        let (_, owner) = inbox.issue_service_credential("agy", now_epoch_ms())?;
        let (credential, watch) = inbox.issue_service_credential("dot", now_epoch_ms())?;
        let (_, code) = inbox.issue_service_credential("codex", now_epoch_ms())?;
        let plan = inbox
            .claim_service_task_at(&owner, "plan", None, now_epoch_ms, || Ok(()))?
            .unwrap();
        let backend = inbox
            .claim_service_task_at(&code, "backend", None, now_epoch_ms, || Ok(()))?
            .unwrap();
        Ok(Self {
            _tmp: tmp,
            db,
            project,
            owner,
            watch,
            credential,
            plan,
            backend,
            code,
            policy,
        })
    }
    fn ro(&self) -> Result<Inbox> {
        Inbox::open_read_only(&self.db)
    }
}

#[test]
fn f9_1_git_tree_survives_branch_switch_dirty_files_and_missing_checkout_paths() -> Result<()> {
    let r = Run::new()?;
    let sid = r.plan.snapshot_id;
    let auth = lease(&r.owner, &r.plan);
    let p = &r.project.root;
    let original = r.ro()?.snapshot_tree(&auth, sid)?;
    assert_eq!(original.tree_oid, git(p, &["rev-parse", "HEAD^{tree}"])?);
    let run: String =
        Connection::open(&r.db)?
            .query_row("SELECT run_uuid FROM qiao_run_meta", [], |x| x.get(0))?;
    assert_eq!(
        git(
            p,
            &[
                "rev-parse",
                &format!("refs/qiao/runs/{run}/snapshots/{}/1-v1", r.plan.task_id)
            ]
        )?,
        r.project.base
    );
    git(p, &["switch", "-c", "unrelated"])?;
    fs::write(p.join("src/lib.rs"), "other commit\n")?;
    git(p, &["commit", "-am", "advance"])?;
    fs::write(p.join(".env.untracked"), DENIED)?;
    fs::remove_file(p.join("src/auth.rs"))?;
    fs::write(p.join("src/lib.rs"), "dirty checkout\n")?;
    let db = r.ro()?;
    let tree = db.snapshot_tree(&auth, sid)?;
    assert_eq!(
        serde_json::to_value(&original)?,
        serde_json::to_value(tree)?
    );
    assert_eq!(
        db.snapshot_read_file(&auth, sid, "src/lib.rs", 1, 2)?.lines,
        ["original stable text"]
    );
    assert!(
        db.snapshot_read_file(&auth, sid, "src/auth.rs", 1, 1)?
            .redacted
    );
    assert_eq!(
        fs::read_to_string(p.join("src/lib.rs"))?,
        "dirty checkout\n"
    );
    Ok(())
}

#[test]
fn f9_2_even_tracked_blacklisted_files_have_no_export_or_search_hits() -> Result<()> {
    let r = Run::new()?;
    let db = r.ro()?;
    let sid = r.plan.snapshot_id;
    let auth = observer(&r.watch);
    let tree = db.snapshot_tree(&auth, sid)?;
    for path in [
        ".env.production",
        "certs/id_rsa",
        "config/credentials.json",
        "extra.private",
    ] {
        assert!(
            tree.omitted_manifest
                .iter()
                .any(|x| x.path == path && x.reason == "filtered_by_export_policy")
        );
        assert!(
            tree.entries
                .iter()
                .any(|x| x.path == path && !x.readable && !x.patch_writable)
        );
        assert!(db.snapshot_read_file(&auth, sid, path, 1, 1).is_err());
    }
    assert!(!serde_json::to_string(&tree)?.contains(DENIED));
    assert!(
        db.snapshot_search(&auth, sid, DENIED, None, 10)?
            .matches
            .is_empty()
    );
    Ok(())
}

#[test]
fn f9_3_middle_pem_lines_and_literal_search_only_see_the_exported_view() -> Result<()> {
    let r = Run::new()?;
    let db = r.ro()?;
    let sid = r.plan.snapshot_id;
    let auth = lease(&r.owner, &r.plan);
    let middle = db.snapshot_read_file(&auth, sid, "src/auth.rs", 3, 5)?;
    assert_eq!(middle.total_lines, AUTH.lines().count());
    assert_eq!(middle.lines, ["[REDACTED:private_key_pem]"; 3]);
    assert!(middle.redacted && !middle.patch_writable);
    for query in ["fixtureBBB", "secret_live_tok_999"] {
        assert!(
            db.snapshot_search(&auth, sid, query, Some("src"), 15)?
                .matches
                .is_empty()
        );
    }
    let found = db.snapshot_search(&auth, sid, "public_fn", Some("src"), 15)?;
    assert_eq!(found.matches.len(), 1);
    assert_eq!(found.matches[0].line, 10);
    assert!(
        found.matches[0].text.contains("[REDACTED:bearer_token]")
            && !found.matches[0].text.contains("secret_live")
    );
    Ok(())
}

#[test]
fn f9_3_diff_and_bound_failed_log_are_scrubbed_before_byte_pagination() -> Result<()> {
    use qiao_core::contracts::{OutputFormat, VisibleScope, builtin_services};
    use qiao_core::retry::{CheckLogIdentity, NativeLineage, ProcessInstance};
    use qiao_core::state_machine::MaterializedCandidate;
    use std::{
        io::Write,
        os::unix::fs::{MetadataExt, OpenOptionsExt},
    };
    let r = Run::new()?;
    let mut db = Inbox::open(&r.db)?;
    let work = r._tmp.path().join("upstream");
    git(
        &r.project.root,
        &[
            "worktree",
            "add",
            "--detach",
            work.to_str().unwrap(),
            &r.project.base,
        ],
    )?;
    let token = format!("ghp_{}", "LongFixture".repeat(24));
    let source = format!("{AUTH}fn new_public() {{}} // {token}\n")
        .replace("fixtureDDD", "ChangedInnerBase64");
    fs::write(work.join("src/auth.rs"), source)?;
    fs::write(work.join(".env.production"), "NEW_DENIED_FIXTURE")?;
    git(&work, &["commit", "-am", "tested upstream"])?;
    let candidate = git(&work, &["rev-parse", "HEAD"])?;
    let payload =
        json!({"project":r.project,"commit":candidate,"summary":"wrote source"}).to_string();
    db.submit_with_recovery(
        &r.db,
        &r.code,
        r.backend.task_id,
        r.backend.claim_seq,
        &r.backend.token,
        "result",
        OutputFormat::GitWorktree,
        payload.as_bytes(),
        now_epoch_ms,
        |_, _, _| {
            Ok(Ok(MaterializedCandidate {
                candidate_commit_oid: Some(candidate.clone()),
                result_text: payload.clone(),
            }))
        },
    )?;
    let (_, web) = db.issue_service_credential("chatgpt-web", now_epoch_ms())?;
    let report = db
        .claim_service_task_at(&web, "report", None, now_epoch_ms, || Ok(()))?
        .unwrap();
    let check = db.claim("integrator")?.unwrap();
    let check_snap: i64 = Connection::open(&r.db)?.query_row(
        "SELECT snapshot_id FROM qiao_claim_leases WHERE task_id=?1 AND active=1",
        [check.id],
        |x| x.get(0),
    )?;
    let log_path =
        PathBuf::from(git(&work, &["rev-parse", "--absolute-git-dir"])?).join("qiao-check.log");
    let mut log = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&log_path)?;
    let nonce = 123u128;
    write!(
        log,
        "Qiao check {nonce:032x}\nstart {token}\n{AUTH}public_log_end\n"
    )?;
    log.sync_all()?;
    let meta = log.metadata()?;
    let identity = CheckLogIdentity {
        path: log_path,
        device: meta.dev(),
        inode: meta.ino(),
        nonce,
    };
    db.record_tracked_launch_with_log(
        check.id,
        check.token.as_deref().unwrap(),
        &work,
        NativeLineage {
            host: "fixture".into(),
            boot: "fixture".into(),
            observer: "fixture".into(),
            root: ProcessInstance {
                pid: 1,
                generation: 1,
            },
            descendants: vec![],
        },
        Some(&identity),
    )?;
    db.fail(
        check.id,
        check.token.as_deref().unwrap(),
        "fixture check failed",
    )?;
    let svc = builtin_services().remove("dot").unwrap();
    let mut grant = svc.default_grant.clone();
    grant.visible_scope = VisibleScope::All;
    db.register_run_service(&svc, &grant)?;
    let report_auth = lease(&web, &report);
    let watch = observer(&r.watch);
    for (auth, sid, target, kind, allowed) in [
        (
            &report_auth,
            report.snapshot_id,
            r.backend.task_id,
            ArtifactKind::Diff,
            "new_public",
        ),
        (
            &watch,
            check_snap,
            check.id,
            ArtifactKind::CheckLog,
            "public_log_end",
        ),
    ] {
        let mut offset = 0;
        let mut combined = Vec::new();
        loop {
            let page = db.snapshot_read_artifact(auth, sid, target, 1, kind, offset, 13)?;
            assert!(page.redacted);
            assert_eq!(page.offset, offset);
            if matches!(kind, ArtifactKind::Diff) {
                assert_eq!(page.omitted_files, 1);
            }
            combined.extend_from_slice(&page.data);
            offset = page.next_offset;
            if !page.has_more {
                assert_eq!(offset, page.total_bytes);
                break;
            }
            assert!(page.truncated && !page.data.is_empty());
        }
        let text = String::from_utf8(combined)?;
        assert!(text.contains(allowed));
        assert!(text.contains("[REDACTED:"));
        for hidden in [
            DENIED,
            "NEW_DENIED_FIXTURE",
            "fixtureDDD",
            "ChangedInnerBase64",
            "secret_live_tok_999",
            "LongFixture",
            ".env.production",
        ] {
            assert!(!text.contains(hidden), "{hidden} escaped");
        }
    }
    assert!(
        db.snapshot_read_artifact(
            &watch,
            r.plan.snapshot_id,
            check.id,
            1,
            ArtifactKind::CheckLog,
            0,
            10
        )
        .is_err(),
        "unrelated despite globally visible task"
    );
    assert!(
        db.snapshot_read_artifact(
            &report_auth,
            report.snapshot_id,
            r.backend.task_id,
            2,
            ArtifactKind::Diff,
            0,
            10
        )
        .is_err(),
        "future attempt"
    );
    Ok(())
}

fn change(path: &str) -> String {
    format!("diff --git a/{path} b/{path}\n--- a/{path}\n+++ b/{path}\n@@ -1 +1 @@\n-old\n+new\n")
}
#[test]
fn f9_4_patch_preflight_agrees_with_frozen_file_flags_on_all_object_kinds() -> Result<()> {
    let r = Run::new()?;
    let raw = Connection::open(&r.db)?;
    let sid = r.plan.snapshot_id;
    let tree = r.ro()?.snapshot_tree(&observer(&r.watch), sid)?;
    let find = |path: &str| {
        tree.entries
            .iter()
            .find(|e| e.path == path)
            .unwrap()
            .patch_writable
    };
    assert!(find("src/lib.rs"));
    validate_unified_diff_against_snapshot(&raw, sid, &change("src/lib.rs"))?;
    for path in [
        "src/auth.rs",
        ".env.production",
        "link",
        "large.txt",
        "image.bin",
        "component",
    ] {
        assert!(!find(path), "{path}");
        assert_eq!(
            validate_unified_diff_against_snapshot(&raw, sid, &change(path))
                .unwrap_err()
                .to_string(),
            "patch_touches_protected_file"
        );
    }
    for path in ["../outside", ".git/HEAD", "link/new", "new.key", "src"] {
        assert!(validate_unified_diff_against_snapshot(&raw, sid, &change(path)).is_err());
    }
    for (a, b) in [("src/auth.rs", "renamed"), ("src/lib.rs", "src/auth.rs")] {
        let patch = format!(
            "diff --git a/{a} b/{b}\nsimilarity index 100%\nrename from {a}\nrename to {b}\n"
        );
        assert!(validate_unified_diff_against_snapshot(&raw, sid, &patch).is_err());
    }
    Ok(())
}

#[test]
fn f9_5_policy_replay_live_lease_and_scoped_observer_fail_closed_after_revocation() -> Result<()> {
    let r = Run::new()?;
    let db = r.ro()?;
    let mut operator = Inbox::open(&r.db)?;
    let raw = Connection::open(&r.db)?;
    let sid = r.plan.snapshot_id;
    let (id,version,body):(i64,i64,String)=raw.query_row("SELECT p.policy_id,p.scrubber_version,p.policy_toml FROM qiao_export_policies p JOIN qiao_input_snapshots s ON s.export_policy_id=p.policy_id WHERE snapshot_id=?1",[sid],|x|Ok((x.get(0)?,x.get(1)?,x.get(2)?)))?;
    assert_eq!(body, r.policy);
    let saved = ExportPolicy::load(&raw, id)?;
    let reproduced = ExportPolicy::parse(version, &body)?.scrub(AUTH);
    assert_eq!(saved.scrub(AUTH), reproduced);
    let new = "version=1\ndeny_globs=[]\nredact_patterns=[]\n";
    raw.execute("INSERT INTO qiao_export_policies(scrubber_version,policy_toml,policy_digest) VALUES(1,?1,?2)",params![new,qiao_core::crypto::sha256_hex(new.as_bytes())])?;
    let auth = observer(&r.watch);
    let file = db.snapshot_read_file(&auth, sid, "src/auth.rs", 1, 100)?;
    assert_eq!(
        file.lines,
        reproduced.sanitized_text.lines().collect::<Vec<_>>()
    );
    assert!(db.snapshot_tree(&auth, r.backend.snapshot_id).is_err());
    assert!(
        db.snapshot_tree(&lease(&r.owner, &r.plan), r.backend.snapshot_id)
            .is_err()
    );
    assert!(
        db.snapshot_tree(&lease(&r.code, &r.backend), r.backend.snapshot_id)
            .is_err(),
        "native service does not support snapshot reads"
    );
    let card =
        operator.post_follow_up(&r.watch, "f9", Some(r.plan.task_id), "info", "done", None)?;
    assert_eq!(
        operator.post_follow_up(&r.watch, "f9", Some(r.plan.task_id), "info", "done", None)?,
        card
    );
    let events = db.poll_service_events(&r.watch, None, 100)?;
    assert!(
        events
            .events
            .iter()
            .all(|e| e.task_id != Some(r.backend.task_id))
    );
    assert_eq!(
        events
            .events
            .iter()
            .filter(|e| e.kind == "follow_up_posted")
            .count(),
        1
    );
    assert_eq!(
        operator
            .ack_service_events(&r.watch, events.next_seq)?
            .acked_seq,
        events.next_seq
    );
    assert_eq!(
        operator.ack_service_events(&r.watch, 0)?.acked_seq,
        events.next_seq
    );
    assert!(operator.revoke_service_credential(r.credential, now_epoch_ms())?);
    assert!(db.snapshot_tree(&auth, sid).is_err());
    assert!(
        db.snapshot_read_file(&auth, sid, "src/lib.rs", 1, 1)
            .is_err()
    );
    assert!(db.snapshot_search(&auth, sid, "original", None, 1).is_err());
    assert!(
        db.snapshot_read_artifact(&auth, sid, r.plan.task_id, 1, ArtifactKind::Diff, 0, 100)
            .is_err()
    );
    assert!(db.poll_service_events(&r.watch, None, 100).is_err());
    assert!(operator.ack_service_events(&r.watch, 0).is_err());
    assert!(
        operator
            .post_follow_up(&r.watch, "f9", Some(r.plan.task_id), "info", "done", None)
            .is_err()
    );
    assert_eq!(db.list_follow_ups(0, 10)?.follow_ups.len(), 1);
    Ok(())
}
