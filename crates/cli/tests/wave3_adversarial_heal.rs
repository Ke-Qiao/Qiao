//! Offline native CLI fixtures, real Git candidates and the public CLI/IPC surfaces.
#[path = "support/control.rs"]
mod control;
#[path = "support/mcp.rs"]
mod mcp;

use anyhow::{Context, Result, ensure};
use qiao_core::{Inbox, review_loop::ReviewVerdict};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Output},
};

fn success(output: Output) -> Result<String> {
    ensure!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    Ok(String::from_utf8(output.stdout)?.trim_end().into())
}

fn git(path: &Path, args: &[&str]) -> Result<String> {
    success(
        Command::new("git")
            .current_dir(path)
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@localhost",
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "commit.gpgSign=false",
            ])
            .args(args)
            .output()?,
    )
}

fn verdict(reject: bool) -> Value {
    if reject {
        json!({"verdict":"changes_requested","summary":"The answer is wrong","findings":[
            {"severity":"major","file":"answer.txt","line":1,"target_node":"backend","comment":"Use the corrected answer"}]})
    } else {
        json!({"verdict":"approve","summary":"Verified the corrected answer","findings":[]})
    }
}

struct Run {
    _tmp: tempfile::TempDir,
    dir: PathBuf,
    repo: PathBuf,
    db: PathBuf,
}

impl Run {
    fn new() -> Result<Self> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path().canonicalize()?;
        let repo = control::project(&dir)?;
        let binary = dir.join("worker");
        fs::write(
            &binary,
            r#"#!/bin/sh
set -eu
if test "$1" = mcp; then echo '[]'; exit; fi
if test "$1" = --version; then echo 1.5.18; exit; fi
prompt=$(cat)
case "$prompt" in
  *"Task [audit]"*)
    case "$1" in
      exec) mode=codex; case " $* " in *" --sandbox read-only "*) ;; *) exit 41;; esac ;;
      -p) mode=claude; case " $* " in *" --permission-mode dontAsk --tools Read,Glob,Grep "*) ;; *) exit 42;; esac ;;
      --input-format) mode=agy; case " $* " in *" --mode plan "*"write_file(*)"*) ;; *) exit 43;; esac ;;
      *) exit 44 ;;
    esac
    answer=$(cat answer.txt)
    printf '%s' "$prompt" > "$FIXTURE/prompt-$answer"
    printf '%s' "$PWD" > "$FIXTURE/cwd-$answer"
    if test -e "$FIXTURE/dirty"; then echo forbidden > forbidden.txt; fi
    cat "$FIXTURE/$mode-$answer"
    ;;
  *"Task [backend]"*)
    case "$prompt" in
      *"[Auto-Heal Round "*)
        printf '%s' "$prompt" > "$FIXTURE/revision-prompt"
        if ! test -f "$FIXTURE/never-fix"; then echo fixed > answer.txt; fi ;;
      *) echo broken > answer.txt; echo API_KEY=fixture-secret-key > settings.txt; echo hidden-path-data > .env ;;
    esac
    echo '{"type":"item.completed","item":{"type":"agent_message","text":"candidate"}}'
    echo '{"type":"turn.completed","usage":{"input_tokens":3,"output_tokens":2}}'
    ;;
  *) exit 49 ;;
