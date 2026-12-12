use anyhow::{Context, Result, ensure};
use qiao_core::Inbox;
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

fn output(cmd: &mut Command) -> Result<String> {
    let out = cmd.output()?;
    ensure!(
        out.status.success(),
        "command failed: {}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?)
}

struct Fixture {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    repo: PathBuf,
    library: PathBuf,
}

impl Fixture {
    fn new() -> Result<Self> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().canonicalize()?;
        let repo = root.join("repo");
        let f = Self {
            _tmp: tmp,
            repo: repo.clone(),
            library: root.join("runs"),
            root,
        };
        fs::create_dir(&repo)?;
        f.git(&["init", "-b", "main"])?;
        fs::write(repo.join(".gitignore"), ".setup\n")?;
        f.commit()?;
        let script = f.root.join("codex");
        fs::write(
            &script,
            r#"#!/bin/sh
set -eu
if [ "$1" = mcp ]; then echo '[]'; exit 0; fi
cat >/dev/null
if [ -e "$TEST_ROOT/wait" ]; then
  touch "$TEST_ROOT/entered"
  i=0
  while [ ! -e "$TEST_ROOT/release" ]; do i=$((i+1)); [ "$i" -lt 400 ]; sleep 0.05; done
fi
if [ -f .git ]; then echo change > feature.txt; fi
echo '{"type":"item.completed","item":{"type":"agent_message","text":"finished"}}'
echo '{"type":"turn.completed"}'
"#,
        )?;
        fs::set_permissions(script, fs::Permissions::from_mode(0o700))?;
        Ok(f)
    }
    fn git(&self, args: &[&str]) -> Result<String> {
        output(
            Command::new("git")
                .current_dir(&self.repo)
                .args([
                    "-c",
                    "core.hooksPath=/dev/null",
                    "-c",
                    "commit.gpgSign=false",
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=test@example.org",
                ])
                .args(args),
        )
    }
    fn commit(&self) -> Result<()> {
        self.git(&["add", "."])?;
        self.git(&["commit", "-m", "fixture"])?;
        Ok(())
    }
    fn cmd(&self, db: Option<&Path>) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_qiao"));
        cmd.current_dir(&self.root)
            .env("XDG_CONFIG_HOME", self.root.join("config"))
            .env("QIAO_CODEX_BIN", self.root.join("codex"))
            .env("QIAO_AGY_BIN", "/usr/bin/false")
            .env("TEST_ROOT", &self.root)
            .env("CARGO_TARGET_DIR", self.root.join("outer-target"))
            .env_remove("QIAO_DISABLE_BUILD_CACHE")
            .env_remove("QIAO_ON_EXTERNAL_READY")
            .env_remove("QIAO_TEST_CACHE")
            .env("QIAO_CACHE_DIR", self.root.join("cache"));
        if let Some(db) = db {
            cmd.arg("--db").arg(db);
        }
        cmd
    }
    fn cli(&self, db: &Path, args: &[&str]) -> Result<Value> {
        Ok(serde_json::from_str(&output(
            self.cmd(Some(db)).args(args),
        )?)?)
    }
    fn api(&self, db: &Path, request: Value) -> Result<Value> {
        let mut child = self
            .cmd(Some(db))
            .arg("api")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        writeln!(
            child.stdin.take().unwrap(),
            "{}",
            json!({"v":1,"id":1,"request":request})
        )?;
        let out = child.wait_with_output()?;
        let response: Value = serde_json::from_slice(&out.stdout)?;
        ensure!(response.get("error").is_none(), "{response}");
        Ok(response["result"].clone())
    }
    fn template(&self, name: &str, pipeline: Value) -> Result<PathBuf> {
        let dir = self.root.join("config/qiao/templates");
        fs::create_dir_all(&dir)?;
        let path = dir.join(format!("{name}.json"));
        fs::write(&path, serde_json::to_vec(&pipeline)?)?;
        Ok(path)
    }
    fn pipeline(&self, checks: Option<Value>) -> Result<PathBuf> {
        let mut node =
            json!({"id":"test","agent":"integrator","needs":["code"],"instruction":"test"});
        if let Some(steps) = checks {
            node["checks"] = steps;
        }
        self.template(
            "coding",
            json!({"nodes":[{"id":"code","agent":"codex","instruction":"edit"},node]}),
        )
    }
    fn run(&self) -> Command {
        let mut c = self.cmd(None);
        c.arg("run")
            .arg("--project")
            .arg(&self.repo)
            .arg("--library")
            .arg(&self.library);
        c
    }
    fn start(&self, args: &[&str]) -> Result<PathBuf> {
        let v: Value = serde_json::from_str(&output(self.run().args(args))?)?;
        Ok(PathBuf::from(
            v["database"].as_str().context("missing database")?,
        ))
    }
    fn wait_state(&self, db: &Path, expected: &str) -> Result<()> {
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            let v = self.cli(db, &["driver"])?;
            if v["state"] == expected {
                return Ok(());
            }
            ensure!(
                matches!(
                    v["state"].as_str(),
                    Some("running" | "starting" | "stopping")
                ) && Instant::now() < end,
                "unexpected driver: {v}"
            );
            thread::sleep(Duration::from_millis(40));
        }
    }
}

