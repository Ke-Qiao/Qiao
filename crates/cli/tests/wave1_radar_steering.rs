//! Exercise the operator interfaces with private Git repositories and local stdio workers.
#[path = "support/control.rs"]
mod control;
#[path = "support/mcp.rs"]
#[allow(dead_code)] // This suite uses fixed coding hosts.
mod mcp;

use anyhow::{Context, Result, ensure};
use qiao_core::Inbox;
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

fn git(root: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new("git")
        .current_dir(root)
        .args([
            "-c",
            "user.name=Wave Test",
            "-c",
            "user.email=wave@localhost",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "commit.gpgSign=false",
        ])
        .args(args)
        .output()?;
    ensure!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?
        .trim_end_matches('\n')
        .to_owned())
}

struct Run {
    temp: tempfile::TempDir,
    repo: PathBuf,
    db: PathBuf,
    ids: Value,
}
impl Run {
    fn new(nodes: Value) -> Result<Self> {
        let temp = tempfile::tempdir()?;
        let repo = control::project(temp.path())?.canonicalize()?;
        fs::write(repo.join("shared"), "original\n")?;
        git(&repo, &["add", "shared"])?;
        git(&repo, &["commit", "-qm", "base"])?;
        let db = temp.path().join("run.sqlite");
        let ids = control::request(
            &db,
            json!({"op":"submit","project":repo,"request":"exercise the workflow","pipeline":{"nodes":nodes}}),
        )?;
        Ok(Self {
            temp,
            repo,
            db,
            ids,
        })
    }
    fn api(&self, op: Value) -> Result<Value> {
        control::request(&self.db, op)
    }
    fn cmd(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_qiao"));
        cmd.arg("--db").arg(&self.db);
        cmd
    }
    fn cli(&self, args: &[&str]) -> Result<Value> {
        let out = self.cmd().args(args).output()?;
        ensure!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(serde_json::from_slice(&out.stdout)?)
    }
    fn host(&self, agent: &str) -> mcp::Host {
        let mut h = mcp::Host::spawn(
            self.cmd()
                .args(["mcp", "--agent", agent, "--coding-work-dir"])
                .arg(self.temp.path().join("coding trees")),
        );
        h.initialize(agent);
        h
    }
    fn id(&self, key: &str) -> i64 {
        self.ids[key].as_i64().unwrap()
    }
}

fn claim(host: &mut mcp::Host, id: i64, attempt: u32) -> Result<(PathBuf, Value, String)> {
    let result = host.call("claim_code", json!({"id":id,"attempt":attempt}))?;
    let tree = PathBuf::from(
        result["worktree"]
            .as_str()
            .context("no worktree in claim")?,
    );
    let task = &result["task"];
    Ok((
        tree,
        json!({"id":id,"attempt":attempt,"token":task["token"]}),
        task["instruction"].as_str().unwrap().into(),
    ))
}

fn finish(host: &mut mcp::Host, receipt: &Value, failed: bool) -> Result<Value> {
    let mut op = receipt.clone();
    op["summary"] = json!("worker result");
    op["failed"] = json!(failed);
    host.call("finish_code", op)
}

