//! Cross-platform remote Worker job execution engine (macOS, Linux, Windows).
//!
//! Zero dependency on `qiao-core` or `nix`. All transport flows through `HubClient` so
//! production TLS/HTTPS and offline sandbox socketpair tests share identical execution logic.
use super::HubClient;
use crate::network::Endpoint;
use anyhow::{Context, Result, ensure};
use qiao_agents::{ExecutionOptions, ExecutionTimeouts, WorkerHooks};
use qiao_protocol::{
    activity::Observation,
    crypto::sha256_hex,
    hub::{
        Capabilities, CheckReceipt, RemoteJobAssignment, RemoteJobHeartbeatReply, RemoteJobKind,
        RemoteJobResult,
    },
    lineage::{CleanupStatus, ContainmentLevel},
    placement::{TargetArch, TargetOs},
};
use serde_json::json;
use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

const MAX_CHECK_LOG_BYTES: usize = 256 * 1024;
const WATCHDOG_SAFETY_MARGIN: Duration = Duration::from_secs(2);

pub(super) fn discover_tool_models(caps: &Capabilities) -> BTreeMap<String, Vec<String>> {
    let mut out = BTreeMap::new();
    for tool in &caps.tools {
        if let Ok(cat) = qiao_agents::models::catalog(tool)
            && !cat.models.is_empty()
        {
            out.insert(tool.clone(), cat.models);
        }
    }
    out
}

fn worker_git(dir: &Path, args: &[&str]) -> Result<Output> {
    let null_dev = qiao_sys::git_env::null_device();
    let hooks = format!("core.hooksPath={null_dev}");
    let mut cmd = Command::new("git");
    cmd.current_dir(dir)
        .env("LC_ALL", "C")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", null_dev)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "Qiao Worker")
        .env("GIT_COMMITTER_NAME", "Qiao Worker")
        .env("GIT_AUTHOR_EMAIL", "worker@localhost")
        .env("GIT_COMMITTER_EMAIL", "worker@localhost")
        .args([
            "-c",
            &hooks,
            "-c",
            "core.autocrlf=false",
            "-c",
            "core.safecrlf=false",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "commit.gpgSign=false",
            "-c",
            "gc.auto=0",
            "-c",
            "i18n.commitEncoding=UTF-8",
        ])
        .args(args);
    cmd.output().with_context(|| format!("run git {:?}", args))
}

fn git_ok(dir: &Path, args: &[&str]) -> Result<String> {
    let out = worker_git(dir, args)?;
    ensure!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr).trim()
    );
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

struct FsProfile {
    filemode_native: bool,
    symlinks_native: bool,
}

fn probe_fs_profile(scratch: &Path) -> FsProfile {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let probe = scratch.join(".qiao-mode-probe");
        let filemode_native = fs::write(&probe, b"").is_ok()
            && fs::set_permissions(&probe, fs::Permissions::from_mode(0o755)).is_ok()
            && fs::metadata(&probe)
                .map(|m| m.permissions().mode() & 0o111 != 0)
                .unwrap_or(false);
        let _ = fs::remove_file(&probe);
        FsProfile {
            filemode_native,
            symlinks_native: true,
        }
    }
    #[cfg(windows)]
    {
        let _ = scratch;
        FsProfile {
            filemode_native: false,
            symlinks_native: false,
        }
    }
}