#[test]
fn run_streams_and_drains_configured_checks_activity_and_driver_log() -> Result<()> {
    let f = Fixture::new()?;
    f.pipeline(None)?;
    fs::write(
        f.root.join("config/qiao/config.toml"),
        r#"
default_template="coding"
concurrency=1
checks=[{name="global",command="exit 71"}]
"#,
    )?;
    fs::write(
        f.repo.join(".qiao.toml"),
        r#"
concurrency=3
checks=[
 {name="build",command="test -f .setup && test -f feature.txt && echo build-ok",idle_timeout_secs=4},
 {name="verify",command=["/bin/sh","-c","test -d \"$QIAO_TEST_CACHE\" && test \"$CARGO_TARGET_DIR\" = \"$TEST_ROOT/outer-target\" && echo verified"],wall_timeout_secs=5}
]
[worktree_setup]
command="test -d \"$QIAO_TEST_CACHE\" && echo prepared > .setup"
[worktree_setup.cache_env]
QIAO_TEST_CACHE="tools/build"
CARGO_TARGET_DIR="unused-cargo"
"#,
    )?;
    f.commit()?;
    let lines = output(f.run().args(["--follow", "same request"]))?;
    let rows: Vec<Value> = lines
        .lines()
        .map(serde_json::from_str)
        .collect::<serde_json::Result<_>>()?;
    let db = PathBuf::from(rows[0]["run"]["database"].as_str().unwrap());
    assert_eq!(fs::metadata(db.parent().unwrap())?.mode() & 0o777, 0o700);
    assert_eq!(rows.last().unwrap()["driver"]["state"], "completed");
    for kind in ["event", "activity", "check_log", "driver_log"] {
        assert!(rows.iter().any(|r| r["type"] == kind), "{kind} missing");
    }
    let cfg = f.cli(&db, &["run-config"])?;
    assert_eq!(cfg["concurrency"], 3);
    assert_eq!(cfg["checks"][0]["name"], "build");
    let bytes = output(f.cmd(Some(&db)).args([
        "check-log",
        "2",
        "--attempt",
        "1",
        "--raw",
        "-f",
        "--limit",
        "7",
    ]))?;
    assert!(bytes.find("=== worktree setup ===") < bytes.find("=== build ==="));
    assert!(bytes.find("=== build ===").unwrap() < bytes.find("=== verify ===").unwrap());
    assert!(bytes.contains("verified") && !bytes.contains("exit 71"));
    let full = f.cli(&db, &["events"])?;
    let events = output(
        f.cmd(Some(&db))
            .args(["events", "--follow", "--limit", "1"]),
    )?;
    assert_eq!(events.lines().count(), full.as_array().unwrap().len());
    let activity = f.cli(&db, &["activity", "1", "--attempt", "1"])?;
    let stream =
        output(
            f.cmd(Some(&db))
                .args(["activity", "1", "--attempt", "1", "-f", "--limit", "1"]),
        )?;
    assert_eq!(
        stream.lines().count(),
        activity["events"].as_array().unwrap().len()
    );
    let last = output(f.cmd(Some(&db)).args(["driver-log", "-f", "-n", "1"]))?;
    assert_eq!(last.lines().count(), 1);
    assert!(last.contains("integrator completed"));
    assert!(
        output(f.cmd(Some(&db)).args(["status", "--format", "table"]))?
            .contains("codex\tcompleted")
    );
    assert!(
        output(
            f.cmd(Some(&db))
                .args(["attempts", "2", "--format", "table"])
        )?
        .contains("WORKTREE")
    );
    assert!(
        output(f.cmd(Some(&db)).args(["usage", "--format", "table"]))?
            .contains("TOKENS.INPUT_TOKENS")
    );
    assert!(
        output(
            f.cmd(None)
                .args(["project-runs", "--format", "table", "--project"])
                .arg(&f.repo)
                .arg("--library")
                .arg(&f.library)
        )?
        .contains(db.to_str().unwrap())
    );
    assert!(!f.repo.join(".setup").exists());
    let code = Inbox::open_read_only(&db)?
        .attempts(1)?
        .pop()
        .unwrap()
        .worktree
        .unwrap();
    assert!(code.join(".setup").exists());
    let cache = fs::read_dir(f.root.join("cache"))?.next().unwrap()?.path();
    assert!(cache.join("tools/build").is_dir());
    assert!(!cache.join("unused-cargo").exists());
    let db2 = f.start(&["--check", "echo explicit-only", "same request"])?;
    assert_ne!(db, db2);
    f.wait_state(&db2, "completed")?;
    let check = output(
        f.cmd(Some(&db2))
            .args(["check-log", "2", "--attempt", "1", "--raw"]),
    )?;
    assert!(check.contains("explicit-only") && !check.contains("=== build ==="));
    Ok(())
}