esac
"#,
        )?;
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o700))?;
        for (answer, reject) in [("broken", true), ("fixed", false)] {
            let body = verdict(reject).to_string();
            let response = if reject {
                format!("Review complete.\n```json\n{body}\n```")
            } else {
                body
            };
            let usage = json!({"input_tokens":3,"output_tokens":2,"cache_read_input_tokens":0,"cache_creation_input_tokens":0,"cache_read_tokens":0});
            fs::write(
                dir.join(format!("codex-{answer}")),
                format!(
                    "{}\n{}\n",
                    json!({"type":"item.completed","item":{"type":"agent_message","text":response}}),
                    json!({"type":"turn.completed","usage":usage})
                ),
            )?;
            fs::write(dir.join(format!("claude-{answer}")), json!({"type":"result","subtype":"success","is_error":false,"result":response,"usage":usage}).to_string())?;
            fs::write(dir.join(format!("agy-{answer}")), json!({"event":"result","result":{"status":"SUCCESS","response":response,"usage":usage}}).to_string())?;
        }
        Ok(Self {
            db: dir.join("run.sqlite"),
            dir,
            repo,
            _tmp: tmp,
        })
    }

    fn fixture_command(&self, binary: &Path) -> Command {
        let mut c = Command::new(binary);
        c.current_dir(&self.dir)
            .env("FIXTURE", &self.dir)
            .env("XDG_CONFIG_HOME", self.dir.join("config"))
            .env("QIAO_CODEX_BIN", self.dir.join("worker"))
            .env("QIAO_CLAUDE_BIN", self.dir.join("worker"))
            .env("QIAO_AGY_BIN", self.dir.join("worker"))
            .env_remove("QIAO_ON_EXTERNAL_READY")
            .env_remove("QIAO_CODEX_REASONING_EFFORT");
        c
    }

    fn command(&self) -> Command {
        let mut cmd = self.fixture_command(Path::new(env!("CARGO_BIN_EXE_qiao")));
        cmd.arg("--db").arg(&self.db);
        cmd
    }

    fn api(&self, op: Value) -> Result<Value> {
        control::request(&self.db, op)
    }

    fn submit(&self, reviewer: Option<&str>, policy: Value, check: &str) -> Result<Value> {
        let mut nodes = vec![
            json!({"id":"backend","agent":"codex","instruction":"Implement the answer"}),
            json!({"id":"verify","agent":"integrator","needs":["backend"],"instruction":"Test it",
                "checks":[{"name":"suite","command":["/bin/sh","-c",check]}]}),
        ];
        if let Some(agent) = reviewer {
            nodes.push(json!({"id":"audit","role":"review","agent":agent,"needs":["verify"],"instruction":"Inspect the tested answer"}));
        }
        self.api(json!({"op":"submit","pipeline":{"auto_heal":policy,"nodes":nodes},
            "project":self.repo,"request":"Deliver a correct answer. Bearer request-fixture-secret"}))
    }

    fn drive(&self) -> Result<Output> {
        let output = self
            .command()
            .args(["drive", "--wait", "0", "--work-dir"])
            .arg(self.dir.join("trees"))
            .output()?;
        if !output.status.success() {
            eprintln!(
                "drive exited {}\n{}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            );
        }
        Ok(output)
    }

    fn cli(&self, args: &[&str]) -> Result<Value> {
        Ok(serde_json::from_str(&success(
            self.command().args(args).output()?,
        )?)?)
    }

    fn events(&self, kind: &str) -> Result<usize> {
        let events = self.api(json!({"op":"events","after":0,"limit":1000}))?;
        Ok(events["events"]
            .as_array()
            .context("event array")?
            .iter()
            .filter(|e| e["kind"] == kind)
            .count())
    }
}

