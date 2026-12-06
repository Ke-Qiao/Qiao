//! Generic `ConflictMediationEngine` for cross-run delivery queue conflict resolution (RFC 4.4 & C11).
//!
//! Runs a configured local native coding agent inside the retained delivery conflict worktree,
//! enforces zero leftover conflict markers, computes a bounded scrubbed `remerge-diff` excerpt,
//! and leaves the resulting commit ready for same-batch landed contract validation and re-verification.
use crate::{config, git};
use anyhow::{Context, Result, bail, ensure};
use qiao_agents::{ExecutionOptions, ExecutionTimeouts, WorkerHooks};
use qiao_core::{
    contracts::{DEFAULT_NATIVE_IDLE_TIMEOUT_SECS, DEFAULT_NATIVE_WALL_TIMEOUT_SECS},
    pipeline::ConflictResolver,
};
use qiao_protocol::redaction::scrub_diagnostic;
use serde_json::{Value, json};
use std::{path::Path, time::Duration};

const MAX_REMERGE_DIFF_BYTES: usize = 256 * 1024;

pub struct MediationRequest<'a> {
    pub project_root: &'a Path,
    pub worktree: &'a Path,
    pub base_oid: &'a str,
    pub expected_target_oid: &'a str,
    pub source_commit_oid: &'a str,
    pub conflicted_paths: &'a [String],
    pub ours_context: Value,
    pub theirs_context: Value,
    pub protected_contracts: &'a [String],
    pub resolver: &'a ConflictResolver,
}

pub struct MediationOutcome {
    pub commit_oid: String,
    pub remerge_diff_excerpt: String,
    pub remerge_diff_truncated: bool,
    pub resolver_agent: String,
}

fn unmerged_paths(worktree: &Path) -> Result<Vec<String>> {
    git::git_bytes(
        worktree,
        &["diff", "--name-only", "--diff-filter=U", "-z", "--"],
    )?
    .split(|b| *b == 0)
    .filter(|entry| !entry.is_empty())
    .map(|entry| Ok(std::str::from_utf8(entry)?.to_owned()))
    .collect()
}

fn has_conflict_markers_in_worktree(worktree: &Path, path: &str) -> Result<bool> {
    let full = worktree.join(path);
    if !full.is_file() {
        return Ok(false);
    }
    let bytes = std::fs::read(&full)?;
    let text = String::from_utf8_lossy(&bytes);
    Ok(text.lines().any(|line| {
        let trimmed = line.trim_start();
        trimmed.starts_with("<<<<<<<")
            || trimmed.starts_with("=======")
            || trimmed.starts_with(">>>>>>>")
    }))
}

fn ensure_no_markers_in_commit(worktree: &Path, commit: &str, paths: &[String]) -> Result<()> {
    for path in paths {
        let code = git::git_command(
            worktree,
            &[
                "--literal-pathspecs",
                "grep",
                "-a",
                "-q",
                "-E",
                "-e",
                "^[[:blank:]]*(<{7}|={7}|>{7})",
                commit,
                "--",
                path,
            ],
        )
        .status()?
        .code();
        match code {
            Some(1) => {}
            Some(0) => bail!("AI mediation left conflict markers in {path}"),
            _ => bail!("cannot inspect conflict markers in {path}"),
        }
    }
    Ok(())
}

