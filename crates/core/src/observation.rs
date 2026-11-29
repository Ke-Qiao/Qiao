//! Service-facing journal projection and operator-facing follow-up cards. A poll does not
//! acknowledge anything. Retrying a post authenticates against the *current* grant and
//! visibility, but replays the original, already-scrubbed receipt without another event.
use crate::{
    Inbox,
    contracts::{AsyncMode, EffectivePermission},
    crypto::sha256_hex,
    export::ExportPolicy,
    inbox::validate_text,
    state_machine::{
        AuthenticatedCaller, authenticate_caller_in_conn, load_task_contract, now_epoch_ms,
    },
};
use anyhow::{Result, ensure};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

const MAX_PAGE: usize = 1000;
const MAX_SUMMARY: usize = 16 * 1024;
const MAX_EXTERNAL_REF: usize = 2048;
const MAX_LIST_BYTES: usize = 1024 * 1024;

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct ServiceEvent {
    pub seq: i64,
    pub task_id: Option<i64>,
    pub kind: String,
    pub status: Option<String>,
    pub timestamp: Option<String>,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct ServiceEventPage {
    pub events: Vec<ServiceEvent>,
    pub acked_seq: i64,
    pub next_seq: i64,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct ServiceCursor {
    pub acked_seq: i64,
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct FollowUpRecord {
    pub id: i64,
    pub service_id: String,
    pub task_id: Option<i64>,
    pub severity: String,
    pub summary: String,
    pub external_ref: Option<String>,
    pub created_at_ms: i64,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct FollowUpPage {
    pub follow_ups: Vec<FollowUpRecord>,
    pub next_id: i64,
}

fn observer(conn: &Connection, token: &str) -> Result<AuthenticatedCaller> {
    let caller = authenticate_caller_in_conn(conn, token)?;
    ensure!(
        caller
            .grant
            .allowed_async_modes
            .contains(&AsyncMode::FollowUp)
            && caller
                .service
                .ceiling
                .allowed_async_modes
                .contains(&AsyncMode::FollowUp),
        "service is not authorized for follow_up"
    );
    Ok(caller)
}

/// Common side-channel read boundary: use the current grant, current executor and frozen task contract.
pub(crate) fn service_can_view_task(
    conn: &Connection,
    who: &AuthenticatedCaller,
    task_id: i64,
) -> Result<bool> {
    // The current executor can differ from original_agent after a takeover.
    let assigned: Option<bool> = conn
        .query_row(
            "SELECT agent=?2 FROM inbox_tasks WHERE id=?1",
            params![task_id, who.service_id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(assigned) = assigned else {
        return Ok(false);
    };
    let contract = load_task_contract(conn, task_id)?;
    Ok(EffectivePermission {
        service: &who.service,
        grant: &who.grant,
        credential_active: true,
    }
    .can_view_task(&contract, assigned))
}

fn stored_ack(conn: &Connection, service: &str) -> Result<i64> {
    Ok(conn
        .query_row(
            "SELECT acked_seq FROM qiao_service_cursors WHERE service_id=?1",
            [service],
            |r| r.get::<_, i64>(0),
        )
        .optional()?
        .unwrap_or(0))
}

fn page_args(cursor: i64, limit: usize) -> Result<()> {
    ensure!(cursor >= 0, "cursor must be nonnegative");
    ensure!((1..=MAX_PAGE).contains(&limit), "page size must be 1–1000");
    Ok(())
}

// Journal kind/status are TEXT for operator diagnostics. Expose only protocol metadata,
// never an arbitrary status, error message, token or serialized task/result. Unknown kinds
// still advance the cursor and can be counted, without exporting arbitrary future payloads.
fn public_kind(raw: &str) -> &str {
    match raw {
        "snapshot"
        | "task_created"
        | "task_status"
        | "run_cancelled"
        | "model_selected"
        | "model_policy_changed"
        | "review_requested"
        | "review_ready"
        | "candidate_invalidated"
        | "task_taken_over"
        | "review_approved"
        | "follow_up_posted" => raw,
        _ => "other",
    }
}

fn public_status(kind: &str, raw: &str) -> Option<String> {
    match raw {
        "queued" | "claimed" | "completed" | "failed" | "blocked" | "cancelled" | "approved"
        | "manual" | "automatic" | "info" | "warning" | "action_needed" => Some(raw.into()),
        _ if kind == "review_ready" => raw
            .strip_prefix('r')?
            .parse::<i64>()
            .ok()
            .filter(|n| *n > 0)
            .map(|n| format!("r{n}")),
        _ => None,
    }
}

fn follow_up_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<FollowUpRecord> {
    Ok(FollowUpRecord {
        id: r.get(0)?,
        service_id: r.get(1)?,
        task_id: r.get(2)?,
        severity: r.get(3)?,
        summary: r.get(4)?,
        external_ref: r.get(5)?,
        created_at_ms: r.get(6)?,
    })
}

impl Inbox {
    /// Scan at most 1000 source events per call; next_seq includes skipped events.
    /// An empty page whose next_seq advanced is progress, not the end of the journal.
    pub fn poll_service_events(
        &self,
        service_token: &str,
        after_seq: Option<i64>,
        limit: usize,
    ) -> Result<ServiceEventPage> {
        let tx = self.conn.unchecked_transaction()?;
        let caller = observer(&tx, service_token)?;
        let acked_seq = stored_ack(&tx, &caller.service_id)?;
        let mut next_seq = after_seq.unwrap_or(acked_seq);
        page_args(next_seq, limit)?;
        let mut events = Vec::new();
        let mut visibility = BTreeMap::new();
        {
            let mut s = tx.prepare(
                "SELECT seq,task_id,kind,status,strftime('%Y-%m-%dT%H:%M:%fZ',timestamp)
                 FROM qiao_events WHERE seq>?1 ORDER BY seq LIMIT ?2",
            )?;
            let mut rows = s.query(params![next_seq, MAX_PAGE as i64])?;
            while let Some(row) = rows.next()? {
                next_seq = row.get(0)?;
                let kind: String = row.get(2)?;
                if !caller.grant.subscribed_events.is_empty()
                    && !caller.grant.subscribed_events.contains(&kind)
                {
                    continue;
                }
                let task_id: Option<i64> = row.get(1)?;
                if let Some(t) = task_id {
                    let allowed = match visibility.entry(t) {
                        std::collections::btree_map::Entry::Occupied(entry) => *entry.get(),
                        std::collections::btree_map::Entry::Vacant(entry) => {
                            *entry.insert(service_can_view_task(&tx, &caller, t)?)
                        }
                    };
                    if !allowed {
                        continue;
                    }
                }
                events.push(ServiceEvent {
                    seq: next_seq,
                    task_id,
                    kind: public_kind(&kind).into(),
                    status: public_status(&kind, &row.get::<_, String>(3)?),
                    timestamp: row.get(4)?,
                });
                if events.len() == limit {
                    break;
                }
            }
        }
        tx.commit()?;
        Ok(ServiceEventPage {
            events,
            acked_seq,
            next_seq,
        })
    }

    pub fn ack_service_events(
        &mut self,
        service_token: &str,
        acked_seq: i64,
    ) -> Result<ServiceCursor> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let caller = observer(&tx, service_token)?;
        ensure!(acked_seq >= 0, "acked_seq must be nonnegative");
        let latest: i64 =
            tx.query_row("SELECT COALESCE(MAX(seq),0) FROM qiao_events", [], |r| {
                r.get(0)
            })?;
        tx.execute(
            "INSERT INTO qiao_service_cursors(service_id,acked_seq,updated_at_ms) VALUES (?1,?2,?3)
             ON CONFLICT(service_id) DO UPDATE SET acked_seq=excluded.acked_seq,updated_at_ms=excluded.updated_at_ms
             WHERE excluded.acked_seq > qiao_service_cursors.acked_seq",
            params![caller.service_id, acked_seq.min(latest), now_epoch_ms()],
        )?;
        let cursor = ServiceCursor {
            acked_seq: stored_ack(&tx, &caller.service_id)?,
        };
        tx.commit()?;
        Ok(cursor)
    }

    /// A request_id belongs to one exact operation for this service (independent of the
    /// issuing credential). Fingerprint the ORIGINAL payload, not its redacted display text.
    pub fn post_follow_up(
        &mut self,
        service_token: &str,
        request_id: &str,
        task_id: Option<i64>,
        severity: &str,
        summary: &str,
        external_ref: Option<&str>,
    ) -> Result<FollowUpRecord> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let caller = observer(&tx, service_token)?;
        validate_text(request_id, "request_id")?;
        ensure!(request_id.len() <= 256, "request_id exceeds 256 bytes");
        ensure!(
            severity.len() <= 32
                && summary.len() <= MAX_SUMMARY
                && external_ref.is_none_or(|s| s.len() <= MAX_EXTERNAL_REF),
            "follow-up input exceeds its byte limit"
        );
        let digest = sha256_hex(&serde_json::to_vec(&(
            "follow_up",
            task_id,
            severity,
            summary,
            external_ref,
        ))?);
        let prior: Option<(String, String, Option<String>)> = tx
            .query_row(
                "SELECT op_kind,payload_digest,CASE WHEN op_kind='follow_up' THEN response_json END
             FROM qiao_idempotency_keys WHERE actor_service=?1 AND request_id=?2",
                params![caller.service_id, request_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        if let Some((kind, hash, _)) = &prior {
            ensure!(
                kind == "follow_up" && hash == &digest,
                "idempotency_conflict"
            );
        }
        if let Some(task) = task_id {
            ensure!(
                service_can_view_task(&tx, &caller, task)?,
                "task is outside the service's visible scope"
            );
        }
        if let Some((_, _, Some(response))) = prior {
            let card = serde_json::from_str(&response)?;
            tx.commit()?;
            return Ok(card);
        }
        ensure!(
            matches!(severity, "info" | "warning" | "action_needed"),
            "invalid follow-up severity"
        );
        validate_text(summary, "follow-up summary")?;
        if let Some(reference) = external_ref {
            validate_text(reference, "external_ref")?;
        }
        let policy_id: i64 = tx.query_row(
            "SELECT policy_id FROM qiao_export_policies ORDER BY policy_id DESC LIMIT 1",
            [],
            |r| r.get(0),
        )?;
        let policy = ExportPolicy::load(&tx, policy_id)?;
        let scrub = |text: &str| redact_receipts(&policy.scrub(text).sanitized_text);
        let safe_summary = scrub(summary);
        let safe_ref = external_ref.map(scrub);
        let now = now_epoch_ms();
        let card = tx.query_row(
            "INSERT INTO qiao_follow_ups(service_id,task_id,severity,summary,external_ref,created_at_ms)
             VALUES (?1,?2,?3,?4,?5,?6) RETURNING id,service_id,task_id,severity,summary,external_ref,created_at_ms",
            params![caller.service_id, task_id, severity, safe_summary, safe_ref, now], follow_up_row)?;
        tx.execute(
            "INSERT INTO qiao_events(task_id,kind,status) VALUES (?1,'follow_up_posted',?2)",
            params![task_id, severity],
        )?;
        tx.execute(
            "INSERT INTO qiao_idempotency_keys(actor_service,request_id,op_kind,payload_digest,response_json,created_at_ms)
             VALUES (?1,?2,'follow_up',?3,?4,?5)",
            params![caller.service_id, request_id, digest, serde_json::to_string(&card)?, now],
        )?;
        tx.commit()?;
        Ok(card)
    }

    /// Trusted operator query. The exclusive cursor always points to the last returned card.
    pub fn list_follow_ups(&self, after_id: i64, limit: usize) -> Result<FollowUpPage> {
        page_args(after_id, limit)?;
        let mut page = FollowUpPage {
            follow_ups: vec![],
            next_id: after_id,
        };
        let exists: bool = self.conn.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='qiao_follow_ups')", [], |r| r.get(0))?;
        if !exists {
            return Ok(page);
        } // old databases need not be migrated for observation
        let mut s = self.conn.prepare(
            "SELECT id,service_id,task_id,severity,summary,external_ref,created_at_ms FROM qiao_follow_ups
             WHERE id>?1 ORDER BY id LIMIT ?2",
        )?;
        let mut bytes = 0;
        for row in s.query_map(params![after_id, limit as i64], follow_up_row)? {
            let card = row?;
            bytes += serde_json::to_vec(&card)?.len() + 1;
            if bytes > MAX_LIST_BYTES && !page.follow_ups.is_empty() {
                break;
            }
            page.next_id = card.id;
            page.follow_ups.push(card);
        }
        Ok(page)
    }
}

// Cards are operator-visible. Qiao-issued service credentials and 64-hex worker receipts
// are never shareable, even under a custom export policy. Legacy receipts have no prefix,
// so an ambiguous full 64-hex digest in free text is conservatively treated as a credential.
fn redact_receipts(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let (mut copied, mut i) = (0, 0);
    while i < bytes.len() {
        let service =
            bytes[i..].starts_with(b"qsvc_") && bytes.get(i + 5).is_some_and(u8::is_ascii_hexdigit);
        if !service && !bytes[i].is_ascii_hexdigit() {
            i += 1;
            continue;
        }
        let start = i;
        if service {
            i += 5;
        }
        let hex_start = i;
        while i < bytes.len() && bytes[i].is_ascii_hexdigit() {
            i += 1;
        }
        if service || i - hex_start >= 64 {
            out.push_str(&text[copied..start]);
            out.push_str(if service {
                "[REDACTED:qiao_service_token]"
            } else {
                "[REDACTED:qiao_claim_token]"
            });
            copied = i;
        }
    }
    out.push_str(&text[copied..]);
    out
}
