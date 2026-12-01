#[path = "support/control.rs"]
mod control;

use anyhow::{Context, Result, ensure};
use chrono::DateTime;
use control::request;
use qiao_core::{
    Inbox, Task,
    activity::{ActivityKind, Observation, TokenUsage},
    retry::{ModelChoice, ReasoningEffortChoice},
};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::Path,
    process::Command,
    thread,
    time::Duration,
};

fn cli(db: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new(env!("CARGO_BIN_EXE_qiao"))
        .arg("--db")
        .arg(db)
        .args(args)
        .output()?;
    ensure!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?)
}

fn json_cli(db: &Path, args: &[&str]) -> Result<Value> {
    Ok(serde_json::from_str(&cli(db, args)?)?)
}
fn path(p: &Path) -> &str {
    p.to_str().unwrap()
}
fn claim(db: &mut Inbox, agent: &str) -> Result<Task> {
    db.claim(agent)?.context("expected a ready task")
}
fn receipt(t: &Task) -> &str {
    t.token.as_deref().unwrap()
}
fn finish(db: &mut Inbox, agent: &str, result: &str) -> Result<()> {
    let t = claim(db, agent)?;
    db.finish(t.id, receipt(&t), result)?;
    Ok(())
}

fn capsule() -> Value {
    json!({"source_agent":"codex","source_session_id":"session-17","source_title":"API_KEY=title-secret",
        "distilled_summary":"Keep the parser. Bearer summary-secret","decisions":["Use UTF-8","sk-decision-secret"],
        "constraints":["Keep the wire format stable."],"referenced_files":["src/parser.rs"],"open_questions":["Who owns rollout?"]})
}

fn flow(model: &str, effort: &str) -> Value {
    json!({"nodes":[{"id":"code","agent":"codex","model":model,"reasoning_effort":effort,"instruction":"Implement"},
        {"id":"check","agent":"integrator","instruction":"Check","needs":["code"]}]})
}

fn report_usage(db: &Inbox, task: &Task, input: u64) -> Result<()> {
    db.record_activity(
        task.id,
        receipt(task),
        &Observation {
            kind: ActivityKind::TurnCompleted,
            tool_name: None,
            detail: None,
            usage: Some(TokenUsage {
                input_tokens: Some(input),
                output_tokens: Some(7),
                cache_read_tokens: Some(3),
                ..Default::default()
            }),
        },
    )?;
    Ok(())
}

