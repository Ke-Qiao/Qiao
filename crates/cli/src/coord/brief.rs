//! Bounded Active Project Board (`qiao coord brief`) and Planner context synthesis.
use super::{open_store_read_only, project_identity};
use crate::git;
use anyhow::Result;
use qiao_core::Inbox;
use qiao_protocol::{coordination::*, redaction::scrub_diagnostic};
use std::{fmt::Write as _, path::Path};

pub const BRIEF_MAX_BYTES: usize = 8 * 1024;
pub const PLANNER_CONTEXT_MAX_BYTES: usize = 16 * 1024;

pub fn build_brief(project_root: &Path) -> Result<CoordBriefResponse> {
    let project = git::project(project_root)?;
    let (project_id, common_dir, _) = project_identity(&project.root)?;
    let store = open_store_read_only(&project.root)?;

    let mut active_runs = Vec::new();
    let mut unlanded_runs = Vec::new();
    let mut pending_tickets = Vec::new();
    let mut landed_contracts = Vec::new();
    let mut active_leases = Vec::new();
    let mut open_collisions = 0;

    if let Some(store) = store {
        for run in store.list_runs(false)? {
            let expected_paths = store.expected_paths_for_run(&run.run_uuid)?;
            let observed_paths = store.observed_paths_for_run(&run.run_uuid)?;
            let locked_contracts = Inbox::open_read_only(&run.db_path)
                .ok()
                .and_then(|db| db.contract_locks().ok())
                .map(|cl| {
                    cl.locks
                        .into_iter()
                        .filter(|l| l.active)
                        .flat_map(|l| l.locked_paths)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let item = BriefRunItem {
                run_uuid: run.run_uuid.clone(),
                request_summary: run.request_summary.clone(),
                run_status: run.run_status.clone(),
                relation_mode: run.relation_mode,
                target_ref: run.target_ref.clone(),
                expected_paths,
                observed_paths,
                locked_contracts,
            };
            if matches!(run.run_status.as_str(), "pending" | "running") {
                active_runs.push(item);
            } else if run.run_status == "completed" {
                unlanded_runs.push(item);
            }
        }
        for t in store.list_tickets(false)? {
            let mut paths = t.explicit_expected_paths.clone();
            for p in t.predicted_expected_paths {
                if !paths.contains(&p) {
                    paths.push(p);
                }
            }
            let waiting_on = t
                .deps
                .iter()
                .filter(|d| d.state == TicketDepState::Pending)
                .map(|d| format!("{}:{}", d.depends_on_kind.as_str(), d.depends_on_id))
                .collect();
            pending_tickets.push(BriefTicketItem {
                ticket_id: t.ticket_id,
                title: t.title,
                state: t.state,
                priority: t.priority,
                expected_paths: paths,
                waiting_on,
            });
        }
        landed_contracts = store.active_landed_contracts(project.branch.as_deref())?;
        active_leases = store.list_leases(false)?;
        open_collisions = store
            .list_collisions(None, false)?
            .into_iter()
            .filter(|c| c.state != CollisionState::Intentional)
            .count();
    }

    let (markdown, truncated) = render_markdown(
        &project_id,
        &project.base,
        project.branch.as_deref(),
        &active_runs,
        &unlanded_runs,
        &pending_tickets,
        &landed_contracts,
        &active_leases,
        open_collisions,
        BRIEF_MAX_BYTES,
    );

    Ok(CoordBriefResponse {
        project_id,
        common_dir: common_dir.to_string_lossy().into_owned(),
        head_oid: project.base,
        head_branch: project.branch,
        active_runs,
        unlanded_runs,
        pending_tickets,
        landed_contracts,
        active_leases,
        open_collisions,
        markdown,
        truncated,
    })
}

#[allow(clippy::too_many_arguments)]
fn render_markdown(
    project_id: &str,
    head_oid: &str,
    head_branch: Option<&str>,
    active_runs: &[BriefRunItem],
    unlanded_runs: &[BriefRunItem],
    pending_tickets: &[BriefTicketItem],
    landed_contracts: &[CoordLandedContract],
    active_leases: &[CoordLeaseRecord],
    open_collisions: usize,
    limit: usize,
) -> (String, bool) {
    let mut out = String::new();
    let short_head = &head_oid[..head_oid.len().min(12)];
    let _ = writeln!(
        out,
        "# Qiao Active Project Board ({project_id})\nHEAD: `{short_head}` ({}) · Open collisions: {open_collisions}\n",
        head_branch.unwrap_or("detached")
    );

    let _ = writeln!(out, "## Active Runs ({})", active_runs.len());
    if active_runs.is_empty() {
        let _ = writeln!(out, "- None\n");
    } else {
        for r in active_runs {
            let _ = writeln!(
                out,
                "- `{}` [{}] {}",
                &r.run_uuid[..r.run_uuid.len().min(12)],
                r.run_status,
                scrub_diagnostic(&r.request_summary)
            );
            if !r.observed_paths.is_empty() {
                let _ = writeln!(out, "  - observed: {}", r.observed_paths.join(", "));
            }
            if !r.expected_paths.is_empty() {
                let _ = writeln!(out, "  - expected: {}", r.expected_paths.join(", "));
            }
            if !r.locked_contracts.is_empty() {
                let _ = writeln!(out, "  - contracts: {}", r.locked_contracts.join(", "));
            }
        }
        out.push('\n');
    }

    let _ = writeln!(out, "## Completed Unlanded Runs ({})", unlanded_runs.len());
    if unlanded_runs.is_empty() {
        let _ = writeln!(out, "- None\n");
    } else {
        for r in unlanded_runs {
            let _ = writeln!(
                out,
                "- `{}` [unlanded] {}",
                &r.run_uuid[..r.run_uuid.len().min(12)],
                scrub_diagnostic(&r.request_summary)
            );
            if !r.observed_paths.is_empty() {
                let _ = writeln!(out, "  - modified: {}", r.observed_paths.join(", "));
            }
        }
        out.push('\n');
    }

    let _ = writeln!(out, "## Pending Tickets ({})", pending_tickets.len());
    if pending_tickets.is_empty() {
        let _ = writeln!(out, "- None\n");
    } else {
        for t in pending_tickets {
            let _ = writeln!(
                out,
                "- #{} [{} / {}] {}",
                t.ticket_id,
                t.state.as_str(),
                t.priority.as_str(),
                scrub_diagnostic(&t.title)
            );
            if !t.expected_paths.is_empty() {
                let _ = writeln!(out, "  - expected: {}", t.expected_paths.join(", "));
            }
            if !t.waiting_on.is_empty() {
                let _ = writeln!(out, "  - waiting_on: {}", t.waiting_on.join(", "));
            }
        }
        out.push('\n');
    }

    if !landed_contracts.is_empty() {
        let _ = writeln!(out, "## Recently Landed Batch Contracts ({})", landed_contracts.len());
        for c in landed_contracts {
            let mut all = c.patterns.clone();
            all.extend(c.literal_paths.clone());
            let _ = writeln!(
                out,
                "- from `{}` ({}): {}",
                &c.source_run_uuid[..c.source_run_uuid.len().min(12)],
                &c.delivered_commit_oid[..c.delivered_commit_oid.len().min(10)],
                all.join(", ")
            );
        }
    }

    if !active_leases.is_empty() {
        let _ = writeln!(out, "## Active Exclusive Leases ({})", active_leases.len());
        for l in active_leases {
            let holder = l
                .holder_run_uuid
                .as_deref()
                .map(|u| &u[..u.len().min(12)])
                .unwrap_or("none");
            let _ = writeln!(
                out,
                "- `{}` [{} / fence={}] held by `{holder}`",
                l.resource_key,
                l.state.as_str(),
                l.fence_token
            );
        }
        out.push('\n');
    }

    truncate_utf8(out, limit)
}

/// Build bounded Planner context containing Concurrent Work Summary and (when waking from `defer_after`)
/// Predecessor Landing Summary (RFC Decision 5.2).
pub fn planner_coordination_context(
    project_root: &Path,
    exclude_run_uuid: Option<&str>,
    predecessor_runs: &[String],
) -> Result<Option<String>> {
    let Some(store) = open_store_read_only(project_root)? else {
        return Ok(None);
    };
    let mut out = String::new();
    let mut has_content = false;

    if !predecessor_runs.is_empty() {
        let mut pred_lines = Vec::new();
        for run_uuid in predecessor_runs {
            if let Some(run) = store.get_run(run_uuid)? {
                let observed = store.observed_paths_for_run(run_uuid)?;
                let commit = run
                    .candidate_oid
                    .as_deref()
                    .map(|c| &c[..c.len().min(12)])
                    .unwrap_or("unknown");
                pred_lines.push(format!(
                    "- Run `{}` ({}, commit `{}`): {}\n  changed: {}",
                    &run.run_uuid[..run.run_uuid.len().min(12)],
                    run.run_status,
                    commit,
                    scrub_diagnostic(&run.request_summary),
                    if observed.is_empty() {
                        "(none recorded)".into()
                    } else {
                        observed.join(", ")
                    }
                ));
            }
        }
        if !pred_lines.is_empty() {
            has_content = true;
            let _ = writeln!(out, "Predecessor landing summary");
            for line in pred_lines {
                let _ = writeln!(out, "{line}");
            }
            out.push('\n');
        }
    }

    let mut concurrent_lines = Vec::new();
    for run in store.list_runs(false)? {
        if exclude_run_uuid == Some(run.run_uuid.as_str()) {
            continue;
        }
        let observed = store.observed_paths_for_run(&run.run_uuid)?;
        let expected = store.expected_paths_for_run(&run.run_uuid)?;
        concurrent_lines.push(format!(
            "- Run `{}` [{}]: {} (observed: {}; expected: {})",
            &run.run_uuid[..run.run_uuid.len().min(12)],
            run.run_status,
            scrub_diagnostic(&run.request_summary),
            if observed.is_empty() {
                "none".into()
            } else {
                observed.join(", ")
            },
            if expected.is_empty() {
                "none".into()
            } else {
                expected.join(", ")
            },
        ));
    }
    if !concurrent_lines.is_empty() {
        has_content = true;
        let _ = writeln!(out, "Current concurrent work");
        for line in concurrent_lines {
            let _ = writeln!(out, "{line}");
        }
    }

    if !has_content {
        return Ok(None);
    }
    let (bounded, _) = truncate_utf8(out, PLANNER_CONTEXT_MAX_BYTES);
    Ok(Some(bounded))
}

fn truncate_utf8(mut text: String, max_bytes: usize) -> (String, bool) {
    if text.len() <= max_bytes {
        return (text, false);
    }
    let suffix = "\n...(truncated)\n";
    let keep = max_bytes.saturating_sub(suffix.len());
    let boundary = text.floor_char_boundary(keep);
    text.truncate(boundary);
    text.push_str(suffix);
    (text, true)
}
