//! Tier 1 deterministic intake triage against the project Active Frontier (RFC Decision 3.2 & 3.3).
use anyhow::Result;
use qiao_core::{
    Inbox,
    coord_store::{CoordStore, NewTicketDep},
    export::Glob,
};
use qiao_protocol::coordination::*;
use serde_json::{Value, json};
use std::collections::BTreeSet;

pub struct TriageInput<'a> {
    pub title: &'a str,
    pub request: &'a str,
    pub explicit_expected_paths: &'a [String],
    pub allowed_paths: &'a [String],
    pub exclusive_resources: &'a [String],
    pub capsule_files: &'a [String],
    pub explicit_depends_on: &'a [(TicketDepKind, String)],
    pub explicit_dep_reason: TicketDepReason,
    pub wake_stage: TicketWakeStage,
    pub priority: TicketPriority,
    pub triage_mode: TriageMode,
}

pub struct TriageOutcome {
    pub decision: TriageDecision,
    pub tier: TriageTier,
    pub initial_state: TicketState,
    pub predicted_paths: Vec<String>,
    pub deps: Vec<NewTicketDep>,
    pub evidence: Value,
}

/// Extract likely repo file paths mentioned inside free-form request text.
pub fn extract_paths_from_text(text: &str) -> Vec<String> {
    const EXTENSIONS: &[&str] = &[
        ".rs", ".swift", ".ts", ".tsx", ".js", ".jsx", ".py", ".go", ".toml", ".json", ".yaml",
        ".yml", ".sql", ".md", ".sh",
    ];
    let mut found = BTreeSet::new();
    for raw in text.split(|c: char| {
        c.is_whitespace() || matches!(c, '`' | '"' | '\'' | '(' | ')' | '[' | ']' | ',' | ';' | ':' | '<' | '>')
    }) {
        let token = raw.trim_matches(|c: char| matches!(c, '.' | '!' | '?'));
        if token.len() < 3 || token.starts_with("http://") || token.starts_with("https://") {
            continue;
        }
        let looks_like_path = token.contains('/')
            || EXTENSIONS.iter().any(|ext| token.ends_with(ext));
        if looks_like_path
            && !token.starts_with('/')
            && !token.contains("..")
            && token
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"/._-*".contains(&b))
        {
            found.insert(token.to_owned());
        }
    }
    found.into_iter().collect()
}

/// Check if two path patterns/literals overlap (exact match, suffix filename match, or glob match).
fn paths_overlap(a: &str, b: &str) -> bool {
    let a = a.trim_start_matches("./");
    let b = b.trim_start_matches("./");
    if a == b {
        return true;
    }
    // Glob matching when either side contains wildcards or trailing slash directory prefix.
    if let Some(dir) = a.strip_suffix('/')
        && (b == dir || b.starts_with(&format!("{dir}/")))
    {
        return true;
    }
    if let Some(dir) = b.strip_suffix('/')
        && (a == dir || a.starts_with(&format!("{dir}/")))
    {
        return true;
    }
    if (a.contains('*') || a.contains('?'))
        && let Ok(glob) = Glob::parse(a.to_owned())
    {
        let parts: Vec<_> = b.split('/').collect();
        if glob.matches_rooted(&parts) {
            return true;
        }
    }
    if (b.contains('*') || b.contains('?'))
        && let Ok(glob) = Glob::parse(b.to_owned())
    {
        let parts: Vec<_> = a.split('/').collect();
        if glob.matches_rooted(&parts) {
            return true;
        }
    }
    // Basename match when one side is a bare filename like `api.rs` and the other is `crates/cli/src/api.rs`.
    if !a.contains('/') && b.rsplit('/').next() == Some(a) {
        return true;
    }
    if !b.contains('/') && a.rsplit('/').next() == Some(b) {
        return true;
    }
    false
}

pub(super) fn find_overlapping_paths(lhs: &[String], rhs: &[String]) -> Vec<String> {
    let mut hits = BTreeSet::new();
    for a in lhs {
        for b in rhs {
            if paths_overlap(a, b) {
                hits.insert(if a.contains('/') { a.clone() } else { b.clone() });
            }
        }
    }
    hits.into_iter().collect()
}