#[test]
fn read_only_cross_model_review_revises_rechecks_and_approves() -> Result<()> {
    let run = Run::new()?;
    let ids = run.submit(
        Some("claude"),
        json!({"max_revisions":2,"on_review_reject":true}),
        "test -s answer.txt && echo suite-passed && echo API_KEY=fixture-log-secret",
    )?;
    assert_eq!(run.cli(&["review-verdicts"])?, json!([]));
    assert_eq!(run.cli(&["snapshot"])?["review_gate_passed"], false);
    success(run.drive()?)?;
    let verdicts = run.cli(&["review-verdicts"])?;
    assert_eq!(verdicts, run.api(json!({"op":"review_verdicts"}))?);
    assert_eq!(verdicts[0]["verdict"], "changes_requested");
    assert_eq!(verdicts[0]["findings"], verdict(true)["findings"]);
    assert_eq!(verdicts[1]["verdict"], "approve");
    assert_eq!(verdicts[1]["attempt"], 2);
    for answer in ["broken", "fixed"] {
        let prompt = fs::read_to_string(run.dir.join(format!("prompt-{answer}")))?;
        for data in [
            "Deliver a correct answer",
            "backend",
            "diff --git",
            "+++ b/answer.txt",
            "suite-passed",
            &format!("+{answer}"),
        ] {
            assert!(prompt.contains(data), "missing {data} in {prompt}");
        }
        for secret in [
            "fixture-log-secret",
            "request-fixture-secret",
            "fixture-secret-key",
            "hidden-path-data",
        ] {
            assert!(!prompt.contains(secret));
        }
        let tree = fs::read_to_string(run.dir.join(format!("cwd-{answer}")))?;
        assert_ne!(Path::new(&tree), run.repo);
        assert_eq!(git(Path::new(&tree), &["status", "--porcelain"])?, "");
    }
    assert_eq!(run.events("auto_healed")?, 1);
    let status = run.cli(&["heal-status"])?;
    assert_eq!(status, run.api(json!({"op":"heal_status"}))?);
    let row = &status["ledger"][0];
    assert_eq!(row["trigger_kind"], "review_reject");
    assert_eq!(row["trigger_task_id"], ids["audit"]);
    assert_eq!(row["target_task_id"], ids["backend"]);
    assert_eq!(row["revised_attempt"], 2);
    assert_eq!(row["tokens_used_snapshot"], 10);
    assert!(
        fs::read_to_string(run.dir.join("revision-prompt"))?.contains("Use the corrected answer")
    );
    assert_eq!(run.cli(&["snapshot"])?["review_gate_passed"], true);
    assert!(!run.repo.join("answer.txt").exists());
    let review = run.api(json!({"op":"review","task":ids["verify"]}))?;
    assert_eq!(review["attempt"], 2);
    run.api(
        json!({"op":"approve","project":run.repo,"task":ids["verify"],
        "expect":review["commit"],"review_revision":review["review_revision"]}),
    )?;
    assert_eq!(
        git(&run.repo, &["rev-parse", "HEAD"])?,
        review["commit"].as_str().unwrap()
    );
    assert_eq!(fs::read_to_string(run.repo.join("answer.txt"))?, "fixed\n");
    Ok(())
}

#[test]
fn each_native_adapter_requests_read_only_access_and_returns_the_fenced_verdict() -> Result<()> {
    if let Some(repo) = std::env::var_os("QIAO_WAVE3_ADAPTER_FIXTURE") {
        let repo = Path::new(&repo);
        for agent in ["codex", "claude", "agy-cli"] {
            let result = qiao_agents::run(agent, repo, "Task [audit]\nReview the frozen answer")?;
            assert_eq!(
                serde_json::to_value(ReviewVerdict::parse(&result)?)?,
                verdict(true)
            );
        }
        return Ok(());
    }
    let run = Run::new()?;
    fs::write(run.repo.join("answer.txt"), "broken\n")?;
    git(&run.repo, &["add", "answer.txt"])?;
    git(&run.repo, &["commit", "-m", "fixture answer"])?;
    success(
        run.fixture_command(&std::env::current_exe()?)
            .args([
                "--exact",
                "each_native_adapter_requests_read_only_access_and_returns_the_fenced_verdict",
                "--nocapture",
            ])
            .env("QIAO_WAVE3_ADAPTER_FIXTURE", &run.repo)
            .output()?,
    )?;
    assert_eq!(git(&run.repo, &["status", "--porcelain"])?, "");
    Ok(())
}

#[test]
fn repeated_check_failure_exhausts_rounds_once_across_driver_restarts() -> Result<()> {
    let run = Run::new()?;
    fs::write(run.dir.join("never-fix"), "")?;
    let ids = run.submit(
        None,
        json!({"max_revisions":2,"on_check_failure":true}),
        "echo API_KEY=fixture-log-secret; echo 'answer.txt: expected fixed'; exit 7",
    )?;
    for _ in 0..2 {
        assert!(!run.drive()?.status.success());
    }
    let status = run.cli(&["heal-status"])?;
    assert_eq!(status["exhausted_reason"], "max_revisions", "{status}");
    assert_eq!(status["rounds_used"], 2);
    let ledger = status["ledger"].as_array().unwrap();
    assert_eq!(ledger.len(), 2);
    for (i, row) in ledger.iter().enumerate() {
        assert_eq!(row["round"], i + 1);
        assert_eq!(row["trigger_kind"], "check_failure");
        assert_eq!(row["trigger_task_id"], ids["verify"]);
        assert_eq!(row["revised_attempt"], i + 2);
        let feedback = row["feedback_summary"].as_str().unwrap();
        assert!(feedback.contains("expected fixed") && !feedback.contains("fixture-log-secret"));
    }
    assert_eq!(run.events("auto_heal_budget_exhausted")?, 1);
    assert_eq!(
        run.api(json!({"op":"attempts","task":ids["verify"]}))?
            .as_array()
            .unwrap()
            .len(),
        3
    );
    Ok(())
}

