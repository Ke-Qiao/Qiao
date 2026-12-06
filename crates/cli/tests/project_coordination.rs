//! Project Coordination acceptance tests (Phase 1–3: C1–C21 + L4-B, Stacking, Negotiator, MCP).
//! Exercises real Git repositories, real `qiao` CLI/IPC processes, isolated `QIAO_COORD_STATE_DIR`,
//! and deterministic local fake worker scripts.
#[allow(dead_code)]
#[path = "support/mcp.rs"]
mod mcp;

use anyhow::{Context, Result, ensure};
use qiao_core::coord_store::CoordStore;
use qiao_protocol::coordination::DeliveryQueueState;
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

fn stdout(out: Output) -> Result<String> {
    ensure!(
        out.status.success(),
        "cmd failed:\nstderr: {}\nstdout: {}",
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
                "user.name=Coord Test",
                "-c",
                "user.email=coord@localhost",
            ])
            .args(args)
            .output()?,
    )
}

struct Env {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    repo: PathBuf,
    coord_state: PathBuf,
    codex: PathBuf,
}

impl Env {
    fn new() -> Result<Self> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().canonicalize()?;
        let repo = root.join("repo");
        let coord_state = root.join("coord_state");
        fs::create_dir(&repo)?;
        git(&repo, &["init", "-q", "-b", "main"])?;
        fs::write(
            repo.join("lib.rs"),
            "fn a() {\n    let x = 1;\n}\n\n\n\n\n\n\nfn b() {\n    let y = 2;\n}\n",
        )?;
        fs::write(
            repo.join("processor.rs"),
            "pub struct Processor;\n\nimpl Processor {\n    pub fn handle_payment(&self) -> u32 {\n        let step1 = 1;\n        let s2 = 2;\n        let s3 = 3;\n        let s4 = 4;\n        let s5 = 5;\n        let s6 = 6;\n        let s7 = 7;\n        let s8 = 8;\n        let s9 = 9;\n        let s10 = 10;\n        let s11 = 11;\n        let s12 = 12;\n        let step_end = step1 + s2 + s3 + s4 + s5 + s6 + s7 + s8 + s9 + s10 + s11 + s12;\n        step_end\n    }\n\n    pub fn handle_refund(&self) -> u32 {\n        let r = 1;\n        r\n    }\n}\n",
        )?;
        fs::create_dir_all(repo.join("tests/contract"))?;
        fs::write(repo.join("tests/contract/auth.rs"), "pub const AUTH_V: u32 = 1;\n")?;
        git(&repo, &["add", "."])?;
        git(&repo, &["commit", "-qm", "base"])?;

        let codex = root.join("codex");
        fs::write(
            &codex,
            r#"#!/bin/sh
set -eu
if test "${1:-}" = mcp; then echo '[]'; exit 0; fi
if test "${1:-}" = --version; then echo 1.5.18; exit 0; fi
prompt=$(cat)
case "$prompt" in
  *"Project Admission Triage classifier"*)
    if test "${QIAO_TEST_TRIAGE_FAIL:-0}" = "1"; then
      echo "simulated triage failure" >&2
      exit 1
    fi
    echo '{"type":"item.completed","item":{"type":"agent_message","text":"{\"predicted_paths\":[\"api.rs\"],\"decision\":\"hold_for_triage\",\"duplicate_of\":\"run-api\",\"rationale\":\"Vague login request touches api.rs\"}"}}'
    echo '{"type":"turn.completed","usage":{"input_tokens":5,"output_tokens":3}}'
    exit 0 ;;
  *"cross-run Git delivery replay conflict"*)
    printf 'fn a() {\n    let x = 1099;\n}\n\n\n\n\n\n\nfn b() {\n    let y = 2;\n}\n' > lib.rs
    echo '{"type":"item.completed","item":{"type":"agent_message","text":"resolved"}}'
    echo '{"type":"turn.completed","usage":{"input_tokens":5,"output_tokens":3}}'
    exit 0 ;;
  *"Cross-Run Adversarial Semantic Reviewer"*)
    case "$prompt" in
      *"expects_secs"*)
        echo '{"type":"item.completed","item":{"type":"agent_message","text":"{\"verdict\":\"request_changes\",\"summary\":\"Timeout unit mismatch between producer and consumer\",\"findings\":[{\"severity\":\"critical\",\"title\":\"Timeout ms vs secs mismatch\",\"detail\":\"timeout.txt returns ms while caller.txt expects secs\",\"files\":[\"timeout.txt\",\"caller.txt\"],\"runs\":[]}]}"}}' ;;
      *)
        echo '{"type":"item.completed","item":{"type":"agent_message","text":"{\"verdict\":\"approve\",\"summary\":\"All cross-run contracts aligned\",\"findings\":[]}"}}' ;;
    esac
    echo '{"type":"turn.completed","usage":{"input_tokens":5,"output_tokens":3}}'
    exit 0 ;;
esac
task_line=$(printf '%s\n' "$prompt" | sed -n '2p')
case "$task_line" in
  *"MAKE_FILE_A"*)
    case "$prompt" in
      *"REVISE_FILE_A_V2"*) echo "from-run-a-v2" > a.txt ;;
      *) echo "from-run-a" > a.txt ;;
    esac ;;
  *"MAKE_FILE_B"*)
    echo "from-run-b" > b.txt ;;
  *"L4B_TIMEOUT_MS"*)
    echo "30000_ms" > timeout.txt ;;
  *"L4B_CALLER_SECS"*)
    case "$prompt" in
      *"FIX_TO_MS"*) echo "expects_ms" > caller.txt ;;
      *) echo "expects_secs" > caller.txt ;;
    esac ;;
  *"L3_PAY_TOP"*)
    sed 's/let step1 = 1;/let step1 = 100;/' processor.rs > processor.rs.tmp && mv processor.rs.tmp processor.rs ;;
  *"L3_PAY_BOT"*)
    sed 's/let step_end = /let step_end = 1 + /' processor.rs > processor.rs.tmp && mv processor.rs.tmp processor.rs ;;
  *"L3_REFUND"*)
    sed 's/let r = 1;/let r = 99;/' processor.rs > processor.rs.tmp && mv processor.rs.tmp processor.rs ;;
  *"HOLD_LIB_EDIT"*)
    printf 'fn a() {\n    let x = 100;\n}\n\n\n\n\n\n\nfn b() {\n    let y = 2;\n}\n' > lib.rs
    if test -n "${QIAO_TEST_READY_FILE:-}"; then touch "$QIAO_TEST_READY_FILE"; fi
    i=0
    while test -n "${QIAO_TEST_RELEASE_FILE:-}" && test ! -f "$QIAO_TEST_RELEASE_FILE" && test "$i" -lt 150; do
      sleep 0.1
      i=$((i + 1))
    done ;;
  *"EDIT_FN_A"*)
    printf 'fn a() {\n    let x = 100;\n}\n\n\n\n\n\n\nfn b() {\n    let y = 2;\n}\n' > lib.rs ;;
  *"EDIT_FN_B"*)
    printf 'fn a() {\n    let x = 1;\n}\n\n\n\n\n\n\nfn b() {\n    let y = 200;\n}\n' > lib.rs ;;
  *"CONFLICT_FN_A"*)
    printf 'fn a() {\n    let x = 999;\n}\n\n\n\n\n\n\nfn b() {\n    let y = 2;\n}\n' > lib.rs ;;
  *"TOUCH_CONTRACT_OK"*)
    mkdir -p tests/contract
    echo 'pub const AUTH_V: u32 = 2;' > tests/contract/auth.rs ;;
  *"TOUCH_CONTRACT_CLASH"*)
    mkdir -p tests/contract
    echo 'pub const AUTH_V: u32 = 99;' > tests/contract/auth.rs ;;
  *"TOUCH_CONTRACT_NEW"*)
    mkdir -p tests/contract
    echo 'pub const AUTH_V: u32 = 3;' > tests/contract/auth.rs ;;
  *"TOUCH_API_RS"*)
    echo 'pub fn api() {}' > api.rs ;;
  *"SCOPE_VIOLATION_EDIT"*)
    if test -n "${QIAO_TEST_CALL_LOG:-}"; then echo call >> "$QIAO_TEST_CALL_LOG"; fi
    mkdir -p src
    echo "ok" > src/allowed.txt
    echo "out-of-scope" > src/extra.txt ;;
  *)
    echo "default-change" > misc.txt ;;
esac
echo '{"type":"item.completed","item":{"type":"agent_message","text":"finished"}}'
echo '{"type":"turn.completed","usage":{"input_tokens":5,"output_tokens":3}}'
"#,
        )?;
        fs::set_permissions(&codex, fs::Permissions::from_mode(0o700))?;
        Ok(Self {
            _tmp: tmp,
            root,
            repo,
            coord_state,
            codex,
        })
    }

    fn cmd(&self, db: Option<&Path>) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_qiao"));
        c.env("QIAO_COORD_STATE_DIR", &self.coord_state)
            .env("QIAO_CODEX_BIN", &self.codex)
            .env("QIAO_COORD_IDLE_SECS", "2")
            .env("XDG_CONFIG_HOME", self.root.join("config"))
            .env_remove("QIAO_ON_EXTERNAL_READY");
        if let Some(db) = db {
            c.arg("--db").arg(db);
        }
        c
    }

    fn cli(&self, db: Option<&Path>, args: &[&str]) -> Result<Value> {
        let out = stdout(self.cmd(db).args(args).output()?)?;
        Ok(serde_json::from_str(&out)?)
    }

    fn api(&self, db: &Path, op: Value) -> Result<Value> {
        let mut child = self
            .cmd(Some(db))
            .arg("api")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        writeln!(
            child.stdin.take().unwrap(),
            "{}",
            json!({"v": 1, "id": 1, "request": op})
        )?;
        let resp: Value = serde_json::from_str(&stdout(child.wait_with_output()?)?)?;
        ensure!(resp.get("result").is_some(), "api error: {resp}");
        Ok(resp["result"].clone())
    }

    /// Create and drive a single-coder + integrator run to a verified review candidate.
    /// Returns `(db_path, run_uuid, integrator_task_id, candidate_commit, review_revision)`.
    fn create_verified_run(
        &self,
        name: &str,
        repo_path: &Path,
        marker: &str,
        contract_paths: Option<&[&str]>,
    ) -> Result<(PathBuf, String, i64, String, i64)> {
        let db = self.root.join(format!("{name}.sqlite"));
        let mut code_node = json!({
            "id": "code",
            "agent": "codex",
            "role": "code",
            "instruction": format!("Execute {marker}")
        });
        if let Some(paths) = contract_paths {
            code_node["contract_lock_paths"] = json!(paths);
        }
        let pipeline = json!({
            "nodes": [
                code_node,
                {
                    "id": "verify",
                    "agent": "integrator",
                    "needs": ["code"],
                    "instruction": "Verify merged change"
                }
            ]
        });
        let pfile = self.root.join(format!("{name}-pipeline.json"));
        fs::write(&pfile, serde_json::to_vec(&pipeline)?)?;
        let ids = self.cli(
            Some(&db),
            &[
                "pipeline",
                "--file",
                pfile.to_str().unwrap(),
                "--project",
                repo_path.to_str().unwrap(),
                &format!("Run {name} ({marker})"),
            ],
        )?;
        let verify_id = ids["verify"].as_i64().context("missing verify id")?;
        let work_dir = self.root.join(format!("{name}-work"));
        let _ = self.cli(
            Some(&db),
            &[
                "drive",
                "--project",
                repo_path.to_str().unwrap(),
                "--work-dir",
                work_dir.to_str().unwrap(),
                "--",
                "/bin/sh",
                "-c",
                "true",
            ],
        )?;
        let review = self.cli(Some(&db), &["review", &verify_id.to_string()])?;
        let commit = review["commit"]
            .as_str()
            .context("missing review commit")?
            .to_owned();
        let rev = review["review_revision"]
            .as_i64()
            .context("missing review_revision")?;
        let status = self.cli(
            None,
            &["coord", "status", "--project", repo_path.to_str().unwrap()],
        )?;
        let canonical_db = db.canonicalize()?;
        let run_uuid = status["runs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| Path::new(r["db_path"].as_str().unwrap()) == canonical_db)
            .and_then(|r| r["run_uuid"].as_str())
            .context("run not registered")?
            .to_owned();
        Ok((db, run_uuid, verify_id, commit, rev))
    }

    fn coord_dir(&self) -> Result<PathBuf> {
        let st = self.cli(
            None,
            &["coord", "status", "--project", self.repo.to_str().unwrap()],
        )?;
        let pid = st["meta"]["project_id"].as_str().unwrap();
        Ok(self.coord_state.join(pid))
    }
}

