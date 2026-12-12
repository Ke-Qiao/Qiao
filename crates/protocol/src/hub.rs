//! Shared contracts for the worker registry, placement and deterministic check results.
pub mod host;

use crate::{
    crypto::{constant_time_eq, sha256_hex},
    lineage::{CleanupStatus, ContainmentLevel},
    placement::{Placement, TargetArch, TargetOs, WorkerPoolPolicy},
};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet},
};

pub const HEARTBEAT_TTL_MS: i64 = 30_000;
pub const DEFAULT_JOB_LEASE_MS: i64 = 30_000;
pub const MAX_CONCURRENCY: u32 = 256;

pub fn valid_job_id(s: &str) -> bool {
    s.strip_prefix("job-")
        .is_some_and(|h| hex_of_len(h, 32))
}

pub fn valid_label(s: &str) -> bool {
    (1..=64).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._=/-".contains(&b))
}

pub fn validate_labels(labels: &BTreeSet<String>) -> Result<()> {
    ensure!(
        labels.len() <= 32 && labels.iter().all(|label| valid_label(label)),
        "expected at most 32 labels of 1–64 lowercase ASCII letters, digits or ._=/-"
    );
    Ok(())
}

pub fn hex_of_len(s: &str, len: usize) -> bool {
    s.len() == len
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub fn valid_pin(s: &str) -> bool {
    s.strip_prefix("sha256:").is_some_and(|h| hex_of_len(h, 64))
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Capabilities {
    pub os: TargetOs,
    pub arch: TargetArch,
    #[serde(default)]
    pub labels: BTreeSet<String>,
    #[serde(default)]
    pub tools: BTreeSet<String>,
    pub max_concurrency: u32,
}

impl Capabilities {
    pub fn validate(&self) -> Result<()> {
        validate_labels(&self.labels)?;
        ensure!(
            self.tools
                .iter()
                .all(|t| crate::NATIVE_AGENT_IDS.contains(&t.as_str())),
            "unknown worker tool"
        );
        ensure!(
            (1..=MAX_CONCURRENCY).contains(&self.max_concurrency),
            "invalid max_concurrency"
        );
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct HubNode {
    pub node_id: String,
    pub name: String,
    #[serde(flatten)]
    pub capabilities: Capabilities,
    pub is_local: bool,
    pub online: bool,
    pub last_seen_ms: i64,
    pub used: u32,
    pub cooldown_until_ms: i64,
    pub rtt_ms: Option<u32>,
}

impl HubNode {
    pub fn available(&self, now_ms: i64) -> bool {
        self.online
            && (0..HEARTBEAT_TTL_MS).contains(&now_ms.saturating_sub(self.last_seen_ms))
            && self.used < self.capabilities.max_concurrency
            && self.cooldown_until_ms <= now_ms
    }
}

/// Compare integer load fractions exactly. Resolve equal loads deterministically.
pub fn select_best_node<'a>(
    nodes: &'a [HubNode],
    pool: WorkerPoolPolicy,
    placement: &Placement,
    now_ms: i64,
) -> Option<&'a HubNode> {
    nodes
        .iter()
        .filter(|n| {
            let cap = &n.capabilities;
            n.available(now_ms)
                && placement.matches_candidate(
                    pool,
                    n.is_local,
                    cap.os,
                    cap.arch,
                    &cap.labels,
                    &n.node_id,
                )
        })
        .min_by(|a, b| {
            let load = (u64::from(a.used) * u64::from(b.capabilities.max_concurrency))
                .cmp(&(u64::from(b.used) * u64::from(a.capabilities.max_concurrency)));
            load.then_with(|| {
                if placement.is_unconstrained() {
                    b.is_local.cmp(&a.is_local)
                } else {
                    Ordering::Equal
                }
            })
            .then_with(|| a.node_id.cmp(&b.node_id))
        })
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct CheckBinding {
    pub candidate_commit_oid: String,
    pub review_revision: i64,
    pub exported_test_tree_oid: String,
    pub export_policy_digest: String,
    pub check_spec_digest: String,
    pub worker_node_id: String,
    pub os: TargetOs,
    pub arch: TargetArch,
    pub containment_level: ContainmentLevel,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CheckReceipt {
    #[serde(flatten)]
    pub binding: CheckBinding,
    pub exit_code: i32,
    pub log_sha256: String,
}

impl CheckReceipt {
    pub fn validate(&self) -> Result<()> {
        let b = &self.binding;
        let size = b.candidate_commit_oid.len();
        ensure!(
            matches!(size, 40 | 64)
                && hex_of_len(&b.candidate_commit_oid, size)
                && hex_of_len(&b.exported_test_tree_oid, size),
            "invalid check Git object ID"
        );
        ensure!(
            b.review_revision > 0 && valid_label(&b.worker_node_id),
            "invalid revision or worker"
        );
        ensure!(
            [
                &b.export_policy_digest,
                &b.check_spec_digest,
                &self.log_sha256
            ]
            .into_iter()
            .all(|d| hex_of_len(d, 64)),
            "invalid check digest"
        );
        ensure!(
            matches!(
                (b.os, b.containment_level),
                (TargetOs::Macos, ContainmentLevel::StrictKernelGeneration)
                    | (
                        TargetOs::Linux,
                        ContainmentLevel::StrictCgroupV2 | ContainmentLevel::BestEffortSession
                    )
                    | (TargetOs::Windows, ContainmentLevel::StrictJobObject)
            ),
            "containment does not match OS"
        );
        Ok(())
    }
}

/// The caller supplies the controller's frozen expectation and actual log bytes.
pub fn verify_check_receipt(
    receipt: &CheckReceipt,
    expected: &CheckBinding,
    log: &[u8],
) -> Result<()> {
    receipt.validate()?;
    ensure!(
        &receipt.binding == expected,
        "receipt does not match the required merged-candidate check"
    );
    ensure!(
        constant_time_eq(receipt.log_sha256.as_bytes(), sha256_hex(log).as_bytes()),
        "check log digest mismatch"
    );
    ensure!(
        receipt.exit_code == 0,
        "required check failed with exit code {}",
        receipt.exit_code
    );
    Ok(())
}

/// Remote worker write-scope & observed-path telemetry reported to the Hub (Phase 4).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct HubScopeReport {
    pub project_id: String,
    pub run_uuid: String,
    pub task_id: i64,
    pub attempt: u32,
    pub node_id: String,
    #[serde(default)]
    pub expected_paths: Vec<String>,
    #[serde(default)]
    pub observed_paths: Vec<String>,
    pub updated_at_ms: i64,
}

/// Multi-machine fenced exclusive-resource lease coordinated by the Hub (Phase 4).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct HubLeaseRecord {
    pub project_id: String,
    pub resource_key: String,
    pub holder_node_id: String,
    pub holder_run_uuid: String,
    pub holder_task_id: Option<i64>,
    pub fence_token: i64,
    pub expires_at_ms: i64,
    pub updated_at_ms: i64,
}

/// Execution mode for a job dispatched to a remote Worker node via the Hub.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteJobKind {
    /// Run a native editing agent in a materialized sanitized worktree and return a delta bundle.
    AgentEdit,
    /// Run a native read-only agent (plan/review/report), optionally with a snapshot and check receipt.
    AgentReadonly,
    /// Run a deterministic check command directly via the Worker supervisor and return a CheckReceipt.
    CheckOnly,
}

/// Frozen job specification prepared by the macOS controller for a remote Worker attempt.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct RemoteJobSpec {
    pub kind: RemoteJobKind,
    pub agent: String,
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    pub idle_timeout_secs: u64,
    pub wall_timeout_secs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exported_commit_oid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub check_command: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_binding: Option<CheckBinding>,
}

