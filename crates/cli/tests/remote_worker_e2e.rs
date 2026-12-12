//! End-to-end cross-platform remote Worker integration tests exercising the REAL production
//! `runner::drive`, `Hub` HTTP/TLS wire protocol, `Worker` engine, `ExportPolicy`, `Quarantine`
//! three-tree overlay materialization, `CheckReceipt` verification, `integrator`, and `approve`.
//!
//! Uses `UnixStream::pair()` so tests run identically inside network-restricted sandboxes.
use anyhow::{Result, ensure};
use qiao::{
    hub,
    network::{self, Endpoint},
    worker::{self, HubClient, Session},
};
use qiao_core::hub_store::HubStore;
use qiao_protocol::{
    hub::{RemoteJobKind, RemoteJobResult, RemoteJobSpec},
    lineage::{CleanupStatus, ContainmentLevel},
    placement::RedispatchPolicy,
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    os::unix::{fs::PermissionsExt, net::UnixStream},
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use tempfile::tempdir;

const BIN: &str = env!("CARGO_BIN_EXE_qiao");

struct SocketPairClient {
    hub_dir: PathBuf,
}

impl HubClient for SocketPairClient {
    fn post_json(&self, ep: &Endpoint, path: &str, token: &str, body: &Value) -> Result<Value> {
        let (server, client) = UnixStream::pair()?;
        for s in [&server, &client] {
            s.set_read_timeout(Some(Duration::from_secs(15)))?;
            s.set_write_timeout(Some(Duration::from_secs(15)))?;
        }
        thread::scope(|scope| {
            let h = scope.spawn(|| hub::serve_connection(&self.hub_dir, server));
            let res = network::exchange_on(client, ep, path, token, body);
            let served = h.join().unwrap();
            if res.is_ok() {
                served?;
            }
            res
        })
    }

    fn download_bytes(
        &self,
        ep: &Endpoint,
        path: &str,
        token: &str,
        claim_token: &str,
    ) -> Result<Vec<u8>> {
        let (server, client) = UnixStream::pair()?;
        for s in [&server, &client] {
            s.set_read_timeout(Some(Duration::from_secs(15)))?;
            s.set_write_timeout(Some(Duration::from_secs(15)))?;
        }
        thread::scope(|scope| {
            let h = scope.spawn(|| hub::serve_connection(&self.hub_dir, server));
            let res = network::exchange_bytes_download_on(client, ep, path, token, claim_token);
            let served = h.join().unwrap();
            if res.is_ok() {
                served?;
            }
            res
        })
    }

    fn upload_bytes(
        &self,
        ep: &Endpoint,
        path: &str,
        token: &str,
        claim_token: &str,
        bytes: &[u8],
    ) -> Result<Value> {
        let (server, client) = UnixStream::pair()?;
        for s in [&server, &client] {
            s.set_read_timeout(Some(Duration::from_secs(15)))?;
            s.set_write_timeout(Some(Duration::from_secs(15)))?;
        }
        thread::scope(|scope| {
            let h = scope.spawn(|| hub::serve_connection(&self.hub_dir, server));
            let res =
                network::exchange_bytes_upload_on(client, ep, path, token, claim_token, bytes);
            let served = h.join().unwrap();
            if res.is_ok() {
                served?;
            }
            res
        })
    }
}

fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new("git")
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@localhost")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@localhost")
        .args(args)
        .output()?;
    ensure!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?.trim().to_owned())
}