#[test]
fn token_ceiling_stops_rejected_candidate_and_blocks_approval() -> Result<()> {
    let run = Run::new()?;
    let ids = run.submit(
        Some("agy-cli"),
        json!({"max_revisions":5,"max_tokens":10,"on_review_reject":true}),
        "echo suite-passed",
    )?;
    assert!(!run.drive()?.status.success());
    let status = run.cli(&["heal-status"])?;
    assert_eq!(status["tokens_used"], 10, "{status}");
    assert_eq!(status["exhausted_reason"], "max_tokens");
    assert_eq!(status["ledger"], json!([]));
    assert_eq!(run.events("auto_heal_budget_exhausted")?, 1);
    assert_eq!(
        run.cli(&["review-verdicts"])?[0]["verdict"],
        "changes_requested"
    );
    let review = run.api(json!({"op":"review","task":ids["verify"]}))?;
    assert!(review["review_revision"].is_null());
    assert_eq!(run.cli(&["snapshot"])?["review_gate_passed"], false);
    assert!(
        !run.command()
            .args(["approve", "--task", &ids["verify"].to_string(), "--project"])
            .arg(&run.repo)
            .args([
                "--expect",
                review["commit"].as_str().unwrap(),
                "--review-revision",
                "1"
            ])
            .output()?
            .status
            .success()
    );
    assert!(!run.repo.join("answer.txt").exists());
    Ok(())
}

#[test]
fn a_reviewer_that_leaves_an_edit_cannot_publish_a_verdict() -> Result<()> {
    let run = Run::new()?;
    fs::write(run.dir.join("dirty"), "")?;
    let ids = run.submit(
        Some("codex"),
        json!({"max_revisions":1,"on_review_reject":true}),
        "echo suite-passed",
    )?;
    assert!(!run.drive()?.status.success());
    assert_eq!(run.cli(&["review-verdicts"])?, json!([]));
    let attempt = run.api(json!({"op":"attempts","task":ids["audit"]}))?;
    assert!(
        attempt[0]["result"]
            .as_str()
            .unwrap()
            .contains("read-only reviewer modified")
    );
    assert!(!run.repo.join("forbidden.txt").exists());
    Ok(())
}