/// Deterministic Tier 1 triage against `CoordStore`'s Active Frontier.
pub fn evaluate_tier1(store: &CoordStore, input: &TriageInput<'_>) -> Result<TriageOutcome> {
    let meta = store.meta()?;
    let mut candidate_paths = BTreeSet::new();
    for p in input.explicit_expected_paths {
        candidate_paths.insert(p.clone());
    }
    for p in input.allowed_paths {
        candidate_paths.insert(p.clone());
    }
    for p in input.capsule_files {
        candidate_paths.insert(p.clone());
    }
    let extracted = extract_paths_from_text(&format!("{} {}", input.title, input.request));
    let mut predicted = Vec::new();
    for p in extracted {
        if !candidate_paths.contains(&p) {
            predicted.push(p.clone());
            candidate_paths.insert(p);
        }
    }
    let all_paths: Vec<String> = candidate_paths.into_iter().collect();

    let mut deps: Vec<NewTicketDep> = Vec::new();
    let mut overlaps_evidence: Vec<Value> = Vec::new();

    // 1. Explicit caller dependencies always honored first.
    for (kind, id) in input.explicit_depends_on {
        deps.push(NewTicketDep {
            depends_on_kind: *kind,
            depends_on_id: id.clone(),
            dep_reason: input.explicit_dep_reason,
            trigger_stage: input.wake_stage,
        });
        overlaps_evidence.push(json!({
            "kind": "explicit_dependency",
            "target_kind": kind.as_str(),
            "target_id": id,
            "reason": input.explicit_dep_reason.as_str(),
        }));
    }

    // 2. Active & unlanded Runs (Active Frontier part 1)
    let runs = store.list_runs(false)?;
    let mut active_run_count: u32 = 0;
    for run in &runs {
        if matches!(run.run_status.as_str(), "pending" | "running") {
            active_run_count += 1;
        }
        if matches!(
            run.run_status.as_str(),
            "delivered" | "cancelled" | "superseded" | "failed"
        ) {
            continue;
        }
        let observed = store.observed_paths_for_run(&run.run_uuid)?;
        let expected = store.expected_paths_for_run(&run.run_uuid)?;
        let mut run_contracts = Vec::new();
        if let Ok(inbox) = Inbox::open_read_only(&run.db_path)
            && let Ok(locks) = inbox.contract_locks()
        {
            for l in locks.locks.into_iter().filter(|l| l.active) {
                run_contracts.extend(l.locked_paths);
            }
        }
        let obs_hits = find_overlapping_paths(&all_paths, &observed);
        let exp_hits = find_overlapping_paths(&all_paths, &expected);
        let contract_hits = find_overlapping_paths(&all_paths, &run_contracts);
        if !obs_hits.is_empty() || !exp_hits.is_empty() || !contract_hits.is_empty() {
            let already = deps
                .iter()
                .any(|d| d.depends_on_kind == TicketDepKind::Run && d.depends_on_id == run.run_uuid);
            if !already {
                deps.push(NewTicketDep {
                    depends_on_kind: TicketDepKind::Run,
                    depends_on_id: run.run_uuid.clone(),
                    dep_reason: TicketDepReason::ConflictWait,
                    trigger_stage: input.wake_stage,
                });
            }
            overlaps_evidence.push(json!({
                "kind": "run_overlap",
                "run_uuid": run.run_uuid,
                "run_status": run.run_status,
                "observed_hits": obs_hits,
                "expected_hits": exp_hits,
                "contract_hits": contract_hits,
            }));
        }
    }

    // 2b. Active / released-unlanded Fenced Leases on `exclusive_resources` (Phase 4)
    if !input.exclusive_resources.is_empty() {
        for lease in store.list_leases(false)? {
            if input.exclusive_resources.contains(&lease.resource_key)
                && let Some(holder_run) = lease.holder_run_uuid
            {
                let already = deps
                    .iter()
                    .any(|d| d.depends_on_kind == TicketDepKind::Run && d.depends_on_id == holder_run);
                if !already {
                    deps.push(NewTicketDep {
                        depends_on_kind: TicketDepKind::Run,
                        depends_on_id: holder_run.clone(),
                        dep_reason: TicketDepReason::ConflictWait,
                        trigger_stage: TicketWakeStage::Delivered,
                    });
                }
                overlaps_evidence.push(json!({
                    "kind": "exclusive_lease_held",
                    "resource_key": lease.resource_key,
                    "holder_run_uuid": holder_run,
                    "lease_state": lease.state.as_str(),
                    "fence_token": lease.fence_token,
                }));
            }
        }
    }

    // 3. Pending Tickets (Active Frontier part 2 — Reservation Barrier against starvation, RFC 3.4 & C18)
    let pending_tickets = store.list_tickets(false)?;
    let mut dispatching_count: u32 = 0;
    for pt in &pending_tickets {
        if pt.state == TicketState::Dispatching {
            dispatching_count += 1;
        }
        if !matches!(
            pt.state,
            TicketState::QueuedWaiting
                | TicketState::QueuedCapacity
                | TicketState::NeedsTriage
                | TicketState::Dispatching
        ) {
            continue;
        }
        let mut pt_paths = pt.explicit_expected_paths.clone();
        pt_paths.extend(pt.predicted_expected_paths.clone());
        let path_hits = find_overlapping_paths(&all_paths, &pt_paths);
        let res_hits: Vec<String> = input
            .exclusive_resources
            .iter()
            .filter(|r| pt.exclusive_resources.contains(*r))
            .cloned()
            .collect();
        if !path_hits.is_empty() || !res_hits.is_empty() {
            // Urgent tickets can bypass reservation barriers unless explicitly depending on the ticket.
            if input.priority != TicketPriority::Urgent {
                let tid_str = pt.ticket_id.to_string();
                let already = deps.iter().any(|d| {
                    d.depends_on_kind == TicketDepKind::Ticket && d.depends_on_id == tid_str
                });
                if !already {
                    deps.push(NewTicketDep {
                        depends_on_kind: TicketDepKind::Ticket,
                        depends_on_id: tid_str,
                        dep_reason: TicketDepReason::ConflictWait,
                        trigger_stage: input.wake_stage,
                    });
                }
            }
            overlaps_evidence.push(json!({
                "kind": "ticket_reservation_barrier",
                "ticket_id": pt.ticket_id,
                "ticket_state": pt.state.as_str(),
                "path_hits": path_hits,
                "resource_hits": res_hits,
            }));
        }
    }

    // 4. Final deterministic routing
    let (decision, initial_state) = if !deps.is_empty() {
        // Check if single dependency is a candidate-ready run and caller explicitly requested candidate wake stage.
        let can_stack = input.wake_stage == TicketWakeStage::CandidateReady
            && deps.len() == 1
            && deps[0].depends_on_kind == TicketDepKind::Run
            && runs.iter().any(|r| {
                r.run_uuid == deps[0].depends_on_id && r.candidate_oid.is_some()
            });
        if can_stack {
            (TriageDecision::StackOnCandidate, TicketState::QueuedCapacity)
        } else {
            (TriageDecision::DeferAfter, TicketState::QueuedWaiting)
        }
    } else if active_run_count + dispatching_count >= meta.max_concurrent_runs {
        (TriageDecision::ParallelNow, TicketState::QueuedCapacity)
    } else {
        (TriageDecision::ParallelNow, TicketState::QueuedCapacity)
    };

    let evidence = json!({
        "tier": "rules",
        "triage_mode_requested": input.triage_mode.as_str(),
        "effective_paths": all_paths,
        "overlaps": overlaps_evidence,
        "active_runs": active_run_count,
        "max_concurrent_runs": meta.max_concurrent_runs,
    });

    Ok(TriageOutcome {
        decision,
        tier: TriageTier::Rules,
        initial_state,
        predicted_paths: predicted,
        deps,
        evidence,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_file_paths_and_matches_basenames_and_globs() {
        let paths = extract_paths_from_text(
            "Fix timeout handling in `crates/cli/src/api.rs` and update config.rs.",
        );
        assert!(paths.contains(&"crates/cli/src/api.rs".to_string()));
        assert!(paths.contains(&"config.rs".to_string()));
        assert!(paths_overlap("api.rs", "crates/cli/src/api.rs"));
        assert!(paths_overlap("crates/cli/**", "crates/cli/src/api.rs"));
        assert!(!paths_overlap("crates/core/src/a.rs", "crates/cli/src/b.rs"));
    }
}
