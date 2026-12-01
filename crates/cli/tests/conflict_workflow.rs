//! Real linked worktrees and Git merges, with a deterministic native CLI in place of a paid model.
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};

fn stdout(out: Output) -> Result<String> {
    ensure!(
        out.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
    );
    Ok(String::from_utf8(out.stdout)?.trim_end().to_owned())
}

fn git(dir: &Path, args: &[&str]) -> Result<String> {
    stdout(
        Command::new("git")
            .current_dir(dir)
            .args([
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "commit.gpgSign=false",
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@localhost",
            ])
            .args(args)
            .output()?,
    )
}

struct Run {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    repo: PathBuf,
    base: String,
}

impl Run {
    fn new() -> Result<Self> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().canonicalize()?;
        let repo = root.join("source");
        fs::create_dir(&repo)?;
        git(&repo, &["init", "-q", "-b", "main"])?;
        for name in ["a spaced.txt", "b.txt"] {
            fs::write(repo.join(name), "base\n")?;
        }
        git(&repo, &["add", "."])?;
        git(&repo, &["commit", "-qm", "base"])?;
        let base = git(&repo, &["rev-parse", "HEAD"])?;
        let worker = root.join("codex");
        fs::write(
            &worker,
            r#"#!/bin/sh
set -eu
if test "$1" = mcp; then echo '[]'; exit 0; fi
if test "$1" = --version; then echo 1.5.18; exit 0; fi
prompt=$(cat)
case "$prompt" in
  *"Merge conflict (data)"*)
    printf '%s\n' "$*" >> "$FIXTURE/calls"
    ours=$(git rev-parse HEAD)
    theirs=$(git rev-parse MERGE_HEAD)
    for value in "$ours" "$theirs" "$(git merge-base "$ours" "$theirs")" "b.txt"; do
      case "$prompt" in *"$value"*) ;; *) exit 27 ;; esac
    done
    if ! test -e "$FIXTURE/no-resolution"; then
      echo resolved > 'a spaced.txt'
      echo resolved > b.txt
    fi ;;
  *"Task [left]"*) echo API_KEY=left-fixture-secret > 'a spaced.txt'; echo left > b.txt ;;
  *"Task [right]"*) echo API_KEY=right-fixture-secret > 'a spaced.txt'; echo right > b.txt ;;
  *"Task [tail]"*) echo third > tail
    if test -e "$FIXTURE/third-conflict"; then echo third > b.txt; fi ;;
  *"Task [report]"*) printf '%s' "$prompt" > "$FIXTURE/report" ;;
  *) exit 28 ;;
esac
if test -e "$FIXTURE/binary"; then
  case "$prompt" in
    *"Merge conflict (data)"*)
      touch "$FIXTURE/resolving"
      i=0
      while test -e "$FIXTURE/hold"; do i=$((i+1)); test "$i" -lt 300; sleep 0.05; done
      printf '\000resolved' > b.txt
      git add -- 'a spaced.txt' b.txt
      git -c user.name=Test -c user.email=test@localhost -c core.hooksPath=/dev/null -c commit.gpgSign=false commit --no-edit >/dev/null ;;
    *"Task [left]"*) printf '\000left' > b.txt ;;
    *"Task [right]"*) printf '\000right' > b.txt ;;
  esac
fi
case "$1" in
  exec) echo '{"type":"item.completed","item":{"type":"agent_message","text":"finished"}}'
        echo '{"type":"turn.completed","usage":{"input_tokens":3,"output_tokens":2}}' ;;
  -p) echo '{"type":"result","subtype":"success","is_error":false,"result":"finished"}' ;;
  --input-format) echo '{"event":"result","result":{"status":"SUCCESS","response":"finished"}}' ;;
  *) exit 29 ;;
