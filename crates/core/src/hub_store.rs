//! The Hub has one private registry for all runs. Token redemption and slot admission each
//! use a single SQLite write transaction, including across processes and Hub restarts.
mod jobs;
pub use jobs::{HubJobRecord, JobEnqueueReceipt};
use crate::inbox::has_table;
use anyhow::{Context, Result, ensure};
use qiao_protocol::{
    crypto::{random_hex, sha256_hex},
    hub::{
        Capabilities, CheckReceipt, HEARTBEAT_TTL_MS, HubLeaseRecord, HubNode, HubScopeReport,
        hex_of_len,
    },
    lineage::{CleanupStatus, ContainmentLevel},
    placement::RedispatchPolicy,
};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use std::{
    fs, io,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::Path,
    time::Duration,
};

const REGISTRY_FILENAME: &str = "hub.sqlite";
const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS qiao_hub_enrollments(digest TEXT PRIMARY KEY, expires_ms INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS qiao_hub_nodes(node_id TEXT PRIMARY KEY, bearer_hash TEXT NOT NULL UNIQUE,
    name TEXT NOT NULL, caps TEXT NOT NULL, last_seen_ms INTEGER NOT NULL, cooldown_ms INTEGER NOT NULL DEFAULT 0, rtt_ms INTEGER);
CREATE TABLE IF NOT EXISTS qiao_hub_slots(run_uuid TEXT NOT NULL, task_id INTEGER NOT NULL, attempt INTEGER NOT NULL,
    node_id TEXT NOT NULL, reservation_id TEXT NOT NULL UNIQUE, released INTEGER NOT NULL DEFAULT 0,
    expires_ms INTEGER NOT NULL, strict_stop INTEGER NOT NULL, os TEXT NOT NULL, arch TEXT NOT NULL,
    PRIMARY KEY(run_uuid,task_id,attempt));
CREATE INDEX IF NOT EXISTS qiao_hub_active_slots ON qiao_hub_slots(node_id,released);
CREATE TABLE IF NOT EXISTS qiao_hub_receipts(reservation_id TEXT NOT NULL, kind TEXT NOT NULL, spec TEXT NOT NULL,
    body TEXT NOT NULL, PRIMARY KEY(reservation_id,kind,spec));
CREATE TABLE IF NOT EXISTS qiao_hub_coord_scopes(
    project_id TEXT NOT NULL,
    run_uuid TEXT NOT NULL,
    task_id INTEGER NOT NULL,
    attempt INTEGER NOT NULL,
    node_id TEXT NOT NULL,
    expected_paths_json TEXT NOT NULL DEFAULT '[]',
    observed_paths_json TEXT NOT NULL DEFAULT '[]',
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY(project_id, run_uuid, task_id, attempt)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS qiao_hub_coord_leases(
    project_id TEXT NOT NULL,
    resource_key TEXT NOT NULL,
    holder_node_id TEXT NOT NULL,
    holder_run_uuid TEXT NOT NULL,
    holder_task_id INTEGER,
    fence_token INTEGER NOT NULL DEFAULT 1,
    expires_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY(project_id, resource_key)
) WITHOUT ROWID;";

pub struct HubStore(Connection);

/// Constructed only after successfully resolving a bearer in the registry.
pub struct NodePrincipal(String);

impl NodePrincipal {
    pub fn id(&self) -> &str {
        &self.0
    }
}

impl HubStore {
    pub fn open(dir: &Path) -> Result<Self> {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
        let dir = dir.canonicalize()?;
        ensure!(
            dir.metadata()?.permissions().mode() & 0o077 == 0,
            "Hub state directory must be owner-private"
        );
        match fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(dir.join(REGISTRY_FILENAME))
        {
            Ok(_) => (),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e.into()),
        }
        let store = Self::existing(&dir)?;
        store.0.execute_batch(SCHEMA)?;
        Ok(store)
    }

    fn connect(dir: &Path, access: OpenFlags) -> Result<Self> {
        // SQLite NOFOLLOW checks every component. Resolve /var and other directory
        // aliases, leaving the filename for both symlink_metadata and SQLite to check.
        let path = dir.canonicalize()?.join(REGISTRY_FILENAME);
        let meta = fs::symlink_metadata(&path)?;
        ensure!(meta.is_file(), "Hub registry must be a regular file");
        ensure!(
            meta.permissions().mode() & 0o7777 == 0o600,
            "Hub registry requires owner-only read/write permissions (0600)"
        );
        let conn = Connection::open_with_flags(path, access | OpenFlags::SQLITE_OPEN_NOFOLLOW)?;
        conn.busy_timeout(Duration::from_secs(5))?;
        Ok(Self(conn))
    }

    pub fn existing(dir: &Path) -> Result<Self> {
        Self::connect(dir, OpenFlags::SQLITE_OPEN_READ_WRITE)
    }

    pub fn open_read_only(dir: &Path) -> Result<Option<Self>> {
        let store = match Self::connect(dir, OpenFlags::SQLITE_OPEN_READ_ONLY) {
            Ok(store) => store,
            Err(e)
                if e.downcast_ref::<io::Error>()
                    .is_some_and(|e| e.kind() == io::ErrorKind::NotFound) =>
            {
                return Ok(None);
            }
            Err(e) => return Err(e),
        };
        Ok(has_table(&store.0, "qiao_hub_nodes")?.then_some(store))
    }

    pub fn inspect(dir: &Path, now: i64) -> Result<Vec<HubNode>> {
        match Self::open_read_only(dir)? {
            Some(store) => store.nodes(now),
            None => Ok(Vec::new()),
        }
    }

    pub fn enroll(&mut self, ttl_secs: u32, now: i64) -> Result<(String, i64)> {
        ensure!((1..=3600).contains(&ttl_secs), "ttl_secs must be 1–3600");
        let expires = now + i64::from(ttl_secs) * 1000;
        let token = format!("qenroll_{}", random_hex(32)?);
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "DELETE FROM qiao_hub_enrollments WHERE expires_ms <= ?1",
            [now],
        )?;
        tx.execute(
            "INSERT INTO qiao_hub_enrollments VALUES (?1,?2)",
            params![sha256_hex(token.as_bytes()), expires],
        )?;
        tx.commit()?;
        Ok((token, expires))
    }

    pub fn pair(
        &mut self,
        token: &str,
        name: &str,
        caps: &Capabilities,
        now: i64,
    ) -> Result<(String, String)> {
        caps.validate()?;
        ensure!(
            !name.trim().is_empty() && name.len() <= 96 && !name.chars().any(char::is_control),
            "invalid worker name"
        );
        ensure!(
            token
                .strip_prefix("qenroll_")
                .is_some_and(|h| hex_of_len(h, 64)),
            "invalid enrollment"
        );
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        ensure!(
            tx.execute(
                "DELETE FROM qiao_hub_enrollments WHERE digest=?1 AND expires_ms>?2",
                params![sha256_hex(token.as_bytes()), now]
            )? == 1,
            "invalid, expired or used enrollment"
        );
        let id = format!("node-{}", random_hex(16)?);
        let bearer = format!("qnode_{}", random_hex(32)?);
        tx.execute("INSERT INTO qiao_hub_nodes(node_id,bearer_hash,name,caps,last_seen_ms) VALUES (?1,?2,?3,?4,?5)",
            params![id, sha256_hex(bearer.as_bytes()), name, serde_json::to_string(caps)?, now])?;
        tx.commit()?;
        Ok((id, bearer))
    }

    pub fn authenticate(&self, bearer: &str) -> Result<NodePrincipal> {
        ensure!(
            bearer
                .strip_prefix("qnode_")
                .is_some_and(|h| hex_of_len(h, 64)),
            "unauthorized node"
        );
        self.0
            .query_row(
                "SELECT node_id FROM qiao_hub_nodes WHERE bearer_hash=?1",
                [sha256_hex(bearer.as_bytes())],
                |r| r.get(0).map(NodePrincipal),
            )
            .optional()?
            .context("unauthorized node")
    }

    pub fn nodes(&self, now: i64) -> Result<Vec<HubNode>> {
        let used = if has_table(&self.0, "qiao_hub_slots")? {
            "(SELECT count(*) FROM qiao_hub_slots s WHERE s.node_id=n.node_id AND released=0 AND (expires_ms>?1 OR strict_stop))"
        } else {
            "0*?1"
        };
        let mut stmt = self.0.prepare(&format!(
            "SELECT n.node_id,name,caps,last_seen_ms,cooldown_ms,rtt_ms,{used}
            FROM qiao_hub_nodes n ORDER BY n.node_id"
        ))?;
        let mut rows = stmt.query([now])?;
        let mut nodes = Vec::new();
        while let Some(r) = rows.next()? {
            let last_seen_ms: i64 = r.get(3)?;
            nodes.push(HubNode {
                node_id: r.get(0)?,
                name: r.get(1)?,
                is_local: false,
                capabilities: serde_json::from_str(&r.get::<_, String>(2)?)?,
                last_seen_ms,
                online: last_seen_ms <= now && now - last_seen_ms < HEARTBEAT_TTL_MS,
                cooldown_until_ms: r.get(4)?,
                rtt_ms: r.get(5)?,
                used: r.get(6)?,
            });
        }
        Ok(nodes)
    }

    pub fn heartbeat(
        &mut self,
        principal: &NodePrincipal,
        caps: &Capabilities,
        cooldown: Option<i64>,
        rtt: Option<u32>,
        active: &[String],
        now: i64,
    ) -> Result<()> {
        caps.validate()?;
        ensure!(cooldown.is_none_or(|t| t >= 0), "invalid cooldown");
        ensure!(
            active.len() <= caps.max_concurrency as usize,
            "too many active reservations"
        );
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        for id in active {
            ensure!(tx.execute("UPDATE qiao_hub_slots SET expires_ms=?4 WHERE node_id=?1 AND reservation_id=?2 AND released=0 AND expires_ms>?3",
                params![principal.id(),id,now,now+HEARTBEAT_TTL_MS])?==1,"unknown or expired active reservation");
        }
        let updated = tx.execute("UPDATE qiao_hub_nodes SET caps=?2,last_seen_ms=?3,
            cooldown_ms=COALESCE(?4,cooldown_ms),rtt_ms=?5 WHERE node_id=?1 AND
            (SELECT count(*) FROM qiao_hub_slots WHERE node_id=?1 AND released=0 AND (expires_ms>?3 OR strict_stop))<=?6",
            params![principal.id(), serde_json::to_string(caps)?, now, cooldown, rtt, caps.max_concurrency])?;
        ensure!(updated == 1, "capacity is below active reservations");
        tx.commit()?;
        Ok(())
    }

    pub fn reserve(
        &mut self,
        p: &NodePrincipal,
        run: &str,
        task: i64,
        attempt: u32,
        policy: RedispatchPolicy,
        now: i64,
    ) -> Result<String> {
        ensure!(
            (1..=96).contains(&run.len())
                && run
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
                && task > 0
                && attempt > 0,
            "invalid reservation scope"
        );
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let strict = policy == RedispatchPolicy::RequireVerifiedStop;
        let prior: Option<(String, bool, i64, bool, String)> = tx
            .query_row(
                "SELECT reservation_id,released,expires_ms,strict_stop,node_id FROM qiao_hub_slots
            WHERE run_uuid=?1 AND task_id=?2 AND attempt=?3",
                params![run, task, attempt],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?;
        if let Some((id, released, expires, was_strict, owner)) = prior {
            ensure!(
                owner == p.id() && !released && expires > now && strict == was_strict,
                "reservation unavailable"
            );
            return Ok(id);
        }
        let id = random_hex(32)?;
        let changed = tx.execute("INSERT INTO qiao_hub_slots(run_uuid,task_id,attempt,node_id,reservation_id,expires_ms,strict_stop,os,arch)
            SELECT ?1,?2,?3,node_id,?5,?8,?9,json_extract(caps,'$.os'),json_extract(caps,'$.arch') FROM qiao_hub_nodes WHERE node_id=?4 AND last_seen_ms>?6 AND cooldown_ms<=?7
            AND NOT EXISTS(SELECT 1 FROM qiao_hub_slots WHERE run_uuid=?1 AND task_id=?2 AND released=0 AND (expires_ms>?7 OR strict_stop))
            AND (SELECT count(*) FROM qiao_hub_slots WHERE node_id=?4 AND released=0 AND (expires_ms>?7 OR strict_stop))<json_extract(caps,'$.max_concurrency')",
            params![run,task,attempt,p.id(),id,now-HEARTBEAT_TTL_MS,now,now+HEARTBEAT_TTL_MS,strict])?;
        ensure!(changed == 1, "node is offline, cooling down or at capacity");
        tx.commit()?;
        Ok(id)
    }

    pub fn release(
        &self,
        p: &NodePrincipal,
        id: &str,
        stopped: Option<(CleanupStatus, ContainmentLevel)>,
    ) -> Result<()> {
        let stopped_os = match stopped {
            Some((CleanupStatus::VerifiedEmpty, ContainmentLevel::StrictJobObject)) => {
                Some("windows")
            }
            Some((CleanupStatus::VerifiedEmpty, ContainmentLevel::StrictKernelGeneration)) => {
                Some("macos")
            }
            Some((CleanupStatus::VerifiedEmpty, ContainmentLevel::StrictCgroupV2)) => Some("linux"),
            _ => None,
        };
        ensure!(
            self.0.execute(
                "UPDATE qiao_hub_slots SET released=1 WHERE node_id=?1 AND reservation_id=?2
            AND (released OR NOT strict_stop OR os=?3)",
                params![p.id(), id, stopped_os]
            )? == 1,
            "unknown reservation or strict stop confirmation required"
        );
        Ok(())
    }

    pub fn register(
        &mut self,
        p: &NodePrincipal,
        reservation: &str,
        receipt: Option<&CheckReceipt>,
        bundle_digest: Option<&str>,
        now: i64,
    ) -> Result<()> {
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (os, arch, released, expires): (String, String, bool, i64) = tx
            .query_row(
                "SELECT os,arch,released,expires_ms FROM qiao_hub_slots
            WHERE node_id=?1 AND reservation_id=?2",
                params![p.id(), reservation],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?
            .context("unknown node reservation")?;
        let (kind, spec, body) = match (receipt, bundle_digest) {
            (Some(r), None) => {
                r.validate()?;
                ensure!(
                    r.binding.worker_node_id == p.id()
                        && r.binding.os.as_str() == os
                        && r.binding.arch.as_str() == arch,
                    "receipt principal or platform mismatch"
                );
                (
                    "check",
                    r.binding.check_spec_digest.as_str(),
                    serde_json::to_string(r)?,
                )
            }
            (None, Some(d)) if hex_of_len(d, 64) => ("bundle", "", d.to_owned()),
            _ => anyhow::bail!("expected one check receipt or bundle SHA-256"),
        };
        let existing: Option<String> = tx.query_row("SELECT body FROM qiao_hub_receipts WHERE reservation_id=?1 AND kind=?2 AND spec=?3",
            params![reservation,kind,spec], |r| r.get(0)).optional()?;
        if let Some(existing) = existing {
            ensure!(existing == body, "conflicting receipt replay");
        } else {
            ensure!(!released && expires > now, "inactive reservation");
            tx.execute(
                "INSERT INTO qiao_hub_receipts VALUES (?1,?2,?3,?4)",
                params![reservation, kind, spec, body],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    // ==================== Multi-Machine Coordination (Phase 4) ====================

    fn ensure_coord_tables(&self) -> Result<()> {
        self.0.execute_batch(
            "CREATE TABLE IF NOT EXISTS qiao_hub_coord_scopes(
                project_id TEXT NOT NULL,
                run_uuid TEXT NOT NULL,
                task_id INTEGER NOT NULL,
                attempt INTEGER NOT NULL,
                node_id TEXT NOT NULL,
                expected_paths_json TEXT NOT NULL DEFAULT '[]',
                observed_paths_json TEXT NOT NULL DEFAULT '[]',
                updated_at_ms INTEGER NOT NULL,
                PRIMARY KEY(project_id, run_uuid, task_id, attempt)
             ) WITHOUT ROWID;
             CREATE TABLE IF NOT EXISTS qiao_hub_coord_leases(
                project_id TEXT NOT NULL,
                resource_key TEXT NOT NULL,
                holder_node_id TEXT NOT NULL,
                holder_run_uuid TEXT NOT NULL,
                holder_task_id INTEGER,
                fence_token INTEGER NOT NULL DEFAULT 1,
                expires_at_ms INTEGER NOT NULL,
                updated_at_ms INTEGER NOT NULL,
                PRIMARY KEY(project_id, resource_key)
             ) WITHOUT ROWID;",
        )?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn report_coord_scope(
        &mut self,
        p: &NodePrincipal,
        project_id: &str,
        run_uuid: &str,
        task_id: i64,
        attempt: u32,
        expected_paths: &[String],
        observed_paths: &[String],
        now: i64,
    ) -> Result<HubScopeReport> {
        ensure!(
            hex_of_len(project_id, 32)
                && (1..=96).contains(&run_uuid.len())
                && run_uuid
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
                && task_id >= 0
                && attempt > 0,
            "invalid coordination scope identifier"
        );
        ensure!(
            expected_paths.len() <= 512 && observed_paths.len() <= 512,
            "too many reported scope paths"
        );
        self.ensure_coord_tables()?;
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO qiao_hub_coord_scopes(
                project_id, run_uuid, task_id, attempt, node_id,
                expected_paths_json, observed_paths_json, updated_at_ms
             ) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)
             ON CONFLICT(project_id, run_uuid, task_id, attempt) DO UPDATE SET
                node_id=excluded.node_id,
                expected_paths_json=excluded.expected_paths_json,
                observed_paths_json=excluded.observed_paths_json,
                updated_at_ms=excluded.updated_at_ms",
            params![
                project_id,
                run_uuid,
                task_id,
                attempt,
                p.id(),
                serde_json::to_string(expected_paths)?,
                serde_json::to_string(observed_paths)?,
                now
            ],
        )?;
        tx.commit()?;
        Ok(HubScopeReport {
            project_id: project_id.to_owned(),
            run_uuid: run_uuid.to_owned(),
            task_id,
            attempt,
            node_id: p.id().to_owned(),
            expected_paths: expected_paths.to_vec(),
            observed_paths: observed_paths.to_vec(),
            updated_at_ms: now,
        })
    }

    pub fn list_coord_scopes(&self, project_id: &str) -> Result<Vec<HubScopeReport>> {
        if !has_table(&self.0, "qiao_hub_coord_scopes")? {
            return Ok(Vec::new());
        }
        let mut stmt = self.0.prepare(
            "SELECT project_id, run_uuid, task_id, attempt, node_id,
                    expected_paths_json, observed_paths_json, updated_at_ms
             FROM qiao_hub_coord_scopes
             WHERE project_id=?1
             ORDER BY updated_at_ms DESC",
        )?;
        let mut out = Vec::new();
        let mut rows = stmt.query([project_id])?;
        while let Some(r) = rows.next()? {
            let exp_raw: String = r.get(5)?;
            let obs_raw: String = r.get(6)?;
            out.push(HubScopeReport {
                project_id: r.get(0)?,
                run_uuid: r.get(1)?,
                task_id: r.get(2)?,
                attempt: r.get(3)?,
                node_id: r.get(4)?,
                expected_paths: serde_json::from_str(&exp_raw)?,
                observed_paths: serde_json::from_str(&obs_raw)?,
                updated_at_ms: r.get(7)?,
            });
        }
        Ok(out)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn acquire_coord_lease(
        &mut self,
        p: &NodePrincipal,
        project_id: &str,
        resource_key: &str,
        run_uuid: &str,
        task_id: Option<i64>,
        ttl_ms: i64,
        now: i64,
    ) -> Result<HubLeaseRecord> {
        ensure!(
            hex_of_len(project_id, 32)
                && !resource_key.trim().is_empty()
                && resource_key.len() <= 128
                && resource_key
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._:/-".contains(&b))
                && (1..=96).contains(&run_uuid.len())
                && ttl_ms > 0
                && ttl_ms <= 3_600_000,
            "invalid Hub lease request"
        );
        self.ensure_coord_tables()?;
        let expires_at = now.saturating_add(ttl_ms);
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existing: Option<(String, String, i64, i64)> = tx
            .query_row(
                "SELECT holder_node_id, holder_run_uuid, fence_token, expires_at_ms
                 FROM qiao_hub_coord_leases WHERE project_id=?1 AND resource_key=?2",
                params![project_id, resource_key],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let next_fence = match existing {
            None => 1,
            Some((holder_node, holder_run, cur_fence, exp)) => {
                let expired = exp <= now;
                let same_owner = holder_node == p.id() && holder_run == run_uuid;
                ensure!(expired || same_owner, "lease unavailable");
                cur_fence + 1
            }
        };
        tx.execute(
            "INSERT INTO qiao_hub_coord_leases(
                project_id, resource_key, holder_node_id, holder_run_uuid,
                holder_task_id, fence_token, expires_at_ms, updated_at_ms
             ) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)
             ON CONFLICT(project_id, resource_key) DO UPDATE SET
                holder_node_id=excluded.holder_node_id,
                holder_run_uuid=excluded.holder_run_uuid,
                holder_task_id=excluded.holder_task_id,
                fence_token=excluded.fence_token,
                expires_at_ms=excluded.expires_at_ms,
                updated_at_ms=excluded.updated_at_ms",
            params![
                project_id,
                resource_key,
                p.id(),
                run_uuid,
                task_id,
                next_fence,
                expires_at,
                now
            ],
        )?;
        tx.commit()?;
        Ok(HubLeaseRecord {
            project_id: project_id.to_owned(),
            resource_key: resource_key.to_owned(),
            holder_node_id: p.id().to_owned(),
            holder_run_uuid: run_uuid.to_owned(),
            holder_task_id: task_id,
            fence_token: next_fence,
            expires_at_ms: expires_at,
            updated_at_ms: now,
        })
    }

    pub fn renew_coord_lease(
        &mut self,
        p: &NodePrincipal,
        project_id: &str,
        resource_key: &str,
        fence_token: i64,
        ttl_ms: i64,
        now: i64,
    ) -> Result<HubLeaseRecord> {
        ensure!(ttl_ms > 0 && ttl_ms <= 3_600_000, "invalid Hub lease ttl");
        self.ensure_coord_tables()?;
        let expires_at = now.saturating_add(ttl_ms);
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row: Option<(String, String, Option<i64>, i64, i64)> = tx
            .query_row(
                "SELECT holder_node_id, holder_run_uuid, holder_task_id, fence_token, expires_at_ms
                 FROM qiao_hub_coord_leases WHERE project_id=?1 AND resource_key=?2",
                params![project_id, resource_key],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?;
        let (holder_node, holder_run, holder_task, cur_fence, exp) =
            row.context("stale fence token")?;
        ensure!(holder_node == p.id(), "lease principal mismatch");
        ensure!(cur_fence == fence_token && exp > now, "stale fence token");
        tx.execute(
            "UPDATE qiao_hub_coord_leases SET expires_at_ms=?3, updated_at_ms=?4
             WHERE project_id=?1 AND resource_key=?2",
            params![project_id, resource_key, expires_at, now],
        )?;
        tx.commit()?;
        Ok(HubLeaseRecord {
            project_id: project_id.to_owned(),
            resource_key: resource_key.to_owned(),
            holder_node_id: holder_node,
            holder_run_uuid: holder_run,
            holder_task_id: holder_task,
            fence_token: cur_fence,
            expires_at_ms: expires_at,
            updated_at_ms: now,
        })
    }

    pub fn release_coord_lease(
        &mut self,
        p: &NodePrincipal,
        project_id: &str,
        resource_key: &str,
        fence_token: i64,
        now: i64,
    ) -> Result<()> {
        self.ensure_coord_tables()?;
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row: Option<(String, i64)> = tx
            .query_row(
                "SELECT holder_node_id, fence_token FROM qiao_hub_coord_leases
                 WHERE project_id=?1 AND resource_key=?2",
                params![project_id, resource_key],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let (holder_node, cur_fence) = row.context("stale fence token")?;
        ensure!(holder_node == p.id(), "lease principal mismatch");
        ensure!(cur_fence == fence_token, "stale fence token");
        tx.execute(
            "UPDATE qiao_hub_coord_leases SET expires_at_ms=?3, updated_at_ms=?3
             WHERE project_id=?1 AND resource_key=?2",
            params![project_id, resource_key, now],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn list_coord_leases(&self, project_id: &str, now: i64) -> Result<Vec<HubLeaseRecord>> {
        if !has_table(&self.0, "qiao_hub_coord_leases")? {
            return Ok(Vec::new());
        }
        let mut stmt = self.0.prepare(
            "SELECT project_id, resource_key, holder_node_id, holder_run_uuid,
                    holder_task_id, fence_token, expires_at_ms, updated_at_ms
             FROM qiao_hub_coord_leases
             WHERE project_id=?1 AND expires_at_ms > ?2
             ORDER BY resource_key ASC",
        )?;
        let mut out = Vec::new();
        let mut rows = stmt.query(params![project_id, now])?;
        while let Some(r) = rows.next()? {
            out.push(HubLeaseRecord {
                project_id: r.get(0)?,
                resource_key: r.get(1)?,
                holder_node_id: r.get(2)?,
                holder_run_uuid: r.get(3)?,
                holder_task_id: r.get(4)?,
                fence_token: r.get(5)?,
                expires_at_ms: r.get(6)?,
                updated_at_ms: r.get(7)?,
            });
        }
        Ok(out)
    }

    pub fn inspect_coord(
        dir: &Path,
        project_id: &str,
        now: i64,
    ) -> Result<(Vec<HubScopeReport>, Vec<HubLeaseRecord>)> {
        match Self::open_read_only(dir)? {
            Some(store) => Ok((
                store.list_coord_scopes(project_id)?,
                store.list_coord_leases(project_id, now)?,
            )),
            None => Ok((Vec::new(), Vec::new())),
        }
    }
}