/// C1 + C4: Two independent runs modifying different files enqueue concurrently;
/// queue delivers A fast-forward then auto clean-replays, re-verifies, and lands B serially.
#[test]
fn c1_c4_two_runs_different_files_auto_serial_delivery() -> Result<()> {
    let env = Env::new()?;
    let (db_a, _, task_a, commit_a, rev_a) =
        env.create_verified_run("run-a", &env.repo, "MAKE_FILE_A", None)?;
    let (db_b, _, task_b, commit_b, rev_b) =
        env.create_verified_run("run-b", &env.repo, "MAKE_FILE_B", None)?;

    let e_a = env.cli(
        Some(&db_a),
        &[
            "coord",
            "enqueue",
            "--task",
            &task_a.to_string(),
            "--expect",
            &commit_a,
            "--review-revision",
            &rev_a.to_string(),
            "--no-daemon",
        ],
    )?;
    let e_b = env.cli(
        Some(&db_b),
        &[
            "coord",
            "enqueue",
            "--task",
            &task_b.to_string(),
            "--expect",
            &commit_b,
            "--review-revision",
            &rev_b.to_string(),
            "--no-daemon",
        ],
    )?;
    assert_eq!(e_a["approval_policy"], "auto_on_clean_replay");
    assert_eq!(e_a["position"], 1);
    assert_eq!(e_b["position"], 2);

    // Tick until queue drains: A ff-only -> M1, then B clean-replay + verify -> M2.
    for _ in 0..6 {
        env.cli(
            None,
            &["coord", "tick", "--project", env.repo.to_str().unwrap(), "--no-start"],
        )?;
    }

    let q = env.cli(
        None,
        &["coord", "queue", "--project", env.repo.to_str().unwrap(), "--all"],
    )?;
    let entries = q["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0]["state"], "delivered");
    assert_eq!(entries[1]["state"], "delivered");
    assert_eq!(entries[0]["attempts"][0]["replay_kind"], "fast_forward");
    assert_eq!(entries[1]["attempts"][0]["replay_kind"], "clean_replay");
    assert_eq!(entries[1]["attempts"][0]["check_status"], "passed");

    assert_eq!(fs::read_to_string(env.repo.join("a.txt"))?.trim(), "from-run-a");
    assert_eq!(fs::read_to_string(env.repo.join("b.txt"))?.trim(), "from-run-b");
    Ok(())
}

/// C2: Two runs modifying disjoint functions in the same file (`lib.rs`) are classified as
/// L2 low-risk (merge-tree clean) and automatically combined by the delivery queue.
#[test]
fn c2_two_runs_same_file_disjoint_functions_low_risk_and_auto_merge() -> Result<()> {
    let env = Env::new()?;
    let (db_a, _, task_a, commit_a, rev_a) =
        env.create_verified_run("fn-a", &env.repo, "EDIT_FN_A", None)?;
    let (db_b, _, task_b, commit_b, rev_b) =
        env.create_verified_run("fn-b", &env.repo, "EDIT_FN_B", None)?;

    let radar = env.cli(
        None,
        &["coord", "collisions", "--project", env.repo.to_str().unwrap()],
    )?;
    let cols = radar["collisions"].as_array().unwrap();
    assert_eq!(cols.len(), 1);
    assert_eq!(cols[0]["path"], "lib.rs");
    assert_eq!(cols[0]["scope"], "cross_run");
    assert_eq!(cols[0]["detection_level"], "l2_hunk");
    assert_eq!(cols[0]["severity"], "low");
    assert_eq!(cols[0]["merge_tree_conflict"], false);

    let prev = env.cli(
        None,
        &["coord", "preview", "--project", env.repo.to_str().unwrap()],
    )?;
    assert_eq!(prev["merge_status"], "clean");

    env.cli(
        Some(&db_a),
        &[
            "coord", "enqueue", "--task", &task_a.to_string(), "--expect", &commit_a,
            "--review-revision", &rev_a.to_string(), "--no-daemon",
        ],
    )?;
    env.cli(
        Some(&db_b),
        &[
            "coord", "enqueue", "--task", &task_b.to_string(), "--expect", &commit_b,
            "--review-revision", &rev_b.to_string(), "--no-daemon",
        ],
    )?;
    for _ in 0..6 {
        env.cli(
            None,
            &["coord", "tick", "--project", env.repo.to_str().unwrap(), "--no-start"],
        )?;
    }
    let content = fs::read_to_string(env.repo.join("lib.rs"))?;
    assert!(content.contains("let x = 100;"), "{content}");
    assert!(content.contains("let y = 200;"), "{content}");
    Ok(())
}

/// C3: Two runs modifying the same line of `lib.rs` trigger L4-A high conflict;
/// delivery queue retains the conflicted worktree instead of deleting it, and manual resolution
/// forces `needs_reapproval` before landing.
#[test]
fn c3_two_runs_same_line_high_conflict_retained_worktree_and_reapproval() -> Result<()> {
    let env = Env::new()?;
    let (db_a, _, task_a, commit_a, rev_a) =
        env.create_verified_run("clash-a", &env.repo, "EDIT_FN_A", None)?;
    let (db_b, _, task_b, commit_b, rev_b) =
        env.create_verified_run("clash-b", &env.repo, "CONFLICT_FN_A", None)?;

    let radar = env.cli(
        None,
        &["coord", "collisions", "--project", env.repo.to_str().unwrap()],
    )?;
    let cols = radar["collisions"].as_array().unwrap();
    assert_eq!(cols.len(), 1);
    assert_eq!(cols[0]["detection_level"], "l4_merge_tree");
    assert_eq!(cols[0]["severity"], "high");
    assert_eq!(cols[0]["merge_tree_conflict"], true);

    env.cli(
        Some(&db_a),
        &[
            "coord", "enqueue", "--task", &task_a.to_string(), "--expect", &commit_a,
            "--review-revision", &rev_a.to_string(), "--no-daemon",
        ],
    )?;
    let e_b = env.cli(
        Some(&db_b),
        &[
            "coord", "enqueue", "--task", &task_b.to_string(), "--expect", &commit_b,
            "--review-revision", &rev_b.to_string(), "--no-daemon",
        ],
    )?;
    let entry_b_id = e_b["entry_id"].as_i64().unwrap();

    for _ in 0..4 {
        env.cli(
            None,
            &["coord", "tick", "--project", env.repo.to_str().unwrap(), "--no-start"],
        )?;
    }

    let q = env.cli(
        None,
        &["coord", "queue", "--project", env.repo.to_str().unwrap(), "--all"],
    )?;
    let entry_b = q["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["entry_id"] == entry_b_id)
        .unwrap();
    assert_eq!(entry_b["state"], "conflicted");
    let wt = PathBuf::from(entry_b["attempts"][0]["worktree_path"].as_str().unwrap());
    assert!(wt.is_dir(), "conflicted worktree must be retained at {}", wt.display());
    assert_eq!(entry_b["attempts"][0]["conflicted_paths"], json!(["lib.rs"]));

    // Operator manually resolves conflict in retained worktree and commits.
    fs::write(
        wt.join("lib.rs"),
        "fn a() {\n    let x = 1099;\n}\n\n\n\n\n\n\nfn b() {\n    let y = 2;\n}\n",
    )?;
    git(&wt, &["add", "lib.rs"])?;
    git(&wt, &["commit", "-m", "Manual conflict resolution"])?;

    let resolved = env.cli(
        None,
        &[
            "coord",
            "resolve",
            "--project",
            env.repo.to_str().unwrap(),
            "--entry",
            &entry_b_id.to_string(),
        ],
    )?;
    // Mediated resolution MUST stop at `needs_reapproval`, even under `auto_on_clean_replay`!
    assert_eq!(resolved["state"], "needs_reapproval");
    let attempt_num = resolved["active_attempt"].as_u64().unwrap();
    let cand_oid = resolved["attempts"][0]["candidate_oid"].as_str().unwrap();

    // Ticking before reapproval must NOT land it.
    env.cli(
        None,
        &["coord", "tick", "--project", env.repo.to_str().unwrap(), "--no-start"],
    )?;
    assert!(!fs::read_to_string(env.repo.join("lib.rs"))?.contains("1099"));

    // Operator re-approves -> next tick lands cleanly.
    env.cli(
        None,
        &[
            "coord",
            "reapprove",
            "--project",
            env.repo.to_str().unwrap(),
            "--entry",
            &entry_b_id.to_string(),
            "--attempt",
            &attempt_num.to_string(),
            "--expect",
            cand_oid,
            "--no-daemon",
        ],
    )?;
    env.cli(
        None,
        &["coord", "tick", "--project", env.repo.to_str().unwrap(), "--no-start"],
    )?;
    assert!(fs::read_to_string(env.repo.join("lib.rs"))?.contains("let x = 1099;"));
    Ok(())
}

/// C5: Dirty source checkout blocks landing while preserving user edits;
/// external commit on main invalidates stale candidate and triggers fresh replay + verification.
#[test]
fn c5_external_head_advance_and_dirty_checkout_guard() -> Result<()> {
    let env = Env::new()?;
    let (db_a, _, task_a, commit_a, rev_a) =
        env.create_verified_run("guard-a", &env.repo, "MAKE_FILE_A", None)?;

    env.cli(
        Some(&db_a),
        &[
            "coord", "enqueue", "--task", &task_a.to_string(), "--expect", &commit_a,
            "--review-revision", &rev_a.to_string(), "--no-daemon",
        ],
    )?;

    // Tick 1 moves A to ready_to_land (fast_forward).
    env.cli(
        None,
        &["coord", "tick", "--project", env.repo.to_str().unwrap(), "--no-start"],
    )?;

    // User introduces an uncommitted file in main checkout.
    fs::write(env.repo.join("user-wip.txt"), "do-not-lose\n")?;
    env.cli(
        None,
        &["coord", "tick", "--project", env.repo.to_str().unwrap(), "--no-start"],
    )?;
    assert_eq!(
        fs::read_to_string(env.repo.join("user-wip.txt"))?,
        "do-not-lose\n"
    );
    assert!(!env.repo.join("a.txt").exists());
    let q = env.cli(
        None,
        &["coord", "queue", "--project", env.repo.to_str().unwrap()],
    )?;
    assert_eq!(q["entries"][0]["state"], "ready_to_land");

    // User cleans wip and makes an external commit on main.
    fs::remove_file(env.repo.join("user-wip.txt"))?;
    fs::write(env.repo.join("external.txt"), "manual-commit\n")?;
    git(&env.repo, &["add", "external.txt"])?;
    git(&env.repo, &["commit", "-m", "external main move"])?;

    // Coordinator detects diverged HEAD, requeues, replays onto external commit, verifies, and lands.
    for _ in 0..4 {
        env.cli(
            None,
            &["coord", "tick", "--project", env.repo.to_str().unwrap(), "--no-start"],
        )?;
    }
    assert!(env.repo.join("external.txt").is_file());
    assert!(env.repo.join("a.txt").is_file());
    let q_done = env.cli(
        None,
        &["coord", "queue", "--project", env.repo.to_str().unwrap(), "--all"],
    )?;
    assert_eq!(q_done["entries"][0]["state"], "delivered");
    assert!(q_done["entries"][0]["attempts"].as_array().unwrap().len() >= 2);
    Ok(())
}

/// C6 + C9: Completed unlanded run still participates in collision radar,
/// and symlink + linked Git worktree map to the exact same `project_id`.
#[test]
fn c6_c9_completed_unlanded_run_in_radar_and_symlink_worktree_identity() -> Result<()> {
    let env = Env::new()?;
    let repo_link = env.root.join("repo-symlink");
    symlink(&env.repo, &repo_link)?;
    let linked_wt = env.root.join("linked-wt");
    git(
        &env.repo,
        &[
            "worktree",
            "add",
            "-b",
            "side-branch",
            linked_wt.to_str().unwrap(),
            "HEAD",
        ],
    )?;

    let s1 = env.cli(None, &["coord", "status", "--project", env.repo.to_str().unwrap()])?;
    let s2 = env.cli(None, &["coord", "status", "--project", repo_link.to_str().unwrap()])?;
    let s3 = env.cli(None, &["coord", "status", "--project", linked_wt.to_str().unwrap()])?;
    assert_eq!(s1["meta"]["project_id"], s2["meta"]["project_id"]);
    assert_eq!(s1["meta"]["project_id"], s3["meta"]["project_id"]);

    // Run A completes (unlanded) via original repo; Run B completes via symlink modifying same line.
    let (_, uuid_a, _, _, _) =
        env.create_verified_run("unlanded-a", &env.repo, "EDIT_FN_A", None)?;
    let (_, uuid_b, _, _, _) =
        env.create_verified_run("unlanded-b", &repo_link, "CONFLICT_FN_A", None)?;

    let cols = env.cli(
        None,
        &["coord", "collisions", "--project", linked_wt.to_str().unwrap()],
    )?;
    let list = cols["collisions"].as_array().unwrap();
    assert_eq!(list.len(), 1);
    let uuids: Vec<&str> = list[0]["participants"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["run_uuid"].as_str().unwrap())
        .collect();
    assert!(uuids.contains(&uuid_a.as_str()));
    assert!(uuids.contains(&uuid_b.as_str()));
    Ok(())
}

/// C7 + C8: Detached background Coordinator delivers queued runs autonomously after CLI exits,
/// and crash recovery in `applying` reconciles idempotently against actual Git HEAD.
#[test]
fn c7_c8_background_daemon_delivery_and_applying_crash_recovery() -> Result<()> {
    let env = Env::new()?;
    let (db_a, _, task_a, commit_a, rev_a) =
        env.create_verified_run("bg-a", &env.repo, "MAKE_FILE_A", None)?;
    let (db_b, _, task_b, commit_b, rev_b) =
        env.create_verified_run("bg-b", &env.repo, "MAKE_FILE_B", None)?;

    // Enqueue WITH daemon auto-spawn (default, no --no-daemon).
    env.cli(
        Some(&db_a),
        &[
            "coord", "enqueue", "--task", &task_a.to_string(), "--expect", &commit_a,
            "--review-revision", &rev_a.to_string(),
        ],
    )?;
    env.cli(
        Some(&db_b),
        &[
            "coord", "enqueue", "--task", &task_b.to_string(), "--expect", &commit_b,
            "--review-revision", &rev_b.to_string(),
        ],
    )?;

    // Poll without running `coord tick`: detached background coordinator must deliver both!
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if env.repo.join("a.txt").is_file() && env.repo.join("b.txt").is_file() {
            break;
        }
        ensure!(
            Instant::now() < deadline,
            "background coordinator did not deliver both runs in time"
        );
        thread::sleep(Duration::from_millis(100));
    }
    let _ = env.cli(None, &["coord", "stop", "--project", env.repo.to_str().unwrap()]);

    // C8 crash recovery: simulate an entry interrupted in `applying` when HEAD ALREADY equals candidate_oid.
    let head = git(&env.repo, &["rev-parse", "HEAD"])?;
    let mut store = CoordStore::open_existing(&env.coord_dir()?)?.unwrap();
    store.set_delivery_state(2, DeliveryQueueState::Applying, None)?;
    store.update_delivery_attempt(
        2, 1, None, None, None, Some(&head), None, None, None, None, None, false,
    )?;
    drop(store);

    env.cli(
        None,
        &["coord", "tick", "--project", env.repo.to_str().unwrap(), "--no-start"],
    )?;
    let q = env.cli(
        None,
        &["coord", "queue", "--project", env.repo.to_str().unwrap(), "--all"],
    )?;
    assert_eq!(q["entries"][1]["state"], "delivered");
    Ok(())
}

/// C10: `qiao gc` skips completed runs protected by delivery queue entries or pending ticket deps.
#[test]
fn c10_gc_skips_protected_queued_run() -> Result<()> {
    let env = Env::new()?;
    let (db_a, _, task_a, commit_a, rev_a) =
        env.create_verified_run("gc-a", &env.repo, "MAKE_FILE_A", None)?;
    env.cli(
        Some(&db_a),
        &[
            "coord", "enqueue", "--task", &task_a.to_string(), "--expect", &commit_a,
            "--review-revision", &rev_a.to_string(), "--no-daemon",
        ],
    )?;

    let gc = env.cli(None, &["gc", "--run", db_a.to_str().unwrap()])?;
    let skipped = gc["skipped_active_runs"].as_array().unwrap();
    assert!(
        skipped
            .iter()
            .any(|p| Path::new(p.as_str().unwrap()) == db_a.canonicalize().unwrap()),
        "queued run must be skipped by gc: {gc}"
    );
    Ok(())
}

/// C14: Run A locks `tests/contract/auth.rs` and lands (`M1`).
/// Same-batch parallel Run B (base `M0`) modifying that path is rejected with `contract_path_violation`.
/// New Run C (base `M1`) modifying that path is allowed and lands cleanly.
#[test]
fn c14_same_batch_landed_contract_protects_old_run_but_allows_new_run() -> Result<()> {
    let env = Env::new()?;
    let (db_a, _, task_a, commit_a, rev_a) = env.create_verified_run(
        "contract-a",
        &env.repo,
        "TOUCH_CONTRACT_OK",
        Some(&["tests/contract/auth.rs"]),
    )?;
    // Old parallel Run B starts on M0 (before A lands) and also touches tests/contract/auth.rs
    let (db_b, _, task_b, commit_b, rev_b) = env.create_verified_run(
        "contract-b",
        &env.repo,
        "TOUCH_CONTRACT_OK", // Same edit on M0 -> clean cherry-pick onto M1? Wait: make B touch another file OR edit auth.rs cleanly!
        None,
    )?;
    let _ = (db_b, task_b, commit_b, rev_b);

    // Let's create Run B cleanly touching tests/contract/new_contract.rs with glob `tests/contract/**`!
    let (db_a2, _, task_a2, commit_a2, rev_a2) = env.create_verified_run(
        "contract-a2",
        &env.repo,
        "MAKE_FILE_A",
        Some(&["tests/contract/**"]),
    )?;
    let (db_b2, _, task_b2, commit_b2, rev_b2) = env.create_verified_run(
        "contract-b2",
        &env.repo,
        "TOUCH_CONTRACT_CLASH",
        None,
    )?;

    // Cancel unused earlier runs from status noise and enqueue A2 then B2.
    let _ = (db_a, task_a, commit_a, rev_a);
    env.cli(
        Some(&db_a2),
        &[
            "coord", "enqueue", "--task", &task_a2.to_string(), "--expect", &commit_a2,
            "--review-revision", &rev_a2.to_string(), "--no-daemon",
        ],
    )?;
    let eb = env.cli(
        Some(&db_b2),
        &[
            "coord", "enqueue", "--task", &task_b2.to_string(), "--expect", &commit_b2,
            "--review-revision", &rev_b2.to_string(), "--no-daemon",
        ],
    )?;
    let entry_b = eb["entry_id"].as_i64().unwrap();

    for _ in 0..6 {
        env.cli(
            None,
            &["coord", "tick", "--project", env.repo.to_str().unwrap(), "--no-start"],
        )?;
    }
    let q = env.cli(
        None,
        &["coord", "queue", "--project", env.repo.to_str().unwrap(), "--all"],
    )?;
    let b_state = q["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["entry_id"] == entry_b)
        .unwrap();
    assert_eq!(b_state["state"], "failed", "{b_state}");
    assert!(
        b_state["last_error"]
            .as_str()
            .unwrap_or("")
            .contains("contract_path_violation"),
        "{b_state}"
    );

    // Now start Run C AFTER A2 has landed (its base includes A2's delivered commit M1).
    let (db_c, _, task_c, commit_c, rev_c) = env.create_verified_run(
        "contract-c",
        &env.repo,
        "TOUCH_CONTRACT_NEW",
        None,
    )?;
    let ec = env.cli(
        Some(&db_c),
        &[
            "coord", "enqueue", "--task", &task_c.to_string(), "--expect", &commit_c,
            "--review-revision", &rev_c.to_string(), "--no-daemon",
        ],
    )?;
    let entry_c = ec["entry_id"].as_i64().unwrap();
    // Cancel failed B2 so C becomes head on main.
    env.cli(
        None,
        &[
            "coord", "cancel-delivery", "--project", env.repo.to_str().unwrap(),
            "--entry", &entry_b.to_string(),
        ],
    )?;
    for _ in 0..4 {
        env.cli(
            None,
            &["coord", "tick", "--project", env.repo.to_str().unwrap(), "--no-start"],
        )?;
    }
    let q2 = env.cli(
        None,
        &["coord", "queue", "--project", env.repo.to_str().unwrap(), "--all"],
    )?;
    let c_state = q2["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["entry_id"] == entry_c)
        .unwrap();
    assert_eq!(c_state["state"], "delivered", "{c_state}");
    assert!(fs::read_to_string(env.repo.join("tests/contract/auth.rs"))?.contains("AUTH_V: u32 = 3"));
    Ok(())
}

/// C15 + C16 + C17 + C18 + C19: Active Project Board (`coord brief`), Tier 1 admission triage,
/// `defer_after` wake-up re-grounding on latest HEAD, `conflict_wait` vs `functional_dep` abort handling,
/// reservation barrier + `max_concurrent_runs`, and `dispatching` crash recovery.
#[test]
fn c15_c16_c17_c18_c19_ticket_intake_brief_wakeup_and_crash_recovery() -> Result<()> {
    let env = Env::new()?;
    // Set max_concurrent_runs = 2.
    env.cli(
        None,
        &[
            "coord", "config", "--project", env.repo.to_str().unwrap(),
            "--max-concurrent-runs", "2",
        ],
    )?;

    // Run A finishes touching api.rs (unlanded).
    let (db_a, uuid_a, task_a, commit_a, rev_a) =
        env.create_verified_run("run-api", &env.repo, "TOUCH_API_RS", None)?;
    // Refresh radar so observed paths for Run A are persisted.
    env.cli(
        None,
        &["coord", "collisions", "--project", env.repo.to_str().unwrap()],
    )?;

    // C15: `coord brief` is bounded <= 8 KiB and lists unlanded Run A; `--dry-run` has zero side effects.
    let brief = env.cli(
        None,
        &["coord", "brief", "--project", env.repo.to_str().unwrap()],
    )?;
    assert!(brief["markdown"].as_str().unwrap().len() <= 8192);
    assert_eq!(brief["unlanded_runs"].as_array().unwrap().len(), 1);

    let dry = env.cli(
        None,
        &[
            "ticket", "submit", "--project", env.repo.to_str().unwrap(),
            "--title", "Extend API",
            "--expected-path", "api.rs",
            "--dry-run",
            "Add endpoint to api.rs",
        ],
    )?;
    assert_eq!(dry["dry_run"], true);
    assert_eq!(dry["decision"], "defer_after");
    let tickets_after_dry = env.cli(
        None,
        &["ticket", "list", "--project", env.repo.to_str().unwrap(), "--all"],
    )?;
    assert!(tickets_after_dry["tickets"].as_array().unwrap().is_empty());

    // C16: Submit real Ticket B overlapping api.rs -> queued_waiting on Run A (conflict_wait, delivered).
    let sub_b = env.cli(
        None,
        &[
            "ticket", "submit", "--project", env.repo.to_str().unwrap(),
            "--title", "Extend API",
            "--expected-path", "api.rs",
            "--expected-path", "extra.rs",
            "--no-start",
            "Add endpoint to api.rs",
        ],
    )?;
    assert_eq!(sub_b["decision"], "defer_after");
    assert_eq!(sub_b["ticket"]["state"], "queued_waiting");
    let tid_b = sub_b["ticket"]["ticket_id"].as_i64().unwrap();

    // C18 Reservation Barrier: Ticket C doesn't touch api.rs, only touches extra.rs (overlapping waiting Ticket B)
    // -> MUST queue behind Ticket B instead of starving it!
    let sub_c = env.cli(
        None,
        &[
            "ticket", "submit", "--project", env.repo.to_str().unwrap(),
            "--title", "Touch extra",
            "--expected-path", "extra.rs",
            "--no-start",
            "Update extra.rs",
        ],
    )?;
    assert_eq!(sub_c["decision"], "defer_after");
    assert_eq!(sub_c["ticket"]["state"], "queued_waiting");
    assert_eq!(sub_c["ticket"]["deps"][0]["depends_on_kind"], "ticket");
    assert_eq!(sub_c["ticket"]["deps"][0]["depends_on_id"], tid_b.to_string());

    // Land Run A via delivery queue -> advances main to M1 -> wakes Ticket B on latest M1!
    env.cli(
        Some(&db_a),
        &[
            "coord", "enqueue", "--task", &task_a.to_string(), "--expect", &commit_a,
            "--review-revision", &rev_a.to_string(), "--no-daemon",
        ],
    )?;
    for _ in 0..4 {
        env.cli(
            None,
            &["coord", "tick", "--project", env.repo.to_str().unwrap(), "--no-start"],
        )?;
    }
    let m1 = git(&env.repo, &["rev-parse", "HEAD"])?;
    let show_b = env.cli(
        None,
        &["ticket", "show", "--project", env.repo.to_str().unwrap(), &tid_b.to_string()],
    )?;
    assert_eq!(show_b["state"], "dispatched", "{show_b}");
    let run_b_uuid = show_b["bound_run_uuid"].as_str().unwrap();

    // Verify Run B's pinned base is M1 and its planner instruction contains Predecessor Landing Summary!
    let st = env.cli(
        None,
        &["coord", "status", "--project", env.repo.to_str().unwrap()],
    )?;
    let run_b_rec = st["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["run_uuid"] == run_b_uuid)
        .unwrap();
    assert_eq!(run_b_rec["base_oid"], m1);
    let run_b_db = PathBuf::from(run_b_rec["db_path"].as_str().unwrap());
    let tasks_b = env.cli(Some(&run_b_db), &["status"])?;
    let plan_instr = tasks_b.as_array().unwrap()[0]["instruction"].as_str().unwrap();
    assert!(
        plan_instr.contains("Predecessor landing summary"),
        "expected predecessor summary in woken run instruction: {plan_instr}"
    );
    assert!(plan_instr.contains(&uuid_a[..12]));

    // C17: Create Ticket W (`conflict_wait`) and Ticket F (`functional_dep`) on Run B; cancel Run B ->
    // W auto-releases & dispatches while F moves to `blocked_dep_failed`!
    let sub_w = env.cli(
        None,
        &[
            "ticket", "submit", "--project", env.repo.to_str().unwrap(),
            "--title", "Conflict wait child",
            "--depends-on", &format!("run:{run_b_uuid}"),
            "--dep-reason", "conflict_wait",
            "--no-start",
            "Independent change after B",
        ],
    )?;
    let sub_f = env.cli(
        None,
        &[
            "ticket", "submit", "--project", env.repo.to_str().unwrap(),
            "--title", "Functional dep child",
            "--depends-on", &format!("run:{run_b_uuid}"),
            "--dep-reason", "functional_dep",
            "--no-start",
            "Requires B output",
        ],
    )?;
    let tid_w = sub_w["ticket"]["ticket_id"].as_i64().unwrap();
    let tid_f = sub_f["ticket"]["ticket_id"].as_i64().unwrap();

    env.cli(Some(&run_b_db), &["cancel"])?;
    env.cli(
        None,
        &["coord", "tick", "--project", env.repo.to_str().unwrap(), "--no-start"],
    )?;

    let show_w = env.cli(
        None,
        &["ticket", "show", "--project", env.repo.to_str().unwrap(), &tid_w.to_string()],
    )?;
    let show_f = env.cli(
        None,
        &["ticket", "show", "--project", env.repo.to_str().unwrap(), &tid_f.to_string()],
    )?;
    assert_eq!(show_w["state"], "dispatched", "{show_w}");
    assert_eq!(show_f["state"], "blocked_dep_failed", "{show_f}");

    // Ticket C (whose conflict_wait dep on Ticket B was rebound to Run B) was ALSO released & dispatched on abort!
    let tid_c = sub_c["ticket"]["ticket_id"].as_i64().unwrap();
    let show_c_auto = env.cli(
        None,
        &["ticket", "show", "--project", env.repo.to_str().unwrap(), &tid_c.to_string()],
    )?;
    assert_eq!(show_c_auto["state"], "dispatched", "{show_c_auto}");

    // C18 capacity limit + C19 dispatching crash recovery:
    // Currently 2 active runs (W and C) == max_concurrent_runs (2), so new Ticket D enters `queued_capacity`.
    let sub_d = env.cli(
        None,
        &[
            "ticket", "submit", "--project", env.repo.to_str().unwrap(),
            "--title", "Capacity queued ticket",
            "--expected-path", "isolated.rs",
            "--no-start",
            "Create isolated.rs",
        ],
    )?;
    assert_eq!(sub_d["ticket"]["state"], "queued_capacity", "{sub_d}");
    let tid_d = sub_d["ticket"]["ticket_id"].as_i64().unwrap();

    // Simulate a `dispatching` crash where no run was created yet -> `coord tick` rolls back to `queued_capacity`.
    let mut store = CoordStore::open_existing(&env.coord_dir()?)?.unwrap();
    store.mark_ticket_dispatching(tid_d)?;
    drop(store);
    env.cli(
        None,
        &["coord", "tick", "--project", env.repo.to_str().unwrap(), "--no-start"],
    )?;
    let show_d = env.cli(
        None,
        &["ticket", "show", "--project", env.repo.to_str().unwrap(), &tid_d.to_string()],
    )?;
    assert_eq!(
        show_d["state"], "queued_capacity",
        "stuck dispatching ticket without run must roll back cleanly: {show_d}"
    );
    Ok(())
}

/// C21: `qiao pipeline` auto-registers by default; `--no-coord` opts out completely.
#[test]
fn c21_auto_registration_and_no_coord_opt_out() -> Result<()> {
    let env = Env::new()?;
    let pfile = env.root.join("p.json");
    fs::write(
        &pfile,
        serde_json::to_vec(&json!({
            "nodes": [{"id": "code", "agent": "codex", "role": "code", "instruction": "MAKE_FILE_A"}]
        }))?,
    )?;

    let db_default = env.root.join("default-reg.sqlite");
    env.cli(
        Some(&db_default),
        &[
            "pipeline",
            "--file",
            pfile.to_str().unwrap(),
            "--project",
            env.repo.to_str().unwrap(),
            "Default registered run",
        ],
    )?;

    let db_optout = env.root.join("optout-reg.sqlite");
    env.cli(
        Some(&db_optout),
        &[
            "pipeline",
            "--no-coord",
            "--file",
            pfile.to_str().unwrap(),
            "--project",
            env.repo.to_str().unwrap(),
            "Opted out run",
        ],
    )?;

    let st = env.cli(
        None,
        &["coord", "status", "--project", env.repo.to_str().unwrap()],
    )?;
    let runs = st["runs"].as_array().unwrap();
    assert_eq!(runs.len(), 1, "only the non-opted-out run should register: {st}");
    assert_eq!(
        Path::new(runs[0]["db_path"].as_str().unwrap()),
        db_default.canonicalize()?
    );

    // Also test IPC `coord_status` & `coord_brief`.
    let ipc_brief = env.api(&db_default, json!({"op": "coord_brief", "project": env.repo}))?;
    assert_eq!(ipc_brief["active_runs"].as_array().unwrap().len(), 1);
    Ok(())
}

/// C11 + Planner Context Injection:
/// Cross-run AI conflict mediation (`qiao coord resolve --agent codex`) resolves a real conflict,
/// verifies checks, attaches `remerge-diff`, and ALWAYS stops at `needs_reapproval` even when
/// `approval_policy = auto_on_clean_replay`. Also verifies Planner auto-receives concurrent context.
#[test]
fn c11_ai_conflict_mediation_forces_reapproval_and_planner_context_injected() -> Result<()> {
    let env = Env::new()?;
    let (db_a, _run_a, task_a, sha_a, rev_a) =
        env.create_verified_run("run-a", &env.repo, "EDIT_FN_A", None)?;
    let (db_b, _run_b, task_b, sha_b, rev_b) =
        env.create_verified_run("run-b", &env.repo, "CONFLICT_FN_A", None)?;

    // Verify Run B's root task automatically received Project Coordination Context mentioning Run A!
    let snap_b = env.api(&db_b, json!({"op": "snapshot"}))?;
    let instr_b = snap_b["tasks"][0]["instruction"].as_str().unwrap_or("");
    assert!(
        instr_b.contains("Project Coordination Context")
            && instr_b.contains("Current concurrent work"),
        "expected Run B to auto-receive Project Coordination Context: {instr_b}"
    );

    // Enqueue A and B under default `auto_on_clean_replay`.
    env.cli(
        Some(&db_a),
        &[
            "coord", "enqueue", "--task", &task_a.to_string(), "--expect", &sha_a,
            "--review-revision", &rev_a.to_string(), "--no-daemon",
        ],
    )?;
    let enq_b = env.cli(
        Some(&db_b),
        &[
            "coord", "enqueue", "--task", &task_b.to_string(), "--expect", &sha_b,
            "--review-revision", &rev_b.to_string(), "--no-daemon",
        ],
    )?;
    assert_eq!(enq_b["approval_policy"], "auto_on_clean_replay");
    let entry_b = enq_b["entry_id"].as_i64().unwrap();

    // Tick 1 & 2: land A; Tick 3: B replays and hits real conflict -> `conflicted`.
    for _ in 0..3 {
        env.cli(None, &["coord", "tick", "--project", env.repo.to_str().unwrap(), "--no-start"])?;
    }
    let q = env.cli(None, &["coord", "queue", "--project", env.repo.to_str().unwrap(), "--all"])?;
    let eb = q["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["entry_id"] == entry_b)
        .unwrap();
    assert_eq!(eb["state"], "conflicted", "{eb}");

    let tip_after_a = git(&env.repo, &["rev-parse", "main"])?;

    // Invoke AI conflict mediation via `qiao coord resolve --agent codex`.
    let mediated = env.cli(
        None,
        &[
            "coord", "resolve", "--project", env.repo.to_str().unwrap(),
            "--entry", &entry_b.to_string(), "--agent", "codex",
        ],
    )?;
    assert_eq!(mediated["state"], "needs_reapproval", "{mediated}");
    let attempt = mediated["attempts"].as_array().unwrap().last().unwrap();
    assert_eq!(attempt["replay_kind"], "ai_mediated", "{attempt}");
    assert_eq!(attempt["resolver_agent"], "codex", "{attempt}");
    assert_eq!(attempt["check_status"], "passed", "{attempt}");
    assert!(
        attempt["remerge_diff_excerpt"]
            .as_str()
            .is_some_and(|d| d.contains("let x = 1099;")),
        "expected remerge-diff excerpt with mediated line: {attempt}"
    );

    // Tick MUST NOT auto-land an AI-mediated entry before human re-approval!
    env.cli(None, &["coord", "tick", "--project", env.repo.to_str().unwrap(), "--no-start"])?;
    assert_eq!(
        git(&env.repo, &["rev-parse", "main"])?,
        tip_after_a,
        "AI-mediated entry must never auto-land without re-approval"
    );

    // Human re-approves -> next tick atomically lands B!
    let att_num = attempt["attempt"].as_u64().unwrap();
    let cand_oid = attempt["candidate_oid"].as_str().unwrap();
    env.cli(
        None,
        &[
            "coord", "reapprove", "--project", env.repo.to_str().unwrap(),
            "--entry", &entry_b.to_string(), "--attempt", &att_num.to_string(),
            "--expect", cand_oid, "--no-daemon",
        ],
    )?;
    env.cli(None, &["coord", "tick", "--project", env.repo.to_str().unwrap(), "--no-start"])?;

    assert!(
        fs::read_to_string(env.repo.join("lib.rs"))?.contains("let x = 1099;"),
        "main should contain AI-mediated resolution after human reapproval"
    );
    Ok(())
}

/// C12: Modifying outside `allowed_write_paths` retains worktree & captured commit and blocks integration;
/// `qiao coord expand-scope` promotes the task directly to `completed` and integration finishes WITHOUT re-running coding.
#[test]
fn c12_allowed_write_paths_violation_and_expand_scope_without_rerun() -> Result<()> {
    let env = Env::new()?;
    let call_log = env.root.join("codex-calls.log");
    let pfile = env.root.join("scoped.json");
    fs::write(
        &pfile,
        serde_json::to_vec(&json!({
            "nodes": [
                {
                    "id": "edit",
                    "agent": "codex",
                    "role": "code",
                    "instruction": "SCOPE_VIOLATION_EDIT",
                    "expected_write_paths": ["src/allowed.txt"],
                    "allowed_write_paths": ["src/allowed.txt"]
                },
                {
                    "id": "integrate",
                    "agent": "integrator",
                    "instruction": "verify",
                    "needs": ["edit"]
                }
            ]
        }))?,
    )?;

    let db = env.root.join("scoped.sqlite");
    let work = env.root.join("scoped-work");
    let ids = env.cli(
        Some(&db),
        &[
            "pipeline", "--file", pfile.to_str().unwrap(),
            "--project", env.repo.to_str().unwrap(),
            "Scoped edit",
        ],
    )?;
    let edit_id = ids["edit"].as_i64().unwrap();
    let int_id = ids["integrate"].as_i64().unwrap();

    // First drive fails on `write_scope_violation` and blocks integrator.
    let first_drive = env
        .cmd(Some(&db))
        .env("QIAO_TEST_CALL_LOG", &call_log)
        .args([
            "drive", "--project", env.repo.to_str().unwrap(),
            "--work-dir", work.to_str().unwrap(),
            "--", "true",
        ])
        .output()?;
    assert!(
        !first_drive.status.success(),
        "drive must fail when coding modifies out-of-scope file"
    );
    let snap1 = env.api(&db, json!({"op": "snapshot"}))?;
    let edit_task = snap1["tasks"].as_array().unwrap().iter().find(|t| t["id"] == edit_id).unwrap();
    let int_task = snap1["tasks"].as_array().unwrap().iter().find(|t| t["id"] == int_id).unwrap();
    assert_eq!(edit_task["status"], "failed", "{edit_task}");
    assert!(
        edit_task["result"]
            .as_str()
            .is_some_and(|r| r.contains("write_scope_violation") && r.contains("src/extra.txt")),
        "expected write_scope_violation naming src/extra.txt: {edit_task}"
    );
    assert_eq!(int_task["status"], "blocked", "integrator must stay blocked: {int_task}");
    assert_eq!(
        fs::read_to_string(&call_log)?.lines().count(),
        1,
        "codex should have run once"
    );

    // Operator approves expanding scope to include `src/extra.txt` -> coding completes immediately!
    let expanded = env.cli(
        Some(&db),
        &[
            "coord", "expand-scope", "--task", &edit_id.to_string(),
            "--path", "src/extra.txt",
        ],
    )?;
    assert_eq!(expanded["status"], "completed", "{expanded}");
    assert!(
        expanded["expanded_paths"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p == "src/extra.txt")
    );

    // Second drive integrates directly WITHOUT re-invoking codex!
    stdout(
        env.cmd(Some(&db))
            .env("QIAO_TEST_CALL_LOG", &call_log)
            .args([
                "drive", "--project", env.repo.to_str().unwrap(),
                "--work-dir", work.to_str().unwrap(),
                "--", "true",
            ])
            .output()?,
    )?;
    let snap2 = env.api(&db, json!({"op": "snapshot"}))?;
    assert_eq!(snap2["status"], "completed", "{snap2}");
    assert_eq!(
        fs::read_to_string(&call_log)?.lines().count(),
        1,
        "expand-scope must NOT re-run the coding agent"
    );
    Ok(())
}

/// C13: Two runs in the same `alternative` group suppress radar alerts (`intentional` / `info`),
/// cannot both be enqueued/landed in the delivery queue, and landing one supersedes its peer.
#[test]
fn c13_alternative_group_suppresses_radar_and_blocks_dual_delivery() -> Result<()> {
    let env = Env::new()?;
    let make_alt_run = |name: &str, marker: &str| -> Result<(PathBuf, String, i64, String, i64)> {
        let db = env.root.join(format!("{name}.sqlite"));
        let work = env.root.join(format!("{name}-work"));
        let pfile = env.root.join(format!("{name}.json"));
        fs::write(
            &pfile,
            serde_json::to_vec(&json!({
                "nodes": [
                    {"id": "code", "agent": "codex", "role": "code", "instruction": marker},
                    {"id": "integrate", "agent": "integrator", "instruction": "verify", "needs": ["code"]}
                ]
            }))?,
        )?;
        let ids = env.cli(
            Some(&db),
            &[
                "pipeline",
                "--relation", "alternative",
                "--alternative-group", "auth-rewrite",
                "--file", pfile.to_str().unwrap(),
                "--project", env.repo.to_str().unwrap(),
                name,
            ],
        )?;
        stdout(
            env.cmd(Some(&db))
                .args([
                    "drive", "--project", env.repo.to_str().unwrap(),
                    "--work-dir", work.to_str().unwrap(),
                    "--", "true",
                ])
                .output()?,
        )?;
        let int_id = ids["integrate"].as_i64().unwrap();
        let rev = env.cli(Some(&db), &["review", &int_id.to_string()])?;
        let run_uuid = qiao_core::Inbox::open_read_only(&db)?
            .run_uuid()?
            .context("missing run_uuid")?;
        Ok((
            db,
            run_uuid,
            int_id,
            rev["commit"].as_str().unwrap().to_owned(),
            rev["review_revision"].as_i64().unwrap(),
        ))
    };

    let (db_a, _run_a, task_a, sha_a, rev_a) = make_alt_run("alt-a", "EDIT_FN_A")?;
    let (db_b, run_b, task_b, sha_b, rev_b) = make_alt_run("alt-b", "CONFLICT_FN_A")?;

    // Radar must classify same-group alternative overlap as intentional/info (zero open alerts!).
    let radar = env.cli(None, &["coord", "collisions", "--project", env.repo.to_str().unwrap()])?;
    let cols = radar["collisions"].as_array().unwrap();
    assert!(!cols.is_empty(), "expected lib.rs overlap record: {radar}");
    assert_eq!(cols[0]["state"], "intentional", "{radar}");
    assert_eq!(cols[0]["severity"], "info", "{radar}");

    let status_before = env.cli(None, &["coord", "status", "--project", env.repo.to_str().unwrap()])?;
    assert_eq!(status_before["open_collisions"], 0, "{status_before}");
    assert_eq!(status_before["high_collisions"], 0, "{status_before}");

    // Enqueue A succeeds; enqueuing B in the same alternative_group MUST be rejected!
    env.cli(
        Some(&db_a),
        &[
            "coord", "enqueue", "--task", &task_a.to_string(), "--expect", &sha_a,
            "--review-revision", &rev_a.to_string(), "--no-daemon",
        ],
    )?;
    let enq_b = env
        .cmd(Some(&db_b))
        .args([
            "coord", "enqueue", "--task", &task_b.to_string(), "--expect", &sha_b,
            "--review-revision", &rev_b.to_string(), "--no-daemon",
        ])
        .output()?;
    assert!(
        !enq_b.status.success(),
        "second alternative run in same group must be rejected from delivery queue"
    );
    assert!(
        String::from_utf8_lossy(&enq_b.stderr).contains("alternative"),
        "expected alternative group error: {}",
        String::from_utf8_lossy(&enq_b.stderr)
    );

    // Deliver A -> B is automatically marked `superseded` (and leaves the active run list).
    env.cli(None, &["coord", "tick", "--project", env.repo.to_str().unwrap(), "--no-start"])?;
    env.cli(None, &["coord", "tick", "--project", env.repo.to_str().unwrap(), "--no-start"])?;
    let status_after = env.cli(None, &["coord", "status", "--project", env.repo.to_str().unwrap()])?;
    assert_eq!(status_after["runs"].as_array().unwrap().len(), 0, "{status_after}");
    let store = CoordStore::open_existing(&env.coord_dir()?)?.unwrap();
    let peer = store.get_run(&run_b)?.context("missing alternative peer run")?;
    assert_eq!(peer.run_status, "superseded");
    Ok(())
}

/// C20: Tier 2 AI triage intercepts a vague natural-language ticket (no `--expected-path`)
/// and safely falls back to deterministic Tier 1 rules when offline or when the AI agent fails.
#[test]
fn c20_tier2_ai_triage_and_safe_offline_fallback() -> Result<()> {
    let env = Env::new()?;
    // Create an active/unlanded Run A modifying `api.rs`.
    let (_db_a, _run_a, _, _, _) =
        env.create_verified_run("run-api", &env.repo, "TOUCH_API_RS", None)?;
    env.cli(None, &["coord", "collisions", "--project", env.repo.to_str().unwrap()])?;

    // Part A: Tier 2 AI triage active on a vague ticket with NO file paths!
    let ai_out = stdout(
        env.cmd(None)
            .env("QIAO_COORD_TRIAGE_AGENT", "codex")
            .args([
                "ticket", "submit", "--project", env.repo.to_str().unwrap(),
                "--title", "Improve login session expiry",
                "--triage", "auto",
                "--no-start",
                "Tighten user session timeout behavior across login endpoints",
            ])
            .output()?,
    )?;
    let ai_resp: Value = serde_json::from_str(&ai_out)?;
    assert_eq!(ai_resp["triage_tier"], "ai", "{ai_resp}");
    assert_eq!(ai_resp["decision"], "hold_for_triage", "{ai_resp}");
    assert_eq!(ai_resp["ticket"]["state"], "needs_triage", "{ai_resp}");
    assert!(
        ai_resp["ticket"]["predicted_expected_paths"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p == "api.rs"),
        "expected Tier 2 AI predicted path api.rs: {ai_resp}"
    );

    // Part B1: Offline mode safely degrades to Tier 1 rules without failing ticket submission.
    let offline_out = stdout(
        env.cmd(None)
            .env("QIAO_COORD_TRIAGE_OFFLINE", "1")
            .args([
                "ticket", "submit", "--project", env.repo.to_str().unwrap(),
                "--title", "Offline vague ticket",
                "--triage", "auto",
                "--dry-run",
                "Adjust background retry jitter",
            ])
            .output()?,
    )?;
    let offline_resp: Value = serde_json::from_str(&offline_out)?;
    assert_eq!(offline_resp["triage_tier"], "rules", "{offline_resp}");
    assert_eq!(
        offline_resp["evidence"]["ai_fallback_reason"], "offline_mode",
        "{offline_resp}"
    );

    // Part B2: Failing AI agent also safely degrades to Tier 1 rules without blocking intake.
    let fail_out = stdout(
        env.cmd(None)
            .env("QIAO_COORD_TRIAGE_AGENT", "codex")
            .env("QIAO_TEST_TRIAGE_FAIL", "1")
            .args([
                "ticket", "submit", "--project", env.repo.to_str().unwrap(),
                "--title", "Failing AI fallback ticket",
                "--triage", "auto",
                "--dry-run",
                "Refine telemetry headers",
            ])
            .output()?,
    )?;
    let fail_resp: Value = serde_json::from_str(&fail_out)?;
    assert_eq!(fail_resp["triage_tier"], "rules", "{fail_resp}");
    assert!(
        fail_resp["evidence"]["ai_fallback_reason"]
            .as_str()
            .is_some_and(|s| !s.is_empty()),
        "expected ai_fallback_reason on agent error: {fail_resp}"
    );
    Ok(())
}

/// Phase 3 (L4-B): Combined pre-merge verification catches an interface/semantic mismatch
/// across disjoint files where L4-A `git merge-tree` is completely clean, persists logs outside
/// the repo, raises a `l4_verify` / `critical` / `blocked` collision, caches results by key,
/// and automatically resolves the collision once the mismatch is fixed.
#[test]
fn p3_l4b_verified_premerge_catches_interface_conflict_and_caches_result() -> Result<()> {
    let env = Env::new()?;
    let (_db_a, run_a, _, _, _) =
        env.create_verified_run("l4b-a", &env.repo, "L4B_TIMEOUT_MS", None)?;
    let (db_b, run_b, verify_b, _, _) =
        env.create_verified_run("l4b-b", &env.repo, "L4B_CALLER_SECS", None)?;

    let count_file = env.root.join("l4b-check-count.log");
    // Disjoint unit/interface contract check: passes individually, fails when combined with ms vs secs!
    let check_script = format!(
        "echo run >> '{}' && (test ! -f timeout.txt || test ! -f caller.txt || (grep -q ms timeout.txt && grep -q expects_ms caller.txt))",
        count_file.display()
    );

    // 1. First L4-B preview: merge-tree is CLEAN, yet combined verification FAILS!
    let preview1 = env.cli(
        None,
        &[
            "coord", "preview",
            "--project", env.repo.to_str().unwrap(),
            "--run", &run_a,
            "--run", &run_b,
            "--verify",
            "--check", &check_script,
        ],
    )?;
    assert_eq!(preview1["merge_status"], "clean", "{preview1}");
    assert_eq!(preview1["verify_status"], "failed", "{preview1}");
    assert!(
        preview1["verify_error"].as_str().is_some_and(|s| !s.is_empty()),
        "expected verify_error: {preview1}"
    );
    let log_path = PathBuf::from(
        preview1["verify_log_path"]
            .as_str()
            .context("missing verify_log_path")?,
    );
    assert!(log_path.is_file(), "persisted verify log must exist at {}", log_path.display());
    assert!(
        !log_path.starts_with(&env.repo),
        "verify log must live outside target repo"
    );
    assert_eq!(fs::read_to_string(&count_file)?.lines().count(), 1);

    // 2. Radar/collisions must surface the `l4_verify` / `critical` / `blocked` collision
    //    (and preserve it even across a fresh L1/L2/L4-A radar scan!).
    let cols = env.cli(None, &["coord", "collisions", "--project", env.repo.to_str().unwrap()])?;
    let l4_col = cols["collisions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["detection_level"] == "l4_verify")
        .context("expected l4_verify collision in radar")?;
    assert_eq!(l4_col["severity"], "critical", "{l4_col}");
    assert_eq!(l4_col["state"], "blocked", "{l4_col}");
    assert_eq!(l4_col["merge_tree_conflict"], false, "{l4_col}");

    // 3. Repeat identical preview -> cache hit (check script does NOT re-execute!).
    let preview2 = env.cli(
        None,
        &[
            "coord", "preview",
            "--project", env.repo.to_str().unwrap(),
            "--run", &run_a,
            "--run", &run_b,
            "--verify",
            "--check", &check_script,
        ],
    )?;
    assert_eq!(preview2["verify_status"], "failed", "{preview2}");
    assert_eq!(
        fs::read_to_string(&count_file)?.lines().count(),
        1,
        "cached L4-B preview must not re-run checks"
    );

    // 4. Fix Run B via `revise` + `drive` so caller expects ms -> L4-B passes & resolves collision!
    let snap_b = env.api(&db_b, json!({"op": "snapshot"}))?;
    let code_b = snap_b["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["agent"] == "codex")
        .unwrap()["id"]
        .as_i64()
        .unwrap();
    let _ = env.cli(
        Some(&db_b),
        &[
            "revise",
            &code_b.to_string(),
            "--expected-attempt", "1",
            "FIX_TO_MS",
        ],
    )?;
    let _ = env.cli(
        Some(&db_b),
        &[
            "drive",
            "--project", env.repo.to_str().unwrap(),
            "--work-dir", env.root.join("l4b-b-work").to_str().unwrap(),
            "--", "/bin/sh", "-c", "true",
        ],
    )?;
    let _ = env.cli(Some(&db_b), &["review", &verify_b.to_string()])?;

    let preview3 = env.cli(
        None,
        &[
            "coord", "preview",
            "--project", env.repo.to_str().unwrap(),
            "--run", &run_a,
            "--run", &run_b,
            "--verify",
            "--check", &check_script,
        ],
    )?;
    assert_eq!(preview3["merge_status"], "clean", "{preview3}");
    assert_eq!(preview3["verify_status"], "passed", "{preview3}");
    assert_eq!(fs::read_to_string(&count_file)?.lines().count(), 2);

    let cols_after = env.cli(None, &["coord", "collisions", "--project", env.repo.to_str().unwrap()])?;
    assert!(
        cols_after["collisions"]
            .as_array()
            .unwrap()
            .iter()
            .all(|c| c["detection_level"] != "l4_verify"),
        "l4_verify collision should be resolved after passing preview: {cols_after}"
    );
    Ok(())
}

/// Phase 3 (Stacking): Ticket woken via `--wake-on candidate` stacks on an unlanded parent
/// candidate commit (`relation_mode = dependent`, `dep_mode = candidate_sha`), automatically
/// flips `stale = true` + emits `run_dep_stale` when the parent revises its candidate, blocks
/// stale delivery queue admission, and clears once `refresh-dep` is executed.
#[test]
fn p3_dependent_candidate_stacking_and_stale_invalidation() -> Result<()> {
    let env = Env::new()?;
    let (db_a, run_a, _verify_a, sha_a1, _rev_a1) =
        env.create_verified_run("stack-parent", &env.repo, "MAKE_FILE_A", None)?;

    // Submit Ticket B with `--depends-on <run_a> --wake-on candidate` -> immediately wakes & stacks on sha_a1!
    let child_pipeline = env.root.join("child-pipeline.json");
    fs::write(
        &child_pipeline,
        serde_json::to_vec(&json!({
            "nodes": [
                {"id": "code", "agent": "codex", "role": "code", "instruction": "Execute MAKE_FILE_B"},
                {"id": "verify", "agent": "integrator", "needs": ["code"], "instruction": "Verify stacked child"}
            ]
        }))?,
    )?;
    let ticket_resp = env.cli(
        None,
        &[
            "ticket", "submit",
            "--project", env.repo.to_str().unwrap(),
            "--title", "Stacked child feature",
            "--depends-on", &run_a,
            "--wake-on", "candidate",
            "--expected-path", "b.txt",
            "--pipeline-file", child_pipeline.to_str().unwrap(),
            "--no-start",
            "Build b.txt on top of parent candidate",
        ],
    )?;
    let run_b = ticket_resp["dispatched_run_uuid"]
        .as_str()
        .context("ticket should wake immediately on parent candidate_oid")?
        .to_owned();
    let db_b = PathBuf::from(
        ticket_resp["dispatched_db_path"]
            .as_str()
            .context("missing dispatched_db_path")?,
    );

    // Verify child run is dependent, pinned directly to sha_a1, and recorded in `run_deps` with stale=false.
    let status1 = env.cli(None, &["coord", "status", "--project", env.repo.to_str().unwrap()])?;
    let child_run = status1["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["run_uuid"] == run_b)
        .context("child run missing from coord status")?;
    assert_eq!(child_run["relation_mode"], "dependent", "{child_run}");
    assert_eq!(child_run["base_oid"], sha_a1, "child must stack directly on parent candidate_oid");
    let dep1 = status1["run_deps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["child_run_uuid"] == run_b && d["parent_run_uuid"] == run_a)
        .context("missing run_deps entry")?;
    assert_eq!(dep1["dep_mode"], "candidate_sha", "{dep1}");
    assert_eq!(dep1["pinned_parent_oid"], sha_a1, "{dep1}");
    assert_eq!(dep1["stale"], false, "{dep1}");

    // Drive stacked child Run B to verified candidate (it inherits `a.txt` from its stacked base!).
    let _ = env.cli(
        Some(&db_b),
        &[
            "drive",
            "--project", env.repo.to_str().unwrap(),
            "--work-dir", env.root.join("child-work").to_str().unwrap(),
            "--", "/bin/sh", "-c", "test -f a.txt && test -f b.txt",
        ],
    )?;
    let snap_b = env.api(&db_b, json!({"op": "snapshot"}))?;
    let verify_b = snap_b["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["agent"] == "integrator")
        .unwrap()["id"]
        .as_i64()
        .unwrap();
    let rev_b = env.cli(Some(&db_b), &["review", &verify_b.to_string()])?;
    let sha_b = rev_b["commit"].as_str().unwrap().to_owned();
    let rev_num_b = rev_b["review_revision"].as_i64().unwrap();

    // Parent Run A now revises and produces a NEW candidate SHA -> child dependency becomes STALE!
    let snap_a = env.api(&db_a, json!({"op": "snapshot"}))?;
    let code_a = snap_a["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["agent"] == "codex")
        .unwrap()["id"]
        .as_i64()
        .unwrap();
    let _ = env.cli(
        Some(&db_a),
        &[
            "revise",
            &code_a.to_string(),
            "--expected-attempt", "1",
            "REVISE_FILE_A_V2",
        ],
    )?;
    let _ = env.cli(
        Some(&db_a),
        &[
            "drive",
            "--project", env.repo.to_str().unwrap(),
            "--work-dir", env.root.join("stack-parent-work").to_str().unwrap(),
            "--", "/bin/sh", "-c", "true",
        ],
    )?;

    // Syncing status must flip child's run_dep to `stale = true` and emit `run_dep_stale`!
    let status2 = env.cli(None, &["coord", "status", "--project", env.repo.to_str().unwrap()])?;
    let parent_after = status2["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["run_uuid"] == run_a)
        .unwrap();
    let sha_a2 = parent_after["candidate_oid"].as_str().unwrap().to_owned();
    assert_ne!(sha_a2, sha_a1, "parent revision must produce a new candidate_oid");
    let dep2 = status2["run_deps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["child_run_uuid"] == run_b && d["parent_run_uuid"] == run_a)
        .unwrap();
    assert_eq!(dep2["stale"], true, "stacked child dep must flip stale=true: {dep2}");

    let events = env.cli(None, &["coord", "events", "--project", env.repo.to_str().unwrap()])?;
    assert!(
        events["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "run_dep_stale" && e["run_uuid"] == run_b),
        "expected run_dep_stale event: {events}"
    );

    // Enqueuing the stale stacked child MUST be rejected with `run_dep_stale`!
    let enq_stale = env
        .cmd(Some(&db_b))
        .args([
            "coord", "enqueue",
            "--task", &verify_b.to_string(),
            "--expect", &sha_b,
            "--review-revision", &rev_num_b.to_string(),
            "--no-daemon",
        ])
        .output()?;
    assert!(!enq_stale.status.success(), "stale child must be rejected from queue");
    assert!(
        String::from_utf8_lossy(&enq_stale.stderr).contains("run_dep_stale"),
        "expected run_dep_stale error: {}",
        String::from_utf8_lossy(&enq_stale.stderr)
    );

    // Running `coord refresh-dep` updates the pin to sha_a2 and clears stale!
    let refreshed = env.cli(
        None,
        &[
            "coord", "refresh-dep",
            "--project", env.repo.to_str().unwrap(),
            "--child", &run_b,
            "--parent", &run_a,
        ],
    )?;
    assert_eq!(refreshed["stale"], false, "{refreshed}");
    assert_eq!(refreshed["pinned_parent_oid"], sha_a2, "{refreshed}");
    Ok(())
}

/// Phase 3 (Layered Auto-Coordination): Native CLI coder (`codex`) receives non-blocking
/// sidecar guidance (`sidecar_advisory` -> `operator_guidance` + `qiao-guidance.md`), while
/// MCP coder (`cursor`) receives a structured request (`mcp_structured` / `pending`), both
/// deduplicated across repeated negotiation passes, and resolvable via `qiao coord respond`.
#[test]
fn p3_layered_auto_coordination_native_sidecar_and_mcp_structured() -> Result<()> {
    let env = Env::new()?;
    let lib = env.root.join("mcp-lib");
    fs::create_dir_all(&lib)?;
    fs::set_permissions(&lib, fs::Permissions::from_mode(0o700))?;

    // Run A: Native CLI coder (`codex`) that holds its claim while modifying `lib.rs`.
    let db_native = env.root.join("native-live.sqlite");
    let p_native = env.root.join("native-live.json");
    fs::write(
        &p_native,
        serde_json::to_vec(&json!({
            "nodes": [
                {"id": "code", "agent": "codex", "role": "code", "instruction": "Execute HOLD_LIB_EDIT"}
            ]
        }))?,
    )?;
    let ids_a = env.cli(
        Some(&db_native),
        &[
            "pipeline", "--file", p_native.to_str().unwrap(),
            "--project", env.repo.to_str().unwrap(),
            "Live native codex run",
        ],
    )?;
    let native_task_id = ids_a["code"].as_i64().unwrap();
    let run_native = qiao_core::Inbox::open_read_only(&db_native)?
        .run_uuid()?
        .unwrap();

    // Run B: MCP coder (`cursor`) inside unified library claiming a task and editing `lib.rs`.
    let run_mcp_dir = lib.join("mcp-run");
    fs::create_dir_all(&run_mcp_dir)?;
    fs::set_permissions(&run_mcp_dir, fs::Permissions::from_mode(0o700))?;
    let db_mcp = run_mcp_dir.join("run.sqlite");
    let p_mcp = env.root.join("mcp-live.json");
    fs::write(
        &p_mcp,
        serde_json::to_vec(&json!({
            "nodes": [
                {"id": "edit", "agent": "cursor", "role": "code", "instruction": "Edit lib.rs over MCP"}
            ]
        }))?,
    )?;
    let ids_b = env.cli(
        Some(&db_mcp),
        &[
            "pipeline", "--file", p_mcp.to_str().unwrap(),
            "--project", env.repo.to_str().unwrap(),
            "Live MCP cursor run",
        ],
    )?;
    let mcp_task_id = ids_b["edit"].as_i64().unwrap();
    let run_mcp = qiao_core::Inbox::open_read_only(&db_mcp)?
        .run_uuid()?
        .unwrap();

    // Claim Run B over real MCP stdio host and edit `lib.rs` line 2 (overlapping with Run A!).
    let mut mcp_cmd = Command::new(env!("CARGO_BIN_EXE_qiao"));
    mcp_cmd
        .env("QIAO_COORD_STATE_DIR", &env.coord_state)
        .env("XDG_CONFIG_HOME", env.root.join("config"))
        .args(["mcp", "--agent", "cursor", "--library"])
        .arg(&lib);
    let mut host = mcp::Host::spawn(&mut mcp_cmd);
    host.initialize("cursor");
    let claimed = host.call(
        "claim_code",
        json!({"run": "mcp-run", "id": mcp_task_id, "attempt": 1}),
    )?;
    let mcp_token = claimed["task"]["token"].as_str().unwrap().to_owned();
    let mcp_wt = PathBuf::from(claimed["worktree"].as_str().unwrap());
    fs::write(
        mcp_wt.join("lib.rs"),
        "fn a() {\n    let x = 777;\n}\n\n\n\n\n\n\nfn b() {\n    let y = 2;\n}\n",
    )?;

    // Spawn Run A (`codex`) in background holding its claim until we release it.
    let ready_file = env.root.join("native.ready");
    let release_file = env.root.join("native.release");
    let mut native_child = env
        .cmd(Some(&db_native))
        .env("QIAO_TEST_READY_FILE", &ready_file)
        .env("QIAO_TEST_RELEASE_FILE", &release_file)
        .args([
            "drive",
            "--project", env.repo.to_str().unwrap(),
            "--work-dir", env.root.join("native-work").to_str().unwrap(),
            "--", "true",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;

    let deadline = Instant::now() + Duration::from_secs(10);
    while !ready_file.exists() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(50));
    }
    ensure!(ready_file.exists(), "fake codex did not signal ready in time");

    // Run radar + layered negotiation!
    let cols = env.cli(None, &["coord", "collisions", "--project", env.repo.to_str().unwrap()])?;
    assert!(
        cols["collisions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["scope"] == "cross_run" && c["path"] == "lib.rs"),
        "expected cross-run collision on lib.rs: {cols}"
    );

    let negotiated = env.cli(None, &["coord", "negotiate", "--project", env.repo.to_str().unwrap()])?;
    let reqs = negotiated.as_array().unwrap();
    let native_req = reqs
        .iter()
        .find(|r| r["target_run_uuid"] == run_native)
        .context("expected sidecar_advisory request for native codex")?;
    assert_eq!(native_req["delivery_mode"], "sidecar_advisory", "{native_req}");
    assert_eq!(native_req["status"], "delivered", "{native_req}");

    let mcp_req = reqs
        .iter()
        .find(|r| r["target_run_uuid"] == run_mcp)
        .context("expected mcp_structured request for cursor")?;
    assert_eq!(mcp_req["delivery_mode"], "mcp_structured", "{mcp_req}");
    assert_eq!(mcp_req["status"], "pending", "{mcp_req}");
    let mcp_req_id = mcp_req["request_id"].as_str().unwrap().to_owned();

    // Verify native task received operator guidance in its inbox!
    let guidance = env.api(&db_native, json!({"op": "guidance", "task": native_task_id}))?;
    assert!(
        guidance
            .as_array()
            .unwrap()
            .iter()
            .any(|g| g["content"]
                .as_str()
                .is_some_and(|c| c.contains("Qiao Project Coordination Advisory") && c.contains("lib.rs"))),
        "expected coordination advisory in native task guidance: {guidance}"
    );

    // Repeat negotiate -> deduplicated (no duplicate requests emitted!).
    let second = env.cli(None, &["coord", "negotiate", "--project", env.repo.to_str().unwrap()])?;
    assert_eq!(second.as_array().unwrap().len(), 0, "negotiate must deduplicate: {second}");

    // Verify MCP `code_status` surfaces `pending_coordination_requests`!
    let status_mcp = host.call(
        "code_status",
        json!({
            "run": "mcp-run",
            "id": mcp_task_id,
            "attempt": 1,
            "token": mcp_token
        }),
    )?;
    let pending_reqs = status_mcp["pending_coordination_requests"]
        .as_array()
        .context("expected pending_coordination_requests in code_status")?;
    assert!(
        pending_reqs.iter().any(|r| r["request_id"] == mcp_req_id),
        "expected mcp_req_id in code_status: {status_mcp}"
    );

    // Respond via CLI `coord respond` (and confirm status updates to `accepted`).
    let responded = env.cli(
        None,
        &[
            "coord", "respond",
            "--project", env.repo.to_str().unwrap(),
            "--request-id", &mcp_req_id,
            "--decision", "accepted",
            "--revised-path", "src/isolated.rs",
            "--reason", "Moving changes to isolated helper",
        ],
    )?;
    assert_eq!(responded["status"], "accepted", "{responded}");

    // Release native worker cleanly and wait for exit.
    fs::write(&release_file, "go")?;
    let status = native_child.wait()?;
    assert!(status.success(), "native drive should finish cleanly after release");
    Ok(())
}

/// Phase 3 (MCP Tools): Unified `qiao mcp --library` exposes `get_project_board`,
/// `submit_ticket` (dry-run + real), and `coordination_respond`, enabling external IDE
/// agents to read the Active Project Board, triage/submit tickets, and respond to collisions.
#[test]
fn p3_mcp_unified_host_board_ticket_and_coordination_respond() -> Result<()> {
    let env = Env::new()?;
    let lib = env.root.join("unified-lib");
    fs::create_dir_all(&lib)?;
    fs::set_permissions(&lib, fs::Permissions::from_mode(0o700))?;

    // Seed an active Run A in the library touching `lib.rs`.
    let run_a_dir = lib.join("run-alpha");
    fs::create_dir_all(&run_a_dir)?;
    fs::set_permissions(&run_a_dir, fs::Permissions::from_mode(0o700))?;
    let db_a = run_a_dir.join("run.sqlite");
    let p_a = env.root.join("alpha.json");
    fs::write(
        &p_a,
        serde_json::to_vec(&json!({
            "nodes": [
                {
                    "id": "edit",
                    "agent": "cursor",
                    "role": "code",
                    "instruction": "Update lib.rs",
                    "expected_write_paths": ["lib.rs"]
                }
            ]
        }))?,
    )?;
    let ids_a = env.cli(
        Some(&db_a),
        &[
            "pipeline", "--file", p_a.to_str().unwrap(),
            "--project", env.repo.to_str().unwrap(),
            "Alpha feature on lib.rs",
        ],
    )?;
    let task_a = ids_a["edit"].as_i64().unwrap();
    let run_a_uuid = qiao_core::Inbox::open_read_only(&db_a)?.run_uuid()?.unwrap();

    // Seed a second Run B so we can create a real coordination request for `coordination_respond`.
    let run_b_dir = lib.join("run-beta");
    fs::create_dir_all(&run_b_dir)?;
    fs::set_permissions(&run_b_dir, fs::Permissions::from_mode(0o700))?;
    let db_b = run_b_dir.join("run.sqlite");
    let ids_b = env.cli(
        Some(&db_b),
        &[
            "pipeline", "--file", p_a.to_str().unwrap(),
            "--project", env.repo.to_str().unwrap(),
            "Beta feature on lib.rs",
        ],
    )?;
    let task_b = ids_b["edit"].as_i64().unwrap();

    let mut mcp_cmd = Command::new(env!("CARGO_BIN_EXE_qiao"));
    mcp_cmd
        .env("QIAO_COORD_STATE_DIR", &env.coord_state)
        .env("XDG_CONFIG_HOME", env.root.join("config"))
        .args(["mcp", "--agent", "cursor", "--library"])
        .arg(&lib);
    let mut host = mcp::Host::spawn(&mut mcp_cmd);
    host.initialize("cursor");

    // Claim both runs via MCP and edit the same lines in `lib.rs` to trigger a collision.
    let c_a = host.call("claim_code", json!({"run": "run-alpha", "id": task_a, "attempt": 1}))?;
    let c_b = host.call("claim_code", json!({"run": "run-beta", "id": task_b, "attempt": 1}))?;
    fs::write(
        PathBuf::from(c_a["worktree"].as_str().unwrap()).join("lib.rs"),
        "fn a() {\n    let x = 11;\n}\n\n\n\n\n\n\nfn b() {\n    let y = 2;\n}\n",
    )?;
    fs::write(
        PathBuf::from(c_b["worktree"].as_str().unwrap()).join("lib.rs"),
        "fn a() {\n    let x = 22;\n}\n\n\n\n\n\n\nfn b() {\n    let y = 2;\n}\n",
    )?;
    env.cli(None, &["coord", "collisions", "--project", env.repo.to_str().unwrap()])?;

    // 1. Call `get_project_board` over MCP (inferring project from the single-project library!).
    let board = host.call("get_project_board", json!({}))?;
    assert!(
        board["active_runs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["run_uuid"] == run_a_uuid),
        "expected run-alpha on Active Project Board: {board}"
    );
    assert!(board["open_collisions"].as_u64().unwrap() >= 1, "{board}");

    // 2. Call `submit_ticket` with `dry_run: true` overlapping `lib.rs` -> `defer_after`!
    let dry = host.call(
        "submit_ticket",
        json!({
            "run": "run-alpha",
            "title": "Follow-up lib.rs refactor",
            "request": "Refactor lib.rs cleanly",
            "expected_paths": ["lib.rs"],
            "triage_mode": "rules",
            "dry_run": true
        }),
    )?;
    assert_eq!(dry["dry_run"], true, "{dry}");
    assert_eq!(dry["decision"], "defer_after", "{dry}");

    // 3. Call `submit_ticket` for real -> creates ticket waiting in pool with source_agent="cursor"!
    let submitted = host.call(
        "submit_ticket",
        json!({
            "run": "run-alpha",
            "title": "Follow-up lib.rs refactor",
            "request": "Refactor lib.rs cleanly",
            "expected_paths": ["lib.rs"],
            "triage_mode": "rules",
            "dry_run": false,
            "no_start": true
        }),
    )?;
    assert_eq!(submitted["dry_run"], false, "{submitted}");
    assert_eq!(submitted["ticket"]["source_agent"], "cursor", "{submitted}");
    assert_eq!(submitted["ticket"]["state"], "queued_waiting", "{submitted}");

    // 4. Negotiate collision -> call `coordination_respond` directly over MCP!
    let negotiated = env.cli(None, &["coord", "negotiate", "--project", env.repo.to_str().unwrap()])?;
    let req_id = negotiated
        .as_array()
        .unwrap()
        .first()
        .context("expected at least one mcp_structured request")?["request_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let mcp_reply = host.call(
        "coordination_respond",
        json!({
            "run": "run-alpha",
            "request_id": req_id,
            "decision": "cannot_avoid",
            "reason": "Both features modify core parser entry point"
        }),
    )?;
    assert_eq!(mcp_reply["status"], "cannot_avoid", "{mcp_reply}");
    Ok(())
}

/// Phase 4 (L3 Symbol Analysis): Distant edits inside the SAME function (`Processor::handle_payment`)
/// where L4-A `git merge-tree` is clean and L2 line distance > 3 are elevated to `l3_symbol` / `medium`
/// with exact qualified symbol attribution, while edits in a sibling method (`Processor::handle_refund`)
/// stay `l2_hunk` / `low` with no false symbol collision.
#[test]
fn p4_l3_symbol_collision_detects_same_function_distant_hunks_while_allowing_sibling_methods()
-> Result<()> {
    let env = Env::new()?;
    let (_db_a, run_a, _, _, _) =
        env.create_verified_run("l3-pay-top", &env.repo, "L3_PAY_TOP", None)?;
    let (_db_b, run_b, _, _, _) =
        env.create_verified_run("l3-pay-bot", &env.repo, "L3_PAY_BOT", None)?;
    let (_db_c, run_c, _, _, _) =
        env.create_verified_run("l3-refund", &env.repo, "L3_REFUND", None)?;

    let radar = env.cli(None, &["coord", "collisions", "--project", env.repo.to_str().unwrap()])?;
    let cols = radar["collisions"].as_array().unwrap();

    // Pair (run_a, run_b): opposite ends of `Processor::handle_payment` -> L3 symbol hit!
    let same_fn = cols
        .iter()
        .find(|c| {
            c["path"] == "processor.rs" && {
                let ps = c["participants"].as_array().unwrap();
                ps.iter().any(|p| p["run_uuid"] == run_a)
                    && ps.iter().any(|p| p["run_uuid"] == run_b)
            }
        })
        .context("expected processor.rs collision for run_a + run_b")?;
    assert_eq!(same_fn["merge_tree_conflict"], false, "{same_fn}");
    assert_eq!(same_fn["detection_level"], "l3_symbol", "{same_fn}");
    assert_eq!(same_fn["severity"], "medium", "{same_fn}");
    assert_eq!(same_fn["symbol"], "Processor::handle_payment", "{same_fn}");

    // Pair (run_a, run_c): `handle_payment` vs `handle_refund` inside same `impl Processor` -> L2 low, no symbol overlap!
    let diff_fn = cols
        .iter()
        .find(|c| {
            c["path"] == "processor.rs" && {
                let ps = c["participants"].as_array().unwrap();
                ps.iter().any(|p| p["run_uuid"] == run_a)
                    && ps.iter().any(|p| p["run_uuid"] == run_c)
            }
        })
        .context("expected processor.rs pair for run_a + run_c")?;
    assert_eq!(diff_fn["detection_level"], "l2_hunk", "{diff_fn}");
    assert_eq!(diff_fn["severity"], "low", "{diff_fn}");
    assert!(diff_fn["symbol"].is_null(), "{diff_fn}");
    Ok(())
}

/// Phase 4 (Fenced Leases): `exclusive_resources` enforces mutual exclusion across runs,
/// monotonic `fence_token` validation, TTL expiry takeover, `released_unlanded` lock retention
/// until delivery, and automatic release on delivery.
#[test]
fn p4_exclusive_resources_fenced_lease_mutual_exclusion_ttl_and_unlanded_protection() -> Result<()> {
    let env = Env::new()?;

    // 1. Run A declares `exclusive_resources: ["migration:coord-db"]` and runs to verified candidate.
    let p_a = env.root.join("lease-a.json");
    fs::write(
        &p_a,
        serde_json::to_vec(&json!({
            "nodes": [
                {
                    "id": "code",
                    "agent": "codex",
                    "role": "code",
                    "exclusive_resources": ["migration:coord-db"],
                    "instruction": "Execute MAKE_FILE_A"
                },
                {"id": "verify", "agent": "integrator", "needs": ["code"], "instruction": "verify"}
            ]
        }))?,
    )?;
    let db_a = env.root.join("lease-a.sqlite");
    let ids_a = env.cli(
        Some(&db_a),
        &[
            "pipeline", "--file", p_a.to_str().unwrap(),
            "--project", env.repo.to_str().unwrap(),
            "Run A holding migration lease",
        ],
    )?;
    stdout(
        env.cmd(Some(&db_a))
            .args([
                "drive",
                "--project", env.repo.to_str().unwrap(),
                "--work-dir", env.root.join("lease-a-work").to_str().unwrap(),
                "--", "true",
            ])
            .output()?,
    )?;
    let run_a = qiao_core::Inbox::open_read_only(&db_a)?.run_uuid()?.unwrap();
    let verify_a = ids_a["verify"].as_i64().unwrap();
    let rev_a = env.cli(Some(&db_a), &["review", &verify_a.to_string()])?;

    // Lease must now be in `released_unlanded` state (fence_token = 1) visible in `coord leases` & `brief`!
    let leases = env.cli(None, &["coord", "leases", "--project", env.repo.to_str().unwrap()])?;
    let lease_a = leases
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["resource_key"] == "migration:coord-db")
        .context("expected released_unlanded lease for migration:coord-db")?;
    assert_eq!(lease_a["state"], "released_unlanded", "{lease_a}");
    assert_eq!(lease_a["holder_run_uuid"], run_a, "{lease_a}");
    assert_eq!(lease_a["fence_token"], 1, "{lease_a}");

    // Ticket declaring `--resource migration:coord-db` must route to `defer_after` waiting on Run A!
    let ticket_dry = env.cli(
        None,
        &[
            "ticket", "submit",
            "--project", env.repo.to_str().unwrap(),
            "--resource", "migration:coord-db",
            "--triage", "rules",
            "--dry-run",
            "Add next DB migration",
        ],
    )?;
    assert_eq!(ticket_dry["decision"], "defer_after", "{ticket_dry}");

    // Competing Run B declaring the same `exclusive_resources` fails with `lease_conflict` while A is unlanded!
    let db_b = env.root.join("lease-b.sqlite");
    let _ = env.cli(
        Some(&db_b),
        &[
            "pipeline", "--file", p_a.to_str().unwrap(),
            "--project", env.repo.to_str().unwrap(),
            "Run B contending migration lease",
        ],
    )?;
    let drive_b = env
        .cmd(Some(&db_b))
        .args([
            "drive",
            "--project", env.repo.to_str().unwrap(),
            "--work-dir", env.root.join("lease-b-work").to_str().unwrap(),
            "--", "true",
        ])
        .output()?;
    assert!(!drive_b.status.success(), "competing run must be blocked by unlanded lease");
    assert!(
        String::from_utf8_lossy(&drive_b.stderr).contains("lease_conflict"),
        "expected lease_conflict: {}",
        String::from_utf8_lossy(&drive_b.stderr)
    );

    // 2. Deliver Run A -> lease automatically frees!
    env.cli(
        Some(&db_a),
        &[
            "coord", "enqueue",
            "--task", &verify_a.to_string(),
            "--expect", rev_a["commit"].as_str().unwrap(),
            "--review-revision", &rev_a["review_revision"].as_i64().unwrap().to_string(),
            "--no-daemon",
        ],
    )?;
    env.cli(None, &["coord", "tick", "--project", env.repo.to_str().unwrap(), "--no-start"])?;
    env.cli(None, &["coord", "tick", "--project", env.repo.to_str().unwrap(), "--no-start"])?;
    let leases_after = env.cli(None, &["coord", "leases", "--project", env.repo.to_str().unwrap()])?;
    assert!(
        leases_after.as_array().unwrap().is_empty(),
        "delivery must automatically free unlanded leases: {leases_after}"
    );

    // 3. Explicit CLI Fenced Lease mutual exclusion + TTL expiry + monotonic fencing token check!
    let run_b = qiao_core::Inbox::open_read_only(&db_b)?.run_uuid()?.unwrap();
    let l1 = env.cli(
        None,
        &[
            "coord", "lease-acquire",
            "--project", env.repo.to_str().unwrap(),
            "--resource", "protocol:worker-v2",
            "--run-uuid", &run_a,
            "--ttl-ms", "30000",
        ],
    )?;
    assert_eq!(l1["fence_token"], 1, "{l1}");

    // Competing acquire while TTL is active MUST fail.
    let contend = env
        .cmd(None)
        .args([
            "coord", "lease-acquire",
            "--project", env.repo.to_str().unwrap(),
            "--resource", "protocol:worker-v2",
            "--run-uuid", &run_b,
            "--ttl-ms", "60000",
        ])
        .output()?;
    assert!(!contend.status.success(), "live lease must reject competing acquire");
    assert!(
        String::from_utf8_lossy(&contend.stderr).contains("lease_conflict"),
        "expected lease_conflict: {}",
        String::from_utf8_lossy(&contend.stderr)
    );

    // Renew with a short 250ms TTL, wait for expiry -> competing acquire takes over with fence_token = 2!
    let _ = env.cli(
        None,
        &[
            "coord", "lease-renew",
            "--project", env.repo.to_str().unwrap(),
            "--resource", "protocol:worker-v2",
            "--run-uuid", &run_a,
            "--fence", "1",
            "--ttl-ms", "250",
        ],
    )?;
    thread::sleep(Duration::from_millis(350));
    let l2 = env.cli(
        None,
        &[
            "coord", "lease-acquire",
            "--project", env.repo.to_str().unwrap(),
            "--resource", "protocol:worker-v2",
            "--run-uuid", &run_b,
            "--ttl-ms", "60000",
        ],
    )?;
    assert_eq!(l2["fence_token"], 2, "{l2}");
    assert_eq!(l2["holder_run_uuid"], run_b, "{l2}");

    // Old holder attempting renew with stale fence_token=1 MUST fail with `stale_fence_token`!
    let stale_renew = env
        .cmd(None)
        .args([
            "coord", "lease-renew",
            "--project", env.repo.to_str().unwrap(),
            "--resource", "protocol:worker-v2",
            "--run-uuid", &run_a,
            "--fence", "1",
        ])
        .output()?;
    assert!(!stale_renew.status.success());
    assert!(
        String::from_utf8_lossy(&stale_renew.stderr).contains("stale_fence_token"),
        "expected stale_fence_token: {}",
        String::from_utf8_lossy(&stale_renew.stderr)
    );
    Ok(())
}

/// Phase 4 (Cross-Run Semantic Review): Read-only adversarial reviewer detects a semantic
/// contradiction across disjoint files (`timeout.txt` ms vs `caller.txt` secs), raises a
/// `l4_semantic:*` critical collision, degrades safely when offline, and resolves once fixed.
#[test]
fn p4_cross_run_semantic_review_detects_unit_mismatch_and_offline_fallback() -> Result<()> {
    let env = Env::new()?;
    let (_db_a, run_a, _, _, _) =
        env.create_verified_run("sem-a", &env.repo, "L4B_TIMEOUT_MS", None)?;
    let (db_b, run_b, verify_b, _, _) =
        env.create_verified_run("sem-b", &env.repo, "L4B_CALLER_SECS", None)?;

    // 1. Offline mode safely returns `verdict = skipped`.
    let offline_out = stdout(
        env.cmd(None)
            .env("QIAO_COORD_SEMANTIC_OFFLINE", "1")
            .args([
                "coord", "semantic-review",
                "--project", env.repo.to_str().unwrap(),
                "--run", &run_a,
                "--run", &run_b,
            ])
            .output()?,
    )?;
    let offline_resp: Value = serde_json::from_str(&offline_out)?;
    assert_eq!(offline_resp["verdict"], "skipped", "{offline_resp}");

    // 2. Active semantic review catches the ms vs secs unit contradiction!
    let rev1 = env.cli(
        None,
        &[
            "coord", "semantic-review",
            "--project", env.repo.to_str().unwrap(),
            "--run", &run_a,
            "--run", &run_b,
            "--agent", "codex",
        ],
    )?;
    assert_eq!(rev1["verdict"], "request_changes", "{rev1}");
    assert_eq!(rev1["findings"].as_array().unwrap().len(), 1, "{rev1}");
    let cid = rev1["collision_id"]
        .as_str()
        .context("expected l4_semantic collision_id")?
        .to_owned();
    assert!(cid.starts_with("l4_semantic:"), "{cid}");

    // Collision persists across regular radar scans.
    let cols = env.cli(None, &["coord", "collisions", "--project", env.repo.to_str().unwrap()])?;
    assert!(
        cols["collisions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["collision_id"] == cid && c["severity"] == "critical"),
        "expected semantic collision in radar: {cols}"
    );

    // 3. Fix Run B (`FIX_TO_MS`) and re-run semantic review -> approve + auto-resolves collision!
    let snap_b = env.api(&db_b, json!({"op": "snapshot"}))?;
    let code_b = snap_b["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["agent"] == "codex")
        .unwrap()["id"]
        .as_i64()
        .unwrap();
    let _ = env.cli(
        Some(&db_b),
        &["revise", &code_b.to_string(), "--expected-attempt", "1", "FIX_TO_MS"],
    )?;
    let _ = env.cli(
        Some(&db_b),
        &[
            "drive",
            "--project", env.repo.to_str().unwrap(),
            "--work-dir", env.root.join("sem-b-work").to_str().unwrap(),
            "--", "/bin/sh", "-c", "true",
        ],
    )?;
    let _ = env.cli(Some(&db_b), &["review", &verify_b.to_string()])?;

    let rev2 = env.cli(
        None,
        &[
            "coord", "semantic-review",
            "--project", env.repo.to_str().unwrap(),
            "--run", &run_a,
            "--run", &run_b,
            "--agent", "codex",
        ],
    )?;
    assert_eq!(rev2["verdict"], "approve", "{rev2}");
    assert!(rev2["collision_id"].is_null(), "{rev2}");

    let cols_after = env.cli(None, &["coord", "collisions", "--project", env.repo.to_str().unwrap()])?;
    assert!(
        cols_after["collisions"]
            .as_array()
            .unwrap()
            .iter()
            .all(|c| c["collision_id"] != cid),
        "semantic collision should be resolved after approve: {cols_after}"
    );
    Ok(())
}

/// Phase 4 (Hub Multi-Machine Extension): Authenticated remote workers report observed write
/// scopes and coordinate fenced exclusive leases via `HubStore` / `qiao hub coord`, and remote
/// worker edits surface automatically in the local project's Collision Radar.
#[test]
fn p4_hub_multi_machine_remote_scope_and_fenced_lease_coordination() -> Result<()> {
    use qiao_core::hub_store::HubStore;
    use qiao_protocol::hub::Capabilities;
    use qiao_protocol::placement::{TargetArch, TargetOs};
    use std::collections::BTreeSet;

    let env = Env::new()?;
    let hub_dir = env.root.join("hub_state");

    // Local Run A edits `lib.rs`.
    let (_db_a, _run_a, _, _, _) =
        env.create_verified_run("hub-local", &env.repo, "EDIT_FN_A", None)?;
    let status = env.cli(None, &["coord", "status", "--project", env.repo.to_str().unwrap()])?;
    let project_id = status["meta"]["project_id"].as_str().unwrap().to_owned();

    // Open HubStore, enroll & pair two remote worker nodes (`node_a`, `node_b`).
    let mut hub = HubStore::open(&hub_dir)?;
    let now = qiao_core::state_machine::now_epoch_ms();
    let caps = Capabilities {
        os: TargetOs::Linux,
        arch: TargetArch::X86_64,
        labels: BTreeSet::new(),
        tools: ["codex".to_owned()].into_iter().collect(),
        max_concurrency: 2,
    };
    let (tok_a, _) = hub.enroll(300, now)?;
    let (node_a_id, bearer_a) = hub.pair(&tok_a, "remote-linux-a", &caps, now)?;
    let (tok_b, _) = hub.enroll(300, now)?;
    let (node_b_id, bearer_b) = hub.pair(&tok_b, "remote-linux-b", &caps, now)?;
    let principal_a = hub.authenticate(&bearer_a)?;
    let principal_b = hub.authenticate(&bearer_b)?;

    // 1. Remote `node_a` reports editing `lib.rs` on `run-remote-1`!
    let scope = hub.report_coord_scope(
        &principal_a,
        &project_id,
        "run-remote-1",
        7,
        1,
        &["lib.rs".into()],
        &["lib.rs".into()],
        now,
    )?;
    assert_eq!(scope.node_id, node_a_id);

    // Local `coord collisions` (pointed at `QIAO_HUB_STATE_DIR`) detects collision with `remote:<node_a_id>`!
    let cols_out = stdout(
        env.cmd(None)
            .env("QIAO_HUB_STATE_DIR", &hub_dir)
            .args(["coord", "collisions", "--project", env.repo.to_str().unwrap()])
            .output()?,
    )?;
    let cols: Value = serde_json::from_str(&cols_out)?;
    let remote_agent_label = format!("remote:{node_a_id}");
    assert!(
        cols["collisions"].as_array().unwrap().iter().any(|c| {
            c["path"] == "lib.rs"
                && c["participants"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|p| p["run_uuid"] == "run-remote-1" && p["agent"] == remote_agent_label)
        }),
        "expected remote Hub worker scope collision in local radar: {cols}"
    );

    // 2. Multi-machine Fenced Lease coordination across `node_a` and `node_b`:
    let lease_a = hub.acquire_coord_lease(
        &principal_a,
        &project_id,
        "schema:proto-v3",
        "run-remote-1",
        Some(7),
        60_000,
        now,
    )?;
    assert_eq!(lease_a.fence_token, 1);
    assert_eq!(lease_a.holder_node_id, node_a_id);

    // Competing node_b cannot steal active lease!
    let steal = hub.acquire_coord_lease(
        &principal_b,
        &project_id,
        "schema:proto-v3",
        "run-remote-2",
        Some(8),
        60_000,
        now,
    );
    assert!(steal.is_err() && steal.unwrap_err().to_string().contains("lease unavailable"));

    // Competing node_b cannot renew or release node_a's lease!
    let hijack = hub.release_coord_lease(&principal_b, &project_id, "schema:proto-v3", 1, now);
    assert!(hijack.is_err() && hijack.unwrap_err().to_string().contains("lease principal mismatch"));

    // CLI `qiao hub coord --project-id <id> --state-dir <dir>` lists both remote scope & active lease!
    let hub_cli = env.cli(
        None,
        &[
            "hub", "coord",
            "--state-dir", hub_dir.to_str().unwrap(),
            "--project-id", &project_id,
        ],
    )?;
    assert_eq!(hub_cli["scopes"].as_array().unwrap().len(), 1, "{hub_cli}");
    assert_eq!(hub_cli["leases"].as_array().unwrap().len(), 1, "{hub_cli}");
    assert_eq!(hub_cli["leases"][0]["resource_key"], "schema:proto-v3");

    // node_a releases -> node_b acquires with monotonically bumped `fence_token = 2`!
    hub.release_coord_lease(&principal_a, &project_id, "schema:proto-v3", 1, now + 10)?;
    let lease_b = hub.acquire_coord_lease(
        &principal_b,
        &project_id,
        "schema:proto-v3",
        "run-remote-2",
        Some(8),
        60_000,
        now + 20,
    )?;
    assert_eq!(lease_b.fence_token, 2);
    assert_eq!(lease_b.holder_node_id, node_b_id);
    Ok(())
}