#[test]
fn capsule_and_playbook_are_scrubbed_before_template_storage_and_worker_claim() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let project = control::project(dir.path())?;
    let qiao = project.join(".qiao");
    fs::create_dir(&qiao)?;
    fs::write(
        qiao.join("playbook.md"),
        "- Test the reader.\n- PASSWORD=book-secret\n",
    )?;
    let db_path = dir.path().join("run.sqlite");
    let cap = dir.path().join("capsule.json");
    let pipeline = dir.path().join("flow.json");
    fs::write(&cap, capsule().to_string())?;
    fs::write(&pipeline, flow("model-a", "low").to_string())?;
    cli(
        &db_path,
        &[
            "pipeline",
            "--file",
            path(&pipeline),
            "--capsule",
            path(&cap),
            "--project",
            path(&project),
            "repair reader",
        ],
    )?;
    let mut db = Inbox::open(&db_path)?;
    let task = claim(&mut db, "codex")?;
    for phrase in [
        "Context Capsule",
        "Keep the parser",
        "Use UTF-8",
        "Constraints",
        "src/parser.rs",
        "Who owns rollout?",
        "Project Playbook",
        "Test the reader",
    ] {
        assert!(task.instruction.contains(phrase), "{phrase}");
    }
    let child = db.get(2)?;
    assert!(child.instruction.contains("Project Playbook"));
    assert!(!child.instruction.contains("Context Capsule"));
    let stored = request(&db_path, json!({"op":"context_capsule"}))?;
    let template = request(&db_path, json!({"op":"pipeline_template"}))?;
    assert_eq!(stored, template["context_capsule"]);
    assert!(
        stored["source_title"]
            .as_str()
            .unwrap()
            .contains("REDACTED")
    );
    for secret in [
        "title-secret",
        "summary-secret",
        "decision-secret",
        "book-secret",
    ] {
        assert!(!task.instruction.contains(secret));
        assert!(!String::from_utf8_lossy(&fs::read(&db_path)?).contains(secret));
    }
    let spare = dir.path().join("unused.db");
    let show = cli(&spare, &["playbook", "show", "--project", path(&project)])?;
    assert_eq!(
        request(&spare, json!({"op":"playbook_read","project":project}))?["markdown"],
        show
    );
    assert!(!show.contains("book-secret") && !spare.exists());

    let dispatch_db = dir.path().join("dispatch.db");
    request(
        &dispatch_db,
        json!({"op":"submit","project":project,"request":"plan","pipeline":{
        "context_capsule":capsule(),"nodes":[{"id":"plan","agent":"agy","instruction":"Divide work",
        "dispatch":{"agents":["writer"],"max_tasks":1}},{"id":"report","agent":"review","instruction":"Summarize","needs":["plan"]}]}}),
    )?;
    let mut dispatcher = Inbox::open(&dispatch_db)?;
    let planner = claim(&mut dispatcher, "agy")?;
    assert!(planner.instruction.contains("Context Capsule"));
    dispatcher.finish(
        planner.id,
        receipt(&planner),
        &json!({"summary":"now write",
        "tasks":[{"agent":"writer","instruction":"describe the parser"}]})
        .to_string(),
    )?;
    let worker = claim(&mut dispatcher, "writer")?;
    assert!(worker.instruction.contains("Test the reader."));
    assert!(
        !worker.instruction.contains("book-secret")
            && !worker.instruction.contains("Context Capsule")
    );

    // Both submission operations accept an inline handoff. Opt-out never opens the file.
    fs::remove_file(qiao.join("playbook.md"))?;
    symlink(&cap, qiao.join("playbook.md"))?;
    assert!(request(&spare, json!({"op":"playbook_read","project":project})).is_err());
    let auto_path = dir.path().join("auto.db");
    request(
        &auto_path,
        json!({"op":"submit_auto","project":project,"request":"plan","context_capsule":capsule(),"disable_playbook":true}),
    )?;
    let root = Inbox::open_read_only(&auto_path)?.get(1)?.instruction;
    assert!(root.contains("Context Capsule") && !root.contains("Project Playbook"));
    fs::remove_file(qiao.join("playbook.md"))?;
    fs::write(qiao.join("playbook.md"), vec![b'P'; 32 * 1024 + 1])?;
    assert!(
        request(
            &spare,
            json!({"op":"submit","project":project,"pipeline":flow("m","low"),"request":"x"})
        )
        .is_err()
    );
    fs::rename(&qiao, dir.path().join("outside"))?;
    symlink(dir.path().join("outside"), &qiao)?;
    assert!(request(&spare, json!({"op":"playbook_read","project":project})).is_err());
    let bypass = dir.path().join("bypass.db");
    request(
        &bypass,
        json!({"op":"submit","project":project,"pipeline":flow("m","low"),"context_capsule":capsule(),"disable_playbook":true,"request":"x"}),
    )?;
    assert_eq!(request(&bypass, json!({"op":"context_capsule"}))?, stored);
    let mut large = capsule();
    large["distilled_summary"] = json!("x".repeat(64 * 1024));
    assert!(
        request(
            &spare,
            json!({"op":"submit_auto","context_capsule":large,"request":"x"})
        )
        .is_err()
    );
    Ok(())
}

fn submit_run(db: &Path, project: &Path, model: &str, effort: &str) -> Result<Inbox> {
    request(
        db,
        json!({"op":"submit","pipeline":flow(model,effort),"context_capsule":capsule(),"project":project,"request":"Build the reader"}),
    )?;
    Inbox::open(db)
}

fn candidate(db: &Inbox) -> Result<String> {
    let project = db.project()?.unwrap();
    Ok(json!({"project":project,"commit":project.base}).to_string())
}

