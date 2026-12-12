//! Durable remote job queue, lease-fenced worker channels, activity streaming and
//! online node model catalogs persisted in `hub.sqlite`.
use super::{HubStore, NodePrincipal};
use crate::inbox::has_table;
use anyhow::{Context, Result, bail, ensure};
use qiao_protocol::{
    activity::Observation,
    crypto::{random_hex, sha256_hex},
    hub::{
        DEFAULT_JOB_LEASE_MS, HEARTBEAT_TTL_MS, RemoteJobAssignment, RemoteJobGuidance,
        RemoteJobHeartbeatReply, RemoteJobResult, RemoteJobSpec, hex_of_len, valid_job_id,
    },
    lineage::{CleanupStatus, ContainmentLevel},
    placement::RedispatchPolicy,
};
use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

const JOB_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS qiao_hub_jobs(
    job_id TEXT PRIMARY KEY,
    reservation_id TEXT NOT NULL UNIQUE,
    run_uuid TEXT NOT NULL,
    task_id INTEGER NOT NULL,
    attempt INTEGER NOT NULL,
    target_node_id TEXT NOT NULL,
    claim_token_hash TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL,
    cancel_requested INTEGER NOT NULL DEFAULT 0,
    lease_expires_ms INTEGER NOT NULL,
    spec_json TEXT NOT NULL,
    bundle_sha256 TEXT,
    result_hash TEXT,
    result_json TEXT,
    cleanup_status TEXT,
    containment_level TEXT,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS qiao_hub_jobs_node_status ON qiao_hub_jobs(target_node_id, status, created_at_ms);
CREATE TABLE IF NOT EXISTS qiao_hub_job_events(
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    job_id TEXT NOT NULL,
    obs_json TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS qiao_hub_job_events_job ON qiao_hub_job_events(job_id, seq);
CREATE TABLE IF NOT EXISTS qiao_hub_job_guidance(
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    job_id TEXT NOT NULL,
    content TEXT NOT NULL,
    delivered INTEGER NOT NULL DEFAULT 0,
    created_at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS qiao_hub_job_guidance_job ON qiao_hub_job_guidance(job_id, delivered, seq);
CREATE TABLE IF NOT EXISTS qiao_hub_node_models(
    node_id TEXT NOT NULL,
    agent TEXT NOT NULL,
    models_json TEXT NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY(node_id, agent)
) WITHOUT ROWID;";

#[derive(Clone, Debug)]
pub struct JobEnqueueReceipt {
    pub job_id: String,
    pub reservation_id: String,
    pub lease_expires_ms: i64,
}

#[derive(Clone, Debug)]
pub struct HubJobRecord {
    pub job_id: String,
    pub reservation_id: String,
    pub run_uuid: String,
    pub task_id: i64,
    pub attempt: u32,
    pub target_node_id: String,
    pub status: String,
    pub cancel_requested: bool,
    pub lease_expires_ms: i64,
    pub bundle_sha256: Option<String>,
    pub result: Option<RemoteJobResult>,
    pub cleanup_status: Option<CleanupStatus>,
    pub containment_level: Option<ContainmentLevel>,
    pub updated_at_ms: i64,
}

fn verify_claim_token_format(token: &str) -> Result<()> {
    ensure!(
        token
            .strip_prefix("qclaim_")
            .is_some_and(|h| hex_of_len(h, 64)),
        "invalid claim token"
    );
    Ok(())
}

fn verify_live_job_tx(
    tx: &Transaction<'_>,
    principal: &NodePrincipal,
    job_id: &str,
    claim_token: &str,
    now: i64,
) -> Result<(String, bool)> {
    ensure!(valid_job_id(job_id), "invalid job ID");
    verify_claim_token_format(claim_token)?;
    let row: Option<(String, String, String, String, bool, i64)> = tx
        .query_row(
            "SELECT reservation_id, target_node_id, claim_token_hash, status, cancel_requested, lease_expires_ms
             FROM qiao_hub_jobs WHERE job_id=?1",
            [job_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
        )
        .optional()?;
    let (reservation_id, target_node_id, token_hash, status, cancel_requested, lease_expires_ms) =
        row.context("unknown job")?;
    ensure!(target_node_id == principal.id(), "node principal mismatch");
    ensure!(
        !token_hash.is_empty() && token_hash == sha256_hex(claim_token.as_bytes()),
        "invalid claim token"
    );
    ensure!(
        status == "running" && lease_expires_ms > now,
        "stale or expired job claim"
    );
    Ok((reservation_id, cancel_requested))
}

impl HubStore {
    fn ensure_job_tables(&self) -> Result<()> {
        self.0.execute_batch(JOB_SCHEMA)?;
        Ok(())
    }

    /// Controller-side atomic enqueue: reserves a cross-run slot on `target_node_id` and
    /// creates a queued remote job in a single SQLite transaction.
    #[allow(clippy::too_many_arguments)]
    pub fn enqueue_job(
        &mut self,
        job_id: &str,
        target_node_id: &str,
        run_uuid: &str,
        task_id: i64,
        attempt: u32,
        policy: RedispatchPolicy,
        spec: &RemoteJobSpec,
        now: i64,
    ) -> Result<JobEnqueueReceipt> {
        ensure!(valid_job_id(job_id), "invalid job ID");
        ensure!(
            (1..=96).contains(&run_uuid.len())
                && run_uuid
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
                && task_id > 0
                && attempt > 0,
            "invalid remote job scope"
        );
        self.ensure_job_tables()?;
        let spec_json = serde_json::to_string(spec)?;
        let reservation_id = random_hex(32)?;
        let strict = policy == RedispatchPolicy::RequireVerifiedStop;
        // Allow 2x lease TTL for initial worker pickup before the job becomes stale.
        let pickup_expires = now.saturating_add(DEFAULT_JOB_LEASE_MS * 2);
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = tx.execute(
            "INSERT INTO qiao_hub_slots(run_uuid,task_id,attempt,node_id,reservation_id,expires_ms,strict_stop,os,arch)
             SELECT ?1,?2,?3,node_id,?5,?8,?9,json_extract(caps,'$.os'),json_extract(caps,'$.arch')
             FROM qiao_hub_nodes
             WHERE node_id=?4 AND last_seen_ms>?6 AND cooldown_ms<=?7
               AND NOT EXISTS(SELECT 1 FROM qiao_hub_slots WHERE run_uuid=?1 AND task_id=?2 AND released=0 AND (expires_ms>?7 OR strict_stop))
               AND (SELECT count(*) FROM qiao_hub_slots WHERE node_id=?4 AND released=0 AND (expires_ms>?7 OR strict_stop))<json_extract(caps,'$.max_concurrency')",
            params![
                run_uuid,
                task_id,
                attempt,
                target_node_id,
                reservation_id,
                now - HEARTBEAT_TTL_MS,
                now,
                pickup_expires,
                strict
            ],
        )?;
        ensure!(changed == 1, "node is offline, cooling down or at capacity");
        tx.execute(
            "INSERT INTO qiao_hub_jobs(
                job_id, reservation_id, run_uuid, task_id, attempt, target_node_id,
                claim_token_hash, status, cancel_requested, lease_expires_ms, spec_json,
                created_at_ms, updated_at_ms
             ) VALUES (?1,?2,?3,?4,?5,?6,'','queued',0,?7,?8,?9,?9)",
            params![
                job_id,
                reservation_id,
                run_uuid,
                task_id,
                attempt,
                target_node_id,
                pickup_expires,
                spec_json,
                now
            ],
        )?;
        tx.commit()?;
        Ok(JobEnqueueReceipt {
            job_id: job_id.to_owned(),
            reservation_id,
            lease_expires_ms: pickup_expires,
        })
    }

    /// Generate a fresh valid `job-<32hex>` identifier for staging and enqueueing.
    pub fn new_job_id() -> Result<String> {
        Ok(format!("job-{}", random_hex(16)?))
    }

    /// Worker-side poll: atomically claims the oldest queued job assigned to `principal.id()`.
    pub fn poll_next_job(
        &mut self,
        principal: &NodePrincipal,
        now: i64,
    ) -> Result<Option<RemoteJobAssignment>> {
        self.ensure_job_tables()?;
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let candidate: Option<(String, String, String, i64, u32, String)> = tx
            .query_row(
                "SELECT job_id, reservation_id, run_uuid, task_id, attempt, spec_json
                 FROM qiao_hub_jobs
                 WHERE target_node_id=?1 AND status='queued' AND cancel_requested=0 AND lease_expires_ms>?2
                 ORDER BY created_at_ms ASC, job_id ASC
                 LIMIT 1",
                params![principal.id(), now],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
            )
            .optional()?;
        let Some((job_id, reservation_id, run_uuid, task_id, attempt, spec_json)) = candidate
        else {
            tx.commit()?;
            return Ok(None);
        };
        let claim_token = format!("qclaim_{}", random_hex(32)?);
        let claim_hash = sha256_hex(claim_token.as_bytes());
        let lease_expires = now.saturating_add(DEFAULT_JOB_LEASE_MS);
        let updated = tx.execute(
            "UPDATE qiao_hub_jobs
             SET status='running', claim_token_hash=?2, lease_expires_ms=?3, updated_at_ms=?4
             WHERE job_id=?1 AND status='queued'",
            params![job_id, claim_hash, lease_expires, now],
        )?;
        ensure!(updated == 1, "job already claimed");
        tx.execute(
            "UPDATE qiao_hub_slots SET expires_ms=?2 WHERE reservation_id=?1 AND released=0",
            params![reservation_id, lease_expires],
        )?;
        tx.commit()?;
        let spec: RemoteJobSpec = serde_json::from_str(&spec_json)?;
        Ok(Some(RemoteJobAssignment {
            job_id,
            reservation_id,
            claim_token,
            run_uuid,
            task_id,
            attempt,
            lease_ttl_ms: DEFAULT_JOB_LEASE_MS,
            spec,
        }))
    }

    /// Verify a Worker is authorized to download the job's snapshot bundle.
    pub fn verify_job_snapshot_access(
        &self,
        principal: &NodePrincipal,
        job_id: &str,
        claim_token: &str,
        now: i64,
    ) -> Result<()> {
        if !has_table(&self.0, "qiao_hub_jobs")? {
            bail!("unknown job");
        }
        let tx = self.0.unchecked_transaction()?;
        let _ = verify_live_job_tx(&tx, principal, job_id, claim_token, now)?;
        tx.commit()?;
        Ok(())
    }

    /// Renew a running job's lease, extend its slot, and deliver any pending guidance or cancel signal.
    pub fn heartbeat_job(
        &mut self,
        principal: &NodePrincipal,
        job_id: &str,
        claim_token: &str,
        hb_seq: u64,
        now: i64,
    ) -> Result<RemoteJobHeartbeatReply> {
        self.ensure_job_tables()?;
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (reservation_id, cancel_requested) =
            verify_live_job_tx(&tx, principal, job_id, claim_token, now)?;
        let next_expires = now.saturating_add(DEFAULT_JOB_LEASE_MS);
        tx.execute(
            "UPDATE qiao_hub_jobs SET lease_expires_ms=?2, updated_at_ms=?3 WHERE job_id=?1",
            params![job_id, next_expires, now],
        )?;
        tx.execute(
            "UPDATE qiao_hub_slots SET expires_ms=?2 WHERE reservation_id=?1 AND released=0",
            params![reservation_id, next_expires],
        )?;
        tx.execute(
            "UPDATE qiao_hub_nodes SET last_seen_ms=?2 WHERE node_id=?1",
            params![principal.id(), now],
        )?;
        let mut guidance = Vec::new();
        {
            let mut stmt = tx.prepare(
                "SELECT seq, content FROM qiao_hub_job_guidance
                 WHERE job_id=?1 AND delivered=0 ORDER BY seq ASC LIMIT 32",
            )?;
            let mut rows = stmt.query([job_id])?;
            while let Some(r) = rows.next()? {
                guidance.push(RemoteJobGuidance {
                    seq: r.get(0)?,
                    content: r.get(1)?,
                });
            }
        }
        for item in &guidance {
            tx.execute(
                "UPDATE qiao_hub_job_guidance SET delivered=1 WHERE seq=?1",
                [item.seq],
            )?;
        }
        tx.commit()?;
        Ok(RemoteJobHeartbeatReply {
            job_id: job_id.to_owned(),
            hb_seq,
            ttl_remaining_ms: DEFAULT_JOB_LEASE_MS,
            cancel_requested,
            guidance,
        })
    }

    /// Append live worker observations (`activity` & token usage) fenced by live job claim.
    pub fn append_job_activity(
        &mut self,
        principal: &NodePrincipal,
        job_id: &str,
        claim_token: &str,
        observations: &[Observation],
        now: i64,
    ) -> Result<usize> {
        ensure!(observations.len() <= 256, "too many observations in batch");
        self.ensure_job_tables()?;
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let _ = verify_live_job_tx(&tx, principal, job_id, claim_token, now)?;
        for obs in observations {
            tx.execute(
                "INSERT INTO qiao_hub_job_events(job_id, obs_json, created_at_ms) VALUES(?1,?2,?3)",
                params![job_id, serde_json::to_string(obs)?, now],
            )?;
        }
        tx.commit()?;
        Ok(observations.len())
    }

    /// Record the verified SHA-256 of an uploaded `delta.bundle` for a live job claim.
    pub fn record_job_bundle(
        &mut self,
        principal: &NodePrincipal,
        job_id: &str,
        claim_token: &str,
        bundle_sha256: &str,
        now: i64,
    ) -> Result<()> {
        ensure!(hex_of_len(bundle_sha256, 64), "invalid bundle digest");
        self.ensure_job_tables()?;
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (reservation_id, cancel_requested) =
            verify_live_job_tx(&tx, principal, job_id, claim_token, now)?;
        ensure!(!cancel_requested, "stale or expired job claim");
        tx.execute(
            "UPDATE qiao_hub_jobs SET bundle_sha256=?2, updated_at_ms=?3 WHERE job_id=?1",
            params![job_id, bundle_sha256, now],
        )?;
        // Also extend lease slightly while upload completes.
        let next_expires = now.saturating_add(DEFAULT_JOB_LEASE_MS);
        tx.execute(
            "UPDATE qiao_hub_jobs SET lease_expires_ms=?2 WHERE job_id=?1",
            params![job_id, next_expires],
        )?;
        tx.execute(
            "UPDATE qiao_hub_slots SET expires_ms=?2 WHERE reservation_id=?1 AND released=0",
            params![reservation_id, next_expires],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Submit final job outcome with strict lease fencing and idempotent receipt replay.
    pub fn complete_job(
        &mut self,
        principal: &NodePrincipal,
        job_id: &str,
        claim_token: &str,
        result: &RemoteJobResult,
        now: i64,
    ) -> Result<bool> {
        ensure!(valid_job_id(job_id), "invalid job ID");
        verify_claim_token_format(claim_token)?;
        let result_json = serde_json::to_string(result)?;
        let result_hash = sha256_hex(result_json.as_bytes());
        self.ensure_job_tables()?;
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row: Option<(
            String,
            String,
            String,
            String,
            bool,
            i64,
            Option<String>,
            Option<String>,
        )> = tx
            .query_row(
                "SELECT reservation_id, target_node_id, claim_token_hash, status,
                        cancel_requested, lease_expires_ms, bundle_sha256, result_hash
                 FROM qiao_hub_jobs WHERE job_id=?1",
                [job_id],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                        r.get(7)?,
                    ))
                },
            )
            .optional()?;
        let (
            reservation_id,
            target_node_id,
            token_hash,
            status,
            cancel_requested,
            lease_expires_ms,
            stored_bundle_sha,
            existing_result_hash,
        ) = row.context("unknown job")?;
        ensure!(target_node_id == principal.id(), "node principal mismatch");
        ensure!(
            !token_hash.is_empty() && token_hash == sha256_hex(claim_token.as_bytes()),
            "invalid claim token"
        );
        // verify_receipt_replay: identical terminal replay succeeds idempotently; conflicting fails 409.
        if let Some(existing_hash) = existing_result_hash {
            ensure!(existing_hash == result_hash, "conflicting receipt replay");
            tx.commit()?;
            return Ok(true);
        }
        // verify_live_claim: expired or cancelled jobs can never publish a successful completion.
        ensure!(
            status == "running" && lease_expires_ms > now,
            "stale or expired job claim"
        );
        if cancel_requested && result.ok {
            bail!("stale or expired job claim");
        }
        if result.has_delta_bundle {
            ensure!(
                result.delta_sha256.is_some() && result.delta_sha256 == stored_bundle_sha,
                "uploaded bundle digest mismatch"
            );
        }
        if let Some(receipt) = &result.check_receipt {
            receipt.validate()?;
            ensure!(
                receipt.binding.worker_node_id == principal.id(),
                "receipt principal or platform mismatch"
            );
            let (slot_os, slot_arch): (String, String) = tx.query_row(
                "SELECT os, arch FROM qiao_hub_slots WHERE reservation_id=?1",
                [&reservation_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            ensure!(
                receipt.binding.os.as_str() == slot_os
                    && receipt.binding.arch.as_str() == slot_arch,
                "receipt principal or platform mismatch"
            );
            tx.execute(
                "INSERT OR IGNORE INTO qiao_hub_receipts(reservation_id, kind, spec, body)
                 VALUES(?1, 'check', ?2, ?3)",
                params![
                    reservation_id,
                    receipt.binding.check_spec_digest,
                    serde_json::to_string(receipt)?
                ],
            )?;
        }
        if let Some(digest) = &result.delta_sha256 {
            ensure!(hex_of_len(digest, 64), "invalid bundle digest");
            tx.execute(
                "INSERT OR IGNORE INTO qiao_hub_receipts(reservation_id, kind, spec, body)
                 VALUES(?1, 'bundle', '', ?2)",
                params![reservation_id, digest],
            )?;
        }
        let next_status = if result.ok { "completed" } else { "failed" };
        let cleanup_str = result
            .cleanup_status
            .map(serde_json::to_value)
            .transpose()?
            .and_then(|v| v.as_str().map(str::to_owned));
        let containment_str = result
            .containment_level
            .map(serde_json::to_value)
            .transpose()?
            .and_then(|v| v.as_str().map(str::to_owned));
        tx.execute(
            "UPDATE qiao_hub_jobs
             SET status=?2, result_hash=?3, result_json=?4,
                 cleanup_status=COALESCE(?5, cleanup_status),
                 containment_level=COALESCE(?6, containment_level),
                 updated_at_ms=?7
             WHERE job_id=?1",
            params![
                job_id,
                next_status,
                result_hash,
                result_json,
                cleanup_str,
                containment_str,
                now
            ],
        )?;
        tx.commit()?;
        Ok(false)
    }

    /// `verify_cleanup_attestation` (F10): accepted even after cancel or lease expiry.
    /// Records process-tree cleanup facts and releases the slot without reviving execution rights.
    pub fn record_job_stopped(
        &mut self,
        principal: &NodePrincipal,
        job_id: &str,
        claim_token: &str,
        cleanup_status: CleanupStatus,
        containment_level: ContainmentLevel,
        now: i64,
    ) -> Result<()> {
        ensure!(valid_job_id(job_id), "invalid job ID");
        verify_claim_token_format(claim_token)?;
        self.ensure_job_tables()?;
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row: Option<(String, String, String)> = tx
            .query_row(
                "SELECT reservation_id, target_node_id, claim_token_hash
                 FROM qiao_hub_jobs WHERE job_id=?1",
                [job_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let (reservation_id, target_node_id, token_hash) = row.context("unknown job")?;
        ensure!(target_node_id == principal.id(), "node principal mismatch");
        ensure!(
            !token_hash.is_empty() && token_hash == sha256_hex(claim_token.as_bytes()),
            "invalid claim token"
        );
        let cleanup_str = serde_json::to_value(cleanup_status)?
            .as_str()
            .unwrap_or("unknown")
            .to_owned();
        let containment_str = serde_json::to_value(containment_level)?
            .as_str()
            .unwrap_or("best_effort_session")
            .to_owned();
        tx.execute(
            "UPDATE qiao_hub_jobs
             SET cleanup_status=?2, containment_level=?3, updated_at_ms=?4
             WHERE job_id=?1",
            params![job_id, cleanup_str, containment_str, now],
        )?;
        let stopped_os = match (cleanup_status, containment_level) {
            (CleanupStatus::VerifiedEmpty, ContainmentLevel::StrictJobObject) => Some("windows"),
            (CleanupStatus::VerifiedEmpty, ContainmentLevel::StrictKernelGeneration) => {
                Some("macos")
            }
            (CleanupStatus::VerifiedEmpty, ContainmentLevel::StrictCgroupV2) => Some("linux"),
            _ => None,
        };
        tx.execute(
            "UPDATE qiao_hub_slots SET released=1
             WHERE node_id=?1 AND reservation_id=?2 AND (released OR NOT strict_stop OR os=?3)",
            params![principal.id(), reservation_id, stopped_os],
        )?;
        tx.commit()?;
        Ok(())
    }

    // ==================== Controller-Side Inspection & Control ====================

    pub fn inspect_job(&self, job_id: &str) -> Result<Option<HubJobRecord>> {
        if !has_table(&self.0, "qiao_hub_jobs")? {
            return Ok(None);
        }
        let row: Option<(
            String,
            String,
            String,
            i64,
            u32,
            String,
            String,
            bool,
            i64,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
            i64,
        )> = self
            .0
            .query_row(
                "SELECT job_id, reservation_id, run_uuid, task_id, attempt, target_node_id,
                        status, cancel_requested, lease_expires_ms, bundle_sha256, result_json,
                        cleanup_status, containment_level, updated_at_ms
                 FROM qiao_hub_jobs WHERE job_id=?1",
                [job_id],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                        r.get(7)?,
                        r.get(8)?,
                        r.get(9)?,
                        r.get(10)?,
                        r.get(11)?,
                        r.get(12)?,
                        r.get(13)?,
                    ))
                },
            )
            .optional()?;
        let Some((
            job_id,
            reservation_id,
            run_uuid,
            task_id,
            attempt,
            target_node_id,
            status,
            cancel_requested,
            lease_expires_ms,
            bundle_sha256,
            result_json,
            cleanup_raw,
            containment_raw,
            updated_at_ms,
        )) = row
        else {
            return Ok(None);
        };
        Ok(Some(HubJobRecord {
            job_id,
            reservation_id,
            run_uuid,
            task_id,
            attempt,
            target_node_id,
            status,
            cancel_requested,
            lease_expires_ms,
            bundle_sha256,
            result: result_json
                .as_deref()
                .map(serde_json::from_str)
                .transpose()?,
            cleanup_status: cleanup_raw
                .as_deref()
                .map(|s| serde_json::from_value(serde_json::Value::String(s.to_owned())))
                .transpose()?,
            containment_level: containment_raw
                .as_deref()
                .map(|s| serde_json::from_value(serde_json::Value::String(s.to_owned())))
                .transpose()?,
            updated_at_ms,
        }))
    }

    pub fn read_job_events(&self, job_id: &str, after_seq: i64) -> Result<Vec<(i64, Observation)>> {
        if !has_table(&self.0, "qiao_hub_job_events")? {
            return Ok(Vec::new());
        }
        let mut stmt = self.0.prepare(
            "SELECT seq, obs_json FROM qiao_hub_job_events
             WHERE job_id=?1 AND seq>?2 ORDER BY seq ASC LIMIT 128",
        )?;
        let mut rows = stmt.query(params![job_id, after_seq])?;
        let mut out = Vec::new();
        while let Some(r) = rows.next()? {
            let seq: i64 = r.get(0)?;
            let raw: String = r.get(1)?;
            out.push((seq, serde_json::from_str(&raw)?));
        }
        Ok(out)
    }

    pub fn request_job_cancel(&mut self, job_id: &str, now: i64) -> Result<()> {
        self.ensure_job_tables()?;
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "UPDATE qiao_hub_jobs
             SET cancel_requested=1,
                 status=CASE WHEN status='queued' THEN 'cancelled' ELSE status END,
                 updated_at_ms=?2
             WHERE job_id=?1",
            params![job_id, now],
        )?;
        // If the job was never picked up by any worker, release its slot immediately.
        tx.execute(
            "UPDATE qiao_hub_slots SET released=1
             WHERE reservation_id=(SELECT reservation_id FROM qiao_hub_jobs WHERE job_id=?1 AND status='cancelled')",
            [job_id],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn push_job_guidance(&mut self, job_id: &str, content: &str, now: i64) -> Result<i64> {
        ensure!(
            !content.trim().is_empty() && content.len() <= 32 * 1024,
            "invalid guidance length"
        );
        self.ensure_job_tables()?;
        self.0.execute(
            "INSERT INTO qiao_hub_job_guidance(job_id, content, delivered, created_at_ms)
             VALUES(?1, ?2, 0, ?3)",
            params![job_id, content, now],
        )?;
        Ok(self.0.last_insert_rowid())
    }

    /// Fence a queued or running job whose lease has expired so late worker submissions fail.
    pub fn expire_stale_job(&mut self, job_id: &str, now: i64) -> Result<bool> {
        self.ensure_job_tables()?;
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = tx.execute(
            "UPDATE qiao_hub_jobs SET status='expired', updated_at_ms=?2
             WHERE job_id=?1 AND status IN ('queued','running') AND lease_expires_ms<=?2",
            params![job_id, now],
        )?;
        if changed == 1 {
            // Release non-strict slots; strict_stop slots wait for /stopped attestation (F10).
            tx.execute(
                "UPDATE qiao_hub_slots SET released=1
                 WHERE reservation_id=(SELECT reservation_id FROM qiao_hub_jobs WHERE job_id=?1)
                   AND NOT strict_stop",
                [job_id],
            )?;
        }
        tx.commit()?;
        Ok(changed == 1)
    }

    /// Controller-side slot release after job completion or non-strict cleanup.
    pub fn release_job_slot(&mut self, reservation_id: &str, force: bool) -> Result<()> {
        if !has_table(&self.0, "qiao_hub_slots")? {
            return Ok(());
        }
        self.0.execute(
            "UPDATE qiao_hub_slots SET released=1
             WHERE reservation_id=?1 AND (?2 OR NOT strict_stop)",
            params![reservation_id, force],
        )?;
        Ok(())
    }

    // ==================== Remote Node Model Catalogs (R5) ====================

    pub fn update_node_models(
        &mut self,
        principal: &NodePrincipal,
        models: &BTreeMap<String, Vec<String>>,
        now: i64,
    ) -> Result<()> {
        if models.is_empty() {
            return Ok(());
        }
        self.ensure_job_tables()?;
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        for (agent, list) in models {
            ensure!(
                qiao_protocol::NATIVE_AGENT_IDS.contains(&agent.as_str()),
                "unknown model catalog agent"
            );
            ensure!(list.len() <= 256, "too many advertised models");
            tx.execute(
                "INSERT INTO qiao_hub_node_models(node_id, agent, models_json, updated_at_ms)
                 VALUES(?1, ?2, ?3, ?4)
                 ON CONFLICT(node_id, agent) DO UPDATE SET
                   models_json=excluded.models_json,
                   updated_at_ms=excluded.updated_at_ms",
                params![principal.id(), agent, serde_json::to_string(list)?, now],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Aggregate model IDs advertised by all currently online nodes for `agent`.
    pub fn inspect_online_models(dir: &Path, agent: &str, now: i64) -> Result<Vec<String>> {
        let Some(store) = Self::open_read_only(dir)? else {
            return Ok(Vec::new());
        };
        if !has_table(&store.0, "qiao_hub_node_models")? {
            return Ok(Vec::new());
        }
        let mut stmt = store.0.prepare(
            "SELECT m.models_json
             FROM qiao_hub_node_models m
             JOIN qiao_hub_nodes n ON n.node_id = m.node_id
             WHERE m.agent=?1 AND n.last_seen_ms<=?2 AND (?2 - n.last_seen_ms) < ?3",
        )?;
        let mut rows = stmt.query(params![agent, now, HEARTBEAT_TTL_MS])?;
        let mut models = BTreeSet::new();
        while let Some(r) = rows.next()? {
            let raw: String = r.get(0)?;
            let list: Vec<String> = serde_json::from_str(&raw)?;
            models.extend(list);
        }
        Ok(models.into_iter().collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use qiao_protocol::{
        hub::{Capabilities, RemoteJobKind},
        placement::{TargetArch, TargetOs},
    };
    use tempfile::tempdir;

    fn sample_caps(os: TargetOs) -> Capabilities {
        Capabilities {
            os,
            arch: TargetArch::X86_64,
            labels: BTreeSet::new(),
            tools: BTreeSet::from(["codex".into()]),
            max_concurrency: 1,
        }
    }

    fn sample_spec() -> RemoteJobSpec {
        RemoteJobSpec {
            kind: RemoteJobKind::AgentEdit,
            agent: "codex".into(),
            prompt: "implement feature".into(),
            model: Some("gpt-5".into()),
            reasoning_effort: None,
            idle_timeout_secs: 300,
            wall_timeout_secs: 600,
            exported_commit_oid: Some("1".repeat(40)),
            snapshot_sha256: Some("2".repeat(64)),
            check_command: Vec::new(),
            check_binding: None,
        }
    }

    #[test]
    fn job_lifecycle_enforces_fencing_replay_and_strict_stop() -> Result<()> {
        let tmp = tempdir()?;
        let dir = tmp.path().join("hub");
        let mut store = HubStore::open(&dir)?;
        let now = 100_000i64;
        let (t1, _) = store.enroll(300, now)?;
        let (node1, b1) = store.pair(&t1, "linux-1", &sample_caps(TargetOs::Linux), now)?;
        let (t2, _) = store.enroll(300, now)?;
        let (_, b2) = store.pair(&t2, "win-1", &sample_caps(TargetOs::Windows), now)?;
        let p1 = store.authenticate(&b1)?;
        let p2 = store.authenticate(&b2)?;

        let job_id = HubStore::new_job_id()?;
        let receipt = store.enqueue_job(
            &job_id,
            &node1,
            "run-1",
            1,
            1,
            RedispatchPolicy::RequireVerifiedStop,
            &sample_spec(),
            now,
        )?;

        // Cross-run slot capacity = 1 blocks second enqueue on node1.
        let job_id_2 = HubStore::new_job_id()?;
        assert!(
            store
                .enqueue_job(
                    &job_id_2,
                    &node1,
                    "run-2",
                    1,
                    1,
                    RedispatchPolicy::FencedLease,
                    &sample_spec(),
                    now,
                )
                .is_err()
        );

        // Wrong node cannot poll node1's job.
        assert!(store.poll_next_job(&p2, now)?.is_none());
        let assigned = store
            .poll_next_job(&p1, now)?
            .context("expected queued job for node1")?;
        assert_eq!(assigned.job_id, job_id);
        assert_eq!(assigned.reservation_id, receipt.reservation_id);

        // Wrong principal cannot access snapshot or heartbeat.
        assert!(
            store
                .verify_job_snapshot_access(&p2, &job_id, &assigned.claim_token, now)
                .is_err()
        );
        store.verify_job_snapshot_access(&p1, &job_id, &assigned.claim_token, now)?;

        // Operator guidance delivered once on heartbeat.
        store.push_job_guidance(&job_id, "focus on tests", now + 10)?;
        let hb = store.heartbeat_job(&p1, &job_id, &assigned.claim_token, 1, now + 100)?;
        assert_eq!(hb.guidance.len(), 1);
        assert_eq!(hb.guidance[0].content, "focus on tests");
        let hb2 = store.heartbeat_job(&p1, &job_id, &assigned.claim_token, 2, now + 200)?;
        assert!(hb2.guidance.is_empty());

        // Bundle + idempotent completion + conflicting replay rejection.
        let bundle_sha = "a".repeat(64);
        store.record_job_bundle(&p1, &job_id, &assigned.claim_token, &bundle_sha, now + 300)?;
        let res = RemoteJobResult {
            ok: true,
            summary: Some("done".into()),
            error: None,
            filemode_native: true,
            explicit_mode_changes: BTreeMap::new(),
            has_delta_bundle: true,
            delta_sha256: Some(bundle_sha.clone()),
            check_receipt: None,
            check_log: None,
            containment_level: Some(ContainmentLevel::StrictCgroupV2),
            cleanup_status: Some(CleanupStatus::VerifiedEmpty),
        };
        assert!(!store.complete_job(&p1, &job_id, &assigned.claim_token, &res, now + 400)?);
        // Identical replay returns Ok(true).
        assert!(store.complete_job(&p1, &job_id, &assigned.claim_token, &res, now + 450)?);
        // Conflicting replay rejected.
        let mut altered = res.clone();
        altered.summary = Some("tampered".into());
        assert!(
            store
                .complete_job(&p1, &job_id, &assigned.claim_token, &altered, now + 500)
                .is_err()
        );

        // Strict stop slot stays held until /stopped attestation with StrictCgroupV2 + VerifiedEmpty!
        assert!(
            store
                .enqueue_job(
                    &job_id_2,
                    &node1,
                    "run-2",
                    1,
                    1,
                    RedispatchPolicy::FencedLease,
                    &sample_spec(),
                    now + 600,
                )
                .is_err()
        );
        // BestEffortSession does NOT release Linux strict_stop slot!
        store.record_job_stopped(
            &p1,
            &job_id,
            &assigned.claim_token,
            CleanupStatus::VerifiedEmpty,
            ContainmentLevel::BestEffortSession,
            now + 610,
        )?;
        assert!(
            store
                .enqueue_job(
                    &job_id_2,
                    &node1,
                    "run-2",
                    1,
                    1,
                    RedispatchPolicy::FencedLease,
                    &sample_spec(),
                    now + 620,
                )
                .is_err()
        );
        // StrictCgroupV2 + VerifiedEmpty releases the slot!
        store.record_job_stopped(
            &p1,
            &job_id,
            &assigned.claim_token,
            CleanupStatus::VerifiedEmpty,
            ContainmentLevel::StrictCgroupV2,
            now + 630,
        )?;
        store.enqueue_job(
            &job_id_2,
            &node1,
            "run-2",
            1,
            1,
            RedispatchPolicy::FencedLease,
            &sample_spec(),
            now + 640,
        )?;
        Ok(())
    }

    #[test]
    fn expired_job_fences_late_worker_completion_and_models_aggregate_online_only() -> Result<()> {
        let tmp = tempdir()?;
        let dir = tmp.path().join("hub");
        let mut store = HubStore::open(&dir)?;
        let now = 50_000i64;
        let (t, _) = store.enroll(300, now)?;
        let (node, bearer) = store.pair(&t, "win", &sample_caps(TargetOs::Windows), now)?;
        let p = store.authenticate(&bearer)?;

        store.update_node_models(
            &p,
            &BTreeMap::from([("codex".into(), vec!["gpt-5".into(), "gpt-5-mini".into()])]),
            now,
        )?;
        assert_eq!(
            HubStore::inspect_online_models(&dir, "codex", now + 1_000)?,
            vec!["gpt-5".to_owned(), "gpt-5-mini".to_owned()]
        );
        // Once node goes offline (> HEARTBEAT_TTL_MS), its models are no longer offered.
        assert!(HubStore::inspect_online_models(&dir, "codex", now + HEARTBEAT_TTL_MS + 1)?.is_empty());

        let job_id = HubStore::new_job_id()?;
        store.enqueue_job(
            &job_id,
            &node,
            "run-exp",
            1,
            1,
            RedispatchPolicy::FencedLease,
            &sample_spec(),
            now,
        )?;
        let assigned = store.poll_next_job(&p, now)?.unwrap();
        let after_ttl = now + DEFAULT_JOB_LEASE_MS + 10;
        assert!(store.expire_stale_job(&job_id, after_ttl)?);
        let late = RemoteJobResult {
            ok: true,
            summary: Some("too late".into()),
            error: None,
            filemode_native: false,
            explicit_mode_changes: BTreeMap::new(),
            has_delta_bundle: false,
            delta_sha256: None,
            check_receipt: None,
            check_log: None,
            containment_level: None,
            cleanup_status: None,
        };
        assert!(
            store
                .complete_job(&p, &job_id, &assigned.claim_token, &late, after_ttl)
                .is_err()
        );
        // Post-expiry /stopped attestation STILL succeeds (F10) without reviving execution!
        store.record_job_stopped(
            &p,
            &job_id,
            &assigned.claim_token,
            CleanupStatus::VerifiedEmpty,
            ContainmentLevel::StrictJobObject,
            after_ttl + 5,
        )?;
        assert_eq!(store.inspect_job(&job_id)?.unwrap().status, "expired");
        Ok(())
    }
}
