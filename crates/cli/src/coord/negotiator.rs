//! Layered auto-coordination engine (Phase 3 / RFC 4.10):
//! - Native CLI coders (`codex`, `claude`, `agy-cli`): non-blocking advisory injected via
//!   `operator_inject_guidance(SupplementInFlight)` (materialized to `qiao-guidance.md` by the worker).
//! - MCP coders (`cursor`, `claude-code`, etc.): structured coordination requests surfaced in
//!   `code_status` (`pending_coordination_requests`) with TTL expiry and `coordination_respond`.
use super::{open_store, open_store_read_only};
use crate::{backend, git};
use anyhow::{Result, bail};
use qiao_core::{
    crypto::new_uuid_v4,
    state_machine::{GuidanceEffectMode, now_epoch_ms},
};
use qiao_protocol::coordination::*;
use serde_json::json;
use std::{env, path::Path};

const DEFAULT_MCP_REQUEST_TTL_MS: i64 = 60_000;

fn mcp_request_ttl_ms() -> i64 {
    env::var("QIAO_COORD_REQUEST_TTL_MS")
        .ok()
        .and_then(|v| v.parse::<i64>().ok())
        .filter(|&ms| ms > 0)
        .unwrap_or(DEFAULT_MCP_REQUEST_TTL_MS)
}

/// Scan open cross-run collisions and issue non-destructive coordination advisories /
/// structured requests to currently claimed participants without duplicating active requests.
pub fn coordinate_open_collisions(project_root: &Path) -> Result<Vec<CoordRequestRecord>> {
    let root = git::project_root(project_root)?;
    let (_, mut store) = open_store(&root)?;
    let _ = store.expire_timed_out_requests()?;

    let collisions = store.list_collisions(None, false)?;
    let mut created = Vec::new();
    let ttl_ms = mcp_request_ttl_ms();

    for c in collisions {
        if c.scope != CollisionScope::CrossRun {
            continue;
        }
        if matches!(c.state, CollisionState::Intentional | CollisionState::Resolved) {
            continue;
        }
        if c.severity < CoordSeverity::Medium {
            continue;
        }
        if c.detection_level == DetectionLevel::L4Verify {
            continue;
        }

        for p in &c.participants {
            if p.status != "claimed" || p.task_id <= 0 {
                continue;
            }
            if store.has_active_coord_request(&c.collision_id, &p.run_uuid, p.task_id, p.attempt)? {
                continue;
            }
            let Some(run) = store.get_run(&p.run_uuid)? else {
                continue;
            };
            let Ok(mut inbox) = backend::existing(&run.db_path) else {
                continue;
            };

            let others: Vec<&CoordCollisionParticipant> = c
                .participants
                .iter()
                .filter(|o| o.run_uuid != p.run_uuid || o.task_id != p.task_id)
                .collect();
            let others_desc = others
                .iter()
                .map(|o| {
                    let short = &o.run_uuid[..o.run_uuid.len().min(8)];
                    format!("run {short} (agent {}, task #{})", o.agent, o.task_id)
                })
                .collect::<Vec<_>>()
                .join(", ");
            let others_json: Vec<serde_json::Value> = others
                .iter()
                .map(|o| {
                    json!({
                        "run_uuid": o.run_uuid,
                        "task_id": o.task_id,
                        "agent": o.agent,
                        "status": o.status,
                        "base_hunks": o.base_hunks,
                    })
                })
                .collect();

            let request_id = format!("req-{}", &new_uuid_v4()?[..12]);
            let request_kind = if c.symbol.is_some() {
                CoordRequestKind::AvoidSymbol
            } else {
                CoordRequestKind::AvoidPath
            };
            let advisory = format!(
                "[Qiao Project Coordination Advisory]\n\
                 Cross-run {} collision ({}) detected on `{}`.\n\
                 Overlapping active work: {}.\n\
                 Avoid editing the overlapping region in `{}` when possible, or isolate new changes into a separate helper/module.\n\
                 (Collision ID: {}, Request ID: {})",
                c.severity.as_str(),
                c.detection_level.as_str(),
                c.path,
                if others_desc.is_empty() {
                    "another active run".to_owned()
                } else {
                    others_desc
                },
                c.path,
                c.collision_id,
                request_id,
            );

            let is_native = backend::is_local(Some(&inbox), &p.agent).unwrap_or(false);
            if is_native {
                match inbox.operator_inject_guidance(
                    p.task_id,
                    Some(p.attempt),
                    &advisory,
                    GuidanceEffectMode::SupplementInFlight,
                    false,
                ) {
                    Ok(receipt) => {
                        let payload = json!({
                            "collision_id": c.collision_id,
                            "path": c.path,
                            "symbol": c.symbol,
                            "severity": c.severity,
                            "detection_level": c.detection_level,
                            "guidance_id": receipt.guidance_id,
                            "advisory": advisory,
                            "other_participants": others_json,
                        });
                        let rec = store.create_coord_request(
                            &request_id,
                            &c.collision_id,
                            &p.run_uuid,
                            p.task_id,
                            p.attempt,
                            CoordRequestDeliveryMode::SidecarAdvisory,
                            request_kind,
                            &payload,
                            CoordRequestStatus::Delivered,
                            None,
                        )?;
                        created.push(rec);
                    }
                    Err(_) => continue,
                }
            } else {
                let expires_at = now_epoch_ms() + ttl_ms;
                let payload = json!({
                    "collision_id": c.collision_id,
                    "path": c.path,
                    "symbol": c.symbol,
                    "severity": c.severity,
                    "detection_level": c.detection_level,
                    "advisory": advisory,
                    "other_participants": others_json,
                    "allowed_decisions": ["accepted", "cannot_avoid", "deferred"],
                });
                let rec = store.create_coord_request(
                    &request_id,
                    &c.collision_id,
                    &p.run_uuid,
                    p.task_id,
                    p.attempt,
                    CoordRequestDeliveryMode::McpStructured,
                    request_kind,
                    &payload,
                    CoordRequestStatus::Pending,
                    Some(expires_at),
                )?;
                created.push(rec);
            }
        }
    }

    Ok(created)
}