#[test]
fn playbook_distills_distinct_runs_and_preserves_handwritten_rules() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let project = control::project(dir.path())?;
    let lib = dir.path().join("Runs");
    let file = project.join(".qiao/playbook.md");
    fs::create_dir(file.parent().unwrap())?;
    fs::write(&file, "# Local rules\n- Keep this hand-written rule.\n")?;
    for i in 0..2 {
        let mut db = submit_run(&lib.join(format!("{i}/run.sqlite")), &project, "m", "low")?;
        let result = candidate(&db)?;
        finish(&mut db, "codex", &result)?;
        let check = claim(&mut db, "integrator")?;
        db.fail(
            check.id,
            receipt(&check),
            &format!("step lint failed; log /local/run/{i}"),
        )?;
        let feedback = if i == 0 {
            "Use checked arithmetic.\nOnly in run zero."
        } else {
            "Use  checked arithmetic!"
        };
        db.revise(1, 1, feedback)?;
    }
    let spare = dir.path().join("unused");
    let op = json!({"op":"playbook_distill","project":project,"library":lib});
    let preview = request(&spare, op.clone())?;
    assert_eq!(preview["scanned_runs"], 2);
    assert_eq!(preview["written"], false);
    assert_eq!(preview["candidates"].as_array().unwrap().len(), 3);
    let md = preview["markdown"].as_str().unwrap();
    assert!(
        md.contains("Keep this hand-written rule")
            && md.contains("checked arithmetic")
            && md.contains("step lint failed")
            && md.contains("wire format")
    );
    assert!(!md.contains("Only in run zero") && !md.contains("/local/run/"));
    assert!(!fs::read_to_string(&file)?.contains("lint"));
    let args = [
        "playbook",
        "distill",
        "--project",
        path(&project),
        "--library",
        path(&lib),
    ];
    assert_eq!(cli(&spare, &args)?, md);
    let mut write_args = args.to_vec();
    write_args.push("--write");
    assert_eq!(cli(&spare, &write_args)?, md);
    assert_eq!(fs::read_to_string(&file)?, md);
    let mut write = op;
    write["write"] = json!(true);
    assert_eq!(request(&spare, write.clone())?["written"], false);
    fs::rename(file.parent().unwrap(), dir.path().join("external"))?;
    symlink(dir.path().join("external"), file.parent().unwrap())?;
    assert!(request(&spare, write).is_err());
    assert_eq!(
        fs::read_to_string(dir.path().join("external/playbook.md"))?,
        md
    );
    assert!(!spare.exists());
    Ok(())
}

fn ms(value: &Value) -> i64 {
    DateTime::parse_from_rfc3339(value.as_str().unwrap())
        .unwrap()
        .timestamp_millis()
}

#[test]
fn timeline_measures_a_parallel_diamond_by_dependency_order() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("run.db");
    request(
        &file,
        json!({"op":"submit","request":"inspect","pipeline":{"nodes":[
        {"id":"join","agent":"joiner","needs":["fast","slow"],"instruction":"join"},
        {"id":"fast","agent":"a","needs":["start"],"instruction":"a"},
        {"id":"slow","agent":"b","needs":["start"],"instruction":"b"},
        {"id":"start","agent":"starter","instruction":"begin"}]}}),
    )?;
    let mut db = Inbox::open(&file)?;
    finish(&mut db, "starter", "started")?;
    let slow = claim(&mut db, "b")?;
    finish(&mut db, "a", "fast")?;
    thread::sleep(Duration::from_millis(30));
    let partial = request(&file, json!({"op":"timeline"}))?;
    assert!(partial["run_ended_at"].is_null());
    db.finish(slow.id, receipt(&slow), "slow")?;
    finish(&mut db, "joiner", "done")?;
    let view = request(&file, json!({"op":"timeline"}))?;
    assert_eq!(json_cli(&file, &["timeline"])?, view);
    assert_eq!(view["critical_path_task_ids"], json!([4, 3, 1]));
    assert_eq!(view["bottleneck_task_id"], 3);
    let events = db.events(0, 100)?;
    assert_eq!(view["run_started_at"], events.first().unwrap().timestamp);
    assert_eq!(view["run_ended_at"], events.last().unwrap().timestamp);
    assert_eq!(
        view["total_duration_ms"],
        ms(&view["run_ended_at"]) - ms(&view["run_started_at"])
    );
    for span in view["spans"].as_array().unwrap() {
        let at = |s| {
            &events
                .iter()
                .find(|e| e.task_id == span["task_id"].as_i64() && e.status == s)
                .unwrap()
                .timestamp
        };
        assert_eq!(&span["started_at"], at("claimed"));
        assert_eq!(&span["queued_at"], at("queued"));
        assert_eq!(&span["ended_at"], at("completed"));
        assert_eq!(
            span["wait_ms"],
            ms(&span["started_at"]) - ms(&span["queued_at"])
        );
        assert_eq!(
            span["active_ms"],
            ms(&span["ended_at"]) - ms(&span["started_at"])
        );
        assert_eq!(span["attempt"], 1);
        assert!(span["input_tokens"].is_null());
    }
    assert!(request(&file, json!({"op":"context_capsule"}))?.is_null());
    Ok(())
}

