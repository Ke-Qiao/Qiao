//! Tier 2 on-demand lightweight read-only AI intake triage (RFC Decision 3.2 & C20).
//!
//! Invoked only when `triage_mode` permits (`auto` on vague/gray-zone tickets, or explicit `ai`)
//! and the project Active Frontier is non-empty. Never writes to the repo and always falls back
//! safely to the deterministic Tier 1 outcome when offline, unavailable, timed out, or malformed.
use super::{
    brief,
    triage::{TriageInput, TriageOutcome, find_overlapping_paths},
};
use crate::config;
use anyhow::{Context, Result, bail};
use qiao_agents::{ExecutionOptions, ExecutionTimeouts, WorkerHooks};
use qiao_core::{
    coord_store::{CoordStore, NewTicketDep},
    write_scope::validate_scope_globs,
};
use qiao_protocol::{coordination::*, redaction::scrub_diagnostic};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    env,
    path::Path,
    time::Duration,
};

const DEFAULT_AI_TRIAGE_TIMEOUT_SECS: u64 = 25;

#[derive(Debug, Deserialize)]
struct AiDepSpec {
    kind: String,
    id: String,
    #[serde(default)]
    reason: Option<String>,
}

#[derive(Debug, Deserialize)]
struct AiTriageVerdict {
    #[serde(default)]
    predicted_paths: Vec<String>,
    #[serde(default)]
    decision: String,
    #[serde(default)]
    depends_on: Vec<AiDepSpec>,
    #[serde(default)]
    duplicate_of: Option<String>,
    #[serde(default)]
    split_suggestions: Vec<String>,
    #[serde(default)]
    rationale: String,
}

fn env_truthy(name: &str) -> bool {
    env::var(name)
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
}