esac
"#,
        )?;
        fs::set_permissions(&worker, fs::Permissions::from_mode(0o700))?;
        fs::write(root.join("catalog"), r#"{"codex":["fixture-model"]}"#)?;
        Ok(Self {
            _tmp: tmp,
            root,
            repo,
            base,
        })
    }

    fn cmd(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_qiao"));
        cmd.arg("--db")
            .arg(self.root.join("run.sqlite"))
            .current_dir(&self.root)
            .env("FIXTURE", &self.root)
            .env("XDG_CONFIG_HOME", self.root.join("config"))
            .env("QIAO_CODEX_BIN", self.root.join("codex"))
            .env("QIAO_CLAUDE_BIN", self.root.join("codex"))
            .env("QIAO_AGY_BIN", self.root.join("codex"))
            .env("QIAO_MODEL_CATALOG", self.root.join("catalog"))
            .env_remove("QIAO_CODEX_REASONING_EFFORT")
            .env_remove("QIAO_ON_EXTERNAL_READY");
        cmd
    }

    fn api(&self, request: Value) -> Result<Value> {
        let mut child = self
            .cmd()
            .arg("api")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        writeln!(
            child.stdin.take().unwrap(),
            "{}",
            json!({"v":1,"id":1,"request":request})
        )?;
        let reply: Value = serde_json::from_str(&stdout(child.wait_with_output()?)?)?;
        ensure!(reply.get("result").is_some(), "{reply}");
        Ok(reply["result"].clone())
    }

    fn cli(&self, args: &[&str]) -> Result<Value> {
        Ok(serde_json::from_str(&stdout(
            self.cmd().args(args).output()?,
        )?)?)
    }

    fn pipeline(automatic: bool, steps: bool, dependent: bool) -> Value {
        let mut nodes = vec![
            json!({"id":"left","agent":"codex","instruction":"left"}),
            json!({"id":"right","agent":"codex","instruction":"right"}),
        ];
        let parents = if dependent {
            nodes.push(
                json!({"id":"join","agent":"codex","needs":["left","right"],"instruction":"join"}),
            );
            json!(["join"])
        } else {
            nodes.push(json!({"id":"tail","agent":"codex","instruction":"third input"}));
            json!(["left", "right", "tail"])
        };
        let mut check =
            json!({"id":"verify","agent":"integrator","needs":parents,"instruction":"verify"});
        if steps {
            check["checks"] = json!([
                {"name":"content","command":"test \"$(cat 'a spaced.txt')\" = resolved && echo content-ok"},
                {"name":"tail","command":["sh","-c","test -f tail && test ! -f \"$FIXTURE/fail-check\" && echo tail-ok"]}
            ]);
        }
        nodes.push(check);
        let mut pipeline = json!({"nodes":nodes});
        if automatic {
            pipeline["on_conflict"] =
                json!({"agent":"codex","model":"fixture-model","reasoning_effort":"high"});
        }
        pipeline
    }

    fn submit(&self, automatic: bool, steps: bool, dependent: bool) -> Result<i64> {
        let ids = self.api(json!({"op":"submit","project":self.repo,"request":"combine","pipeline":Self::pipeline(automatic,steps,dependent)}))?;
        Ok(ids[if dependent { "join" } else { "verify" }]
            .as_i64()
            .unwrap())
    }

    fn with_report(&self, automatic: bool) -> Result<i64> {
        let mut pipeline = Self::pipeline(automatic, true, false);
        pipeline["nodes"].as_array_mut().unwrap().push(json!({
            "id":"report","agent":"codex","role":"report","needs":["verify"],"instruction":"report the tested commit"
        }));
        Ok(self.api(
            json!({"op":"submit","project":self.repo,"request":"combine","pipeline":pipeline}),
        )?["verify"]
            .as_i64()
            .unwrap())
    }

    fn drive(&self, single_check: bool) -> Result<Output> {
        let mut cmd = self.cmd();
        cmd.args(["drive", "--wait", "0", "--work-dir"])
            .arg(self.root.join("trees"));
        if single_check {
            cmd.args([
                "--",
                "/bin/sh",
                "-c",
                "test \"$(cat 'a spaced.txt')\" = resolved && test -f tail && echo single-ok",
            ]);
        }
        Ok(cmd.output()?)
    }

    fn conflict(&self, id: i64) -> Result<Value> {
        let attempt = &self.api(json!({"op":"attempts","task":id}))?[0];
        let d = &attempt["conflict"];
        assert_eq!(
            d["conflicted_files"],
            json!(["a spaced.txt", "b.txt"]),
            "{attempt}"
        );
        let path = Path::new(d["worktree"].as_str().unwrap());
        assert_eq!(d["worktree"], attempt["worktree"]);
        assert_eq!(
            d["parent_commits"],
            json!([
                git(path, &["rev-parse", "HEAD"])?,
                git(path, &["rev-parse", "MERGE_HEAD"])?
            ])
        );
        assert_eq!(d["merge_bases"], json!([self.base]));
        assert!(d["summary"].as_str().unwrap().contains("@@@"));
        assert!(d["summary"].as_str().unwrap().len() < 1024);
        assert!(!d.to_string().contains("fixture-secret"));
        assert_eq!(
            git(path, &["diff", "--name-only", "--diff-filter=U"])?,
            "a spaced.txt\nb.txt"
        );
        let task = self.cli(&["status", &id.to_string()])?;
        assert!(
            task["result"]
                .as_str()
                .unwrap()
                .contains("worktree retained")
        );
        assert_eq!(task["conflict"], *d);
        assert_eq!(self.api(json!({"op":"status","task":id}))?["conflict"], *d);
        let snap = self.api(json!({"op":"snapshot"}))?;
        assert!(snap["active_review_revision"].is_null());
        for tasks in [self.cli(&["status"])?, snap["tasks"].clone()] {
            assert_eq!(
                tasks
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|t| t["id"] == id)
                    .unwrap()["conflict"],
                *d
            );
        }
        let review = self.api(json!({"op":"review","task":id}))?;
        assert_eq!(review["conflict"], *d);
        assert!(review["review_revision"].is_null() && review["commit"].is_null());
        Ok(d.clone())
    }

    fn approve(&self, id: i64, marker: &str) -> Result<Value> {
        let review = self.cli(&["review", &id.to_string()])?;
        let revision = review["review_revision"]
            .as_i64()
            .context("missing review evidence")?;
        assert!(revision > 0);
        assert!(review["check_log"].as_str().unwrap().contains(marker));
        let commit = review["commit"].as_str().unwrap();
        let log = self
            .api(json!({"op":"check_log","task":id,"attempt":review["attempt"],"limit":65536}))?;
        assert_eq!(log["available"], true);
        let bytes: Vec<u8> = serde_json::from_value(log["data"].clone())?;
        assert!(String::from_utf8(bytes)?.contains(marker));
        let history = self.api(json!({"op":"attempts","task":id}))?;
        let path = Path::new(
            history.as_array().unwrap().last().unwrap()["worktree"]
                .as_str()
                .unwrap(),
        );
        assert_eq!(git(path, &["rev-parse", "HEAD"])?, commit);
        assert_eq!(git(path, &["ls-files", "--unmerged"])?, "");
        let parents = &history[0]["conflict"]["parent_commits"];
        for p in parents.as_array().unwrap() {
            git(
                path,
                &["merge-base", "--is-ancestor", p.as_str().unwrap(), commit],
            )?;
        }
        assert_eq!(git(&self.repo, &["rev-parse", "HEAD"])?, self.base);
        let receipt = self.api(json!({"op":"approve","project":self.repo,"task":id,"expect":commit,"review_revision":revision}))?;
        assert_eq!(receipt["approved"], commit);
        assert_eq!(git(&self.repo, &["rev-parse", "HEAD"])?, commit);
        assert_eq!(fs::read_to_string(self.repo.join("tail"))?, "third\n");
        Ok(review)
    }
}