#[test]
fn analytics_attributes_revisions_tokens_and_approvals_to_attempt_models() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let project = control::project(dir.path())?;
    let lib = dir.path().join("Runs");
    let one = lib.join("one/run.sqlite");
    let mut first = submit_run(&one, &project, "a", "low")?;
    let result = candidate(&first)?;
    let task = claim(&mut first, "codex")?;
    report_usage(&first, &task, 10)?;
    first.finish(task.id, receipt(&task), &result)?;
    finish(&mut first, "integrator", &result)?;
    first.revise_with_choices(
        task.id,
        1,
        "add coverage",
        ModelChoice::Set("b"),
        ReasoningEffortChoice::Set("high"),
        |_| Ok(()),
    )?;
    let next = claim(&mut first, "codex")?;
    report_usage(&first, &next, 50)?;
    first.finish(next.id, receipt(&next), &result)?;
    finish(&mut first, "integrator", &result)?;
    let rc = first.active_review_candidate()?.unwrap();
    first.approve_review_revision(
        rc.integrator_task_id,
        &rc.commit_oid,
        rc.review_revision,
        |_, _| Ok(()),
    )?;
    let two = lib.join("two/run.sqlite");
    let mut second = submit_run(&two, &project, "a", "low")?;
    let task = claim(&mut second, "codex")?;
    report_usage(&second, &task, 20)?;
    second.finish(task.id, receipt(&task), &result)?;
    let check = claim(&mut second, "integrator")?;
    second.fail(check.id, receipt(&check), "step lint failed")?;
    let mut third = submit_run(&lib.join("three/run.sqlite"), &project, "a", "high")?;
    let task = claim(&mut third, "codex")?;
    third.fail(task.id, receipt(&task), "failed")?;
    let other_dir = tempfile::tempdir()?;
    submit_run(
        &lib.join("other/run.sqlite"),
        &control::project(other_dir.path())?,
        "other",
        "low",
    )?;
    let spare = dir.path().join("unused");
    let report = request(
        &spare,
        json!({"op":"analytics","project":project,"library":lib}),
    )?;
    assert_eq!(
        report,
        json_cli(
            &spare,
            &[
                "analytics",
                "--project",
                path(&project),
                "--library",
                path(&lib)
            ]
        )?
    );
    assert_eq!(
        report["summary"],
        json!({"total_runs":3,"approved_runs":1,"failed_runs":2,"total_revisions":1})
    );
    let groups = report["groups"].as_array().unwrap();
    let group = |model, effort| {
        groups
            .iter()
            .find(|g| {
                g["agent"] == "codex" && g["model"] == model && g["reasoning_effort"] == effort
            })
            .unwrap()
    };
    let a = group("a", "low");
    assert_eq!(a["attempts"], 2);
    assert_eq!(a["completed_attempts"], 2);
    assert_eq!(a["first_pass_rate"], 0.5);
    assert_eq!(a["avg_revisions_per_task"], 0.5);
    assert_eq!(a["total_input_tokens"], 30);
    assert_eq!(a["total_output_tokens"], 14);
    assert_eq!(a["cache_read_tokens"], 6);
    assert_eq!(a["approved_runs"], 1);
    assert_eq!(group("b", "high")["total_input_tokens"], 50);
    assert_eq!(group("a", "high")["failed_attempts"], 1);
    let replay = request(&one, json!({"op":"timeline"}))?;
    let spans = replay["spans"].as_array().unwrap();
    assert_eq!(spans[0]["activity_count"], 1);
    assert_eq!(spans[1]["attempt"], 2);
    assert_eq!(spans[1]["model"], "b");
    assert_eq!(spans[1]["input_tokens"], 50);
    let other = request(&two, json!({"op":"timeline"}))?;
    assert_eq!(
        a["median_active_ms"],
        spans[0]["active_ms"]
            .as_u64()
            .unwrap()
            .midpoint(other["spans"][0]["active_ms"].as_u64().unwrap())
    );
    assert!(!spare.exists());
    Ok(())
}