#[test]
fn mcp_claim_and_completion_share_the_frozen_dossier_and_gate() -> Result<()> {
    let run = Run::new()?;
    let ids=run.api(json!({"op":"submit","project":run.repo,"request":"original spec",
        "pipeline":{"auto_heal":{"max_revisions":1,"on_review_reject":true},
        "nodes":[{"id":"backend","agent":"cursor","role":"code","instruction":"write"},
                 {"id":"audit","agent":"agy","role":"review","instruction":"inspect","needs":["backend"]}]}}))?;
    let mut inbox = Inbox::open_existing(&run.db)?;
    let base = inbox.project()?.unwrap();
    let id = ids["backend"].as_i64().unwrap();
    let code = inbox.claim_external_code_for("cursor", id, 1)?.unwrap();
    let work = run.dir.join("mcp-code");
    git(
        &run.repo,
        &[
            "worktree",
            "add",
            "--detach",
            work.to_str().unwrap(),
            &base.base,
        ],
    )?;
    fs::write(work.join("answer.txt"), "broken\n")?;
    git(&work, &["add", "answer.txt"])?;
    git(&work, &["commit", "-m", "worker"])?;
    let commit = git(&work, &["rev-parse", "HEAD"])?;
    let change = json!({"project":base,"worktree":work,"commit":commit,"summary":"wrote answer","diffstat":"","check_log":null});
    inbox.finish_external_code(id, 1, code.token.as_ref().unwrap(), &change.to_string())?;
    let mut host = mcp::Host::start(&run.db);
    host.initialize("review fixture");
    let first = host.call("claim_task", json!({}))?["task"].clone();
    let prompt = first["instruction"].as_str().unwrap();
    assert!(
        prompt.contains("+broken")
            && prompt.contains("backend")
            && prompt.contains("original spec")
    );
    let submit = |result: String| json!({"id":ids["audit"],"token":first["token"],"result":result});
    assert!(
        host.call("complete_task", submit("I approve".into()))
            .is_err()
    );
    host.call("complete_task", submit(verdict(true).to_string()))?;
    host.close();
    // The MCP host can disconnect before the driver starts. The pending trigger is durable.
    drop(inbox);
    let _ = run.drive()?;
    let mut inbox = Inbox::open_existing(&run.db)?;
    assert_eq!(inbox.heal_status()?.rounds_used, 1);
    let code = inbox.claim_external_code_for("cursor", id, 2)?.unwrap();
    assert!(code.instruction.contains("[Auto-Heal Round 1/1]"));
    fs::write(work.join("answer.txt"), "fixed\n")?;
    git(&work, &["commit", "-am", "correct answer"])?;
    let mut corrected = change;
    corrected["commit"] = json!(git(&work, &["rev-parse", "HEAD"])?);
    inbox.finish_external_code(id, 2, code.token.as_ref().unwrap(), &corrected.to_string())?;
    let mut host = mcp::Host::start(&run.db);
    host.initialize("review fixture");
    let audit = host.call("claim_task", json!({}))?["task"].clone();
    assert!(audit["instruction"].as_str().unwrap().contains("+fixed"));
    host.call(
        "complete_task",
        json!({"id":ids["audit"],"token":audit["token"],"result":verdict(false).to_string()}),
    )?;
    host.close();
    success(run.drive()?)?;
    assert!(inbox.review_gate_passed()?);
    assert_eq!(inbox.review_verdicts()?.len(), 2);
    Ok(())
}

#[test]
fn invalid_verdicts_and_out_of_range_policies_are_rejected() -> Result<()> {
    for (key, value) in [
        ("severity", json!("urgent")),
        ("file", json!("../x")),
        ("line", json!(0)),
        ("other", json!(1)),
    ] {
        let mut v = verdict(true);
        v["findings"][0][key] = value;
        assert!(ReviewVerdict::parse(&v.to_string()).is_err());
    }
    let mut v = verdict(true);
    v["verdict"] = json!("reject");
    assert!(ReviewVerdict::parse(&v.to_string()).is_err());
    let mut v = verdict(true);
    v["findings"][0]
        .as_object_mut()
        .unwrap()
        .remove("target_node");
    v["findings"][0]["comment"] = json!("Close the literal ``` in the Markdown output");
    assert!(
        ReviewVerdict::parse(&format!("```json\n{v}\n```"))?.findings[0]
            .target_node
            .is_none()
    );
    let nodes = json!([{"id":"audit","agent":"codex","role":"review","instruction":"inspect"}]);
    let p: qiao_core::pipeline::Pipeline =
        serde_json::from_value(json!({"auto_heal":{"max_revisions":6},"nodes":nodes}))?;
    assert!(p.validate().is_err());
    Ok(())
}

fn pinned_change(inbox: &Inbox) -> Result<String> {
    let p = inbox.project()?.unwrap();
    Ok(json!({"project":p,"commit":p.base,"summary":"fixture candidate","worktree":p.root,"diffstat":"","check_log":null}).to_string())
}

