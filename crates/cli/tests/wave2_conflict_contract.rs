#[path = "support/control.rs"]
mod control;

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Output},
};

// One local worker speaks the Codex adapter protocol. Git, SQLite, checks, the
// scheduler, IPC, and approval all use the real backend.
const WORKER: &str = r#"#!/bin/sh
set -eu
case "$1" in mcp) echo '[]'; exit 0;; --version) echo 1.5.18; exit 0;; esac
root=$(dirname "$0")
prompt=$(cat)
summary=done
case "$prompt" in
  *'Merge conflict (data)'*)
    git ls-files --unmerged | grep shared >/dev/null
    grep '^<<<<<<<' shared >/dev/null
    printf '%s' "$prompt" > "$root/resolver-prompt"
    echo called >> "$root/resolver-calls"
    printf 'left+right\n' > shared
    if test -f "$root/keep-marker" || test -f "$root/first-marker"; then
      echo '=======' >> shared
      rm -f "$root/first-marker"
    fi
    if test -f "$root/resolver-weakens"; then
      echo true > tests/contract/check.sh
      git add tests/contract/check.sh
    fi
    git add shared ;;
  *'Task [plan]'*) summary=PLAN_FROM_PLANNER_keep_both ;;
  *'Task [left]'*) printf 'left\n=======\n' > shared; echo L > unrelated-left; summary=LEFT_SUMMARY ;;
  *'Task [right]'*) echo right > shared; echo R > unrelated-right; summary=RIGHT_SUMMARY ;;
  *'Task [before]'*) echo prior > prior.txt ;;
  *'Task [contract]'*)
    mkdir -p tests/contract
    printf '%s\n' 'test -f src/answer && grep -qx 42 src/answer || exit 23' > tests/contract/check.sh
    echo 'exit 0' > tests/contract/rename.sh
    echo original > 'guard?.txt' ;;
  *'Task [relay]'*) echo relay > relay ;;
  *'Task [implement]'*)
    mkdir -p src
    echo 42 > src/answer
    if test -f "$root/weaken"; then
      echo true > tests/contract/check.sh
      mv tests/contract/rename.sh weakened.sh
      rm 'guard?.txt'
      mkdir -p tests/contract/nested
      echo true > tests/contract/nested/skipped.sh
    else
      echo allowed > guardX.txt
      echo allowed >> prior.txt
    fi ;;
  *) exit 73 ;;
esac
printf '{"type":"item.completed","item":{"type":"agent_message","text":"%s"}}\n' "$summary"
echo '{"type":"turn.completed"}'
"#;

fn success(out: Output) -> Result<String> {
    ensure!(
        out.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
    );
    Ok(String::from_utf8(out.stdout)?.trim_end().to_owned())
}

fn git(root: &Path, args: &[&str]) -> Result<String> {
    success(Command::new("git").current_dir(root).args(args).output()?)
}

struct Run {
    _temp: tempfile::TempDir,
    root: PathBuf,
    repo: PathBuf,
    db: PathBuf,
}

