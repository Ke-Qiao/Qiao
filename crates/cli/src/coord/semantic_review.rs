//! Cross-run semantic contradiction review engine (Phase 4 / RFC Section 7 Phase 4):
//! Inspects combined multi-run diffs (even when Git `merge-tree` is completely clean across
//! disjoint files) using a read-only adversarial reviewer agent to detect interface/unit/protocol/
//! state-machine semantic contradictions (e.g., Run A returns ms while Run B assumes secs).
use super::{merge_tree, open_store, project_identity, sync_run_record_if_present};
use crate::{config, git};
use anyhow::{Context, Result, ensure};
use qiao_agents::{ExecutionOptions, ExecutionTimeouts, WorkerHooks};
use qiao_core::{Inbox, crypto::sha256_hex, state_machine::now_epoch_ms};
use qiao_protocol::{collisions::Touch, coordination::*, redaction::scrub_diagnostic};
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    fmt::Write as _,
    path::Path,
    time::Duration,
};

const DEFAULT_SEMANTIC_REVIEW_TIMEOUT_SECS: u64 = 45;
const MAX_DIFF_BYTES_PER_RUN: usize = 16 * 1024;
const MAX_TOTAL_PROMPT_DIFF_BYTES: usize = 48 * 1024;

pub struct SemanticReviewRequest<'a> {
    pub project_root: &'a Path,
    pub run_uuids: Option<&'a [String]>,
    pub target_ref: Option<&'a str>,
    pub agent: Option<&'a str>,
}

#[derive(Debug, Deserialize)]
struct RawSemanticVerdict {
    verdict: String,
    #[serde(default)]
    summary: String,
    #[serde(default)]
    findings: Vec<CoordSemanticFinding>,
}

fn env_truthy(name: &str) -> bool {
    env::var(name)
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
}

fn review_timeout() -> Duration {
    let secs = env::var("QIAO_COORD_SEMANTIC_TIMEOUT_SECS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(|s| s.clamp(1, 180))
        .unwrap_or(DEFAULT_SEMANTIC_REVIEW_TIMEOUT_SECS);
    Duration::from_secs(secs)
}

fn pick_reviewer_agent(explicit: Option<&str>) -> Option<String> {
    if let Some(agent) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(agent.to_owned());
    }
    if let Ok(env_agent) = env::var("QIAO_COORD_SEMANTIC_AGENT") {
        let trimmed = env_agent.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_owned());
        }
    }
    let discovered = qiao_agents::discover();
    for preferred in ["claude", "codex", "agy-cli"] {
        if discovered
            .iter()
            .any(|a| a.id == preferred && a.executable.is_some())
        {
            return Some(preferred.to_owned());
        }
    }
    None
}

fn extract_json_object(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    if trimmed.starts_with('{') && trimmed.ends_with('}') {
        return Some(trimmed);
    }
    if let Some(start) = trimmed.find("```json") {
        let rest = &trimmed[start + 7..];
        if let Some(end) = rest.find("```") {
            return Some(rest[..end].trim());
        }
    }
    let first = trimmed.find('{')?;
    let last = trimmed.rfind('}')?;
    (last > first).then_some(&trimmed[first..=last])
}

fn truncate_utf8(mut s: String, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s.truncate(end);
    s.push_str("\n... (truncated)");
    s
}

fn semantic_collision_id(target_ref: Option<&str>, run_uuids: &[String]) -> String {
    let sorted: BTreeSet<&str> = run_uuids.iter().map(String::as_str).collect();
    let joined = sorted.into_iter().collect::<Vec<_>>().join(",");
    let raw = format!("l4_semantic:{}:{joined}", target_ref.unwrap_or("HEAD"));
    format!("l4_semantic:{}", &sha256_hex(raw.as_bytes())[..16])
}