#[test]
fn conflicting_candidates_are_reviewed_separately_and_only_the_named_target_revises() -> Result<()>
{
    let run = Run::new()?;
    let ids = run.api(json!({"op":"submit","project":run.repo,"request":"inspect both candidates",
        "pipeline":{"heal_budget":{"max_revisions":1,"on_review_reject":true},"nodes":[
            {"id":"left","agent":"codex","instruction":"implement left"},
            {"id":"right","agent":"codex","instruction":"implement right"},
            {"id":"audit","agent":"agy","role":"review","instruction":"inspect","needs":["left","right"]}
        ]}}))?;
    let mut inbox = Inbox::open_existing(&run.db)?;
    let project = inbox.project()?.unwrap();
    for slug in ["left", "right"] {
        let task = inbox.claim("codex")?.unwrap();
        assert_eq!(task.id, ids[slug]);
        let tree = run.dir.join(slug);
        git(
            &run.repo,
            &[
                "worktree",
                "add",
                "--detach",
                tree.to_str().unwrap(),
                &project.base,
            ],
        )?;
        fs::write(tree.join("answer.txt"), format!("{slug} answer\n"))?;
        git(&tree, &["add", "answer.txt"])?;
        git(&tree, &["commit", "-m", slug])?;
        let candidate = json!({"project":project,"worktree":tree,"commit":git(&tree,&["rev-parse","HEAD"])?,
            "summary":slug,"diffstat":"","check_log":null});
        inbox.finish(
            task.id,
            task.token.as_ref().unwrap(),
            &candidate.to_string(),
        )?;
    }
    let audit = inbox.claim("agy")?.unwrap();
    let token = audit.token.as_ref().unwrap();
    assert_eq!(
        inbox.review_base(audit.id, token)?.as_ref(),
        Some(&project.base)
    );
    for expected in [
        "Upstream candidates conflict",
        "+left answer",
        "+right answer",
    ] {
        assert!(audit.instruction.contains(expected));
    }
    let mut rejection = verdict(true);
    rejection["findings"][0]["target_node"] = json!("right");
    inbox.finish(audit.id, token, &rejection.to_string())?;
    assert!(inbox.advance_auto_heal(|_, _| Ok(()))?);
    let status = inbox.heal_status()?;
    assert_eq!(status.ledger.len(), 1);
    assert_eq!(status.ledger[0].target_task_id, ids["right"]);
    assert_eq!(
        inbox.get(ids["left"].as_i64().unwrap())?.status,
        "completed"
    );
    Ok(())
}

#[test]
fn a_configured_token_ceiling_stops_a_round_with_unreported_usage() -> Result<()> {
    let run = Run::new()?;
    run.submit(
        None,
        json!({"max_revisions":1,"max_tokens":1000,"on_check_failure":true}),
        "false",
    )?;
    let mut inbox = Inbox::open_existing(&run.db)?;
    let code = inbox.claim("codex")?.unwrap();
    inbox.finish(
        code.id,
        code.token.as_ref().unwrap(),
        &pinned_change(&inbox)?,
    )?;
    let check = inbox.claim("integrator")?.unwrap();
    inbox.fail_check(
        check.id,
        check.token.as_ref().unwrap(),
        "suite failed",
        "exit 1",
    )?;
    assert!(!inbox.advance_auto_heal(|_, _| panic!("unmetered round started"))?);
    let status = inbox.heal_status()?;
    assert_eq!(status.exhausted_reason.as_deref(), Some("usage_unknown"));
    assert!(!status.usage_complete && status.ledger.is_empty());
    assert_eq!(run.events("auto_heal_budget_exhausted")?, 1);
    Ok(())
}

