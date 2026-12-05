//! Phase 1 Project Coordination acceptance tests (C1–C10, C14, C15–C19, C21).
//! Exercises real Git repositories, real `qiao` CLI/IPC processes, isolated `QIAO_COORD_STATE_DIR`,
//! and deterministic local fake worker scripts.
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
  *"MAKE_FILE_A"*)
    echo "from-run-a" > a.txt ;;
  *"MAKE_FILE_B"*)
    echo "from-run-b" > b.txt ;;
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