#[test]
fn stop_drains_a_claim_and_resume_completes_the_same_run() -> Result<()> {
    let f = Fixture::new()?;
    f.pipeline(None)?;
    fs::write(f.root.join("wait"), "")?;
    let db = f.start(&[
        "--template",
        "coding",
        "--check",
        "echo resumed",
        "pause this",
    ])?;
    let deadline = Instant::now() + Duration::from_secs(10);
    while !f.root.join("entered").exists() {
        ensure!(Instant::now() < deadline, "worker did not start");
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(f.api(&db, json!({"op":"stop"}))?["state"], "stopping");
    let gc = f.cli(&db, &["gc"])?;
    assert_eq!(gc["skipped_active_runs"], json!([db]));
    assert_eq!(gc["reclaimed_bytes"], 0);
    fs::write(f.root.join("release"), "")?;
    f.wait_state(&db, "stopped")?;
    assert_eq!(f.cli(&db, &["stop"])?["state"], "stopped");
    assert!(!Inbox::open_read_only(&db)?.is_cancelled()?);
    assert_eq!(f.cli(&db, &["status", "2"])?["status"], "queued");
    f.cli(&db, &["resume"])?;
    f.wait_state(&db, "completed")?;
    assert_eq!(f.cli(&db, &["attempts", "1"])?.as_array().unwrap().len(), 1);
    Ok(())
}

#[test]
fn gc_honors_each_lock_age_latest_ref_namespace_and_approval_receipt() -> Result<()> {
    let f = Fixture::new()?;
    f.pipeline(Some(json!([
        {"name":"first","command":"echo began"},
        {"name":"timeout","command":"sleep 4","idle_timeout_secs":1},
        {"name":"unreachable","command":"touch never"}
    ])))?;
    fs::write(
        f.repo.join(".qiao.toml"),
        "cleanup_on_approve = true\nchecks=[{name='lower-priority',command='true'}]",
    )?;
    f.commit()?;
    let db = f.start(&["--template", "coding", "collect"])?;
    f.wait_state(&db, "failed")?;
    let attempt = Inbox::open_read_only(&db)?.attempts(2)?.pop().unwrap();
    assert!(attempt.result.unwrap().contains("idle timeout"));
    let old = attempt.worktree.unwrap();
    assert!(!old.join("never").exists());
    let log = output(
        f.cmd(Some(&db))
            .args(["check-log", "2", "--attempt", "1", "--raw"]),
    )?;
    assert!(log.contains("=== timeout ===") && !log.contains("unreachable"));
    f.cli(&db, &["retry", "2"])?;
    let work = db.parent().unwrap().join("worktrees");
    output(
        f.cmd(Some(&db))
            .arg("start")
            .arg("--work-dir")
            .arg(&work)
            .args(["--", "/usr/bin/true"]),
    )?;
    f.wait_state(&db, "completed")?;
    let inbox = Inbox::open_read_only(&db)?;
    let uuid = inbox.run_uuid()?.unwrap();
    let foreign = "refs/qiao/runs/00000000-0000-4000-8000-000000000000/snapshots/2/1-v1";
    f.git(&["update-ref", foreign, "HEAD"])?;
    let refs = f.git(&[
        "for-each-ref",
        "--format=%(refname)",
        &format!("refs/qiao/runs/{uuid}"),
    ])?;
    assert!(
        refs.contains("/2/1-v1") && refs.contains("/2/2-v1"),
        "{refs}"
    );
    let d = db.with_file_name("run.sqlite.driver");
    let task_lock = fs::read_dir(&d)?
        .filter_map(|e| e.ok())
        .find(|e| e.file_name().to_string_lossy().starts_with("task-"))
        .unwrap()
        .path();
    for path in [d.join("lock"), d.join("approve.lock"), task_lock] {
        use std::os::unix::fs::OpenOptionsExt;
        let lock = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(path)?;
        lock.lock()?;
        let report = f.api(&db, json!({"op":"cleanup"}))?;
        assert_eq!(report["skipped_active_runs"], json!([db]));
        assert!(old.exists());
    }
    let age = f.cli(&db, &["gc", "--older-than", "1"])?;
    assert_eq!(age["reclaimed_bytes"], 0);
    let preview = f.api(
        &db,
        json!({"op":"gc","dry_run":true,"keep_latest_attempt":true}),
    )?;
    assert_eq!(preview["planned_worktrees"], json!([old]));
    assert_eq!(preview["removed_worktrees"], json!([]));
    let subset: Value = serde_json::from_str(&output(
        f.cmd(None)
            .args(["cleanup", "--run"])
            .arg(&db)
            .arg("--keep-latest-attempt"),
    )?)?;
    assert_eq!(subset["removed_worktrees"], json!([old]));
    assert!(subset["reclaimed_bytes"].as_u64().unwrap() > 0 && !old.exists());
    assert_eq!(
        subset["pruned_refs"],
        json!([format!("refs/qiao/runs/{uuid}/snapshots/2/1-v1")])
    );
    let review = f.cli(&db, &["review", "2"])?;
    let approve = json!({"op":"approve","project":f.repo,"task":2,"expect":review["commit"],"review_revision":review["review_revision"],"cleanup":false});
    let receipt = f.api(&db, approve)?;
    assert!(receipt.get("cleanup").is_none());
    let result: Value = serde_json::from_str(&output(
        f.cmd(Some(&db))
            .args(["approve", "--project"])
            .arg(&f.repo)
            .args([
                "--task",
                "2",
                "--expect",
                review["commit"].as_str().unwrap(),
                "--review-revision",
                &review["review_revision"].to_string(),
                "--cleanup",
            ]),
    )?)?;
    assert_eq!(result["approved"], review["commit"]);
    assert_eq!(
        result["cleanup"]["removed_worktrees"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        f.git(&["rev-parse", "HEAD"])?.trim(),
        review["commit"].as_str().unwrap()
    );
    assert_eq!(inbox.attempts(2)?.len(), 2);
    assert!(
        !f.git(&[
            "for-each-ref",
            "--format=%(refname)",
            &format!("refs/qiao/runs/{uuid}")
        ])?
        .contains(&uuid)
    );
    f.git(&["show-ref", "--verify", foreign])?;
    assert_eq!(
        f.api(&db, json!({"op":"cleanup","library":f.library}))?["reclaimed_bytes"],
        0
    );
    Ok(())
}

#[test]
fn templates_validate_auto_and_pipeline_template_share_the_api_shapes() -> Result<()> {
    let f = Fixture::new()?;
    let custom = f.pipeline(None)?;
    let absent = f.root.join("unused.db");
    let templates = f.cli(&absent, &["templates"])?;
    assert_eq!(templates, f.api(&absent, json!({"op":"templates"}))?);
    for name in ["team", "review", "dispatch", "agy-code", "agy-app", "coding"] {
        assert!(
            templates
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v["name"] == name)
        );
    }
    assert!(output(f.cmd(None).args(["templates", "--format", "table"]))?.contains("coding\tuser"));
    assert_eq!(
        f.cli(&absent, &["validate", "--file", custom.to_str().unwrap()])?,
        json!({"valid":true})
    );
    for template in templates
        .as_array()
        .unwrap()
        .iter()
        .filter(|v| v["source"] == "builtin")
    {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../examples")
            .join(format!("{}.json", template["name"].as_str().unwrap()));
        output(f.cmd(None).args(["validate", "--file"]).arg(path))?;
    }
    assert!(!absent.exists());
    fs::write(
        &custom,
        r#"{"nodes":[{"id":"bad","agent":"codex","instruction":"bad","checks":[{"name":"no","command":"true"}]}]}"#,
    )?;
    assert!(
        !f.cmd(None)
            .args(["validate", "--file"])
            .arg(custom)
            .output()?
            .status
            .success()
    );
    let db = f.root.join("auto.sqlite");
    let ids = f.cli(&db, &["submit-auto", "text only"])?;
    assert_eq!(ids, json!({"auto":1}));
    assert_eq!(
        f.cli(&db, &["pipeline-template"])?,
        f.api(&db, json!({"op":"pipeline_template"}))?
    );
    let db = f.start(&["--auto", "plan in project"])?;
    assert!(f.cli(&db, &["pipeline-template"])?["nodes"][0]["dispatch"].is_object());
    f.wait_state(&db, "failed")?;
    Ok(())
}

#[test]
fn desktop_auto_respects_the_requested_pool_and_offline_host() -> Result<()> {
    let f = Fixture::new()?;
    let db = f.root.join("desktop-auto.sqlite");
    f.api(&db, json!({
        "op":"submit_auto","request":"desktop work","project":f.repo,
        "planner":"agy-app", "dispatch":{"agents":["codex-app"],"max_tasks":1}
    }))?;
    let plan = f.api(&db, json!({"op":"pipeline_template"}))?;
    assert_eq!(plan["nodes"][0]["agent"], "agy-app");
    assert_eq!(plan["nodes"][0]["dispatch"]["agents"], json!(["codex-app"]));
    assert_eq!(plan["nodes"][2]["agent"], "agy-app");

    let db = f.root.join("desktop-text.sqlite");
    let ids = f.cli(&db, &["submit-auto", "--planner", "agy-app", "desktop text"])?;
    let output = f.cmd(Some(&db))
        .env("QIAO_APP_HOME", f.root.join("empty-desktop-profile"))
        .args(["drive", "--work-dir"]).arg(f.root.join("work"))
        .output()?;
    assert!(!output.status.success());
    let task = Inbox::open_read_only(&db)?.get(ids["auto"].as_i64().unwrap())?;
    assert_eq!(task.agent, "agy-app");
    assert_eq!(task.status, "failed");
    assert!(task.result.as_deref().is_some_and(|s| s.contains("未连接")));
    Ok(())
}

#[test]
fn copied_databases_and_replaced_worktrees_cannot_collect_original_artifacts() -> Result<()> {
    let f = Fixture::new()?;
    f.pipeline(None)?;
    let db = f.start(&["--template", "coding", "guard ownership"])?;
    f.wait_state(&db, "completed")?;
    let copy = f.library.join("backup.sqlite");
    fs::copy(&db, &copy)?;
    let report = f.cli(&copy, &["gc"])?;
    assert_eq!(
        report["skipped_runs"][copy.to_str().unwrap()],
        "copied_database"
    );
    assert_eq!(report["reclaimed_bytes"], 0);
    let inbox = Inbox::open_read_only(&db)?;
    let code = inbox.attempts(1)?.pop().unwrap().worktree.unwrap();
    let integration = inbox.attempts(2)?.pop().unwrap().worktree.unwrap();
    let uuid = inbox.run_uuid()?.unwrap();
    let before = f.git(&[
        "for-each-ref",
        "--format=%(refname)",
        &format!("refs/qiao/runs/{uuid}"),
    ])?;
    assert!(!before.is_empty());
    let saved = code.with_extension("saved");
    fs::rename(&code, &saved)?;
    std::os::unix::fs::symlink(&f.repo, &code)?;
    let result = f.api(&db, json!({"op":"cleanup"}))?;
    assert!(result["errors"][db.to_str().unwrap()].is_string());
    assert_eq!(result["removed_worktrees"], json!([]));
    assert_eq!(
        f.git(&[
            "for-each-ref",
            "--format=%(refname)",
            &format!("refs/qiao/runs/{uuid}")
        ])?,
        before
    );
    assert!(integration.is_dir() && saved.is_dir() && f.repo.join(".git").is_dir());
    fs::remove_file(&code)?;
    fs::rename(saved, &code)?;
    // Both registrations outlive a missing directory. GC may remove only this run's.
    let unrelated = f.root.join("other-worktree");
    f.git(&[
        "worktree",
        "add",
        "--detach",
        unrelated.to_str().unwrap(),
        "HEAD",
    ])?;
    fs::remove_dir_all(&unrelated)?;
    fs::remove_dir_all(&code)?;
    let report = f.api(&db, json!({"op":"gc","library":f.library}))?;
    assert_eq!(report["errors"], json!({}));
    assert_eq!(report["removed_worktrees"].as_array().unwrap().len(), 2);
    let registered = f.git(&["worktree", "list", "--porcelain"])?;
    assert!(
        registered.contains(unrelated.to_str().unwrap())
            && !registered.contains(code.to_str().unwrap())
    );
    assert_eq!(
        report["skipped_runs"][copy.to_str().unwrap()],
        "copied_database"
    );
    assert!(db.is_file() && copy.is_file());
    Ok(())
}

#[test]
fn configured_worker_choices_reach_dispatch_and_explicit_choices_win() -> Result<()> {
    let f = Fixture::new()?;
    fs::write(
        f.repo.join(".qiao.toml"),
        "default_model='project-model'\ndefault_effort='medium'\n[retry_policy]\nmax_retries=2\n",
    )?;
    let db = f.root.join("dispatch.db");
    let graph = json!({"nodes":[
        {"id":"planner","agent":"agy","instruction":"dispatch","dispatch":{"agents":["codex"],"max_tasks":2}},
        {"id":"test","agent":"integrator","instruction":"verify","needs":["planner"]}
    ]});
    f.api(
        &db,
        json!({"op":"submit","pipeline":graph,"project":f.repo,"request":"run defaults"}),
    )?;
    let mut inbox = Inbox::open(&db)?;
    let claim = inbox.claim("agy")?.unwrap();
    let plan = json!({"summary":"two parts","tasks":[
        {"id":"first","agent":"codex","instruction":"inherit"},
        {"id":"second","agent":"codex","instruction":"override","model":"chosen-model","reasoning_effort":"low"}
    ]});
    inbox.finish(claim.id, claim.token.as_deref().unwrap(), &plan.to_string())?;
    for (slug, model, effort) in [
        ("first", "project-model", "medium"),
        ("second", "chosen-model", "low"),
    ] {
        let id = inbox.task_id_for_key(slug)?;
        let a = inbox.attempts(id)?.pop().unwrap();
        assert_eq!(a.requested_model.as_deref(), Some(model));
        assert_eq!(a.requested_reasoning_effort.as_deref(), Some(effort));
        assert_eq!(inbox.task_retry_policy(id)?.unwrap().max_retries, 2);
    }
    Ok(())
}

#[test]
fn api_start_overrides_project_checks_and_approve_uses_project_cleanup() -> Result<()> {
    let f = Fixture::new()?;
    let template = f.pipeline(None)?;
    fs::write(
        f.repo.join(".qiao.toml"),
        r#"
default_work_dir = "../nested/work"
cleanup_on_approve = true
checks = [{name="project",command="false"}]
[worktree_setup]
command = "false"
[worktree_setup.cache_env]
QIAO_TEST_CACHE = "build"
"#,
    )?;
    f.commit()?;
    let db = f.root.join("api.sqlite");
    let graph: Value = serde_json::from_slice(&fs::read(template)?)?;
    f.api(
        &db,
        json!({"op":"submit","project":f.repo,"request":"API settings","pipeline":graph}),
    )?;
    f.api(
        &db,
        json!({"op":"start","concurrency":1,
        "worktree_setup":{"command":"test -d \"$QIAO_TEST_CACHE\""},
        "checks":[{"name":"API","command":"test -f feature.txt && echo api-passed"}]}),
    )?;
    f.wait_state(&db, "completed")?;
    let cfg = f.api(&db, json!({"op":"run_config"}))?;
    assert_eq!(cfg["work_dir"], json!(f.root.join("nested/work")));
    assert_eq!(
        cfg["worktree_setup"]["cache_env"]["QIAO_TEST_CACHE"],
        "build"
    );
    let review = f.api(&db, json!({"op":"review","task":2}))?;
    let log = review["check_log"].as_str().unwrap();
    assert!(log.contains("=== API ===") && !log.contains("=== project ==="));
    let receipt = f.api(
        &db,
        json!({"op":"approve","project":f.repo,"task":2,"expect":review["commit"],
        "review_revision":review["review_revision"]}),
    )?;
    assert_eq!(
        receipt["cleanup"]["removed_worktrees"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert!(db.is_file());
    Ok(())
}

#[test]
fn log_follow_publishes_bytes_while_a_check_is_running_and_drains_on_exit() -> Result<()> {
    use std::io::{BufRead, BufReader};
    let f = Fixture::new()?;
    f.pipeline(None)?;
    let db=f.start(&["--template","coding","--check",
        "echo live; i=0; while ! test -e \"$TEST_ROOT/release\"; do i=$((i+1)); test \"$i\" -lt 300 || exit 1; sleep 0.05; done; echo final",
        "stream live"])?;
    let end = Instant::now() + Duration::from_secs(10);
    while !f.cli(&db, &["check-log", "2", "--attempt", "1"])?["available"]
        .as_bool()
        .unwrap()
    {
        ensure!(Instant::now() < end, "check did not start");
        thread::sleep(Duration::from_millis(25));
    }
    let mut child = f
        .cmd(Some(&db))
        .args([
            "check-log",
            "2",
            "--attempt",
            "1",
            "--follow",
            "--raw",
            "--limit",
            "31",
        ])
        .stdout(Stdio::piped())
        .spawn()?;
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let mut received = String::new();
    loop {
        let mut row = String::new();
        ensure!(
            reader.read_line(&mut row)? > 0,
            "log ended before live output"
        );
        received.push_str(&row);
        if row == "live\n" {
            break;
        }
    }
    assert!(child.try_wait()?.is_none());
    fs::write(f.root.join("release"), "")?;
    std::io::Read::read_to_string(&mut reader, &mut received)?;
    assert!(child.wait()?.success());
    assert!(received.contains("\nfinal\n"));
    assert_eq!(
        received,
        output(
            f.cmd(Some(&db))
                .args(["check-log", "2", "--attempt", "1", "--raw"])
        )?
    );
    f.wait_state(&db, "completed")?;
    Ok(())
}
