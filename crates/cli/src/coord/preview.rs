//! Event-driven L4-A (`git merge-tree`) and L4-B (ephemeral verified worktree)
//! combined pre-merge preview engine with build-cache reuse and persistent log caching.
use super::{merge_tree, open_store, project_identity, sync_run_record_if_present};
use crate::{background, config, git};
use anyhow::{Context, Result};
use qiao_core::{
    Inbox,
    crypto::sha256_hex,
    pipeline::{CheckStep, Project},
    state_machine::now_epoch_ms,
};
use qiao_protocol::{collisions::Touch, coordination::*};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, DirBuilder},
    io::ErrorKind,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::{Path, PathBuf},
};

pub struct PreviewRequest<'a> {
    pub project_root: &'a Path,
    pub run_uuids: Option<&'a [String]>,
    pub target_ref: Option<&'a str>,
    pub verify: bool,
    pub check: &'a [String],
    pub force: bool,
}

struct EphemeralWorktreeGuard {
    project_root: PathBuf,
    worktree_path: PathBuf,
}

impl Drop for EphemeralWorktreeGuard {
    fn drop(&mut self) {
        let _ = git::git(
            &self.project_root,
            &[
                "worktree",
                "remove",
                "--force",
                "--",
                &self.worktree_path.to_string_lossy(),
            ],
        );
        let _ = fs::remove_dir_all(&self.worktree_path);
    }
}

fn ensure_private_dir(dir: &Path) -> Result<()> {
    match DirBuilder::new().recursive(true).mode(0o700).create(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e.into()),
    }
    Ok(())
}

fn persist_verify_log(source_log: &Path, preview_dir: &Path, key_prefix: &str) -> Option<PathBuf> {
    if !source_log.is_file() {
        return None;
    }
    let dst = preview_dir.join(format!("verify-{key_prefix}.log"));
    if fs::copy(source_log, &dst).is_ok() {
        let _ = fs::set_permissions(&dst, fs::Permissions::from_mode(0o600));
        return Some(dst);
    }
    None
}

fn resolve_verify_checks(
    project_root: &Path,
    explicit_check: &[String],
    runs: &[CoordRunRecord],
) -> (Vec<String>, Vec<CheckStep>, Option<config::WorktreeSetup>) {
    let cfg = config::Config::load(Some(project_root)).unwrap_or_default();
    if !explicit_check.is_empty() {
        return (explicit_check.to_vec(), Vec::new(), cfg.worktree_setup);
    }
    for run in runs {
        if let Ok(Some(saved)) = background::saved_config(&run.db_path) {
            if !saved.check.is_empty() {
                return (
                    saved.check,
                    Vec::new(),
                    saved.worktree_setup.or(cfg.worktree_setup),
                );
            }
            if let Some(steps) = saved.checks
                && !steps.is_empty()
            {
                return (
                    Vec::new(),
                    steps,
                    saved.worktree_setup.or(cfg.worktree_setup),
                );
            }
        }
    }
    if let Some(steps) = cfg.checks
        && !steps.is_empty()
    {
        return (Vec::new(), steps, cfg.worktree_setup);
    }
    (Vec::new(), Vec::new(), cfg.worktree_setup)
}

fn verify_collision_id(target_ref: Option<&str>, inputs: &[PreviewInputItem]) -> String {
    let uuids: BTreeSet<&str> = inputs.iter().map(|i| i.run_uuid.as_str()).collect();
    let joined = uuids.into_iter().collect::<Vec<_>>().join(",");
    let raw = format!("l4_verify:{}:{joined}", target_ref.unwrap_or("HEAD"));
    format!("l4_verify:{}", &sha256_hex(raw.as_bytes())[..16])
}

fn read_log_tail(path: &Path, max_bytes: usize) -> Option<String> {
    let bytes = fs::read(path).ok()?;
    let slice = if bytes.len() > max_bytes {
        &bytes[bytes.len() - max_bytes..]
    } else {
        &bytes
    };
    let text = String::from_utf8_lossy(slice).trim().to_owned();
    (!text.is_empty()).then_some(text)
}