#[test]
fn resolve_conflict_runs_chosen_agent_original_check_and_approval() -> Result<()> {
    let f = Run::new()?;
    let id = f.submit(false, false, false)?;
    assert!(!f.drive(true)?.status.success());
    let first = f.conflict(id)?;
    let result = f.cli(&[
        "resolve-conflict",
        &id.to_string(),
        "--agent",
        "codex",
        "--model",
        "fixture-model",
        "--effort",
        "high",
        "--expected-attempt",
        "1",
    ])?;
    assert_eq!(result["status"], "completed");
    assert!(result.get("conflict").is_none());
    let args = fs::read_to_string(f.root.join("calls"))?;
    assert!(
        args.contains("--model fixture-model") && args.contains("model_reasoning_effort=\"high\"")
    );
    let history = f.api(json!({"op":"attempts","task":id}))?;
    assert_eq!(history.as_array().unwrap().len(), 2);
    assert_eq!(history[0]["conflict"], first);
    assert_eq!(history[1]["usage"]["input_tokens"], 3);
    assert_eq!(
        history[1]["resolution"],
        json!({"source_attempt":1,"mode":"agent","agent":"codex","model":"fixture-model","reasoning_effort":"high"})
    );
    assert_eq!(f.api(json!({"op":"usage"}))?["agents"][0]["attempts"], 4);
    let review = f.approve(id, "single-ok")?;
    assert_eq!(review["attempt"], 2);
    assert_eq!(review["resolution"]["conflict"], first);
    assert!(review["resolution"].get("checks").is_none());
    Ok(())
}