fn triage_timeout() -> Duration {
    let secs = env::var("QIAO_COORD_TRIAGE_TIMEOUT_SECS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(|s| s.clamp(1, 120))
        .unwrap_or(DEFAULT_AI_TRIAGE_TIMEOUT_SECS);
    Duration::from_secs(secs)
}

fn tokenize_keywords(text: &str) -> BTreeSet<String> {
    const STOP: &[&str] = &[
        "the", "and", "for", "with", "that", "this", "from", "into", "update", "fix", "add",
        "change", "implement", "support", "task", "run",
    ];
    text.split(|c: char| !c.is_alphanumeric() && c != '_')
        .map(|tok| tok.to_ascii_lowercase())
        .filter(|tok| tok.chars().count() >= 3 && !STOP.contains(&tok.as_str()))
        .collect()
}

fn has_gray_zone_keyword_overlap(
    input: &TriageInput<'_>,
    runs: &[CoordRunRecord],
    tickets: &[CoordTicketRecord],
) -> bool {
    let incoming = tokenize_keywords(&format!("{} {}", input.title, input.request));
    if incoming.is_empty() {
        return false;
    }
    for run in runs {
        if matches!(
            run.run_status.as_str(),
            "delivered" | "cancelled" | "superseded" | "failed"
        ) {
            continue;
        }
        let other = tokenize_keywords(&run.request_summary);
        if incoming.intersection(&other).count() >= 2 {
            return true;
        }
    }
    for tk in tickets {
        if tk.state.is_terminal() {
            continue;
        }
        let other = tokenize_keywords(&format!("{} {}", tk.title, tk.request));
        if incoming.intersection(&other).count() >= 2 {
            return true;
        }
    }
    false
}

fn should_invoke_tier2(
    store: &CoordStore,
    input: &TriageInput<'_>,
    tier1: &TriageOutcome,
) -> Result<bool> {
    if input.triage_mode == TriageMode::Rules {
        return Ok(false);
    }
    let runs = store.list_runs(false)?;
    let active_frontier_runs: Vec<_> = runs
        .iter()
        .filter(|r| {
            !matches!(
                r.run_status.as_str(),
                "delivered" | "cancelled" | "superseded" | "failed"
            )
        })
        .collect();
    let tickets = store.list_tickets(false)?;
    if active_frontier_runs.is_empty() && tickets.is_empty() {
        return Ok(false);
    }
    if input.triage_mode == TriageMode::Ai {
        return Ok(true);
    }
    // `TriageMode::Auto`: only escalate to Tier 2 when Tier 1 did NOT already establish a
    // deterministic dependency (so explicit `--depends-on` and rule-detected overlaps stay fast
    // and deterministic), AND either paths are missing or keywords suggest gray-zone overlap.
    if tier1.decision != TriageDecision::ParallelNow || !tier1.deps.is_empty() {
        return Ok(false);
    }
    let effective_paths_empty = tier1
        .evidence
        .get("effective_paths")
        .and_then(|v| v.as_array())
        .is_none_or(|a| a.is_empty());
    if effective_paths_empty {
        return Ok(true);
    }
    if has_gray_zone_keyword_overlap(input, &runs, &tickets) {
        return Ok(true);
    }
    Ok(false)
}

fn pick_triage_agent() -> Option<String> {
    if let Ok(explicit) = env::var("QIAO_COORD_TRIAGE_AGENT") {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_owned());
        }
    }
    let discovered = qiao_agents::discover();
    for preferred in ["codex", "claude", "agy-cli"] {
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

fn run_read_only_triage_agent(
    project_root: &Path,
    agent: &str,
    brief_md: &str,
    input: &TriageInput<'_>,
) -> Result<AiTriageVerdict> {
    let prompt = format!(
        "You are Qiao's read-only Project Admission Triage classifier. Do NOT edit files or run mutating commands.\n\
         Given the active project board and an incoming ticket, predict likely repo-relative file paths this ticket will modify,\n\
         check for semantic duplicates or conflicts with active runs or pending tickets, and return ONLY one JSON object:\n\
         {{\"predicted_paths\":[\"path/to/file\"],\"decision\":\"parallel_now|defer_after|amend_or_merge|hold_for_triage\",\
         \"depends_on\":[{{\"kind\":\"run|ticket\",\"id\":\"<id>\",\"reason\":\"conflict_wait|functional_dep\"}}],\
         \"duplicate_of\":null,\"split_suggestions\":[],\"rationale\":\"concise explanation\"}}\n\n\
         ## Active Project Board\n{brief}\n\n\
         ## Incoming Ticket\nTitle: {title}\nRequest: {req}\nExplicit expected paths: {exp}\n",
        brief = brief_md,
        title = scrub_diagnostic(input.title),
        req = scrub_diagnostic(input.request),
        exp = serde_json::to_string(input.explicit_expected_paths)?,
    );
    let timeout = triage_timeout();
    let timeouts = ExecutionTimeouts {
        idle: Some(timeout),
        wall: timeout,
    };
    let proxy = config::worker_proxy().ok();
    let raw = qiao_agents::run_observed_with_options(
        agent,
        project_root,
        &prompt,
        false, // strictly read-only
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
    .context("tier 2 AI triage execution failed")?;
    let json_slice = extract_json_object(&raw)
        .context("tier 2 AI triage did not return a JSON object")?;
    let verdict: AiTriageVerdict =
        serde_json::from_str(json_slice).context("parse tier 2 AI triage JSON")?;
    Ok(verdict)
}

fn annotate_fallback(mut tier1: TriageOutcome, reason: &str) -> TriageOutcome {
    if let Some(obj) = tier1.evidence.as_object_mut() {
        obj.insert(
            "ai_fallback_reason".into(),
            Value::String(scrub_diagnostic(reason)),
        );
    }
    tier1
}

fn parse_ai_decision(raw: &str) -> Result<TriageDecision> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "parallel_now" => Ok(TriageDecision::ParallelNow),
        "defer_after" => Ok(TriageDecision::DeferAfter),
        "stack_on_candidate" => Ok(TriageDecision::StackOnCandidate),
        "amend_or_merge" => Ok(TriageDecision::AmendOrMerge),
        "hold_for_triage" => Ok(TriageDecision::HoldForTriage),
        other => bail!("unknown AI triage decision {other:?}"),
    }
}