#[test]
fn radar_compares_unrelated_tasks_and_preserves_both_git_indexes() -> Result<()> {
    let run = Run::new(json!([
        {"id":"old","agent":"agy","role":"code","instruction":"edit"},
        {"id":"bridge","agent":"notes","needs":["old"],"instruction":"report"},
        {"id":"child","agent":"agy","role":"code","needs":["bridge"],"instruction":"more edits"},
        {"id":"peer","agent":"agy","role":"code","instruction":"edit independently"},
        {"id":"missing","agent":"codex","instruction":"missing tree"}
    ]))?;
    let mut h = run.host("agy");
    let (old, receipt, _) = claim(&mut h, run.id("old"), 1)?;
    fs::write(old.join("lineage only"), "ancestor")?;
    fs::write(old.join("shared"), "committed")?;
    finish(&mut h, &receipt, false)?;
    let mut db = Inbox::open_existing(&run.db)?;
    let bridge = db.claim("notes")?.unwrap();
    db.finish(bridge.id, &bridge.token.unwrap(), "continue")?;
    let (child, _, _) = claim(&mut h, run.id("child"), 1)?;
    let (peer, _, _) = claim(&mut h, run.id("peer"), 1)?;
    fs::rename(&old, run.temp.path().join("archived worktree"))?;
    db.claim("codex")?.context("missing native claim")?;
    fs::write(peer.join("shared"), "peer commit")?;
    git(&peer, &["add", "shared"])?;
    git(&peer, &["commit", "-qm", "peer"])?;
    fs::write(peer.join("shared"), "peer dirty")?;
    let untracked = "folder with space\nname";
    fs::write(peer.join(untracked), "peer")?;
    fs::write(child.join(untracked), "child")?;
    let index = |tree: &Path| -> Result<PathBuf> {
        Ok(PathBuf::from(git(tree, &["rev-parse", "--absolute-git-dir"])?).join("index"))
    };
    let indexes = [index(&peer)?, index(&child)?];
    let before = [fs::read(&indexes[0])?, fs::read(&indexes[1])?];
    let database = fs::read(&run.db)?;
    let report = run.cli(&["collisions"])?;
    chrono::DateTime::parse_from_rfc3339(report["checked_at"].as_str().unwrap())?;
    assert_eq!(
        report["parallel_tasks"],
        json!([
            run.id("old"),
            run.id("child"),
            run.id("peer"),
            run.id("missing")
        ])
    );
    assert_eq!(report["unreadable_tasks"], json!([run.id("missing")]));
    assert_eq!(report["overlaps"].as_array().unwrap().len(), 2);
    let first = &report["overlaps"][0];
    assert_eq!(first["path"], untracked);
    assert_eq!(first["severity"], "warning");
    assert!(
        first["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .all(|t| t["touch"] == "dirty")
    );
    let shared = &report["overlaps"][1];
    assert_eq!(shared["path"], "shared");
    assert_eq!(shared["severity"], "high");
    assert_eq!(shared["tasks"][0]["touch"], "committed");
    assert_eq!(
        shared["tasks"][2],
        json!({"task_id":run.id("peer"),"attempt":1,"agent":"agy","status":"claimed","touch":"both"})
    );
    assert_eq!(
        run.api(json!({"op":"collisions"}))?["overlaps"],
        report["overlaps"]
    );
    assert_eq!(before, [fs::read(&indexes[0])?, fs::read(&indexes[1])?]);
    assert_eq!(database, fs::read(&run.db)?);
    h.close();
    Ok(())
}

#[test]
fn operator_prompt_and_live_mcp_ack_are_bound_to_the_attempt() -> Result<()> {
    let run = Run::new(json!([{"id":"code","agent":"agy","role":"code","instruction":"work"}]))?;
    let id = run.id("code");
    let n = id.to_string();
    let prior = run.cli(&["steer", &n, "--expected-attempt", "1", "before the claim"])?;
    let list = || run.cli(&["guidance", &n]);
    assert_eq!(list()?[0]["status"], "pending");
    let mut h = run.host("agy");
    let (_, receipt, prompt) = claim(&mut h, id, 1)?;
    assert_eq!(prompt.matches("before the claim").count(), 1);
    assert_eq!(list()?[0]["status"], "acked");
    let live=run.api(json!({"op":"steer","task":id,"mode":"current_turn","expected_attempt":1,"message":"during work"}))?;
    let mut ack = receipt.clone();
    ack["ack_guidance"] = json!([live["guidance_id"]]);
    assert!(h.call("code_status", ack.clone()).is_err());
    let status = h.call("code_status", receipt.clone())?;
    assert_eq!(
        status["pending_guidance"],
        json!([{"guidance_id":live["guidance_id"],"content":"during work"}])
    );
    assert_eq!(list()?[1]["status"], "delivered");
    assert_eq!(
        h.call("code_status", receipt.clone())?["pending_guidance"],
        status["pending_guidance"]
    );
    assert!(
        h.call("code_status", ack)?
            .get("pending_guidance")
            .is_none()
    );
    let rows = run.api(json!({"op":"guidance","task":id}))?;
    for item in rows.as_array().unwrap() {
        assert_eq!(item["status"], "acked");
        assert_eq!(item["actor"], "operator");
        assert_eq!(item["target_attempt"], 1);
        assert!(item["acked_at_ms"].as_i64() >= item["delivered_at_ms"].as_i64());
    }
    assert_eq!(prior["guidance_id"], rows[0]["guidance_id"]);
    assert!(
        run.cli(&["steer", &n, "--expected-attempt", "2", "stale"])
            .is_err()
    );
    run.cli(&[
        "steer",
        &n,
        "--invalidate-in-flight",
        "correct the next attempt",
    ])?;
    assert!(finish(&mut h, &receipt, false).is_err());
    finish(&mut h, &receipt, true)?;
    run.api(json!({"op":"retry","task":id,"expected_attempt":1}))?;
    let (_, _, next) = claim(&mut h, id, 2)?;
    assert!(next.contains("correct the next attempt") && !next.contains("before the claim"));
    assert!(h.call("code_status", receipt).is_err());
    assert_eq!(list()?[2]["target_attempt"], 2);
    assert_eq!(list()?[2]["status"], "acked");
    h.close();
    Ok(())
}

#[test]
fn preserved_takeover_reassigns_to_registered_mcp_and_freezes_partial_work() -> Result<()> {
    let run = Run::new(json!([
        {"id":"code","agent":"agy","role":"code","instruction":"work"},
        {"id":"later","agent":"peer","role":"code","needs":["code"],"instruction":"later"}
    ]))?;
    let id = run.id("code");
    let mut old = run.host("agy");
    let (tree, receipt, _) = claim(&mut old, id, 1)?;
    fs::write(tree.join("a"), "committed")?;
    git(&tree, &["add", "a"])?;
    git(&tree, &["commit", "-qm", "partial"])?;
    fs::write(tree.join("shared"), "staged")?;
    git(&tree, &["add", "shared"])?;
    fs::write(tree.join("shared"), "latest")?;
    fs::write(tree.join("new"), "untracked")?;
    let before = git(&tree, &["status", "--porcelain=v1"])?;
    let old_head = git(&tree, &["rev-parse", "HEAD"])?;
    let takeover = |to: &str, attempt: u32| {
        run.api(
            json!({"op":"takeover","task":id,"to":to,"expected_attempt":attempt,
        "preserve_worktree":true,"reason":"continue with the current edits"}),
        )
    };
    assert!(takeover("unregistered", 1).is_err());
    assert!(takeover("integrator", 1).is_err());
    assert!(takeover("peer", 2).is_err());
    assert_eq!(git(&tree, &["rev-parse", "HEAD"])?, old_head);
    let result = takeover("peer", 1)?;
    let oid = result["handoff_commit"].as_str().unwrap();
    assert_eq!(result["status"], "queued");
    assert_eq!(result["attempt"], 2);
    assert_eq!(git(&tree, &["rev-parse", "HEAD"])?, old_head);
    assert_eq!(git(&tree, &["status", "--porcelain=v1"])?, before);
    assert_eq!(
        git(&run.repo, &["show", &format!("{oid}:shared")])?,
        "latest"
    );
    let refs = git(
        &run.repo,
        &[
            "for-each-ref",
            "--format=%(objectname) %(refname)",
            "refs/qiao/runs",
        ],
    )?;
    assert!(
        refs.lines()
            .any(|line| line.starts_with(oid) && line.contains("/handoffs/"))
    );
    assert!(!run.repo.join("a").exists());
    assert!(finish(&mut old, &receipt, false).is_err());
    // Reassign once more before the worker claims. The saved baseline must survive.
    assert_eq!(takeover("peer", 2)?["handoff_commit"], oid);
    let mut new = run.host("peer");
    let (next, new_receipt, prompt) = claim(&mut new, id, 3)?;
    assert_eq!(git(&next, &["rev-parse", "HEAD"])?, oid);
    assert!(git(&next, &["status", "--porcelain=v1"])?.is_empty());
    assert!(prompt.contains("continue with the current edits"));
    assert_eq!(fs::read_to_string(next.join("new"))?, "untracked");
    let history = run.api(json!({"op":"attempts","task":id}))?;
    assert_eq!(history[0]["status"], "abandoned");
    assert_eq!(history[1]["takeover"]["from_agent"], "agy");
    assert_eq!(history[1]["takeover"]["handoff_commit"], oid);
    let patch = |n| {
        run.api(json!({"op":"human_patch","task":id,"expected_attempt":n,"summary":"human fix"}))
    };
    assert!(patch(3).is_err());
    fs::write(next.join("fix"), "human")?;
    assert!(patch(1).is_err());
    let human = patch(3)?;
    assert_eq!(human["actor"], "human");
    assert_eq!(human["status"], "completed");
    assert!(finish(&mut new, &new_receipt, false).is_err());
    assert!(
        Inbox::open_read_only(&run.db)?
            .events(0, 100)?
            .iter()
            .any(|e| e.kind == "task_taken_over")
    );
    old.close();
    new.close();
    Ok(())
}

#[test]
fn handoff_keeps_a_partial_commit_when_a_working_edit_undoes_it() -> Result<()> {
    let run = Run::new(json!([{"id":"code","agent":"agy","role":"code","instruction":"edit"}]))?;
    let id = run.id("code");
    let mut host = run.host("agy");
    let (tree, _, _) = claim(&mut host, id, 1)?;
    let base_tree = git(&tree, &["rev-parse", "HEAD^{tree}"])?;
    fs::write(tree.join("shared"), "partial\n")?;
    git(&tree, &["commit", "-qam", "partial change"])?;
    let partial = git(&tree, &["rev-parse", "HEAD"])?;
    fs::write(tree.join("shared"), "original\n")?;

    let result = run.api(json!({"op":"takeover","task":id,"to":"agy",
        "expected_attempt":1,"preserve_worktree":true}))?;
    let handoff = result["handoff_commit"]
        .as_str()
        .context("missing handoff")?;
    assert_eq!(git(&tree, &["rev-parse", "HEAD"])?, partial);
    assert_eq!(git(&tree, &["rev-parse", &format!("{handoff}^")])?, partial);
    let (next, _, _) = claim(&mut host, id, 2)?;
    assert_eq!(git(&next, &["rev-parse", "HEAD"])?, handoff);
    assert_eq!(git(&next, &["rev-parse", "HEAD^{tree}"])?, base_tree);
    assert!(git(&next, &["status", "--porcelain=v1"])?.is_empty());
    host.close();
    Ok(())
}

#[test]
fn racing_native_takeovers_apply_one_target_model_and_effort() -> Result<()> {
    let run = Run::new(json!([{"id":"code","agent":"codex","instruction":"code"}]))?;
    let id = run.id("code").to_string();
    let catalog = run.temp.path().join("models.json");
    fs::write(&catalog, br#"{"agy-cli":["test-model"]}"#)?;
    let command = |model: &str, effort: &str| {
        let mut cmd = run.cmd();
        cmd.env("QIAO_MODEL_CATALOG", &catalog)
            .args([
                "takeover",
                &id,
                "--to",
                "agy-cli",
                "--expected-attempt",
                "1",
                "--model",
                model,
                "--effort",
                effort,
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd
    };
    assert!(!command("missing", "low").output()?.status.success());
    assert!(!command("test-model", "ultra").output()?.status.success());
    let first = command("test-model", "high").spawn()?;
    let second = command("test-model", "high").spawn()?;
    let replies = [first.wait_with_output()?, second.wait_with_output()?];
    assert_eq!(replies.iter().filter(|r| r.status.success()).count(), 1);
    let history = run.cli(&["attempts", &id])?;
    assert_eq!(history.as_array().unwrap().len(), 2);
    assert_eq!(history[1]["requested_model"], "test-model");
    assert_eq!(history[1]["requested_reasoning_effort"], "high");
    assert_eq!(history[1]["takeover"]["to_agent"], "agy-cli");
    assert!(history[1]["takeover"]["handoff_commit"].is_null());
    Ok(())
}

#[test]
fn recorded_native_cwd_adds_dirty_evidence_beside_a_pinned_candidate() -> Result<()> {
    let run = Run::new(json!([
        {"id":"a","agent":"codex","instruction":"first"},
        {"id":"b","agent":"claude","instruction":"second"}
    ]))?;
    let mut inbox = Inbox::open_existing(&run.db)?;
    let base = git(&run.repo, &["rev-parse", "HEAD"])?;
    let mut trees = Vec::new();
    for agent in ["codex", "claude"] {
        let task = inbox.claim(agent)?.unwrap();
        let token = task.token.unwrap();
        let tree = run.temp.path().join(agent);
        git(
            &run.repo,
            &["worktree", "add", "--detach", tree.to_str().unwrap(), &base],
        )?;
        // Only the radar consumes this cwd. The fixture does not launch a process.
        inbox.record_native_process(task.id, &token, &tree, std::process::id())?;
        fs::write(tree.join("shared"), agent)?;
        if agent == "codex" {
            git(&tree, &["commit", "-qam", "partial"])?;
            let oid = git(&tree, &["rev-parse", "HEAD"])?;
            inbox.finish(task.id, &token, &json!({"commit":oid}).to_string())?;
            fs::write(tree.join("shared"), "after completion")?;
        }
        trees.push(tree);
    }
    let report = run.cli(&["collisions"])?;
    let items = &report["overlaps"][0];
    assert_eq!(items["severity"], "high");
    assert_eq!(items["tasks"][0]["touch"], "both");
    assert_eq!(items["tasks"][1]["touch"], "dirty");
    fs::rename(&trees[0], run.temp.path().join("moved"))?;
    let partial = run.cli(&["collisions"])?;
    assert_eq!(partial["unreadable_tasks"], json!([run.id("a")]));
    assert_eq!(partial["overlaps"][0]["tasks"][0]["touch"], "committed");
    Ok(())
}

#[test]
fn radar_reads_a_recorded_primary_checkout_and_rejects_an_unrelated_repository() -> Result<()> {
    let run = Run::new(json!([
        {"id":"primary","agent":"codex","instruction":"edit"},
        {"id":"peer","agent":"agy","role":"code","instruction":"edit"},
        {"id":"foreign","agent":"claude","instruction":"edit"}
    ]))?;
    let mut host = run.host("agy");
    let (peer, _, _) = claim(&mut host, run.id("peer"), 1)?;
    let foreign = run.temp.path().join("unrelated");
    fs::create_dir(&foreign)?;
    git(&foreign, &["init", "-q"])?;
    let mut inbox = Inbox::open_existing(&run.db)?;
    for (agent, cwd) in [("codex", &run.repo), ("claude", &foreign)] {
        let task = inbox.claim(agent)?.context("missing native task")?;
        inbox.record_native_process(task.id, &task.token.unwrap(), cwd, std::process::id())?;
    }
    fs::write(peer.join("shared"), "peer")?;
    fs::write(run.repo.join("shared"), "primary")?;
    let index = run.repo.join(".git/index");
    let before = fs::read(&index)?;
    let report = run.api(json!({"op":"collisions"}))?;
    assert_eq!(report["unreadable_tasks"], json!([run.id("foreign")]));
    assert_eq!(report["overlaps"][0]["path"], "shared");
    assert_eq!(report["overlaps"][0]["severity"], "high");
    assert_eq!(
        report["overlaps"][0]["tasks"][0]["task_id"],
        run.id("primary")
    );
    assert_eq!(fs::read(index)?, before);
    assert_eq!(fs::read_to_string(run.repo.join("shared"))?, "primary");
    host.close();
    Ok(())
}

fn wait_for(mut read: impl FnMut() -> Result<bool>) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !read()? {
        ensure!(
            Instant::now() < deadline,
            "timed out waiting for the worker"
        );
        thread::sleep(Duration::from_millis(30));
    }
    Ok(())
}

#[test]
fn resume_integrates_the_human_patch_and_approves_the_reviewed_commit() -> Result<()> {
    let run = Run::new(json!([
        {"id":"code","agent":"agy","role":"code","instruction":"work"},
        {"id":"test","agent":"integrator","needs":["code"],"instruction":"check"}
    ]))?;
    let id = run.id("code");
    run.api(json!({"op":"start","work_dir":run.temp.path().join("workers"),"check":["/bin/sh","-c","test \"$(cat fix)\" = human"]}))?;
    run.api(json!({"op":"stop"}))?;
    wait_for(|| Ok(run.api(json!({"op":"driver"}))?["state"] == "stopped"))?;
    let mut h = run.host("agy");
    let (tree, receipt, _) = claim(&mut h, id, 1)?;
    finish(&mut h, &receipt, true)?;
    assert_eq!(
        Inbox::open_read_only(&run.db)?.get(run.id("test"))?.status,
        "blocked"
    );
    fs::write(tree.join("fix"), "human\n")?;
    let human = run.cli(&[
        "human-patch",
        &id.to_string(),
        "--expected-attempt",
        "1",
        "--summary",
        "hand fix",
    ])?;
    assert_eq!(human["actor"], "human");
    run.api(json!({"op":"resume"}))?;
    wait_for(|| {
        let driver = run.api(json!({"op":"driver"}))?;
        ensure!(driver["state"] != "failed", "{driver}");
        Ok(driver["state"] == "completed")
    })?;
    assert!(!run.repo.join("fix").exists());
    let review = run.api(json!({"op":"review","task":run.id("test")}))?;
    run.api(json!({"op":"approve","task":run.id("test"),"project":run.repo,"expect":review["commit"],"review_revision":review["review_revision"]}))?;
    assert_eq!(git(&run.repo, &["rev-parse", "HEAD"])?, review["commit"]);
    assert_eq!(fs::read_to_string(run.repo.join("fix"))?, "human\n");
    assert!(
        run.api(json!({"op":"steer","task":id,"message":"too late"}))
            .is_err()
    );
    h.close();
    Ok(())
}

#[test]
fn live_native_sidecar_and_verified_force_stop() -> Result<()> {
    // A separate process group keeps this child alive through the supervisor's
    // killpg, making the leader-first exit deterministic on macOS.
    if std::env::var_os("QIAO_WAVE1_CHILD").is_some() {
        let pid = nix::unistd::getpid();
        nix::unistd::setpgid(pid, pid)?;
        fs::write("child.tmp", pid.to_string())?;
        fs::rename("child.tmp", "child")?;
        let deadline = Instant::now() + Duration::from_secs(40);
        while Path::new("work").exists() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(50));
        }
        return Ok(());
    }
    let run = Run::new(json!([{"id":"code","agent":"codex","instruction":"edit files"}]))?;
    let id = run.id("code");
    let script = run.temp.path().join("native");
    fs::write(
        &script,
        r#"#!/bin/sh
if test "$1" = mcp; then echo '[]'; exit 0; fi
cat > prompt.txt
echo partial > work
sleep 40 &
QIAO_WAVE1_CHILD=1 "$QIAO_WAVE1_TEST_BIN" --exact live_native_sidecar_and_verified_force_stop </dev/null >/dev/null 2>&1 &
wait
"#,
    )?;
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700))?;
    run.api(json!({"op":"steer","task":id,"message":"initial correction"}))?;
    let tree = run.temp.path().join("native-tree");
    let mut worker = run
        .cmd()
        .args(["work", "--agent", "codex", "--project"])
        .arg(&run.repo)
        .arg("--worktree")
        .arg(&tree)
        .env("QIAO_CODEX_BIN", &script)
        .env("QIAO_WAVE1_TEST_BIN", std::env::current_exe()?)
        .stdout(Stdio::null())
        .spawn()?;
    wait_for(|| {
        ensure!(
            worker.try_wait()?.is_none(),
            "native worker exited before publishing its child"
        );
        Ok(tree.join("child").is_file())
    })?;
    let prompt = fs::read_to_string(tree.join("prompt.txt"))?;
    assert!(prompt.contains("initial correction") && prompt.contains("qiao-guidance.md"));
    let pid: u32 = fs::read_to_string(tree.join("child"))?.trim().parse()?;
    let lineage = Inbox::open_read_only(&run.db)?
        .native_lineage(id, 1)?
        .unwrap();
    let child = qiao_sys::process_tree::inspect(lineage.root, &[])?
        .live
        .into_iter()
        .find(|p| p.pid == pid)
        .context("expected a live descendant of the native process")?;
    let child_pid = nix::unistd::Pid::from_raw(i32::try_from(pid)?);
    assert_ne!(child.pid, lineage.root.pid);
    assert_eq!(nix::unistd::getpgid(Some(child_pid))?, child_pid);
    let take = |force| {
        run.api(json!({"op":"takeover","task":id,"expected_attempt":1,"to":"claude","preserve_worktree":true,"force_stop":force}))
    };
    assert!(take(false).is_err());
    assert!(
        run.api(json!({"op":"human_patch","task":id,"expected_attempt":1}))
            .is_err()
    );
    run.api(json!({"op":"steer","task":id,"mode":"current_turn","message":"update while idle"}))?;
    let sidecar =
        PathBuf::from(git(&tree, &["rev-parse", "--absolute-git-dir"])?).join("qiao-guidance.md");
    wait_for(|| Ok(fs::read_to_string(&sidecar)?.contains("update while idle")))?;
    assert_eq!(fs::metadata(&sidecar)?.permissions().mode() & 0o777, 0o600);
    assert!(!tree.join("qiao-guidance.md").exists());
    let next = take(true)?;
    assert_eq!(next["attempt"], 2);
    worker.wait()?;
    let inspection = qiao_sys::process_tree::inspect(lineage.root, &[child])?;
    assert!(inspection.live.is_empty() && inspection.unresolved.is_empty());
    assert_eq!(
        git(
            &tree,
            &[
                "show",
                &format!("{}:work", next["handoff_commit"].as_str().unwrap())
            ]
        )?,
        "partial"
    );
    Ok(())
}