fn materialize_workspace(
    scratch: &Path,
    snapshot_bytes: &[u8],
    exported_commit_oid: &str,
) -> Result<(PathBuf, FsProfile)> {
    let profile = probe_fs_profile(scratch);
    let bare = scratch.join("repo.git");
    fs::create_dir_all(&bare)?;
    git_ok(&bare, &["init", "--bare", "-q"])?;
    git_ok(&bare, &["config", "core.autocrlf", "false"])?;
    git_ok(&bare, &["config", "core.safecrlf", "false"])?;
    git_ok(
        &bare,
        &[
            "config",
            "core.filemode",
            if profile.filemode_native {
                "true"
            } else {
                "false"
            },
        ],
    )?;
    git_ok(
        &bare,
        &[
            "config",
            "core.symlinks",
            if profile.symlinks_native {
                "true"
            } else {
                "false"
            },
        ],
    )?;
    if cfg!(windows) || !profile.filemode_native {
        let _ = git_ok(&bare, &["config", "core.protectNTFS", "true"]);
        let _ = git_ok(&bare, &["config", "core.longpaths", "true"]);
    }
    let snap_path = scratch.join("snapshot.bundle");
    fs::write(&snap_path, snapshot_bytes)?;
    let snap_str = snap_path.to_str().context("non-UTF8 snapshot path")?;
    git_ok(&bare, &["bundle", "unbundle", snap_str])?;
    git_ok(
        &bare,
        &["update-ref", "refs/heads/qiao-base", exported_commit_oid],
    )?;

    // Create a genuine linked Git worktree so qiao-agents' edit isolation guard is satisfied natively.
    let wt = scratch.join("worktree");
    let wt_str = wt.to_str().context("non-UTF8 worktree path")?;
    git_ok(
        &bare,
        &["worktree", "add", "-q", "--detach", wt_str, exported_commit_oid],
    )?;

    // Protect 120000 symlink placeholders on filesystems without native symlinks (Design §2.2).
    if !profile.symlinks_native {
        let out = worker_git(&wt, &["ls-tree", "-r", "-z", exported_commit_oid])?;
        if out.status.success() {
            for entry in out.stdout.split(|&b| b == 0).filter(|e| !e.is_empty()) {
                if let Some(tab) = entry.iter().position(|&b| b == b'\t')
                    && entry[..tab].starts_with(b"120000 ")
                    && let Ok(rel) = std::str::from_utf8(&entry[tab + 1..])
                {
                    let target = wt.join(rel);
                    if let Ok(meta) = fs::metadata(&target) {
                        let mut perms = meta.permissions();
                        perms.set_readonly(true);
                        let _ = fs::set_permissions(&target, perms);
                    }
                }
            }
        }
    }
    Ok((wt, profile))
}

fn capture_delta_bundle(
    worktree: &Path,
    scratch: &Path,
    exported_commit_oid: &str,
) -> Result<Option<(Vec<u8>, String)>> {
    git_ok(worktree, &["add", "-A", "--", "."])?;
    let diff = worker_git(
        worktree,
        &["diff", "--cached", "--quiet", exported_commit_oid, "--"],
    )?;
    match diff.status.code() {
        Some(0) => return Ok(None),
        Some(1) => {}
        _ => anyhow::bail!(
            "cannot inspect worker changes: {}",
            String::from_utf8_lossy(&diff.stderr).trim()
        ),
    }
    let staged = worker_git(worktree, &["diff", "--cached", "--quiet", "--"])?;
    if staged.status.code() == Some(1) {
        git_ok(
            worktree,
            &[
                "commit",
                "-q",
                "--no-gpg-sign",
                "-m",
                "Capture Qiao remote worker changes",
            ],
        )?;
    }
    git_ok(worktree, &["branch", "-f", "qiao-candidate", "HEAD"])?;
    let delta_path = scratch.join("delta.bundle");
    let delta_str = delta_path.to_str().context("non-UTF8 delta bundle path")?;
    let exclude = format!("^{exported_commit_oid}");
    git_ok(
        worktree,
        &[
            "bundle",
            "create",
            "-q",
            delta_str,
            &exclude,
            "refs/heads/qiao-candidate",
        ],
    )?;
    let bytes = fs::read(&delta_path)?;
    let sha = sha256_hex(&bytes);
    Ok(Some((bytes, sha)))
}

fn append_guidance_file(scratch: &Path, guidance: &[qiao_protocol::hub::RemoteJobGuidance]) {
    if guidance.is_empty() {
        return;
    }
    let path = scratch.join("qiao-guidance.md");
    if let Ok(mut file) = fs::OpenOptions::new().create(true).append(true).open(&path) {
        for item in guidance {
            let _ = writeln!(file, "\n## Guidance #{}\n{}\n", item.seq, item.content);
        }
    }
}

fn run_supervised_check(
    argv: &[String],
    cwd: &Path,
    timeouts: ExecutionTimeouts,
    cancel: &dyn Fn() -> Result<bool>,
    node_id: &str,
    template_binding: Option<&qiao_protocol::hub::CheckBinding>,
) -> Result<(i32, String, Option<CheckReceipt>, ContainmentLevel, CleanupStatus)> {
    let outcome = qiao_sys::supervisor::run_check_command_sync(argv, cwd, timeouts, cancel)?;
    let mut combined = outcome.stdout;
    if !outcome.stderr.is_empty() {
        if !combined.is_empty() && !combined.ends_with(b"\n") {
            combined.push(b'\n');
        }
        combined.extend_from_slice(&outcome.stderr);
    }
    if combined.len() > MAX_CHECK_LOG_BYTES {
        let start = combined.len() - MAX_CHECK_LOG_BYTES;
        combined.drain(..start);
    }
    let log_text = String::from_utf8_lossy(&combined).into_owned();
    let log_sha256 = sha256_hex(log_text.as_bytes());
    let receipt = if let Some(tpl) = template_binding {
        let mut binding = tpl.clone();
        binding.worker_node_id = node_id.to_owned();
        if let Some(os) = TargetOs::current() {
            binding.os = os;
        }
        if let Some(arch) = TargetArch::current() {
            binding.arch = arch;
        }
        binding.containment_level = outcome.containment;
        Some(CheckReceipt {
            binding,
            exit_code: outcome.exit_code,
            log_sha256,
        })
    } else {
        None
    };
    Ok((
        outcome.exit_code,
        log_text,
        receipt,
        outcome.containment,
        outcome.cleanup,
    ))
}