/// Refine a deterministic Tier 1 outcome with Tier 2 read-only AI triage when appropriate.
/// Guaranteed never to fail ticket submission on AI unavailability, offline mode, timeout, or parse error.
pub fn refine_with_tier2(
    project_root: &Path,
    store: &CoordStore,
    input: &TriageInput<'_>,
    tier1: TriageOutcome,
) -> Result<TriageOutcome> {
    if !should_invoke_tier2(store, input, &tier1)? {
        return Ok(tier1);
    }
    if env_truthy("QIAO_COORD_TRIAGE_OFFLINE") {
        return Ok(annotate_fallback(tier1, "offline_mode"));
    }
    let Some(agent) = pick_triage_agent() else {
        return Ok(annotate_fallback(tier1, "no_local_triage_agent"));
    };
    let brief_doc = match brief::build_brief(project_root) {
        Ok(b) => b,
        Err(err) => return Ok(annotate_fallback(tier1, &format!("brief_failed: {err}"))),
    };
    let verdict = match run_read_only_triage_agent(project_root, &agent, &brief_doc.markdown, input)
    {
        Ok(v) => v,
        Err(err) => return Ok(annotate_fallback(tier1, &format!("{err:#}"))),
    };

    let ai_decision = match parse_ai_decision(&verdict.decision) {
        Ok(d) => d,
        Err(err) => return Ok(annotate_fallback(tier1, &err.to_string())),
    };

    // Keep only valid repo-relative predicted paths.
    let mut predicted_set: BTreeSet<String> = tier1.predicted_paths.iter().cloned().collect();
    let mut valid_ai_paths = Vec::new();
    for p in verdict.predicted_paths {
        let trimmed = p.trim().to_owned();
        if validate_scope_globs(std::slice::from_ref(&trimmed), "predicted_paths").is_ok() {
            predicted_set.insert(trimmed.clone());
            valid_ai_paths.push(trimmed);
        }
    }

    // Re-check predicted paths against active frontier runs and pending tickets.
    let runs = store.list_runs(false)?;
    let pending_tickets = store.list_tickets(false)?;
    let mut deps = tier1.deps.clone();
    let mut ai_overlaps: Vec<Value> = Vec::new();

    for run in &runs {
        if matches!(
            run.run_status.as_str(),
            "delivered" | "cancelled" | "superseded" | "failed"
        ) {
            continue;
        }
        let observed = store.observed_paths_for_run(&run.run_uuid)?;
        let expected = store.expected_paths_for_run(&run.run_uuid)?;
        let obs_hits = find_overlapping_paths(&valid_ai_paths, &observed);
        let exp_hits = find_overlapping_paths(&valid_ai_paths, &expected);
        if !obs_hits.is_empty() || !exp_hits.is_empty() {
            if !deps
                .iter()
                .any(|d| d.depends_on_kind == TicketDepKind::Run && d.depends_on_id == run.run_uuid)
            {
                deps.push(NewTicketDep {
                    depends_on_kind: TicketDepKind::Run,
                    depends_on_id: run.run_uuid.clone(),
                    dep_reason: TicketDepReason::ConflictWait,
                    trigger_stage: input.wake_stage,
                });
            }
            ai_overlaps.push(json!({
                "kind": "ai_predicted_run_overlap",
                "run_uuid": run.run_uuid,
                "observed_hits": obs_hits,
                "expected_hits": exp_hits,
            }));
        }
    }
    for pt in &pending_tickets {
        if pt.state.is_terminal() {
            continue;
        }
        let mut pt_paths = pt.explicit_expected_paths.clone();
        pt_paths.extend(pt.predicted_expected_paths.clone());
        let hits = find_overlapping_paths(&valid_ai_paths, &pt_paths);
        if !hits.is_empty() {
            let tid = pt.ticket_id.to_string();
            if input.priority != TicketPriority::Urgent
                && !deps
                    .iter()
                    .any(|d| d.depends_on_kind == TicketDepKind::Ticket && d.depends_on_id == tid)
            {
                deps.push(NewTicketDep {
                    depends_on_kind: TicketDepKind::Ticket,
                    depends_on_id: tid,
                    dep_reason: TicketDepReason::ConflictWait,
                    trigger_stage: input.wake_stage,
                });
            }
            ai_overlaps.push(json!({
                "kind": "ai_predicted_ticket_overlap",
                "ticket_id": pt.ticket_id,
                "path_hits": hits,
            }));
        }
    }

    // Validate AI-proposed explicit depends_on against real frontier targets.
    for dep in &verdict.depends_on {
        let kind = match dep.kind.as_str() {
            "run" => TicketDepKind::Run,
            "ticket" => TicketDepKind::Ticket,
            _ => continue,
        };
        let exists = match kind {
            TicketDepKind::Run => runs.iter().any(|r| {
                r.run_uuid == dep.id
                    && !matches!(
                        r.run_status.as_str(),
                        "delivered" | "cancelled" | "superseded" | "failed"
                    )
            }),
            TicketDepKind::Ticket => pending_tickets
                .iter()
                .any(|t| t.ticket_id.to_string() == dep.id && !t.state.is_terminal()),
        };
        if !exists {
            continue;
        }
        if !deps
            .iter()
            .any(|d| d.depends_on_kind == kind && d.depends_on_id == dep.id)
        {
            let reason = dep
                .reason
                .as_deref()
                .and_then(|r| TicketDepReason::parse(r).ok())
                .unwrap_or(TicketDepReason::ConflictWait);
            deps.push(NewTicketDep {
                depends_on_kind: kind,
                depends_on_id: dep.id.clone(),
                dep_reason: reason,
                trigger_stage: input.wake_stage,
            });
        }
    }

    let has_duplicate_or_split =
        verdict.duplicate_of.is_some() || !verdict.split_suggestions.is_empty();
    let (final_decision, final_state) = match ai_decision {
        TriageDecision::AmendOrMerge => (TriageDecision::AmendOrMerge, TicketState::NeedsTriage),
        TriageDecision::HoldForTriage => (TriageDecision::HoldForTriage, TicketState::NeedsTriage),
        TriageDecision::DeferAfter => {
            if !deps.is_empty() {
                (TriageDecision::DeferAfter, TicketState::QueuedWaiting)
            } else {
                // AI recommended deferring without a concrete frontier dependency -> ask operator to triage.
                (TriageDecision::HoldForTriage, TicketState::NeedsTriage)
            }
        }
        TriageDecision::StackOnCandidate => {
            if !deps.is_empty() {
                (TriageDecision::StackOnCandidate, TicketState::QueuedWaiting)
            } else {
                (TriageDecision::HoldForTriage, TicketState::NeedsTriage)
            }
        }
        TriageDecision::ParallelNow => {
            if has_duplicate_or_split {
                (TriageDecision::HoldForTriage, TicketState::NeedsTriage)
            } else if !deps.is_empty() {
                (TriageDecision::DeferAfter, TicketState::QueuedWaiting)
            } else {
                (TriageDecision::ParallelNow, TicketState::QueuedCapacity)
            }
        }
    };

    let mut evidence = tier1.evidence;
    if let Some(obj) = evidence.as_object_mut() {
        obj.insert("tier".into(), Value::String("ai".into()));
        obj.insert("ai_agent".into(), Value::String(agent));
        obj.insert("ai_predicted_paths".into(), json!(valid_ai_paths));
        obj.insert("ai_overlaps".into(), json!(ai_overlaps));
        obj.insert("ai_decision".into(), Value::String(ai_decision.as_str().into()));
        obj.insert("ai_duplicate_of".into(), json!(verdict.duplicate_of));
        obj.insert(
            "ai_split_suggestions".into(),
            json!(verdict.split_suggestions),
        );
        obj.insert(
            "ai_rationale".into(),
            Value::String(scrub_diagnostic(&verdict.rationale)),
        );
    }

    Ok(TriageOutcome {
        decision: final_decision,
        tier: TriageTier::Ai,
        initial_state: final_state,
        predicted_paths: predicted_set.into_iter().collect(),
        deps,
        evidence,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_fenced_and_inline_json_verdicts() {
        let fenced = "Here is the verdict:\n```json\n{\"predicted_paths\":[\"src/a.rs\"],\"decision\":\"hold_for_triage\",\"rationale\":\"overlap\"}\n```";
        let extracted = extract_json_object(fenced).unwrap();
        let parsed: AiTriageVerdict = serde_json::from_str(extracted).unwrap();
        assert_eq!(parsed.predicted_paths, vec!["src/a.rs"]);
        assert_eq!(parsed.decision, "hold_for_triage");
    }
}