#[test]
fn manual_continue_verifies_index_merge_head_ancestry_and_clean_tree_before_checks() -> Result<()> {
    let f = Run::new()?;
    let id = f.submit(false, true, false)?;
    assert!(!f.drive(false)?.status.success());
    let conflict = f.conflict(id)?;
    let tree = Path::new(conflict["worktree"].as_str().unwrap());
    let resume =
        |attempt| f.api(json!({"op":"continue_integration","task":id,"expected_attempt":attempt}));
    assert!(resume(8).unwrap_err().to_string().contains("stale attempt"));
    assert!(resume(1).unwrap_err().to_string().contains("unmerged"));
    git(tree, &["add", "-u"])?;
    git(tree, &["commit", "--no-edit"])?;
    assert!(
        resume(1)
            .unwrap_err()
            .to_string()
            .contains("conflict markers")
    );
    git(
        tree,
        &[
            "reset",
            "--hard",
            conflict["parent_commits"][0].as_str().unwrap(),
        ],
    )?;
    assert!(
        Command::new("git")
            .current_dir(tree)
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@localhost",
                "merge",
                "--no-edit",
                conflict["parent_commits"][1].as_str().unwrap()
            ])
            .output()?
            .status
            .code()
            == Some(1)
    );
    for file in ["a spaced.txt", "b.txt"] {
        fs::write(tree.join(file), "resolved\n")?;
    }
    git(tree, &["add", "-u"])?;
    assert!(
        resume(1)
            .unwrap_err()
            .to_string()
            .contains("commit the resolved merge")
    );
    git(tree, &["commit", "--no-edit"])?;
    let good = git(tree, &["rev-parse", "HEAD"])?;
    let left = conflict["parent_commits"][0].as_str().unwrap();
    let wrong = git(
        tree,
        &[
            "commit-tree",
            "HEAD^{tree}",
            "-p",
            left,
            "-p",
            &f.base,
            "-m",
            "wrong merge",
        ],
    )?;
    git(tree, &["reset", "--hard", &wrong])?;
    assert!(
        resume(1)
            .unwrap_err()
            .to_string()
            .contains("does not descend")
    );
    git(tree, &["reset", "--hard", &good])?;
    fs::write(tree.join("b.txt"), "dirty\n")?;
    assert!(
        resume(1)
            .unwrap_err()
            .to_string()
            .contains("tracked or staged")
    );
    git(tree, &["add", "b.txt"])?;
    assert!(resume(1).is_err());
    git(tree, &["reset", "--hard", &good])?;
    fs::write(tree.join("private-local-note"), "operator note")?;
    assert_eq!(
        f.api(json!({"op":"attempts","task":id}))?
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        f.cli(&[
            "continue-integration",
            &id.to_string(),
            "--expected-attempt",
            "1"
        ])?["status"],
        "completed"
    );
    let review = f.approve(id, "tail-ok")?;
    assert_eq!(review["resolution"]["mode"], "manual");
    assert_eq!(review["resolution"]["commit"], good);
    assert!(review["check_log"].as_str().unwrap().contains("content-ok"));
    assert!(!f.repo.join("private-local-note").exists());
    assert!(resume(1).is_err());
    Ok(())
}