fn is_fenced_error(err: &anyhow::Error) -> bool {
    let msg = format!("{err:#}");
    msg.contains("Hub HTTP 403") || msg.contains("Hub HTTP 409") || msg.contains("Hub HTTP 401")
}

/// Execute one assigned remote job end-to-end with RTT-deducted lease watchdog, live activity
/// streaming, sanitized workspace materialization, delta bundle upload, and cleanup attestation.
pub fn execute_assignment<C: HubClient + 'static>(
    client: Arc<C>,
    endpoint: Endpoint,
    node_id: String,
    bearer: String,
    assignment: RemoteJobAssignment,
) -> Result<RemoteJobResult> {
    let job_id = assignment.job_id.clone();
    let claim_token = assignment.claim_token.clone();
    let spec = assignment.spec.clone();

    let scratch = tempfile::Builder::new()
        .prefix(&format!("qiao-worker-{job_id}-"))
        .tempdir()
        .context("create worker scratch directory")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(scratch.path(), fs::Permissions::from_mode(0o700));
    }

    let cancel_flag = Arc::new(AtomicBool::new(false));
    let done_flag = Arc::new(AtomicBool::new(false));
    let scratch_path = scratch.path().to_path_buf();

    // Start RTT-deducted heartbeat & watchdog thread immediately upon claim (Design §2.2 / F9).
    let hb_handle = {
        let client = Arc::clone(&client);
        let ep = endpoint.clone();
        let bearer = bearer.clone();
        let node_id = node_id.clone();
        let job_id = job_id.clone();
        let claim_token = claim_token.clone();
        let cancel_flag = Arc::clone(&cancel_flag);
        let done_flag = Arc::clone(&done_flag);
        let guidance_dir = scratch_path.clone();
        let initial_ttl = Duration::from_millis(assignment.lease_ttl_ms.max(3_000) as u64);
        thread::spawn(move || {
            let mut hb_seq: u64 = 0;
            let mut kill_deadline =
                Instant::now() + initial_ttl.saturating_sub(WATCHDOG_SAFETY_MARGIN);
            let mut next_hb = Instant::now() + (initial_ttl / 3).clamp(Duration::from_millis(500), Duration::from_secs(4));
            while !done_flag.load(Ordering::Acquire) {
                let now = Instant::now();
                if now >= kill_deadline {
                    cancel_flag.store(true, Ordering::Release);
                    break;
                }
                if now >= next_hb {
                    hb_seq += 1;
                    let t_req_sent = Instant::now();
                    let path = format!("/v1/jobs/{job_id}/heartbeat");
                    let body = json!({
                        "node_id": node_id,
                        "claim_token": claim_token,
                        "hb_seq": hb_seq,
                    });
                    match client.post_json(&ep, &path, &bearer, &body) {
                        Ok(raw) => {
                            if let Ok(reply) = serde_json::from_value::<RemoteJobHeartbeatReply>(raw)
                                && reply.hb_seq == hb_seq
                            {
                                let ttl = Duration::from_millis(reply.ttl_remaining_ms.max(0) as u64);
                                kill_deadline = t_req_sent + ttl.saturating_sub(WATCHDOG_SAFETY_MARGIN);
                                next_hb = Instant::now()
                                    + (ttl / 3).clamp(Duration::from_millis(500), Duration::from_secs(4));
                                if reply.cancel_requested {
                                    cancel_flag.store(true, Ordering::Release);
                                    break;
                                }
                                if !reply.guidance.is_empty() {
                                    append_guidance_file(&guidance_dir, &reply.guidance);
                                }
                            } else {
                                next_hb = Instant::now() + Duration::from_secs(1);
                            }
                        }
                        Err(e) if is_fenced_error(&e) => {
                            cancel_flag.store(true, Ordering::Release);
                            break;
                        }
                        Err(_) => {
                            next_hb = Instant::now() + Duration::from_secs(1);
                        }
                    }
                }
                thread::sleep(Duration::from_millis(100));
            }
        })
    };

    let cancel = || Ok(cancel_flag.load(Ordering::Acquire));
    let mut containment = qiao_sys::process_tree::containment_capability();
    let mut cleanup = CleanupStatus::VerifiedEmpty;
    let mut recorded_receipt: Option<CheckReceipt> = None;
    let mut recorded_check_log: Option<String> = None;

    let exec_outcome: Result<RemoteJobResult> = (|| {
        // 1. Download and materialize sanitized workspace snapshot if provided.
        let (work_dir, filemode_native) = if let (Some(exported_oid), Some(expected_sha)) =
            (&spec.exported_commit_oid, &spec.snapshot_sha256)
        {
            let snap_path = format!("/v1/jobs/{job_id}/snapshot");
            let snap_bytes =
                client.download_bytes(&endpoint, &snap_path, &bearer, &claim_token)?;
            ensure!(
                sha256_hex(&snap_bytes) == *expected_sha,
                "downloaded snapshot bundle SHA-256 mismatch"
            );
            let (wt, profile) =
                materialize_workspace(scratch.path(), &snap_bytes, exported_oid)?;
            (wt, profile.filemode_native)
        } else {
            let empty = scratch.path().join("empty");
            fs::create_dir_all(&empty)?;
            (empty, cfg!(unix))
        };

        let timeouts = ExecutionTimeouts::new(
            Some(Duration::from_secs(spec.idle_timeout_secs.max(1))),
            Duration::from_secs(spec.wall_timeout_secs.max(1)),
        );

        // 2. Run deterministic check command directly under platform supervisor when requested.
        let mut check_exit: Option<i32> = None;
        if spec.kind == RemoteJobKind::CheckOnly || !spec.check_command.is_empty() {
            let (code, log, receipt, c_level, c_status) = run_supervised_check(
                &spec.check_command,
                &work_dir,
                timeouts,
                &cancel,
                &node_id,
                spec.check_binding.as_ref(),
            )?;
            containment = c_level;
            cleanup = c_status;
            check_exit = Some(code);
            recorded_check_log = Some(log);
            recorded_receipt = receipt;
        }

        if spec.kind == RemoteJobKind::CheckOnly {
            let ok = check_exit == Some(0);
            return Ok(RemoteJobResult {
                ok,
                summary: Some(if ok {
                    "remote deterministic check passed".into()
                } else {
                    format!(
                        "remote deterministic check failed with exit code {}",
                        check_exit.unwrap_or(1)
                    )
                }),
                error: (!ok).then(|| {
                    format!(
                        "check failed with exit code {}",
                        check_exit.unwrap_or(1)
                    )
                }),
                filemode_native,
                explicit_mode_changes: BTreeMap::new(),
                has_delta_bundle: false,
                delta_sha256: None,
                check_receipt: recorded_receipt.clone(),
                check_log: recorded_check_log.clone(),
                containment_level: Some(containment),
                cleanup_status: Some(cleanup),
            });
        }

        // 3. Build prompt (injecting deterministic check evidence if a check ran before review).
        let mut prompt = spec.prompt.clone();
        if spec.kind == RemoteJobKind::AgentEdit {
            let gpath = scratch.path().join("qiao-guidance.md");
            prompt.push_str(&format!(
                "\nIf operator guidance arrives during execution, it will be written to {}.",
                gpath.display()
            ));
        }
        if let Some(ref receipt) = recorded_receipt {
            let excerpt = recorded_check_log
                .as_deref()
                .map(|s| {
                    if s.len() > 4096 {
                        &s[s.len() - 4096..]
                    } else {
                        s
                    }
                })
                .unwrap_or("");
            prompt.push_str(&format!(
                "\n\n[Qiao Supervisor Check Receipt]\nnode: {}\nplatform: {}/{}\ncontainment: {:?}\nexit_code: {}\nlog_sha256: {}\nlog_tail:\n{}\n",
                receipt.binding.worker_node_id,
                receipt.binding.os.as_str(),
                receipt.binding.arch.as_str(),
                receipt.binding.containment_level,
                receipt.exit_code,
                receipt.log_sha256,
                excerpt
            ));
        }

        // 4. Execute native agent with live observation batching -> Hub `/v1/jobs/<id>/activity`.
        let obs_buffer: Mutex<(Vec<Observation>, Instant)> =
            Mutex::new((Vec::new(), Instant::now()));
        let flush_obs = |force: bool| {
            let batch = {
                let Ok(mut guard) = obs_buffer.lock() else {
                    return;
                };
                if guard.0.is_empty()
                    || (!force && guard.0.len() < 8 && guard.1.elapsed() < Duration::from_millis(400))
                {
                    return;
                }
                guard.1 = Instant::now();
                std::mem::take(&mut guard.0)
            };
            let act_path = format!("/v1/jobs/{job_id}/activity");
            let body = json!({
                "node_id": node_id,
                "claim_token": claim_token,
                "observations": batch,
            });
            let _ = client.post_json(&endpoint, &act_path, &bearer, &body);
        };
        let on_activity = |obs: &Observation| -> Result<()> {
            if let Ok(mut guard) = obs_buffer.lock() {
                guard.0.push(obs.clone());
            }
            flush_obs(false);
            Ok(())
        };

        let edit = spec.kind == RemoteJobKind::AgentEdit;
        let summary = qiao_agents::run_observed_with_options(
            &spec.agent,
            &work_dir,
            &prompt,
            edit,
            ExecutionOptions {
                model: spec.model.as_deref(),
                reasoning_effort: spec.reasoning_effort.as_deref(),
                timeouts,
                ..Default::default()
            },
            &cancel,
            WorkerHooks {
                on_start: &|_| Ok(()),
                on_activity: &on_activity,
                ..Default::default()
            },
        );
        flush_obs(true);
        let summary = summary?;
        ensure!(!cancel_flag.load(Ordering::Acquire), "job cancelled or lease expired");

        // 5. Capture and upload delta.bundle for AgentEdit jobs.
        let mut has_delta_bundle = false;
        let mut delta_sha256 = None;
        if edit && let Some(exported_oid) = &spec.exported_commit_oid {
            if let Some((bundle_bytes, sha)) =
                capture_delta_bundle(&work_dir, scratch.path(), exported_oid)?
            {
                let upload_path = format!("/v1/jobs/{job_id}/bundle");
                let reply = client.upload_bytes(
                    &endpoint,
                    &upload_path,
                    &bearer,
                    &claim_token,
                    &bundle_bytes,
                )?;
                ensure!(
                    reply["bundle_sha256"].as_str() == Some(sha.as_str()),
                    "Hub bundle upload digest mismatch"
                );
                has_delta_bundle = true;
                delta_sha256 = Some(sha);
            }
        }

        Ok(RemoteJobResult {
            ok: true,
            summary: Some(summary),
            error: None,
            filemode_native,
            explicit_mode_changes: BTreeMap::new(),
            has_delta_bundle,
            delta_sha256,
            check_receipt: recorded_receipt.clone(),
            check_log: recorded_check_log.clone(),
            containment_level: Some(containment),
            cleanup_status: Some(cleanup),
        })
    })();

    // Stop heartbeat thread cleanly before posting terminal state.
    done_flag.store(true, Ordering::Release);
    let _ = hb_handle.join();

    let final_result = match exec_outcome {
        Ok(res) => res,
        Err(err) => RemoteJobResult {
            ok: false,
            summary: None,
            error: Some(format!("{err:#}")),
            filemode_native: cfg!(unix),
            explicit_mode_changes: BTreeMap::new(),
            has_delta_bundle: false,
            delta_sha256: None,
            check_receipt: recorded_receipt,
            check_log: recorded_check_log,
            containment_level: Some(containment),
            cleanup_status: Some(cleanup),
        },
    };

    // Submit final result (with idempotent retry on transient transport errors).
    let complete_path = format!("/v1/jobs/{job_id}/complete");
    let complete_body = json!({
        "node_id": node_id,
        "claim_token": claim_token,
        "result": final_result,
    });
    for attempt in 0..3 {
        match client.post_json(&endpoint, &complete_path, &bearer, &complete_body) {
            Ok(_) => break,
            Err(e) if is_fenced_error(&e) || attempt == 2 => break,
            Err(_) => thread::sleep(Duration::from_millis(250)),
        }
    }

    // Always emit cleanup attestation /stopped (F10), even after cancel or lease expiry.
    let stopped_path = format!("/v1/jobs/{job_id}/stopped");
    let stopped_body = json!({
        "node_id": node_id,
        "claim_token": claim_token,
        "cleanup_status": cleanup,
        "containment_level": containment,
    });
    let _ = client.post_json(&endpoint, &stopped_path, &bearer, &stopped_body);

    Ok(final_result)
}
