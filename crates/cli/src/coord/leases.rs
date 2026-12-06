//! Exclusive logical resource Fenced Leases (Phase 4 / RFC Section 3.3 & 4.2):
//! Provides atomic lease acquisition with monotonically increasing `fence_token`,
//! TTL expiry, renewal, fencing validation before publish, and `released_unlanded`
//! protection until the holding run lands or aborts.
use super::{open_store, open_store_read_only};
use crate::git;
use anyhow::Result;
use qiao_protocol::coordination::CoordLeaseRecord;
use std::{
    env,
    path::{Path, PathBuf},
};

pub const DEFAULT_LEASE_TTL_MS: i64 = 120_000;

pub fn default_lease_ttl_ms() -> i64 {
    env::var("QIAO_COORD_LEASE_TTL_MS")
        .ok()
        .and_then(|v| v.parse::<i64>().ok())
        .filter(|&ms| ms > 0)
        .unwrap_or(DEFAULT_LEASE_TTL_MS)
}

pub fn list(project_root: &Path, include_free: bool) -> Result<Vec<CoordLeaseRecord>> {
    let root = git::project_root(project_root)?;
    let Some(store) = open_store_read_only(&root)? else {
        return Ok(Vec::new());
    };
    store.list_leases(include_free)
}

pub fn acquire(
    project_root: &Path,
    resource_key: &str,
    run_uuid: &str,
    task_id: Option<i64>,
    attempt: Option<u32>,
    ttl_ms: Option<i64>,
    associated_globs: &[String],
) -> Result<CoordLeaseRecord> {
    let root = git::project_root(project_root)?;
    let (_, mut store) = open_store(&root)?;
    store.acquire_lease(
        resource_key,
        run_uuid,
        task_id,
        attempt,
        ttl_ms.unwrap_or_else(default_lease_ttl_ms),
        associated_globs,
    )
}

pub fn renew(
    project_root: &Path,
    resource_key: &str,
    run_uuid: &str,
    fence_token: i64,
    ttl_ms: Option<i64>,
) -> Result<CoordLeaseRecord> {
    let root = git::project_root(project_root)?;
    let (_, mut store) = open_store(&root)?;
    store.renew_lease(
        resource_key,
        run_uuid,
        fence_token,
        ttl_ms.unwrap_or_else(default_lease_ttl_ms),
    )
}

pub fn release(
    project_root: &Path,
    resource_key: &str,
    run_uuid: Option<&str>,
    fence_token: Option<i64>,
    unlanded: bool,
) -> Result<CoordLeaseRecord> {
    let root = git::project_root(project_root)?;
    let (_, mut store) = open_store(&root)?;
    store.release_lease(resource_key, run_uuid, fence_token, unlanded)
}

/// RAII guard for task-level `exclusive_resources` leases during local coding execution.
/// Releases acquired leases back to `free` if the task errors/cancels, or verifies fencing
/// tokens and transitions them to `released_unlanded` on clean task completion.
pub struct TaskLeaseGuard {
    project_root: PathBuf,
    run_uuid: String,
    held: Vec<(String, i64)>,
    committed: bool,
}

impl TaskLeaseGuard {
    pub fn acquire_all(
        project_root: &Path,
        run_uuid: &str,
        task_id: i64,
        attempt: u32,
        resources: &[String],
    ) -> Result<Self> {
        let root = git::project_root(project_root)?;
        let (_, mut store) = open_store(&root)?;
        let ttl = default_lease_ttl_ms();
        let mut held: Vec<(String, i64)> = Vec::new();
        for key in resources {
            match store.acquire_lease(key, run_uuid, Some(task_id), Some(attempt), ttl, &[]) {
                Ok(rec) => held.push((rec.resource_key, rec.fence_token)),
                Err(err) => {
                    // Roll back any partial set of leases acquired before the conflict.
                    for (prev_key, prev_fence) in held {
                        let _ = store.release_lease(
                            &prev_key,
                            Some(run_uuid),
                            Some(prev_fence),
                            false,
                        );
                    }
                    return Err(err);
                }
            }
        }
        Ok(Self {
            project_root: root,
            run_uuid: run_uuid.to_owned(),
            held,
            committed: false,
        })
    }

    /// Verify every lease's fence token before publishing changes, then transition them to
    /// `released_unlanded` so competing runs cannot claim the resource until this run lands.
    pub fn commit_unlanded(mut self) -> Result<()> {
        if self.held.is_empty() {
            self.committed = true;
            return Ok(());
        }
        let (_, mut store) = open_store(&self.project_root)?;
        for (key, fence) in &self.held {
            store.verify_lease_fence(key, &self.run_uuid, *fence)?;
        }
        for (key, fence) in &self.held {
            store.release_lease(key, Some(&self.run_uuid), Some(*fence), true)?;
        }
        self.committed = true;
        Ok(())
    }
}

impl Drop for TaskLeaseGuard {
    fn drop(&mut self) {
        if self.committed || self.held.is_empty() {
            return;
        }
        if let Ok((_, mut store)) = open_store(&self.project_root) {
            for (key, fence) in &self.held {
                let _ = store.release_lease(key, Some(&self.run_uuid), Some(*fence), false);
            }
        }
    }
}