#[test]
fn pipeline_resolution_stops_on_unresolved_agent_and_can_recover_after_a_failed_check() -> Result<()>
{
    let f = Run::new()?;
    let id = f.submit(true, true, false)?;
    fs::write(f.root.join("no-resolution"), "")?;
    assert!(!f.drive(false)?.status.success());
    let history = f.api(json!({"op":"attempts","task":id}))?;
    assert_eq!(history.as_array().unwrap().len(), 2);
    assert!(
        history[1]["result"]
            .as_str()
            .unwrap()
            .contains("unmerged path")
    );
    assert_eq!(history[1]["conflict"]["worktree"], history[1]["worktree"]);
    assert_eq!(fs::read_to_string(f.root.join("calls"))?.lines().count(), 1);
    fs::remove_file(f.root.join("no-resolution"))?;
    fs::write(f.root.join("fail-check"), "")?;
    let failed = f
        .api(json!({"op":"resolve_conflict","task":id,"agent":"claude","reasoning_effort":"high","expected_attempt":2}))
        .unwrap_err();
    let calls = fs::read_to_string(f.root.join("calls"))?;
    let last = calls.lines().last().unwrap();
    assert!(
        last.starts_with("-p ") && last.contains("--effort high"),
        "{last}"
    );
    assert!(failed.to_string().contains("step tail failed"), "{failed}");
    let snapshot = f.api(json!({"op":"snapshot"}))?;
    assert!(snapshot["active_review_revision"].is_null());
    assert_eq!(
        f.api(json!({"op":"attempts","task":id}))?
            .as_array()
            .unwrap()
            .len(),
        3
    );
    fs::remove_file(f.root.join("fail-check"))?;
    assert_eq!(
        f.api(json!({"op":"continue_integration","task":id,"expected_attempt":3}))?["status"],
        "completed"
    );
    assert_eq!(f.approve(id, "tail-ok")?["attempt"], 4);
    Ok(())
}

#[test]
fn on_conflict_automatically_resolves_checks_and_publishes_review() -> Result<()> {
    let f = Run::new()?;
    let id = f.with_report(true)?;
    fs::write(f.root.join("third-conflict"), "")?;
    stdout(f.drive(false)?)?;
    assert_eq!(fs::read_to_string(f.root.join("calls"))?.lines().count(), 2);
    let review = f.approve(id, "tail-ok")?;
    assert_eq!(review["attempt"], 3);
    assert!(
        fs::read_to_string(f.root.join("report"))?.contains(review["commit"].as_str().unwrap())
    );
    Ok(())
}