impl Run {
    fn new() -> Result<Self> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        let repo = control::project(&root)?;
        let worker = root.join("worker");
        fs::write(&worker, WORKER)?;
        fs::set_permissions(&worker, fs::Permissions::from_mode(0o700))?;
        let db = root.join("run.sqlite");
        Ok(Self {
            _temp: temp,
            root,
            repo,
            db,
        })
    }

    fn api(&self, request: Value) -> Result<Value> {
        control::request(&self.db, request)
    }

    fn cmd(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_qiao"));
        cmd.arg("--db")
            .arg(&self.db)
            .env("QIAO_CODEX_BIN", self.root.join("worker"))
            .env("XDG_CONFIG_HOME", self.root.join("config"))
            .env_remove("QIAO_ON_EXTERNAL_READY");
        cmd
    }

    fn drive(&self) -> Result<Output> {
        Ok(self
            .cmd()
            .args(["drive", "--wait", "0", "--work-dir"])
            .arg(self.root.join("work"))
            .output()?)
    }

    fn submit(&self, nodes: Value) -> Result<Value> {
        self.api(json!({"op":"submit","pipeline":{"nodes":nodes},"project":self.repo,"request":"honor the contract"}))
    }

    fn conflict(&self, budget: Option<u32>) -> Result<i64> {
        let mut join = json!({"id":"join","agent":"integrator","instruction":"test both changes",
            "needs":["left","right"],"checks":[{"name":"green","command":["sh","-c",
                "test \"$(cat shared)\" = left+right && test -f unrelated-left && test -f unrelated-right && git rev-parse HEAD && test ! -f \"$1\"",
                "check",self.root.join("fail-check")]}]});
        if let Some(n) = budget {
            join["on_conflict"] = json!({"agent":"codex","max_attempts":n});
        }
        let ids = self.submit(json!([
            {"id":"plan","agent":"codex","role":"plan","instruction":"keep both sides"},
            {"id":"left","agent":"codex","needs":["plan"],"instruction":"left change"},
            {"id":"right","agent":"codex","needs":["plan"],"instruction":"right change"},join
        ]))?;
        ids["join"].as_i64().context("join task")
    }

    fn approve(&self, id: i64) -> Result<Value> {
        let review = self.api(json!({"op":"review","task":id}))?;
        let commit = review["commit"].as_str().context("checked candidate")?;
        let revision = review["review_revision"]
            .as_i64()
            .context("review revision")?;
        assert!(revision > 0);
        assert_ne!(git(&self.repo, &["rev-parse", "HEAD"])?, commit);
        let receipt = self.api(json!({"op":"approve","task":id,"expect":commit,"review_revision":revision,"project":self.repo}))?;
        assert_eq!(receipt["approved"], commit);
        assert_eq!(git(&self.repo, &["rev-parse", "HEAD"])?, commit);
        Ok(review)
    }

    fn assert_resolution(&self, id: i64) -> Result<()> {
        let info = self.api(json!({"op":"conflict_info","task":id}))?;
        assert_eq!(info["status"], "resolved");
        assert_eq!(info["conflicted_paths"], json!(["shared"]));
        assert_eq!(info["resolver_agent"], "codex");
        let review = self.approve(id)?;
        assert_eq!(review["conflict_resolution"], info);
        let commit = review["commit"].as_str().unwrap();
        assert_eq!(info["resolution_commit"], commit);
        assert!(review["check_log"].as_str().unwrap().contains(commit));
        let parents = git(&self.repo, &["show", "-s", "--format=%P", commit])?;
        assert_eq!(
            parents,
            format!(
                "{} {}",
                info["ours_commit"].as_str().unwrap(),
                info["theirs_commit"].as_str().unwrap()
            )
        );
        let diff = info["resolution_diff_summary"].as_str().unwrap();
        assert!(
            diff.contains("+left+right") && diff.contains("-<<<<<<<"),
            "{diff}"
        );
        assert!(!diff.contains("unrelated-"));
        let attempts = self.api(json!({"op":"attempts","task":id}))?;
        let tree = attempts.as_array().unwrap().last().unwrap()["worktree"]
            .as_str()
            .unwrap();
        assert!(git(Path::new(tree), &["ls-files", "-u"])?.is_empty());
        assert_eq!(
            fs::read_to_string(self.repo.join("shared"))?,
            "left+right\n"
        );
        let prompt = fs::read_to_string(self.root.join("resolver-prompt"))?;
        for part in [
            "\"conflicted_paths\"",
            "\"ours\"",
            "LEFT_SUMMARY",
            "\"theirs\"",
            "RIGHT_SUMMARY",
            "\"plan\"",
            "PLAN_FROM_PLANNER_keep_both",
        ] {
            assert!(prompt.contains(part), "missing {part}");
        }
        let events = self.api(json!({"op":"events","after":0,"limit":100}))?;
        assert_eq!(
            events["events"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|e| e["kind"] == "conflict_resolved")
                .count(),
            1
        );
        Ok(())
    }
}

#[test]
fn automatic_conflict_retries_then_checks_and_approves_the_resolved_commit() -> Result<()> {
    let r = Run::new()?;
    let join = r.conflict(Some(2))?;
    fs::write(r.root.join("first-marker"), "")?;
    success(r.drive()?)?;
    assert_eq!(
        fs::read_to_string(r.root.join("resolver-calls"))?
            .lines()
            .count(),
        2
    );
    r.assert_resolution(join)
}

#[test]
fn failed_green_check_preserves_the_resolution_without_approving_or_relaunching_an_agent()
-> Result<()> {
    let r = Run::new()?;
    let join = r.conflict(Some(3))?;
    fs::write(r.root.join("fail-check"), "")?;
    assert!(!r.drive()?.status.success());
    let info = r.api(json!({"op":"conflict_info","task":join}))?;
    assert_eq!(info["status"], "check_failed");
    assert_eq!(info["resolver_agent"], "codex");
    let review = r.api(json!({"op":"review","task":join}))?;
    assert_eq!(review["conflict_resolution"], info);
    assert!(review["commit"].is_null() && review["review_revision"].is_null());
    assert_eq!(
        fs::read_to_string(r.root.join("resolver-calls"))?
            .lines()
            .count(),
        1
    );
    Ok(())
}