pub fn list_requests(
    project_root: &Path,
    run_uuid: Option<&str>,
    active_only: bool,
) -> Result<Vec<CoordRequestRecord>> {
    let root = git::project_root(project_root)?;
    let Some(store) = open_store_read_only(&root)? else {
        return Ok(Vec::new());
    };
    store.list_coord_requests(run_uuid, active_only)
}

pub fn respond(
    project_root: &Path,
    request_id: &str,
    decision: &str,
    revised_write_paths: &[String],
    reason: Option<&str>,
) -> Result<CoordRequestRecord> {
    let new_status = match decision.trim() {
        "accepted" => CoordRequestStatus::Accepted,
        "cannot_avoid" => CoordRequestStatus::CannotAvoid,
        "deferred" => CoordRequestStatus::Superseded,
        other => bail!(
            "invalid coordination decision {other:?}; expected accepted|cannot_avoid|deferred"
        ),
    };
    let root = git::project_root(project_root)?;
    let (_, mut store) = open_store(&root)?;
    let _ = store.expire_timed_out_requests();
    let response = json!({
        "decision": decision.trim(),
        "revised_write_paths": revised_write_paths,
        "reason": reason,
    });
    let updated = store.respond_coord_request(request_id, new_status, &response)?;

    // If the agent accepted and provided a revised write plan, update its expected scope
    // while preserving any existing allowed_paths and agent metadata.
    if new_status == CoordRequestStatus::Accepted && !revised_write_paths.is_empty() {
        let _ = store.update_scope_expected_paths(
            &updated.target_run_uuid,
            updated.target_task_id,
            updated.target_attempt,
            revised_write_paths,
        );
    }

    Ok(updated)
}