pub fn mediate_delivery_conflict(req: &MediationRequest<'_>) -> Result<MediationOutcome> {
    req.resolver.validate()?;
    ensure!(
        req.worktree.is_dir(),
        "retained conflict worktree {} no longer exists",
        req.worktree.display()
    );
    let proxy = config::worker_proxy()?;
    if let Some(model) = &req.resolver.model {
        qiao_agents::models::ensure_available_with_proxy(
            &req.resolver.agent,
            model,
            &proxy,
            &|| Ok(false),
        )?;
    }

    let context_json = json!({
        "base_oid": req.base_oid,
        "target_tip_oid": req.expected_target_oid,
        "incoming_commit_oid": req.source_commit_oid,
        "conflicted_paths": req.conflicted_paths,
        "protected_landed_contracts": req.protected_contracts,
        "ours_target_branch": req.ours_context,
        "theirs_incoming_run": req.theirs_context,
    });
    let instruction = format!(
        "You are resolving a cross-run Git delivery replay conflict in the current worktree.\n\
         Preserve both the already-landed target branch intent (`ours_target_branch`) and the incoming run's intent (`theirs_incoming_run`).\n\
         Remove all conflict markers from the conflicted paths, stage the resolved files (including deletions), and commit if possible.\n\
         If you cannot run git commit, edit the conflicted files cleanly and Qiao will stage and commit your resolution.\n\
         CRITICAL RULES:\n\
         1. Do NOT modify or weaken any path listed in `protected_landed_contracts`.\n\
         2. If the two runs have a fundamental semantic contradiction (e.g. one deletes a capability the other extends), do NOT guess: exit non-zero and clearly explain the contradiction for the operator.\n\n\
         Conflict context (data)\n{}",
        scrub_diagnostic(&context_json.to_string()),
    );

    let timeouts = ExecutionTimeouts {
        idle: Some(Duration::from_secs(DEFAULT_NATIVE_IDLE_TIMEOUT_SECS)),
        wall: Duration::from_secs(u64::from(DEFAULT_NATIVE_WALL_TIMEOUT_SECS)),
    };
    qiao_agents::run_observed_with_options(
        &req.resolver.agent,
        req.worktree,
        &instruction,
        true,
        ExecutionOptions {
            model: req.resolver.model.as_deref(),
            reasoning_effort: req.resolver.reasoning_effort.as_deref(),
            timeouts,
            worker_proxy: Some(&proxy),
            ..Default::default()
        },
        &|| Ok(false),
        WorkerHooks {
            on_start: &|_| Ok(()),
            on_activity: &|_| Ok(()),
            ..Default::default()
        },
    )
    .with_context(|| {
        format!(
            "AI conflict resolver {} failed in retained worktree {}",
            req.resolver.agent,
            req.worktree.display()
        )
    })?;

    let current_head = git::git(req.worktree, &["rev-parse", "--verify", "HEAD^{commit}"])?;
    if current_head == req.expected_target_oid {
        // Agent edited conflicted files without committing — verify markers and commit cleanly.
        for path in req.conflicted_paths {
            ensure!(
                !has_conflict_markers_in_worktree(req.worktree, path)?,
                "AI resolver left conflict markers in {path}"
            );
        }
        git::git(req.worktree, &["add", "-A", "--"])?;
        let remaining = unmerged_paths(req.worktree)?;
        ensure!(
            remaining.is_empty(),
            "AI resolver left unmerged paths: {}",
            remaining.join(", ")
        );
        git::git(
            req.worktree,
            &[
                "commit",
                "--no-gpg-sign",
                "-m",
                &format!("AI-mediated delivery replay by {}", req.resolver.agent),
            ],
        )?;
    }

    let resolved_head = git::git(req.worktree, &["rev-parse", "--verify", "HEAD^{commit}"])?;
    ensure!(
        resolved_head != req.expected_target_oid,
        "AI resolver produced no commit on top of {}",
        req.expected_target_oid
    );
    ensure!(
        git::is_ancestor(req.project_root, req.expected_target_oid, &resolved_head)?,
        "AI-mediated commit {resolved_head} does not descend from {}",
        req.expected_target_oid
    );
    let remaining = unmerged_paths(req.worktree)?;
    ensure!(
        remaining.is_empty(),
        "AI-mediated worktree still has unmerged paths: {}",
        remaining.join(", ")
    );
    let porcelain = git::git(
        req.worktree,
        &["status", "--porcelain=v1", "--untracked-files=all"],
    )?;
    ensure!(
        porcelain.is_empty(),
        "AI-mediated worktree {} has uncommitted changes",
        req.worktree.display()
    );
    ensure_no_markers_in_commit(req.worktree, &resolved_head, req.conflicted_paths)?;

    let raw_diff = git::git(
        req.worktree,
        &[
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            req.expected_target_oid,
            &resolved_head,
            "--",
        ],
    )
    .unwrap_or_default();
    let scrubbed = scrub_diagnostic(&raw_diff);
    let truncated = scrubbed.len() > MAX_REMERGE_DIFF_BYTES;
    let excerpt = if truncated {
        scrubbed[..scrubbed.floor_char_boundary(MAX_REMERGE_DIFF_BYTES)].to_owned()
    } else {
        scrubbed
    };

    Ok(MediationOutcome {
        commit_oid: resolved_head,
        remerge_diff_excerpt: excerpt,
        remerge_diff_truncated: truncated,
        resolver_agent: req.resolver.agent.clone(),
    })
}