#[test]
fn review_reads_private_legacy_check_evidence_and_refuses_a_replaced_log() -> Result<()> {
    let run = Run::new()?;
    run.api(json!({"op":"submit","project":run.repo,"request":"review legacy evidence",
        "pipeline":{"nodes":[
            {"id":"backend","agent":"codex","instruction":"implement"},
            {"id":"test","agent":"integrator","instruction":"verify","needs":["backend"]},
            {"id":"first","agent":"agy","role":"review","instruction":"inspect","needs":["test"]},
            {"id":"second","agent":"claude","role":"review","instruction":"inspect","needs":["test"]}
        ]}}))?;
    let mut inbox = Inbox::open_existing(&run.db)?;
    let code = inbox.claim("codex")?.unwrap();
    let change = pinned_change(&inbox)?;
    inbox.finish(code.id, code.token.as_ref().unwrap(), &change)?;
    let check = inbox.claim("integrator")?.unwrap();
    let mut tested: Value = serde_json::from_str(&change)?;
    let tree = run.dir.join("legacy-check");
    git(
        &run.repo,
        &[
            "worktree",
            "add",
            "--detach",
            tree.to_str().unwrap(),
            "HEAD",
        ],
    )?;
    let admin = PathBuf::from(git(&tree, &["rev-parse", "--absolute-git-dir"])?);
    let proof = admin.join("qiao-integration.json");
    let log = admin.join("qiao-check.log");
    tested["worktree"] = json!(tree);
    tested["check_log"] = json!(log);
    fs::write(&proof, tested.to_string())?;
    fs::write(
        &log,
        "Command test\nlegacy-suite-passed\nAPI_KEY=fixture-legacy-secret\n",
    )?;
    for file in [&proof, &log] {
        fs::set_permissions(file, fs::Permissions::from_mode(0o600))?;
    }
    inbox.finish(check.id, check.token.as_ref().unwrap(), &tested.to_string())?;
    let first = inbox.claim("agy")?.unwrap();
    assert!(first.instruction.contains("legacy-suite-passed"));
    assert!(!first.instruction.contains("fixture-legacy-secret"));
    inbox.finish(
        first.id,
        first.token.as_ref().unwrap(),
        &verdict(false).to_string(),
    )?;
    let other = run.dir.join("outside-log");
    fs::write(&other, "Command private-outside-data\n")?;
    fs::remove_file(&log)?;
    std::os::unix::fs::symlink(other, log)?;
    let second = inbox.claim("claude")?.unwrap();
    assert!(second.instruction.contains("[check log unavailable]"));
    assert!(!second.instruction.contains("private-outside-data"));
    Ok(())
}

#[test]
fn a_failed_round_rolls_back_every_target_and_a_restart_debits_the_round_once() -> Result<()> {
    let run = Run::new()?;
    let ids = run.api(
        json!({"op":"submit","project":run.repo,"request":"test siblings","pipeline":{
        "auto_heal":{"max_revisions":1,"on_check_failure":true},
        "nodes":[{"id":"left","agent":"cursor","role":"code","instruction":"left"},
                 {"id":"right","agent":"agy","role":"code","instruction":"right"},
                 {"id":"verify","agent":"integrator","instruction":"check","needs":["left","right"],
                  "checks":[{"name":"suite","command":"false"}]}]}}),
    )?;
    let mut inbox = Inbox::open_existing(&run.db)?;
    let change = pinned_change(&inbox)?;
    let verify = ids["verify"].as_i64().unwrap();
    for attempt in 1..=2 {
        for (slug, agent) in [("left", "cursor"), ("right", "agy")] {
            let id = ids[slug].as_i64().unwrap();
            let task = inbox.claim_external_code_for(agent, id, attempt)?.unwrap();
            if attempt == 2 {
                assert!(task.instruction.contains("[Auto-Heal Round 1/1]"));
            }
            inbox.finish_external_code(id, attempt, task.token.as_ref().unwrap(), &change)?;
        }
        let task = inbox.claim("integrator")?.unwrap();
        inbox.fail_check(
            verify,
            task.token.as_ref().unwrap(),
            "suite failed",
            "failed assertion in suite",
        )?;
        if attempt == 1 {
            let calls = std::cell::Cell::new(0);
            let result = inbox.advance_auto_heal(|_, _| {
                calls.set(calls.get() + 1);
                ensure!(calls.get() < 2, "second target preflight failed");
                Ok(())
            });
            assert!(result.is_err());
            assert_eq!(calls.get(), 2);
            assert_eq!(inbox.heal_status()?.rounds_used, 0);
            assert_eq!(
                inbox.get(ids["left"].as_i64().unwrap())?.status,
                "completed"
            );
            assert_eq!(run.drive()?.status.code(), Some(2));
        }
    }
    assert!(!run.drive()?.status.success());
    assert!(!run.drive()?.status.success());
    let status = inbox.heal_status()?;
    assert_eq!(status.exhausted_reason.as_deref(), Some("max_revisions"));
    assert_eq!(status.rounds_used, 1);
    assert_eq!(status.ledger.len(), 2);
    assert!(
        status
            .ledger
            .iter()
            .all(|row| row.round == 1 && row.trigger_task_id == verify && row.revised_attempt == 2)
    );
    assert_eq!(run.events("auto_healed")?, 1);
    assert_eq!(run.events("auto_heal_budget_exhausted")?, 1);
    Ok(())
}