/// Lease-bound job assignment issued to an authenticated Worker by `POST /v1/jobs/poll`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct RemoteJobAssignment {
    pub job_id: String,
    pub reservation_id: String,
    pub claim_token: String,
    pub run_uuid: String,
    pub task_id: i64,
    pub attempt: u32,
    pub lease_ttl_ms: i64,
    pub spec: RemoteJobSpec,
}

/// Operator steering guidance delivered to a running remote job during heartbeat.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct RemoteJobGuidance {
    pub seq: i64,
    pub content: String,
}

/// Response from `POST /v1/jobs/<job_id>/heartbeat`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct RemoteJobHeartbeatReply {
    pub job_id: String,
    pub hb_seq: u64,
    pub ttl_remaining_ms: i64,
    pub cancel_requested: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub guidance: Vec<RemoteJobGuidance>,
}

/// Final execution envelope uploaded to `POST /v1/jobs/<job_id>/complete`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct RemoteJobResult {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default)]
    pub filemode_native: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub explicit_mode_changes: BTreeMap<String, String>,
    #[serde(default)]
    pub has_delta_bundle: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delta_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_receipt: Option<CheckReceipt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_log: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub containment_level: Option<ContainmentLevel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cleanup_status: Option<CleanupStatus>,
}