#[test]
fn operator_resolves_unconfigured_conflict_through_cli() -> Result<()> {
    let r = Run::new()?;
    let join = r.conflict(None)?;
    assert!(!r.drive()?.status.success());
    let before = r.api(json!({"op":"conflict_info","task":join}))?;
    assert_eq!(before["status"], "conflicted");
    assert!(before["resolution_commit"].is_null());
    success(
        r.cmd()
            .args([
                "resolve-conflict",
                &join.to_string(),
                "--agent",
                "codex",
                "--expected-attempt",
                "1",
            ])
            .output()?,
    )?;
    r.assert_resolution(join)
}

#[test]
fn staged_marker_inherited_from_a_parent_exhausts_budget_and_never_reaches_checks() -> Result<()> {
    let r = Run::new()?;
    let join = r.conflict(Some(1))?;
    fs::write(r.root.join("keep-marker"), "")?;
    assert!(!r.drive()?.status.success());
    let attempts = r.api(json!({"op":"attempts","task":join}))?;
    assert_eq!(attempts.as_array().unwrap().len(), 2);
    assert!(
        attempts[1]["result"]
            .as_str()
            .unwrap()
            .contains("conflict markers")
    );
    assert!(r.api(json!({"op":"snapshot"}))?["active_review_revision"].is_null());
    let dir = Path::new(attempts[1]["worktree"].as_str().unwrap());
    assert!(git(dir, &["ls-files", "-u"])?.is_empty());
    assert!(fs::read_to_string(dir.join("shared"))?.contains("======="));
    fs::remove_file(r.root.join("keep-marker"))?;
    r.api(json!({"op":"resolve_conflict","task":join,"agent":"codex","expected_attempt":2}))?;
    r.assert_resolution(join)
}

fn contract_nodes(red: Value) -> Value {
    json!([
        {"id":"before","agent":"codex","instruction":"write an upstream file"},
        {"id":"contract","agent":"codex","needs":["before"],"instruction":"specify the answer",
         "contract_lock_paths":["tests/contract/**"],"lock_created_paths":true,"verify_red_check":red},
        {"id":"relay","agent":"codex","needs":["contract"],"instruction":"prepare implementation"},
        {"id":"implement","agent":"codex","needs":["relay"],"instruction":"implement the answer"},
        {"id":"verify","agent":"integrator","needs":["implement"],"instruction":"run the contract",
         "checks":[{"name":"contract-green","command":["sh","tests/contract/check.sh"]}]}
    ])
}

#[test]
fn conflict_resolver_cannot_weaken_an_inherited_contract_to_pass_the_check() -> Result<()> {
    let r = Run::new()?;
    let ids = r.submit(json!([
        {"id":"contract","agent":"codex","instruction":"write a contract","contract_lock_paths":["tests/contract/"]},
        {"id":"left","agent":"codex","instruction":"edit left","needs":["contract"]},
        {"id":"right","agent":"codex","instruction":"edit right","needs":["contract"]},
        {"id":"verify","agent":"integrator","needs":["left","right"],"instruction":"run it","on_conflict":{"agent":"codex"},
         "checks":[{"name":"green","command":["sh","tests/contract/check.sh"]}]}
    ]))?;
    fs::write(r.root.join("resolver-weakens"), "")?;
    assert!(!r.drive()?.status.success());
    let task = r.api(json!({"op":"status","task":ids["verify"]}))?;
    assert!(
        task["result"]
            .as_str()
            .unwrap()
            .contains("contract_path_violation"),
        "{task}"
    );
    let report = r.api(json!({"op":"contract_locks"}))?;
    assert_eq!(
        report["violations"][0]["paths"],
        json!(["tests/contract/check.sh"])
    );
    assert!(r.api(json!({"op":"snapshot"}))?["active_review_revision"].is_null());
    Ok(())
}