pub fn run_semantic_review(req: SemanticReviewRequest<'_>) -> Result<CoordSemanticReviewResponse> {
    let project = git::project(req.project_root)?;
    let (project_id, _, _) = project_identity(&project.root)?;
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
            out.push(store.get_run(u)?.unwrap_or(run));
        }
        out
    } else {
        let initial = store.list_runs(false)?;
        for r in &initial {
            let _ = sync_run_record_if_present(&mut store, &r.db_path);
        }
        store.list_runs(false)?
    };

    let run_uuids: Vec<String> = selected_runs.iter().map(|r| r.run_uuid.clone()).collect();
    if selected_runs.len() < 2 {
        return Ok(CoordSemanticReviewResponse {
            project_id,
            target_ref: resolved_ref,
            target_tip_oid: tip,
            runs: run_uuids,
            reviewer_agent: None,
            verdict: "skipped".into(),
            summary: "cross-run semantic review requires at least 2 active or unlanded runs".into(),
            findings: Vec::new(),
            collision_id: None,
        });
    }

    if env_truthy("QIAO_COORD_SEMANTIC_OFFLINE") {
        return Ok(CoordSemanticReviewResponse {
            project_id,
            target_ref: resolved_ref,
            target_tip_oid: tip,
            runs: run_uuids,
            reviewer_agent: None,
            verdict: "skipped".into(),
            summary: "semantic review skipped because QIAO_COORD_SEMANTIC_OFFLINE is enabled".into(),
            findings: Vec::new(),
            collision_id: None,
        });
    }

    let Some(agent) = pick_reviewer_agent(req.agent) else {
        return Ok(CoordSemanticReviewResponse {
            project_id,
            target_ref: resolved_ref,
            target_tip_oid: tip,
            runs: run_uuids,
            reviewer_agent: None,
            verdict: "skipped".into(),
            summary: "no native read-only reviewer agent available".into(),
            findings: Vec::new(),
            collision_id: None,
        });
    };

    let run_map: BTreeMap<String, CoordRunRecord> = selected_runs
        .iter()
        .map(|r| (r.run_uuid.clone(), r.clone()))
        .collect();

    // Collect bounded per-run diffs relative to each run's base commit.
    let mut diff_dossier = String::new();
    let mut total_bytes = 0usize;
    for run in &selected_runs {
        let snap_oid = if let Some(cand) = &run.candidate_oid {
            Some(cand.clone())
        } else if let Ok(inbox) = Inbox::open_read_only(&run.db_path)
            && let Ok(Some(proj)) = inbox.project()
            && let Ok(inputs) = inbox.radar_inputs()
            && let Some(task) = inputs.tasks.first()
        {
            if let Some(commit) = task.commit.as_deref().filter(|_| task.status == "completed") {
                Some(commit.to_owned())
            } else if let Some(tree) = task.native_cwd.as_deref().or(task.worktree.as_deref()) {
                merge_tree::capture_ephemeral_commit(&proj, tree).ok()
            } else {
                None
            }
        } else {
            None
        };

        let _ = writeln!(
            diff_dossier,
            "### Run `{}`\nSummary: {}\nStatus: {}\n",
            run.run_uuid,
            scrub_diagnostic(&run.request_summary),
            run.run_status
        );
        if let Some(oid) = snap_oid {
            let raw_diff = git::git(
                &project.root,
                &[
                    "diff",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--no-color",
                    &run.base_oid,
                    &oid,
                    "--",
                ],
            )
            .unwrap_or_default();
            let remaining = MAX_TOTAL_PROMPT_DIFF_BYTES.saturating_sub(total_bytes);
            let cap = remaining.min(MAX_DIFF_BYTES_PER_RUN);
            let trimmed = truncate_utf8(scrub_diagnostic(&raw_diff), cap);
            total_bytes += trimmed.len();
            let _ = writeln!(diff_dossier, "```diff\n{trimmed}\n```\n");
        } else {
            let _ = writeln!(diff_dossier, "(no committed or working diff observed yet)\n");
        }
    }

    let prompt = format!(
        "You are Qiao's read-only Cross-Run Adversarial Semantic Reviewer. Do NOT modify any files or run mutating commands.\n\
         Analyze the following parallel runs targeting the same Git branch. Even if they touch disjoint files and merge cleanly in Git,\n\
         check for semantic contradictions: mismatched units (e.g. ms vs secs), incompatible function/API contracts, conflicting state machines,\n\
         contradictory retry/timeout policies, or broken cross-file assumptions.\n\
         Return ONLY one JSON object matching:\n\
         {{\"verdict\":\"approve|request_changes\",\"summary\":\"concise summary\",\"findings\":[{{\"severity\":\"critical|high|medium|low\",\"title\":\"short title\",\"detail\":\"specific explanation\",\"files\":[\"path\"],\"runs\":[\"run_uuid\"]}}]}}\n\n\
         ## Parallel Runs Dossier\n{diff_dossier}"
    );

    let timeout = review_timeout();
    let timeouts = ExecutionTimeouts {
        idle: Some(timeout),
        wall: timeout,
    };
    let proxy = config::worker_proxy().ok();
    // Execute inside an isolated empty tempdir so the reviewer can never mutate the source repo.
    let empty_dir = tempfile::tempdir()?;
    let raw = qiao_agents::run_observed_with_options(
        &agent,
        empty_dir.path(),
        &prompt,
        false,
        ExecutionOptions {
            timeouts,
            worker_proxy: proxy.as_ref(),
            ..Default::default()
        },
        &|| Ok(false),
        WorkerHooks {
            on_start: &|_| Ok(()),
            on_activity: &|_| Ok(()),
            ..Default::default()
        },
    )
    .with_context(|| format!("cross-run semantic review with agent {agent} failed"))?;

    let json_slice =
        extract_json_object(&raw).context("semantic reviewer did not return a JSON object")?;
    let parsed: RawSemanticVerdict =
        serde_json::from_str(json_slice).context("parse semantic review JSON verdict")?;
    let normalized_verdict = match parsed.verdict.trim().to_ascii_lowercase().as_str() {
        "approve" | "approved" => "approve".to_owned(),
        "request_changes" | "reject" | "conflict" => "request_changes".to_owned(),
        other => {
            ensure!(
                false,
                "invalid semantic review verdict {other:?}; expected approve|request_changes"
            );
            unreachable!()
        }
    };

    let cid = semantic_collision_id(resolved_ref.as_deref(), &run_uuids);
    let collision_id_out = if normalized_verdict == "request_changes" {
        let now = now_epoch_ms();
        let max_sev = if parsed
            .findings
            .iter()
            .any(|f| f.severity.eq_ignore_ascii_case("critical"))
        {
            CoordSeverity::Critical
        } else {
            CoordSeverity::High
        };
        let label = parsed
            .findings
            .first()
            .map(|f| f.title.clone())
            .filter(|s| !s.trim().is_empty())
            .or_else(|| (!parsed.summary.trim().is_empty()).then(|| parsed.summary.clone()));
        let participants: Vec<CoordCollisionParticipant> = run_uuids
            .iter()
            .map(|u| {
                let run = run_map.get(u);
                CoordCollisionParticipant {
                    run_uuid: u.clone(),
                    task_id: run.and_then(|r| r.candidate_task_id).unwrap_or(0),
                    attempt: 1,
                    agent: agent.clone(),
                    status: run
                        .map(|r| r.run_status.clone())
                        .unwrap_or_else(|| "unknown".into()),
                    touch: Touch::Committed,
                    base_hunks: Vec::new(),
                }
            })
            .collect();
        store.upsert_collision(&CoordCollisionRecord {
            collision_id: cid.clone(),
            scope: CollisionScope::CrossRun,
            detection_level: DetectionLevel::L4Verify,
            severity: max_sev,
            state: CollisionState::Open,
            path: "(semantic review)".into(),
            symbol: label,
            participants,
            merge_tree_conflict: false,
            first_seen_ms: now,
            updated_at_ms: now,
        })?;
        Some(cid)
    } else {
        let _ = store.resolve_collision_by_id(&cid);
        None
    };

    Ok(CoordSemanticReviewResponse {
        project_id,
        target_ref: resolved_ref,
        target_tip_oid: tip,
        runs: run_uuids,
        reviewer_agent: Some(agent),
        verdict: normalized_verdict,
        summary: parsed.summary,
        findings: parsed.findings,
        collision_id: collision_id_out,
    })
}