#[test]
fn archived_token_reports_count_once_and_stop_exactly_at_the_ceiling() -> Result<()> {
    use qiao_core::activity::{ActivityKind, Observation, TokenUsage};
    let run = Run::new()?;
    let ids = run.submit(
        None,
        json!({"max_revisions":5,"max_tokens":10,"on_check_failure":true}),
        "false",
    )?;
    let mut inbox = Inbox::open_existing(&run.db)?;
    let change = pinned_change(&inbox)?;
    for attempt in 1..=2 {
        let code = inbox.claim("codex")?.unwrap();
        let token = code.token.as_ref().unwrap();
        let count = Observation {
            kind: ActivityKind::TurnCompleted,
            tool_name: None,
            detail: None,
            usage: Some(TokenUsage {
                input_tokens: Some(3),
                output_tokens: Some(2),
                cache_read_tokens: Some(2),
                cache_write_tokens: None,
            }),
        };
        inbox.record_activity(code.id, token, &count)?;
        inbox.record_activity(code.id, token, &count)?;
        inbox.finish(code.id, token, &change)?;
        let check = inbox.claim("integrator")?.unwrap();
        inbox.fail_check(
            check.id,
            check.token.as_ref().unwrap(),
            "exit 7",
            "failed assertion",
        )?;
        assert_eq!(inbox.advance_auto_heal(|_, _| Ok(()))?, attempt == 1);
    }
    let s = run.cli(&["heal-status"])?;
    assert_eq!(s["rounds_used"], 1);
    assert_eq!(s["tokens_used"], 10);
    assert_eq!(s["ledger"][0]["tokens_used_snapshot"], 5);
    assert_eq!(s["exhausted_reason"], "max_tokens");
    assert_eq!(s["usage_complete"], true);
    assert_eq!(run.events("auto_heal_budget_exhausted")?, 1);
    assert_eq!(inbox.attempt_number(ids["verify"].as_i64().unwrap())?, 2);
    Ok(())
}

#[test]
fn minor_rejection_below_threshold_requires_a_fresh_review_before_approval() -> Result<()> {
    let run = Run::new()?;
    let ids = run.submit(
        Some("claude"),
        json!({"max_revisions":2,"on_review_reject":true}),
        "true",
    )?;
    let mut db = Inbox::open_existing(&run.db)?;
    let change = pinned_change(&db)?;
    for agent in ["codex", "integrator"] {
        let task = db.claim(agent)?.unwrap();
        db.finish(task.id, task.token.as_ref().unwrap(), &change)?;
    }
    let review = db.claim("claude")?.unwrap();
    let mut v = verdict(true);
    v["findings"][0]["severity"] = json!("minor");
    db.finish(review.id, review.token.as_ref().unwrap(), &v.to_string())?;
    assert!(!db.has_pending_auto_heal()?);
    assert!(!db.review_gate_passed()?);
    assert!(db.active_review_candidate()?.is_none());
    let project = db.project()?.unwrap();
    let verify = ids["verify"].as_i64().unwrap();
    let err = db
        .approve_review_revision(verify, &project.base, 1, |_, _| {
            panic!("no delivery while rejected")
        })
        .unwrap_err();
    assert!(err.to_string().contains("model review"));
    db.revise(
        ids["backend"].as_i64().unwrap(),
        1,
        "human requested a second pass",
    )?;
    for agent in ["codex", "integrator", "claude"] {
        let task = db.claim(agent)?.unwrap();
        let pass = verdict(false).to_string();
        db.finish(
            task.id,
            task.token.as_ref().unwrap(),
            if agent == "claude" { &pass } else { &change },
        )?;
    }
    assert!(db.review_gate_passed()? && db.active_review_candidate()?.is_some());
    Ok(())
}