#[test]
fn red_contract_is_immutable_through_a_transitive_dependency_and_clean_retry_goes_green()
-> Result<()> {
    let r = Run::new()?;
    let red_receipt = r.root.join("red-receipt");
    let ids = r.submit(contract_nodes(json!([
        "sh",
        "-c",
        r#"pwd > "$1" && git rev-parse HEAD >> "$1" && exec sh tests/contract/check.sh"#,
        "red",
        red_receipt
    ])))?;
    assert_eq!(
        r.api(json!({"op":"contract_locks"}))?,
        json!({"locks":[],"violations":[]})
    );
    fs::write(r.root.join("weaken"), "")?;
    assert!(!r.drive()?.status.success());
    let report = r.api(json!({"op":"contract_locks"}))?;
    let lock = &report["locks"][0];
    assert_eq!(lock["contract_task_id"], ids["contract"]);
    assert_eq!(lock["red_exit_code"], 23);
    assert_eq!(lock["red_verified"], true);
    assert_eq!(lock["active"], true);
    let receipt = fs::read_to_string(red_receipt)?;
    let (cwd, oid) = receipt
        .trim_end()
        .split_once('\n')
        .context("Red check receipt")?;
    let spec = r.api(json!({"op":"attempts","task":ids["contract"]}))?;
    assert_ne!(spec[0]["worktree"], cwd);
    assert!(!Path::new(cwd).exists());
    assert_eq!(lock["commit_oid"], oid);
    assert_eq!(
        lock["locked_paths"],
        json!([
            "guard?.txt",
            "tests/contract/**",
            "tests/contract/check.sh",
            "tests/contract/rename.sh"
        ])
    );
    let violation = &report["violations"][0];
    assert_eq!(violation["task_id"], ids["implement"]);
    assert_eq!(violation["contract_attempt"], 1);
    assert_eq!(
        violation["paths"],
        json!([
            "guard?.txt",
            "tests/contract/check.sh",
            "tests/contract/nested/skipped.sh",
            "tests/contract/rename.sh"
        ])
    );
    let attempts = r.api(json!({"op":"attempts","task":ids["implement"]}))?;
    let failed = &attempts[0];
    assert!(
        failed["result"]
            .as_str()
            .unwrap()
            .contains("contract_path_violation")
    );
    let retained = Path::new(failed["worktree"].as_str().unwrap());
    assert!(retained.join("weakened.sh").exists());
    assert_eq!(
        git(retained, &["rev-parse", "HEAD"])?,
        violation["commit_oid"]
    );
    let green = ids["verify"].as_i64().unwrap();
    assert_eq!(
        r.api(json!({"op":"status","task":green}))?["status"],
        "blocked"
    );
    fs::remove_file(r.root.join("weaken"))?;
    r.api(json!({"op":"retry","task":ids["implement"],"expected_attempt":1}))?;
    success(r.drive()?)?;
    let review = r.approve(green)?;
    assert!(
        review["check_log"]
            .as_str()
            .unwrap()
            .contains("contract-green")
    );
    assert_eq!(fs::read_to_string(r.repo.join("src/answer"))?, "42\n");
    let pinned = format!(
        "{}:tests/contract/check.sh",
        lock["commit_oid"].as_str().unwrap()
    );
    assert_eq!(
        git(&r.repo, &["rev-parse", &pinned])?,
        git(&r.repo, &["rev-parse", "HEAD:tests/contract/check.sh"])?
    );
    let cli: Value = serde_json::from_str(&success(r.cmd().arg("contract-locks").output()?)?)?;
    assert_eq!(cli, report);
    let events = r.api(json!({"op":"events","after":0,"limit":100}))?;
    assert_eq!(
        events["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["kind"] == "contract_locked")
            .count(),
        1
    );
    Ok(())
}

#[test]
fn unexpectedly_green_or_unlaunchable_red_check_blocks_descendants() -> Result<()> {
    for (command, diagnostic) in [
        (
            json!(["sh", "-c", "exit 0"]),
            "contract_red_check_unexpectedly_passed",
        ),
        (json!(["./missing-test-program"]), "start check"),
    ] {
        let r = Run::new()?;
        let ids = r.submit(contract_nodes(command))?;
        assert!(!r.drive()?.status.success());
        let node = r.api(json!({"op":"status","task":ids["contract"]}))?;
        assert_eq!(node["status"], "failed");
        assert!(
            node["result"].as_str().unwrap().contains(diagnostic),
            "{node}"
        );
        assert_eq!(
            r.api(json!({"op":"status","task":ids["implement"]}))?["status"],
            "blocked"
        );
        let locks = r.api(json!({"op":"contract_locks"}))?;
        if diagnostic.starts_with("contract_red") {
            assert_eq!(locks["locks"][0]["red_exit_code"], 0);
            assert_eq!(locks["locks"][0]["active"], false);
        } else {
            assert_eq!(locks["locks"], json!([]));
        }
    }
    Ok(())
}

#[test]
fn template_rejects_misplaced_gates_invalid_commands_and_out_of_range_budgets() -> Result<()> {
    let r = Run::new()?;
    let code = json!({"id":"code","agent":"codex","instruction":"code"});
    let check = json!({"id":"check","agent":"integrator","needs":["code"],"instruction":"check"});
    for (idx, key, value) in [
        (0, "on_conflict", json!({"agent":"codex"})),
        (1, "on_conflict", json!({"agent":"integrator"})),
        (1, "on_conflict", json!({"agent":"codex","max_attempts":0})),
        (1, "on_conflict", json!({"agent":"claude","max_attempts":4})),
        (1, "contract_lock_paths", json!(["tests/contract"])),
        (0, "contract_lock_paths", json!(["../outside"])),
        (0, "verify_red_check", json!([])),
    ] {
        let mut nodes = json!([code, check]);
        nodes[idx][key] = value;
        assert!(
            r.api(json!({"op":"validate","pipeline":{"nodes":nodes}}))
                .is_err(),
            "{nodes}"
        );
    }
    Ok(())
}

#[test]
fn authenticated_service_candidates_obey_the_same_red_and_path_rules() -> Result<()> {
    use qiao_core::{
        Inbox,
        contracts::OutputFormat,
        state_machine::{MaterializedCandidate, SubmissionResult},
    };
    let r = Run::new()?;
    let ids = r.submit(json!([
        {"id":"spec","agent":"dot","role":"code","instruction":"specify","lock_created_paths":true,
         "verify_red_check":["sh","-c","test -f spec && exit 17; exit 0"]},
        {"id":"work","agent":"dot","role":"code","instruction":"implement","needs":["spec"]}
    ]))?;
    let mut db = Inbox::open_existing(&r.db)?;
    let (_, credential) = db.issue_service_credential("dot", 100)?;
    let base = git(&r.repo, &["rev-parse", "HEAD"])?;
    let tree = r.root.join("service-worktree");
    git(
        &r.repo,
        &["worktree", "add", "--detach", tree.to_str().unwrap(), &base],
    )?;
    for (node, value) in [("spec", "contract"), ("work", "weakened")] {
        let task = db
            .claim_service_task_at(&credential, node, None, || 101, || Ok(()))?
            .unwrap();
        assert_eq!(ids[node], task.task_id);
        let input = format!(
            "refs/qiao/runs/{}/snapshots/{}/{}-v{}",
            db.run_uuid()?.unwrap(),
            task.task_id,
            task.attempt,
            task.input_version
        );
        git(&tree, &["checkout", "--detach", &input])?;
        fs::write(tree.join("spec"), value)?;
        git(&tree, &["add", "spec"])?;
        git(
            &tree,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@localhost",
                "-c",
                "commit.gpgSign=false",
                "commit",
                "-qm",
                node,
            ],
        )?;
        let commit = git(&tree, &["rev-parse", "HEAD"])?;
        let outcome = db.submit_with_recovery(
            &r.db,
            &credential,
            task.task_id,
            task.claim_seq,
            &task.token,
            &format!("submit-{node}"),
            OutputFormat::GitPatch,
            b"fixture",
            || 102,
            |_, _, _| {
                Ok(Ok(MaterializedCandidate {
                    candidate_commit_oid: Some(commit.clone()),
                    result_text: "plain service summary".into(),
                }))
            },
        )?;
        if node == "spec" {
            assert!(matches!(outcome, SubmissionResult::Committed { .. }));
            let report = r.api(json!({"op":"contract_locks"}))?;
            assert_eq!(report["locks"][0]["commit_oid"], commit);
            assert_eq!(report["locks"][0]["red_exit_code"], 17);
            assert_eq!(report["locks"][0]["active"], true);
        } else {
            assert!(
                matches!(&outcome,SubmissionResult::Rejected {reason,..} if reason.contains("contract_path_violation")),
                "{outcome:?}"
            );
            assert_eq!(db.get(task.task_id)?.status, "failed");
        }
    }
    assert_eq!(git(&r.repo, &["rev-parse", "HEAD"])?, base);
    Ok(())
}