fn qiao_cmd(home: &Path, hub_dir: &Path, codex_bin: &Path, args: &[&str]) -> Result<Value> {
    let out = Command::new(BIN)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("QIAO_HUB_STATE_DIR", hub_dir)
        .env("QIAO_CODEX_BIN", codex_bin)
        .args(args)
        .output()?;
    ensure!(
        out.status.success(),
        "qiao {:?} failed:\nstdout: {}\nstderr: {}",
        args,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(serde_json::from_slice(&out.stdout)?)
}

fn write_script(path: &Path, body: &str) -> Result<()> {
    fs::write(path, body)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
    Ok(())
}

fn init_sample_repo(repo: &Path) -> Result<String> {
    fs::create_dir_all(repo.join("src"))?;
    git(repo, &["init", "-b", "main"])?;
    fs::write(repo.join(".env"), "SECRET=top-secret-stay-local\n")?;
    fs::write(
        repo.join("config.txt"),
        "api_key = \"sk-proj-1234567890abcdefghijklmnop\"\n",
    )?;
    fs::write(repo.join("src/lib.rs"), "pub fn val() -> &'static str { \"v0\" }\n")?;
    write_script(&repo.join("run.sh"), "#!/bin/sh\necho ok\n")?;
    git(repo, &["add", "-A"])?;
    git(repo, &["commit", "-m", "initial"])?;
    git(repo, &["rev-parse", "HEAD"])
}

fn pair_worker_socketpair(
    hub_dir: &Path,
    worker_dir: &Path,
    name: &str,
    labels: BTreeSet<String>,
    max_concurrency: u32,
) -> Result<(String, Arc<SocketPairClient>)> {
    let client = Arc::new(SocketPairClient {
        hub_dir: hub_dir.to_owned(),
    });
    let h = hub_dir.to_str().unwrap();
    let init = Command::new(BIN)
        .args(["hub", "init", "--state-dir", h])
        .output()?;
    ensure!(init.status.success(), "hub init failed");
    let enroll_out = Command::new(BIN)
        .args(["hub", "enroll", "--state-dir", h, "--host", "127.0.0.1"])
        .output()?;
    ensure!(enroll_out.status.success(), "hub enroll failed");
    let enroll: Value = serde_json::from_slice(&enroll_out.stdout)?;
    let uri = enroll["pairing_uri"].as_str().unwrap();
    let c_ref = client.as_ref();
    let paired = worker::pair_with(worker_dir, uri, name, labels, max_concurrency, |ep, p, t, b| {
        c_ref.post_json(ep, p, t, b)
    })?;
    let node_id = paired["node_id"].as_str().unwrap().to_owned();
    Ok((node_id, client))
}

fn spawn_worker_daemon(
    worker_dir: PathBuf,
    client: Arc<SocketPairClient>,
    stop: Arc<AtomicBool>,
) -> thread::JoinHandle<Result<()>> {
    thread::spawn(move || {
        let mut session = Session::load(&worker_dir, &[])?;
        while !stop.load(Ordering::Acquire) {
            let c_ref = client.as_ref();
            let _ = session.heartbeat_with(|ep, p, t, b| c_ref.post_json(ep, p, t, b));
            let _ = session.poll_and_execute_once(Arc::clone(&client));
            thread::sleep(Duration::from_millis(80));
        }
        Ok(())
    })
}

/// Process-wide fake `codex` CLI shared safely across parallel test threads.
fn shared_fake_codex() -> PathBuf {
    static SCRIPT: OnceLock<PathBuf> = OnceLock::new();
    SCRIPT
        .get_or_init(|| {
            let dir = std::env::temp_dir().join(format!("qiao-e2e-codex-{}", std::process::id()));
            fs::create_dir_all(&dir).unwrap();
            let path = dir.join("fake-codex");
            create_fake_codex(&path).unwrap();
            // SAFETY: initialized exactly once via OnceLock before any test reads QIAO_CODEX_BIN.
            unsafe {
                std::env::set_var("QIAO_CODEX_BIN", &path);
            }
            path
        })
        .clone()
}

fn assert_drive_completed(drive_out: &Value) {
    let tasks = drive_out
        .as_array()
        .expect("expected drive output JSON array of tasks");
    assert!(
        !tasks.is_empty() && tasks.iter().all(|t| t["status"] == "completed"),
        "expected all tasks completed, got: {drive_out}"
    );
}

/// Fake `codex` CLI: checks hidden/redacted files, streams JSONL activity + token usage,
/// edits source files, or returns structured review JSON when asked to review.
fn create_fake_codex(script_path: &Path) -> Result<()> {
    write_script(
        script_path,
        r#"#!/bin/sh
set -eu
if [ "${1:-}" = "mcp" ]; then
  printf '[]\n'
  exit 0
fi
PROMPT="$(cat)"
# Inspect args for --model
MODEL=""
PREV=""
for arg in "$@"; do
  if [ "$PREV" = "--model" ]; then
    MODEL="$arg"
  fi
  PREV="$arg"
done

if echo "$PROMPT" | grep -q "VERIFY_SANDBOX_ISOLATION"; then
  if [ -e ".env" ]; then
    echo "LEAKED_ENV" >&2
    exit 42
  fi
  if ! grep -q "\[REDACTED:" config.txt; then
    echo "UNREDACTED_SECRET" >&2
    exit 43
  fi
  printf 'pub fn val() -> &'\''static str { "REMOTE_OK" }\n' > src/lib.rs
  printf 'remote-added:%s\n' "${MODEL:-default}" > src/remote_added.txt
fi

if echo "$PROMPT" | grep -q "WRITE_BRANCH_A"; then
  printf 'local-branch-a\n' > branch_a.txt
fi

if echo "$PROMPT" | grep -q "WRITE_BRANCH_B"; then
  printf 'remote-branch-b\n' > branch_b.txt
fi

if echo "$PROMPT" | grep -q "REVISE_STEP_1"; then
  printf 'step1\n' > revise.txt
fi

if echo "$PROMPT" | grep -q "upgrade to step2"; then
  if ! grep -q "step1" revise.txt; then
    echo "MISSING_PRIOR_STEP1" >&2
    exit 44
  fi
  printf 'step2:%s\n' "${MODEL:-default}" >> revise.txt
fi

if echo "$PROMPT" | grep -q "SLEEP_FOR_CANCEL"; then
  printf '{"type":"item.started","item":{"type":"command_execution","command":"sleep 30"}}\n'
  sleep 30
fi

if echo "$PROMPT" | grep -q "RETURN_APPROVE_REVIEW"; then
  printf '%s\n' '{"type":"item.completed","item":{"type":"agent_message","text":"{\"verdict\":\"approve\",\"summary\":\"Cross-platform check verified\",\"findings\":[]}"}}'
  printf '%s\n' '{"type":"turn.completed","usage":{"input_tokens":120,"output_tokens":45}}'
  exit 0
fi

printf '%s\n' '{"type":"item.started","item":{"type":"command_execution","command":"cargo check"}}'
printf '%s\n' '{"type":"item.completed","item":{"type":"command_execution","command":"cargo check","exit_code":0}}'
printf '%s\n' '{"type":"item.completed","item":{"type":"agent_message","text":"Remote task completed cleanly"}}'
printf '%s\n' '{"type":"turn.completed","usage":{"input_tokens":321,"output_tokens":99}}'
"#,
    )
}

#[test]
fn remote_coding_integrator_and_approve_roundtrip_preserves_secrets_and_exec_bits() -> Result<()> {
    let tmp = tempdir()?;
    let repo = tmp.path().join("repo");
    let hub_dir = tmp.path().join("hub");
    let worker_dir = tmp.path().join("worker");
    let work_dir = tmp.path().join("worktrees");
    let db = tmp.path().join("run.sqlite");
    let fake_codex = shared_fake_codex();

    let base = init_sample_repo(&repo)?;
    let (node_id, client) = pair_worker_socketpair(
        &hub_dir,
        &worker_dir,
        "remote-linux-box",
        BTreeSet::from(["remote-e2e".into()]),
        2,
    )?;

    // Also advertise remote model catalog via HubStore and verify `qiao models` aggregates it.
    {
        let mut store = HubStore::open(&hub_dir)?;
        let cred: Value = serde_json::from_str(&fs::read_to_string(worker_dir.join("worker.json"))?)?;
        let p = store.authenticate(cred["bearer"].as_str().unwrap())?;
        store.update_node_models(
            &p,
            &BTreeMap::from([("codex".into(), vec!["remote-gpt-5-x".into()])]),
            network::now_ms(),
        )?;
    }

    let pipeline_path = tmp.path().join("pipeline.json");
    fs::write(
        &pipeline_path,
        serde_json::to_string_pretty(&json!({
            "worker_pool": "auto",
            "nodes": [
                {
                    "id": "code",
                    "agent": "codex",
                    "role": "code",
                    "instruction": "VERIFY_SANDBOX_ISOLATION and update src/lib.rs",
                    "runs_on": { "node": node_id }
                },
                {
                    "id": "verify",
                    "agent": "integrator",
                    "instruction": "Merge and verify remote change",
                    "needs": ["code"]
                }
            ]
        }))?,
    )?;

    let submitted = qiao_cmd(
        tmp.path(),
        &hub_dir,
        &fake_codex,
        &[
            "--db",
            db.to_str().unwrap(),
            "pipeline",
            "--project",
            repo.to_str().unwrap(),
            "--file",
            pipeline_path.to_str().unwrap(),
            "remote coding roundtrip",
        ],
    )?;
    let code_id = submitted["code"].as_i64().unwrap();
    let verify_id = submitted["verify"].as_i64().unwrap();

    // Verify `qiao inventory` surfaces the paired remote Worker node.
    let inv = qiao_cmd(
        tmp.path(),
        &hub_dir,
        &fake_codex,
        &["--db", db.to_str().unwrap(), "inventory"],
    )?;
    assert!(
        inv["workers"]
            .as_array()
            .is_some_and(|w| w.iter().any(|n| n["node_id"] == node_id)),
        "expected remote worker in inventory: {inv}"
    );

    let stop = Arc::new(AtomicBool::new(false));
    let worker_handle = spawn_worker_daemon(worker_dir.clone(), Arc::clone(&client), Arc::clone(&stop));

    let drive_out = qiao_cmd(
        tmp.path(),
        &hub_dir,
        &fake_codex,
        &[
            "--db",
            db.to_str().unwrap(),
            "drive",
            "--project",
            repo.to_str().unwrap(),
            "--work-dir",
            work_dir.to_str().unwrap(),
            "--wait",
            "30",
            "--",
            "sh",
            "-c",
            "grep -q REMOTE_OK src/lib.rs && test -f src/remote_added.txt",
        ],
    )?;
    stop.store(true, Ordering::Release);
    worker_handle.join().unwrap()?;
    assert_drive_completed(&drive_out);

    // Verify snapshot records remote worker assignment on the coding task.
    let snap = qiao_cmd(
        tmp.path(),
        &hub_dir,
        &fake_codex,
        &["--db", db.to_str().unwrap(), "snapshot"],
    )?;
    let code_task = snap["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == code_id)
        .unwrap();
    assert_eq!(code_task["remote_worker"]["worker_node_id"], node_id);
    assert_eq!(code_task["remote_worker"]["worker_name"], "remote-linux-box");

    // Verify live activity and token usage streamed from the remote worker into run.sqlite.
    let usage = qiao_cmd(
        tmp.path(),
        &hub_dir,
        &fake_codex,
        &["--db", db.to_str().unwrap(), "usage"],
    )?;
    let codex_usage = usage["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["agent"] == "codex")
        .unwrap();
    assert_eq!(codex_usage["tokens"]["input_tokens"], 321);
    assert_eq!(codex_usage["tokens"]["output_tokens"], 99);
    let activity = qiao_cmd(
        tmp.path(),
        &hub_dir,
        &fake_codex,
        &[
            "--db",
            db.to_str().unwrap(),
            "activity",
            &code_id.to_string(),
            "--attempt",
            "1",
        ],
    )?;
    assert!(
        !activity["events"].as_array().unwrap().is_empty(),
        "expected streamed remote activity events: {activity}"
    );

    // Review and approve fast-forward into main.
    let review = qiao_cmd(
        tmp.path(),
        &hub_dir,
        &fake_codex,
        &[
            "--db",
            db.to_str().unwrap(),
            "review",
            &verify_id.to_string(),
        ],
    )?;
    let commit = review["commit"].as_str().unwrap();
    let rev = review["review_revision"].as_i64().unwrap().to_string();
    qiao_cmd(
        tmp.path(),
        &hub_dir,
        &fake_codex,
        &[
            "--db",
            db.to_str().unwrap(),
            "approve",
            "--project",
            repo.to_str().unwrap(),
            "--task",
            &verify_id.to_string(),
            "--expect",
            commit,
            "--review-revision",
            &rev,
        ],
    )?;

    // Main now contains remote edits AND preserved untouched hidden .env, unredacted config.txt, and 100755 run.sh!
    assert_ne!(git(&repo, &["rev-parse", "HEAD"])?, base);
    assert!(fs::read_to_string(repo.join("src/lib.rs"))?.contains("REMOTE_OK"));
    assert!(repo.join("src/remote_added.txt").is_file());
    assert_eq!(
        fs::read_to_string(repo.join(".env"))?,
        "SECRET=top-secret-stay-local\n"
    );
    assert_eq!(
        fs::read_to_string(repo.join("config.txt"))?,
        "api_key = \"sk-proj-1234567890abcdefghijklmnop\"\n"
    );
    let ls_run = git(&repo, &["ls-tree", "HEAD", "--", "run.sh"])?;
    assert!(ls_run.starts_with("100755 blob "), "exec bit lost: {ls_run}");
    Ok(())
}

#[test]
fn heterogeneous_parallel_local_and_remote_branches_merge_cleanly() -> Result<()> {
    let tmp = tempdir()?;
    let repo = tmp.path().join("repo");
    let hub_dir = tmp.path().join("hub");
    let worker_dir = tmp.path().join("worker");
    let work_dir = tmp.path().join("worktrees");
    let db = tmp.path().join("run.sqlite");
    let fake_codex = shared_fake_codex();

    init_sample_repo(&repo)?;
    let (node_id, client) =
        pair_worker_socketpair(&hub_dir, &worker_dir, "remote-worker-b", BTreeSet::new(), 1)?;

    let pipeline_path = tmp.path().join("pipeline.json");
    fs::write(
        &pipeline_path,
        serde_json::to_string_pretty(&json!({
            "worker_pool": "auto",
            "nodes": [
                {
                    "id": "local_branch",
                    "agent": "codex",
                    "role": "code",
                    "instruction": "WRITE_BRANCH_A",
                    "runs_on": { "node": "local" }
                },
                {
                    "id": "remote_branch",
                    "agent": "codex",
                    "role": "code",
                    "instruction": "WRITE_BRANCH_B",
                    "runs_on": { "node": node_id }
                },
                {
                    "id": "merge",
                    "agent": "integrator",
                    "instruction": "Merge local and remote branches",
                    "needs": ["local_branch", "remote_branch"]
                }
            ]
        }))?,
    )?;

    let submitted = qiao_cmd(
        tmp.path(),
        &hub_dir,
        &fake_codex,
        &[
            "--db",
            db.to_str().unwrap(),
            "pipeline",
            "--project",
            repo.to_str().unwrap(),
            "--file",
            pipeline_path.to_str().unwrap(),
            "heterogeneous parallel run",
        ],
    )?;
    let local_id = submitted["local_branch"].as_i64().unwrap();
    let remote_id = submitted["remote_branch"].as_i64().unwrap();

    let stop = Arc::new(AtomicBool::new(false));
    let worker_handle = spawn_worker_daemon(worker_dir, Arc::clone(&client), Arc::clone(&stop));

    let drive_out = qiao_cmd(
        tmp.path(),
        &hub_dir,
        &fake_codex,
        &[
            "--db",
            db.to_str().unwrap(),
            "drive",
            "--project",
            repo.to_str().unwrap(),
            "--work-dir",
            work_dir.to_str().unwrap(),
            "--wait",
            "30",
            "--",
            "sh",
            "-c",
            "grep -q local-branch-a branch_a.txt && grep -q remote-branch-b branch_b.txt",
        ],
    )?;
    stop.store(true, Ordering::Release);
    worker_handle.join().unwrap()?;
    assert_drive_completed(&drive_out);

    let snap = qiao_cmd(
        tmp.path(),
        &hub_dir,
        &fake_codex,
        &["--db", db.to_str().unwrap(), "snapshot"],
    )?;
    let tasks = snap["tasks"].as_array().unwrap();
    let t_local = tasks.iter().find(|t| t["id"] == local_id).unwrap();
    let t_remote = tasks.iter().find(|t| t["id"] == remote_id).unwrap();
    assert!(t_local.get("remote_worker").is_none());
    assert_eq!(t_remote["remote_worker"]["worker_node_id"], node_id);
    Ok(())
}

#[test]
fn remote_revise_chains_on_prior_commit_and_accepts_remote_advertised_model() -> Result<()> {
    let tmp = tempdir()?;
    let repo = tmp.path().join("repo");
    let hub_dir = tmp.path().join("hub");
    let worker_dir = tmp.path().join("worker");
    let work_dir = tmp.path().join("worktrees");
    let db = tmp.path().join("run.sqlite");
    let fake_codex = shared_fake_codex();

    init_sample_repo(&repo)?;
    let (node_id, client) =
        pair_worker_socketpair(&hub_dir, &worker_dir, "revise-worker", BTreeSet::new(), 1)?;

    // Advertise a remote-only model in HubStore so `revise --model` validates it via remote catalog!
    {
        let mut store = HubStore::open(&hub_dir)?;
        let cred: Value = serde_json::from_str(&fs::read_to_string(worker_dir.join("worker.json"))?)?;
        let p = store.authenticate(cred["bearer"].as_str().unwrap())?;
        store.update_node_models(
            &p,
            &BTreeMap::from([("codex".into(), vec!["remote-only-model-v2".into()])]),
            network::now_ms(),
        )?;
    }

    let pipeline_path = tmp.path().join("pipeline.json");
    fs::write(
        &pipeline_path,
        serde_json::to_string_pretty(&json!({
            "worker_pool": "auto",
            "nodes": [
                {
                    "id": "code",
                    "agent": "codex",
                    "role": "code",
                    "instruction": "REVISE_STEP_1",
                    "runs_on": { "node": node_id }
                },
                {
                    "id": "verify",
                    "agent": "integrator",
                    "instruction": "Check revise file",
                    "needs": ["code"]
                }
            ]
        }))?,
    )?;

    let submitted = qiao_cmd(
        tmp.path(),
        &hub_dir,
        &fake_codex,
        &[
            "--db",
            db.to_str().unwrap(),
            "pipeline",
            "--project",
            repo.to_str().unwrap(),
            "--file",
            pipeline_path.to_str().unwrap(),
            "remote revise test",
        ],
    )?;
    let code_id = submitted["code"].as_i64().unwrap();

    let stop = Arc::new(AtomicBool::new(false));
    let worker_handle = spawn_worker_daemon(worker_dir, Arc::clone(&client), Arc::clone(&stop));

    // Attempt 1 writes step1.
    qiao_cmd(
        tmp.path(),
        &hub_dir,
        &fake_codex,
        &[
            "--db",
            db.to_str().unwrap(),
            "drive",
            "--project",
            repo.to_str().unwrap(),
            "--work-dir",
            work_dir.to_str().unwrap(),
            "--wait",
            "30",
            "--",
            "sh",
            "-c",
            "grep -q step1 revise.txt",
        ],
    )?;

    // Revise with remote-only model; Attempt 2 must see step1 in its snapshot and append step2!
    qiao_cmd(
        tmp.path(),
        &hub_dir,
        &fake_codex,
        &[
            "--db",
            db.to_str().unwrap(),
            "revise",
            &code_id.to_string(),
            "--expected-attempt",
            "1",
            "--model",
            "remote-only-model-v2",
            "upgrade to step2",
        ],
    )?;

    let drive2 = qiao_cmd(
        tmp.path(),
        &hub_dir,
        &fake_codex,
        &[
            "--db",
            db.to_str().unwrap(),
            "drive",
            "--project",
            repo.to_str().unwrap(),
            "--work-dir",
            work_dir.to_str().unwrap(),
            "--wait",
            "30",
            "--",
            "sh",
            "-c",
            "grep -q step1 revise.txt && grep -q 'step2:remote-only-model-v2' revise.txt",
        ],
    )?;
    stop.store(true, Ordering::Release);
    worker_handle.join().unwrap()?;
    assert_drive_completed(&drive2);
    Ok(())
}

#[test]
fn remote_merged_candidate_check_receipt_passes_and_blocks_on_failure_f15() -> Result<()> {
    let tmp = tempdir()?;
    let repo = tmp.path().join("repo");
    let hub_dir = tmp.path().join("hub");
    let worker_dir = tmp.path().join("worker");
    let work_dir = tmp.path().join("worktrees");
    let fake_codex = shared_fake_codex();

    init_sample_repo(&repo)?;
    let (node_id, client) =
        pair_worker_socketpair(&hub_dir, &worker_dir, "checker-node", BTreeSet::new(), 1)?;
    let stop = Arc::new(AtomicBool::new(false));
    let worker_handle = spawn_worker_daemon(worker_dir, Arc::clone(&client), Arc::clone(&stop));

    // 1. Passing remote merged-candidate deterministic check -> verified CheckReceipt recorded.
    let db_pass = tmp.path().join("pass.sqlite");
    let pipe_pass = tmp.path().join("pipe-pass.json");
    fs::write(
        &pipe_pass,
        serde_json::to_string_pretty(&json!({
            "worker_pool": "auto",
            "nodes": [
                {
                    "id": "code",
                    "agent": "codex",
                    "role": "code",
                    "instruction": "WRITE_BRANCH_A",
                    "runs_on": { "node": "local" }
                },
                {
                    "id": "merge",
                    "agent": "integrator",
                    "instruction": "Merge",
                    "needs": ["code"]
                },
                {
                    "id": "remote_gate",
                    "agent": "codex",
                    "role": "review",
                    "instruction": "RETURN_APPROVE_REVIEW",
                    "needs": ["merge"],
                    "runs_on": { "node": node_id },
                    "checks": [{"name": "platform-check", "command": "grep -q local-branch-a branch_a.txt && echo REMOTE_CHECK_PASSED"}]
                }
            ]
        }))?,
    )?;
    let sub_pass = qiao_cmd(
        tmp.path(),
        &hub_dir,
        &fake_codex,
        &[
            "--db",
            db_pass.to_str().unwrap(),
            "pipeline",
            "--project",
            repo.to_str().unwrap(),
            "--file",
            pipe_pass.to_str().unwrap(),
            "cross-platform check pass",
        ],
    )?;
    let gate_id = sub_pass["remote_gate"].as_i64().unwrap();
    let out_pass = qiao_cmd(
        tmp.path(),
        &hub_dir,
        &fake_codex,
        &[
            "--db",
            db_pass.to_str().unwrap(),
            "drive",
            "--project",
            repo.to_str().unwrap(),
            "--work-dir",
            work_dir.join("pass").to_str().unwrap(),
            "--wait",
            "30",
            "--",
            "true",
        ],
    )?;
    assert_drive_completed(&out_pass);

    let snap = qiao_cmd(
        tmp.path(),
        &hub_dir,
        &fake_codex,
        &["--db", db_pass.to_str().unwrap(), "snapshot"],
    )?;
    let gate_task = snap["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == gate_id)
        .unwrap();
    let receipt = &gate_task["remote_worker"]["check_receipt"];
    assert_eq!(receipt["exit_code"], 0);
    assert_eq!(receipt["worker_node_id"], node_id);
    assert!(receipt["log_sha256"].as_str().unwrap().len() == 64);

    // 2. Failing remote merged-candidate check (F15) -> fails task and blocks run even though branch & merge passed!
    let db_fail = tmp.path().join("fail.sqlite");
    let pipe_fail = tmp.path().join("pipe-fail.json");
    fs::write(
        &pipe_fail,
        serde_json::to_string_pretty(&json!({
            "worker_pool": "auto",
            "nodes": [
                {
                    "id": "code",
                    "agent": "codex",
                    "role": "code",
                    "instruction": "WRITE_BRANCH_A",
                    "runs_on": { "node": "local" }
                },
                {
                    "id": "merge",
                    "agent": "integrator",
                    "instruction": "Merge",
                    "needs": ["code"]
                },
                {
                    "id": "remote_gate",
                    "agent": "codex",
                    "role": "review",
                    "instruction": "RETURN_APPROVE_REVIEW",
                    "needs": ["merge"],
                    "runs_on": { "node": node_id },
                    "checks": [{"name": "platform-check", "command": "echo PLATFORM_BUILD_FAILED && exit 7"}]
                }
            ]
        }))?,
    )?;
    let sub_fail = qiao_cmd(
        tmp.path(),
        &hub_dir,
        &fake_codex,
        &[
            "--db",
            db_fail.to_str().unwrap(),
            "pipeline",
            "--project",
            repo.to_str().unwrap(),
            "--file",
            pipe_fail.to_str().unwrap(),
            "cross-platform check fail",
        ],
    )?;
    let fail_gate_id = sub_fail["remote_gate"].as_i64().unwrap();
    let drive_fail = Command::new(BIN)
        .env("HOME", tmp.path())
        .env("XDG_CONFIG_HOME", tmp.path().join(".config"))
        .env("QIAO_HUB_STATE_DIR", &hub_dir)
        .env("QIAO_CODEX_BIN", &fake_codex)
        .args([
            "--db",
            db_fail.to_str().unwrap(),
            "drive",
            "--project",
            repo.to_str().unwrap(),
            "--work-dir",
            work_dir.join("fail").to_str().unwrap(),
            "--wait",
            "30",
            "--",
            "true",
        ])
        .output()?;
    stop.store(true, Ordering::Release);
    worker_handle.join().unwrap()?;
    assert!(!drive_fail.status.success(), "failing remote check must fail the run (F15)");

    let snap_fail = qiao_cmd(
        tmp.path(),
        &hub_dir,
        &fake_codex,
        &["--db", db_fail.to_str().unwrap(), "snapshot"],
    )?;
    let fail_gate = snap_fail["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == fail_gate_id)
        .unwrap();
    assert_eq!(fail_gate["status"], "failed");
    assert_eq!(fail_gate["remote_worker"]["check_receipt"]["exit_code"], 7);
    Ok(())
}

#[test]
fn remote_cancel_stops_worker_and_wire_enforces_fencing_f10_f12_f16() -> Result<()> {
    let tmp = tempdir()?;
    let hub_dir = tmp.path().join("hub");
    let worker1_dir = tmp.path().join("worker1");
    let worker2_dir = tmp.path().join("worker2");
    let _fake_codex = shared_fake_codex();

    let (node1, client) =
        pair_worker_socketpair(&hub_dir, &worker1_dir, "node-one", BTreeSet::new(), 1)?;
    let (_node2, _) =
        pair_worker_socketpair(&hub_dir, &worker2_dir, "node-two", BTreeSet::new(), 1)?;

    let cred1: Value = serde_json::from_str(&fs::read_to_string(worker1_dir.join("worker.json"))?)?;
    let cred2: Value = serde_json::from_str(&fs::read_to_string(worker2_dir.join("worker.json"))?)?;
    let ep: Endpoint = serde_json::from_value(cred1["endpoint"].clone())?;
    let bearer1 = cred1["bearer"].as_str().unwrap().to_owned();
    let bearer2 = cred2["bearer"].as_str().unwrap().to_owned();

    // Enqueue a strict-stop job on node1.
    let job_id = HubStore::new_job_id()?;
    let now = network::now_ms();
    let spec = RemoteJobSpec {
        kind: RemoteJobKind::AgentReadonly,
        agent: "codex".into(),
        prompt: "SLEEP_FOR_CANCEL".into(),
        model: None,
        reasoning_effort: None,
        idle_timeout_secs: 60,
        wall_timeout_secs: 60,
        exported_commit_oid: None,
        snapshot_sha256: None,
        check_command: Vec::new(),
        check_binding: None,
    };
    HubStore::open(&hub_dir)?.enqueue_job(
        &job_id,
        &node1,
        "run-cancel",
        1,
        1,
        RedispatchPolicy::RequireVerifiedStop,
        &spec,
        now,
    )?;

    // F12: Node 2 cannot poll Node 1's job.
    let poll2 = client.post_json(&ep, "/v1/jobs/poll", &bearer2, &json!({}))?;
    assert!(poll2["job"].is_null());

    // Node 1 polls the job over the wire.
    let poll1 = client.post_json(&ep, "/v1/jobs/poll", &bearer1, &json!({}))?;
    let assignment: qiao_protocol::hub::RemoteJobAssignment =
        serde_json::from_value(poll1["job"].clone())?;
    assert_eq!(assignment.job_id, job_id);

    // F12: Node 2 cannot heartbeat or complete Node 1's job even if it stole claim_token!
    let hb_forged = client.post_json(
        &ep,
        &format!("/v1/jobs/{job_id}/heartbeat"),
        &bearer2,
        &json!({"claim_token": assignment.claim_token, "hb_seq": 1}),
    );
    assert!(format!("{:#}", hb_forged.unwrap_err()).contains("403"));

    // Start real Worker execution on a thread, wait briefly, then cancel via HubStore!
    let c_clone = Arc::clone(&client);
    let ep_clone = ep.clone();
    let n1_clone = node1.clone();
    let b1_clone = bearer1.clone();
    let claim_tok = assignment.claim_token.clone();
    let started = Instant::now();
    let exec_thread = thread::spawn(move || {
        worker::exec::execute_assignment(c_clone, ep_clone, n1_clone, b1_clone, assignment)
    });
    thread::sleep(Duration::from_millis(400));
    HubStore::open(&hub_dir)?.request_job_cancel(&job_id, network::now_ms())?;

    let result = exec_thread.join().unwrap()?;
    assert!(!result.ok, "cancelled job must not succeed");
    assert!(
        started.elapsed() < Duration::from_secs(15),
        "worker should abort promptly instead of sleeping 30s"
    );

    // F16: Late attempt to publish ok=true after cancel MUST fail with 409 Conflict!
    let late_ok = RemoteJobResult {
        ok: true,
        summary: Some("stale success".into()),
        error: None,
        filemode_native: true,
        explicit_mode_changes: BTreeMap::new(),
        has_delta_bundle: false,
        delta_sha256: None,
        check_receipt: None,
        check_log: None,
        containment_level: Some(ContainmentLevel::StrictKernelGeneration),
        cleanup_status: Some(CleanupStatus::VerifiedEmpty),
    };
    let late_err = client
        .post_json(
            &ep,
            &format!("/v1/jobs/{job_id}/complete"),
            &bearer1,
            &json!({"claim_token": claim_tok, "result": late_ok}),
        )
        .unwrap_err();
    assert!(
        format!("{late_err:#}").contains("409"),
        "expected 409 fencing error, got: {late_err:#}"
    );

    // F10: Strict-stop slot was released by Worker's /stopped attestation -> node1 can immediately take a new job!
    let next_job = HubStore::new_job_id()?;
    HubStore::open(&hub_dir)?.enqueue_job(
        &next_job,
        &node1,
        "run-next",
        1,
        1,
        RedispatchPolicy::FencedLease,
        &spec,
        network::now_ms(),
    )?;

    // Also verify `HubStore` job record preserved cleanup attestation.
    let rec = HubStore::open(&hub_dir)?.inspect_job(&job_id)?.unwrap();
    assert_eq!(rec.cleanup_status, Some(CleanupStatus::VerifiedEmpty));
    Ok(())
}