fn git(repo: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new("git")
        .current_dir(repo)
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@localhost",
            "-c",
            "commit.gpgSign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .output()?;
    ensure!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?.trim().to_owned())
}

#[test]
fn portable_bundle_replays_git_diff_and_verified_log_and_rejects_tampering() -> Result<()> {
    let dest = tempfile::tempdir()?;
    let archive = dest.path().join("review.qiaorun");
    let unused = dest.path().join("absent.db");
    let directory = tempfile::tempdir()?;
    let project = control::project(directory.path())?;
    let key_fixture = format!(
        "-----BEGIN PRIVATE KEY-----\n{}old-private-line\n{}-----END PRIVATE KEY-----\n",
        "unchanged-private-line\n".repeat(8),
        "unchanged-private-line\n".repeat(8)
    );
    fs::write(project.join("test-data.txt"), &key_fixture)?;
    git(&project, &["add", "test-data.txt"])?;
    git(&project, &["commit", "-m", "test fixture"])?;
    let file = directory.path().join("run.db");
    let mut graph = flow("a", "low");
    graph["export_policy_toml"] =
        json!("version = 1\ndeny_globs = [\"internal.txt\"]\nredact_patterns = []\n");
    request(
        &file,
        json!({"op":"submit","project":project,"request":"Review Bearer user-secret","pipeline":graph}),
    )?;
    let mut db = Inbox::open(&file)?;
    let (_, service_token) = db.issue_service_credential("codex", 1)?;
    let code = claim(&mut db, "codex")?;
    let tree = directory.path().canonicalize()?.join("candidate");
    git(&project, &["worktree", "add", "--detach", path(&tree)])?;
    // A raw Git hunk for this edit contains only the middle of a PEM block.
    fs::write(
        tree.join("test-data.txt"),
        key_fixture.replace("old-private-line", "new-private-line"),
    )?;
    fs::write(
        tree.join("safe.rs"),
        format!(
            "visible change\nPASSWORD=diff-secret\n{}\nclaimReceipt=opaque-receipt\ncredentials: {{\n  \"name\": \"object-secret\"\n}}\n",
            receipt(&code)
        ),
    )?;
    fs::write(tree.join(".env"), "bare-denied-value")?;
    fs::write(
        tree.join("large.txt"),
        format!("{}end-of-large-diff\n", "visible row\n".repeat(6600)),
    )?;
    fs::write(tree.join("internal.txt"), "custom-denied-value")?;
    git(&tree, &["add", "--force", "."])?;
    git(&tree, &["commit", "-m", "candidate"])?;
    let commit = git(&tree, &["rev-parse", "HEAD"])?;
    let admin = std::path::PathBuf::from(git(&tree, &["rev-parse", "--absolute-git-dir"])?);
    let log = admin.join("qiao-check.log");
    fs::write(
        &log,
        format!(
            "Command check\nchecks passed\nAuthorization: Bearer log-secret\n{service_token}\n{}\n{}end-of-large-log\n",
            receipt(&code),
            "ordinary output\n".repeat(4500)
        ),
    )?;
    let out = json!({"project":db.project()?.unwrap(),"commit":commit,"worktree":tree,"check_log":log,
        "summary":"ghp_summary-secret","diffstat":"1 file","credentials":{"k":"nested-secret"},"claimReceipt":"opaque-structured"});
    for (p, body) in [
        (admin.join("qiao-integration.json"), Some(out.to_string())),
        (log.clone(), None),
    ] {
        if let Some(body) = body {
            fs::write(&p, body)?;
        }
        fs::set_permissions(&p, fs::Permissions::from_mode(0o600))?;
    }
    report_usage(&db, &code, 9)?;
    db.finish(code.id, receipt(&code), &out.to_string())?;
    finish(&mut db, "integrator", &out.to_string())?;
    let rc = db.active_review_candidate()?.unwrap();
    db.approve_review_revision(
        rc.integrator_task_id,
        &commit,
        rc.review_revision,
        |_, _| Ok(()),
    )?;
    let exported = json_cli(&file, &["export-bundle", "--out", path(&archive)])?;
    let second = dest.path().join("second.qiaorun");
    assert_eq!(
        request(&file, json!({"op":"export_bundle","out":second}))?["sha256"],
        exported["sha256"]
    );
    let original = fs::read_to_string(&archive)?;
    for secret in [
        receipt(&code),
        &service_token,
        "user-secret",
        "log-secret",
        "diff-secret",
        "bare-denied-value",
        "custom-denied-value",
        "summary-secret",
        "nested-secret",
        "opaque-receipt",
        "object-secret",
        "opaque-structured",
        "old-private-line",
        "new-private-line",
        "unchanged-private-line",
    ] {
        assert!(!original.contains(secret), "secret escaped export");
    }
    assert!(request(&file, json!({"op":"export_bundle","out":archive})).is_err());
    drop(db);
    directory.close()?;
    let bundle = json_cli(&unused, &["inspect-bundle", path(&archive)])?;
    assert_eq!(
        bundle,
        request(&unused, json!({"op":"inspect_bundle","file":archive}))?
    );
    assert_eq!(bundle["format"], "qiaorun.v1");
    assert_eq!(bundle["sha256"], exported["sha256"]);
    let data = &bundle["payload"];
    assert_eq!(data["approval"]["commit"], commit);
    assert_eq!(data["snapshot"]["edges"], json!([{"from":1,"to":2}]));
    assert_eq!(data["usage"]["agents"][0]["tokens"]["input_tokens"], 9);
    assert_eq!(data["timeline"]["spans"].as_array().unwrap().len(), 2);
    assert!(data["events"].as_array().unwrap().len() > 5);
    let review = &data["reviews"][1];
    assert!(review["diff"].as_str().unwrap().contains("+visible change"));
    assert!(
        review["diff"]
            .as_str()
            .unwrap()
            .contains("+end-of-large-diff")
    );
    assert_eq!(review["omitted_files"], 2);
    assert_eq!(review["log_truncated"], true);
    assert!(review["check_log"].as_str().unwrap().len() <= 64 * 1024);
    assert!(
        review["check_log"]
            .as_str()
            .unwrap()
            .contains("checks passed")
    );
    assert_eq!(review["unavailable"], json!([]));
    let mut altered = bundle.clone();
    altered["payload"]["snapshot"]["status"] = json!("other");
    fs::write(&archive, altered.to_string())?;
    assert!(
        cli(&unused, &["inspect-bundle", path(&archive)])
            .unwrap_err()
            .to_string()
            .contains("integrity")
    );
    altered["format"] = json!("qiaorun.v2");
    fs::write(&archive, altered.to_string())?;
    assert!(request(&unused, json!({"op":"inspect_bundle","file":archive})).is_err());
    // A valid checksum still requires a known, scrubbed v1 payload.
    for (field, value) in [
        ("status", "Bearer injected-credential"),
        ("unexpected", "extra"),
    ] {
        let mut forged = bundle.clone();
        forged["payload"]["snapshot"][field] = json!(value);
        forged["sha256"] = json!(qiao_core::crypto::sha256_hex(&serde_json::to_vec(
            &forged["payload"]
        )?));
        fs::write(&archive, forged.to_string())?;
        assert!(request(&unused, json!({"op":"inspect_bundle","file":archive})).is_err());
    }
    assert!(!unused.exists());
    Ok(())
}