#[test]
fn resolving_a_stopped_on_conflict_background_run_finishes_its_report() -> Result<()> {
    let f = Run::new()?;
    let id = f.with_report(false)?;
    f.api(json!({"op":"start","work_dir":f.root.join("trees")}))?;
    let wait = |wanted: &str| -> Result<()> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        loop {
            let driver = f.cli(&["driver"])?;
            if driver["state"] == wanted {
                return Ok(());
            }
            ensure!(
                std::time::Instant::now() < deadline,
                "driver did not reach {wanted}: {driver}"
            );
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    };
    wait("failed")?;
    let reply =
        f.api(json!({"op":"resolve_conflict","task":id,"agent":"agy-cli","reasoning_effort":"high","expected_attempt":1}))?;
    assert_eq!(reply["status"], "completed");
    let args = fs::read_to_string(f.root.join("calls"))?;
    assert!(args.contains("--mode accept-edits") && args.contains("--effort high"));
    wait("completed")?;
    assert_eq!(f.approve(id, "tail-ok")?["attempt"], 2);
    Ok(())
}

#[test]
fn dependent_coding_worktree_records_the_actual_unmerged_index() -> Result<()> {
    let f = Run::new()?;
    let id = f.submit(false, true, true)?;
    assert!(!f.drive(false)?.status.success());
    f.conflict(id)?;
    assert!(
        f.api(json!({"op":"resolve_conflict","task":id,"agent":"codex"}))
            .unwrap_err()
            .to_string()
            .contains("integrator")
    );
    Ok(())
}

#[test]
fn standalone_integrate_keeps_the_named_conflict_tree_and_checks_the_new_attempt() -> Result<()> {
    let f = Run::new()?;
    let id = f.submit(true, true, false)?;
    for side in ["left", "right", "tail"] {
        stdout(
            f.cmd()
                .args(["work", "--agent", "codex", "--project"])
                .arg(&f.repo)
                .arg("--worktree")
                .arg(f.root.join(side))
                .output()?,
        )?;
    }
    let named = f.root.join("operator-selected-tree");
    let out = stdout(
        f.cmd()
            .args(["integrate", "--project"])
            .arg(&f.repo)
            .arg("--worktree")
            .arg(&named)
            .output()?,
    )?;
    assert_eq!(serde_json::from_str::<Value>(&out)?["status"], "completed");
    assert_eq!(
        git(&named, &["diff", "--name-only", "--diff-filter=U"])?,
        "a spaced.txt\nb.txt"
    );
    let review = f.approve(id, "tail-ok")?;
    assert_eq!(review["attempt"], 2);
    assert_eq!(review["resolution"]["conflict"]["worktree"], json!(named));
    Ok(())
}

#[test]
fn a_single_resolver_owns_the_attempt_and_can_commit_a_binary_resolution() -> Result<()> {
    let f = Run::new()?;
    fs::write(f.root.join("binary"), "")?;
    let id = f.submit(false, true, false)?;
    assert!(!f.drive(false)?.status.success());
    f.conflict(id)?;
    assert!(
        f.api(json!({"op":"resolve_conflict","task":id,"agent":"agy"}))
            .is_err()
    );
    assert!(
        f.api(json!({"op":"resolve_conflict","task":id,"agent":"codex","model":"missing"}))
            .is_err()
    );
    let gate = f.root.join("hold");
    fs::write(&gate, "")?;
    let agent = f
        .cmd()
        .args([
            "resolve-conflict",
            &id.to_string(),
            "--agent",
            "codex",
            "--expected-attempt",
            "1",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    while !f.root.join("resolving").exists() {
        ensure!(
            std::time::Instant::now() < deadline,
            "resolver did not enter its workspace"
        );
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    let second =
        f.api(json!({"op":"resolve_conflict","task":id,"agent":"codex","expected_attempt":1}));
    fs::remove_file(&gate)?;
    stdout(agent.wait_with_output()?)?;
    assert!(second.unwrap_err().to_string().contains("owns this task"));
    assert_eq!(f.approve(id, "tail-ok")?["attempt"], 2);
    assert_eq!(fs::read(f.repo.join("b.txt"))?, b"\0resolved");
    assert_eq!(fs::read_to_string(f.root.join("calls"))?.lines().count(), 1);
    Ok(())
}