pub fn run_preview(req: PreviewRequest<'_>) -> Result<CoordPreviewResponse> {
    let project = git::project(req.project_root)?;
    let (project_id, _, state_dir) = project_identity(&project.root)?;
    let (_, mut store) = open_store(&project.root)?;

    let resolved_ref = req
        .target_ref
        .map(str::to_owned)
        .or_else(|| project.branch.clone());
    let tip = match &resolved_ref {
        Some(r) => git::git(
            &project.root,
            &["rev-parse", "--verify", &format!("{r}^{{commit}}")],
        )?,
        None => project.base.clone(),
    };

    let selected_runs: Vec<CoordRunRecord> = if let Some(uuids) = req.run_uuids {
        let mut out = Vec::new();
        for u in uuids {
            let run = store
                .get_run(u)?
                .with_context(|| format!("unknown run_uuid {u}"))?;
            let _ = sync_run_record_if_present(&mut store, &run.db_path);
            let refreshed = store.get_run(u)?.unwrap_or(run);
            out.push(refreshed);
        }
        out
    } else {
        // Default to active delivery queue order, or all unlanded runs.
        let q = store.list_delivery_queue(resolved_ref.as_deref(), false)?;
        if !q.is_empty() {
            let mut out = Vec::new();
            for entry in q {
                if let Some(r) = store.get_run(&entry.run_uuid)? {
                    let _ = sync_run_record_if_present(&mut store, &r.db_path);
                    if let Some(refreshed) = store.get_run(&entry.run_uuid)? {
                        out.push(refreshed);
                    }
                }
            }
            out
        } else {
            let initial = store.list_runs(false)?;
            for r in &initial {
                let _ = sync_run_record_if_present(&mut store, &r.db_path);
            }
            store.list_runs(false)?
        }
    };

    let run_map: BTreeMap<String, CoordRunRecord> = selected_runs
        .iter()
        .map(|r| (r.run_uuid.clone(), r.clone()))
        .collect();

    let mut items = Vec::new();
    for run in &selected_runs {
        if let Some(cand) = &run.candidate_oid {
            items.push((run.run_uuid.clone(), run.base_oid.clone(), cand.clone(), true));
        } else if let Ok(inbox) = Inbox::open_read_only(&run.db_path)
            && let Ok(Some(proj)) = inbox.project()
            && let Ok(inputs) = inbox.radar_inputs()
            && let Some(task) = inputs.tasks.first()
        {
            if let Some(commit) = task.commit.as_deref().filter(|_| task.status == "completed") {
                items.push((run.run_uuid.clone(), proj.base, commit.to_owned(), true));
            } else if let Some(tree) = task.native_cwd.as_deref().or(task.worktree.as_deref())
                && let Ok(snap) = merge_tree::capture_ephemeral_commit(&proj, tree)
            {
                items.push((run.run_uuid.clone(), proj.base, snap, false));
            }
        }
    }

    let mut response = merge_tree::preview_sequence(
        &project.root,
        &project_id,
        resolved_ref.as_deref(),
        &tip,
        &items,
    )?;
    let kind = if items.len() == 2 {
        PreviewKind::Pairwise
    } else {
        PreviewKind::QueuePrefix
    };
    let base_key = merge_tree::preview_cache_key(kind, &tip, &response.inputs);

    if !req.verify {
        if store.cached_preview_verify(&base_key)?.is_none() {
            store.save_preview(
                &base_key,
                kind,
                resolved_ref.as_deref(),
                &tip,
                &response.inputs,
                response.merge_status,
                response.merged_tree_oid.as_deref(),
                &response.conflicted_paths,
            )?;
        }
        return Ok(response);
    }

    // L4-B only runs on a clean L4-A merged tree.
    let Some(merged_tree_oid) = response.merged_tree_oid.clone() else {
        response.verify_status = Some("skipped".into());
        store.save_preview_with_verify(
            &base_key,
            kind,
            resolved_ref.as_deref(),
            &tip,
            &response.inputs,
            response.merge_status,
            None,
            &response.conflicted_paths,
            "skipped",
            None,
        )?;
        return Ok(response);
    };

    let (check_cmd, check_steps, worktree_setup) =
        resolve_verify_checks(&project.root, req.check, &selected_runs);
    if check_cmd.is_empty() && check_steps.is_empty() {
        response.verify_status = Some("skipped".into());
        response.verify_error = Some(
            "no verification command configured (pass --check or configure .qiao.toml checks)".into(),
        );
        store.save_preview_with_verify(
            &base_key,
            kind,
            resolved_ref.as_deref(),
            &tip,
            &response.inputs,
            response.merge_status,
            Some(&merged_tree_oid),
            &response.conflicted_paths,
            "skipped",
            None,
        )?;
        return Ok(response);
    }

    let check_fingerprint = serde_json::to_string(&(&check_cmd, &check_steps))?;
    let verify_key = sha256_hex(format!("{base_key}:{check_fingerprint}").as_bytes());
    let key_prefix = &verify_key[..12];

    if !req.force
        && let Some((cached_status, cached_log)) = store.cached_preview_verify(&verify_key)?
    {
        response.verify_status = Some(cached_status.clone());
        response.verify_log_path = cached_log.clone();
        if cached_status == "failed" {
            response.verify_error = cached_log
                .as_deref()
                .and_then(|p| read_log_tail(p, 1024))
                .or_else(|| Some("cached L4-B combined verification failed".into()));
        }
        return Ok(response);
    }

    let preview_dir = state_dir.join("preview");
    ensure_private_dir(&preview_dir)?;

    let synthetic_oid = git::git(
        &project.root,
        &[
            "commit-tree",
            &merged_tree_oid,
            "-p",
            &tip,
            "-m",
            "Qiao L4-B pre-merge preview",
        ],
    )?;

    let preview_project = Project {
        base: tip.clone(),
        ..project.clone()
    };
    let wt_dest = preview_dir.join(format!("wt-{key_prefix}-{}", now_epoch_ms()));
    let wt_path = git::worktree_at(&preview_project, &wt_dest, &synthetic_oid)?;
    let _guard = EphemeralWorktreeGuard {
        project_root: project.root.clone(),
        worktree_path: wt_path.clone(),
    };

    let cache_root = state_dir.join("build-cache-root");
    let build_cache_dir = git::resolve_project_cache_dir(&preview_project, &cache_root)
        .ok()
        .flatten();
    let options = git::IntegrateOptions {
        build_cache_dir: build_cache_dir.as_deref(),
        steps: &check_steps,
        setup: worktree_setup.as_ref(),
        ..Default::default()
    };

    let wt_log_path = git::admin(&wt_path)
        .ok()
        .map(|d| d.join("qiao-check.log"));
    let verify_outcome = git::verify_worktree(
        &preview_project,
        wt_path.clone(),
        &synthetic_oid,
        &check_cmd,
        options,
        &|| Ok(false),
        &|_, _, _| Ok(()),
    );

    let persisted_log = wt_log_path
        .as_deref()
        .and_then(|src| persist_verify_log(src, &preview_dir, key_prefix));
    let cid = verify_collision_id(resolved_ref.as_deref(), &response.inputs);

    match verify_outcome {
        Ok(change) => {
            if let Some(dir) = change.artifacts {
                drop(dir);
            }
            response.verify_status = Some("passed".into());
            response.verify_log_path = persisted_log.clone();
            response.verify_error = None;
            store.save_preview_with_verify(
                &verify_key,
                kind,
                resolved_ref.as_deref(),
                &tip,
                &response.inputs,
                response.merge_status,
                Some(&merged_tree_oid),
                &response.conflicted_paths,
                "passed",
                persisted_log.as_deref(),
            )?;
            let _ = store.resolve_collision_by_id(&cid);
        }
        Err(err) => {
            let err_msg = format!("{err:#}");
            response.verify_status = Some("failed".into());
            response.verify_log_path = persisted_log.clone();
            response.verify_error = Some(err_msg);
            store.save_preview_with_verify(
                &verify_key,
                kind,
                resolved_ref.as_deref(),
                &tip,
                &response.inputs,
                response.merge_status,
                Some(&merged_tree_oid),
                &response.conflicted_paths,
                "failed",
                persisted_log.as_deref(),
            )?;
            let now = now_epoch_ms();
            let participants: Vec<CoordCollisionParticipant> = response
                .inputs
                .iter()
                .map(|item| {
                    let run = run_map.get(&item.run_uuid);
                    CoordCollisionParticipant {
                        run_uuid: item.run_uuid.clone(),
                        task_id: run.and_then(|r| r.candidate_task_id).unwrap_or(0),
                        attempt: 1,
                        agent: "integrator".into(),
                        status: run
                            .map(|r| r.run_status.clone())
                            .unwrap_or_else(|| "unknown".into()),
                        touch: Touch::Committed,
                        base_hunks: Vec::new(),
                    }
                })
                .collect();
            let scope = if response.inputs.len() >= 2 {
                CollisionScope::CrossRun
            } else {
                CollisionScope::IntraRun
            };
            let _ = store.upsert_collision(&CoordCollisionRecord {
                collision_id: cid,
                scope,
                detection_level: DetectionLevel::L4Verify,
                severity: CoordSeverity::Critical,
                state: CollisionState::Blocked,
                path: "(combined verification)".into(),
                symbol: resolved_ref.clone(),
                participants,
                merge_tree_conflict: false,
                first_seen_ms: now,
                updated_at_ms: now,
            });
        }
    }

    Ok(response)
}