#[test]
fn a_standalone_inbox_without_optional_tables_remains_byte_for_byte_read_only() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("run.db");
    let db = Inbox::open(&file)?;
    let task = db.enqueue("worker", "run the check")?;
    drop(db);
    let before = fs::read(&file)?;
    let version = &before[60..64]; // SQLite's big-endian user_version in the file header
    assert_eq!(version, 5u32.to_be_bytes());
    assert!(!String::from_utf8_lossy(&before).contains("qiao_context_capsules"));
    assert!(request(&file, json!({"op":"context_capsule"}))?.is_null());
    let replay = json_cli(&file, &["timeline"])?;
    assert!(replay["run_ended_at"].is_null() && replay["bottleneck_task_id"].is_null());
    let span = &replay["spans"][0];
    assert_eq!(span["task_id"], task.id);
    assert!(span["started_at"].is_null() && span["output_tokens"].is_null());
    assert_eq!(span["activity_count"], 0);
    let out = dir.path().join("queued.qiaorun");
    request(&file, json!({"op":"export_bundle","out":out}))?;
    let archived = request(&file, json!({"op":"inspect_bundle","file":out}))?;
    assert_eq!(archived["payload"]["timeline"], replay);
    assert_eq!(fs::read(&file)?, before);
    Ok(())
}
