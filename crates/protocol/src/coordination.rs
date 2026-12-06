//! Project-level coordination, ticket pool, cross-run radar and delivery queue wire types.
use crate::collisions::Touch;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalPolicy {
    #[default]
    AutoOnCleanReplay,
    ManualReapprove,
}

impl ApprovalPolicy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AutoOnCleanReplay => "auto_on_clean_replay",
            Self::ManualReapprove => "manual_reapprove",
        }
    }

    pub fn parse(raw: &str) -> anyhow::Result<Self> {
        match raw {
            "auto_on_clean_replay" => Ok(Self::AutoOnCleanReplay),
            "manual_reapprove" => Ok(Self::ManualReapprove),
            other => anyhow::bail!("unknown approval policy {other:?}"),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunRelationMode {
    #[default]
    Independent,
    Dependent,
    Alternative,
}

impl RunRelationMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Independent => "independent",
            Self::Dependent => "dependent",
            Self::Alternative => "alternative",
        }
    }

    pub fn parse(raw: &str) -> anyhow::Result<Self> {
        match raw {
            "independent" => Ok(Self::Independent),
            "dependent" => Ok(Self::Dependent),
            "alternative" => Ok(Self::Alternative),
            other => anyhow::bail!("unknown run relation mode {other:?}"),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TicketWakeStage {
    #[default]
    Delivered,
    CandidateReady,
}

impl TicketWakeStage {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Delivered => "delivered",
            Self::CandidateReady => "candidate_ready",
        }
    }

    pub fn parse(raw: &str) -> anyhow::Result<Self> {
        match raw {
            "delivered" => Ok(Self::Delivered),
            "candidate_ready" | "candidate" => Ok(Self::CandidateReady),
            other => anyhow::bail!("unknown ticket wake stage {other:?}"),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TriageMode {
    #[default]
    Auto,
    Rules,
    Ai,
}

impl TriageMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Rules => "rules",
            Self::Ai => "ai",
        }
    }

    pub fn parse(raw: &str) -> anyhow::Result<Self> {
        match raw {
            "auto" => Ok(Self::Auto),
            "rules" => Ok(Self::Rules),
            "ai" => Ok(Self::Ai),
            other => anyhow::bail!("unknown triage mode {other:?}"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TriageTier {
    Rules,
    Ai,
    Manual,
}

impl TriageTier {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Rules => "rules",
            Self::Ai => "ai",
            Self::Manual => "manual",
        }
    }

    pub fn parse(raw: &str) -> anyhow::Result<Self> {
        match raw {
            "rules" => Ok(Self::Rules),
            "ai" => Ok(Self::Ai),
            "manual" => Ok(Self::Manual),
            other => anyhow::bail!("unknown triage tier {other:?}"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TriageDecision {
    ParallelNow,
    DeferAfter,
    StackOnCandidate,
    AmendOrMerge,
    HoldForTriage,
}

impl TriageDecision {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ParallelNow => "parallel_now",
            Self::DeferAfter => "defer_after",
            Self::StackOnCandidate => "stack_on_candidate",
            Self::AmendOrMerge => "amend_or_merge",
            Self::HoldForTriage => "hold_for_triage",
        }
    }

    pub fn parse(raw: &str) -> anyhow::Result<Self> {
        match raw {
            "parallel_now" => Ok(Self::ParallelNow),
            "defer_after" => Ok(Self::DeferAfter),
            "stack_on_candidate" => Ok(Self::StackOnCandidate),
            "amend_or_merge" => Ok(Self::AmendOrMerge),
            "hold_for_triage" => Ok(Self::HoldForTriage),
            other => anyhow::bail!("unknown triage decision {other:?}"),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TicketPriority {
    #[default]
    Normal,
    Urgent,
}

impl TicketPriority {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Urgent => "urgent",
        }
    }

    pub fn parse(raw: &str) -> anyhow::Result<Self> {
        match raw {
            "normal" => Ok(Self::Normal),
            "urgent" => Ok(Self::Urgent),
            other => anyhow::bail!("unknown ticket priority {other:?}"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TicketState {
    Draft,
    Triaging,
    NeedsTriage,
    QueuedWaiting,
    QueuedCapacity,
    BlockedDepFailed,
    Dispatching,
    Dispatched,
    Merged,
    Cancelled,
}

impl TicketState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::Triaging => "triaging",
            Self::NeedsTriage => "needs_triage",
            Self::QueuedWaiting => "queued_waiting",
            Self::QueuedCapacity => "queued_capacity",
            Self::BlockedDepFailed => "blocked_dep_failed",
            Self::Dispatching => "dispatching",
            Self::Dispatched => "dispatched",
            Self::Merged => "merged",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn parse(raw: &str) -> anyhow::Result<Self> {
        match raw {
            "draft" => Ok(Self::Draft),
            "triaging" => Ok(Self::Triaging),
            "needs_triage" => Ok(Self::NeedsTriage),
            "queued_waiting" => Ok(Self::QueuedWaiting),
            "queued_capacity" => Ok(Self::QueuedCapacity),
            "blocked_dep_failed" => Ok(Self::BlockedDepFailed),
            "dispatching" => Ok(Self::Dispatching),
            "dispatched" => Ok(Self::Dispatched),
            "merged" => Ok(Self::Merged),
            "cancelled" => Ok(Self::Cancelled),
            other => anyhow::bail!("unknown ticket state {other:?}"),
        }
    }

    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Dispatched | Self::Merged | Self::Cancelled)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TicketDepKind {
    Run,
    Ticket,
}

impl TicketDepKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Run => "run",
            Self::Ticket => "ticket",
        }
    }

    pub fn parse(raw: &str) -> anyhow::Result<Self> {
        match raw {
            "run" => Ok(Self::Run),
            "ticket" => Ok(Self::Ticket),
            other => anyhow::bail!("unknown ticket dep kind {other:?}"),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TicketDepReason {
    #[default]
    ConflictWait,
    FunctionalDep,
}

impl TicketDepReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ConflictWait => "conflict_wait",
            Self::FunctionalDep => "functional_dep",
        }
    }

    pub fn parse(raw: &str) -> anyhow::Result<Self> {
        match raw {
            "conflict_wait" => Ok(Self::ConflictWait),
            "functional_dep" => Ok(Self::FunctionalDep),
            other => anyhow::bail!("unknown ticket dep reason {other:?}"),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TicketDepState {
    #[default]
    Pending,
    Satisfied,
    ReleasedOnAbort,
    FailedBlocking,
}

impl TicketDepState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Satisfied => "satisfied",
            Self::ReleasedOnAbort => "released_on_abort",
            Self::FailedBlocking => "failed_blocking",
        }
    }

    pub fn parse(raw: &str) -> anyhow::Result<Self> {
        match raw {
            "pending" => Ok(Self::Pending),
            "satisfied" => Ok(Self::Satisfied),
            "released_on_abort" => Ok(Self::ReleasedOnAbort),
            "failed_blocking" => Ok(Self::FailedBlocking),
            other => anyhow::bail!("unknown ticket dep state {other:?}"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TicketResolveAction {
    Parallel,
    Wait,
    Stack,
    Merge,
    Alternative,
    Split,
    Cancel,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CollisionScope {
    IntraRun,
    CrossRun,
}

impl CollisionScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::IntraRun => "intra_run",
            Self::CrossRun => "cross_run",
        }
    }

    pub fn parse(raw: &str) -> anyhow::Result<Self> {
        match raw {
            "intra_run" => Ok(Self::IntraRun),
            "cross_run" => Ok(Self::CrossRun),
            other => anyhow::bail!("unknown collision scope {other:?}"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DetectionLevel {
    L1Path,
    L2Hunk,
    L3Symbol,
    L4MergeTree,
    L4Verify,
}

impl DetectionLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::L1Path => "l1_path",
            Self::L2Hunk => "l2_hunk",
            Self::L3Symbol => "l3_symbol",
            Self::L4MergeTree => "l4_merge_tree",
            Self::L4Verify => "l4_verify",
        }
    }

    pub fn parse(raw: &str) -> anyhow::Result<Self> {
        match raw {
            "l1_path" => Ok(Self::L1Path),
            "l2_hunk" => Ok(Self::L2Hunk),
            "l3_symbol" => Ok(Self::L3Symbol),
            "l4_merge_tree" => Ok(Self::L4MergeTree),
            "l4_verify" => Ok(Self::L4Verify),
            other => anyhow::bail!("unknown detection level {other:?}"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CoordSeverity {
    Info,
    Low,
    Medium,
    High,
    Critical,
}

impl CoordSeverity {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Critical => "critical",
        }
    }

    pub fn parse(raw: &str) -> anyhow::Result<Self> {
        match raw {
            "info" => Ok(Self::Info),
            "low" => Ok(Self::Low),
            "medium" => Ok(Self::Medium),
            "high" => Ok(Self::High),
            "critical" => Ok(Self::Critical),
            other => anyhow::bail!("unknown collision severity {other:?}"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CollisionState {
    Open,
    Monitoring,
    Coordinating,
    Resolving,
    Resolved,
    Intentional,
    Blocked,
}

impl CollisionState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Monitoring => "monitoring",
            Self::Coordinating => "coordinating",
            Self::Resolving => "resolving",
            Self::Resolved => "resolved",
            Self::Intentional => "intentional",
            Self::Blocked => "blocked",
        }
    }

    pub fn parse(raw: &str) -> anyhow::Result<Self> {
        match raw {
            "open" => Ok(Self::Open),
            "monitoring" => Ok(Self::Monitoring),
            "coordinating" => Ok(Self::Coordinating),
            "resolving" => Ok(Self::Resolving),
            "resolved" => Ok(Self::Resolved),
            "intentional" => Ok(Self::Intentional),
            "blocked" => Ok(Self::Blocked),
            other => anyhow::bail!("unknown collision state {other:?}"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryQueueState {
    Queued,
    Rebasing,
    Conflicted,
    Mediating,
    Verifying,
    NeedsReapproval,
    ReadyToLand,
    Applying,
    Delivered,
    Failed,
    Cancelled,
}

impl DeliveryQueueState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Rebasing => "rebasing",
            Self::Conflicted => "conflicted",
            Self::Mediating => "mediating",
            Self::Verifying => "verifying",
            Self::NeedsReapproval => "needs_reapproval",
            Self::ReadyToLand => "ready_to_land",
            Self::Applying => "applying",
            Self::Delivered => "delivered",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn parse(raw: &str) -> anyhow::Result<Self> {
        match raw {
            "queued" => Ok(Self::Queued),
            "rebasing" => Ok(Self::Rebasing),
            "conflicted" => Ok(Self::Conflicted),
            "mediating" => Ok(Self::Mediating),
            "verifying" => Ok(Self::Verifying),
            "needs_reapproval" => Ok(Self::NeedsReapproval),
            "ready_to_land" => Ok(Self::ReadyToLand),
            "applying" => Ok(Self::Applying),
            "delivered" => Ok(Self::Delivered),
            "failed" => Ok(Self::Failed),
            "cancelled" => Ok(Self::Cancelled),
            other => anyhow::bail!("unknown delivery queue state {other:?}"),
        }
    }

    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Delivered | Self::Cancelled)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplayKind {
    FastForward,
    CleanReplay,
    AiMediated,
    ManualMediated,
}

impl ReplayKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::FastForward => "fast_forward",
            Self::CleanReplay => "clean_replay",
            Self::AiMediated => "ai_mediated",
            Self::ManualMediated => "manual_mediated",
        }
    }

    pub fn parse(raw: &str) -> anyhow::Result<Self> {
        match raw {
            "fast_forward" => Ok(Self::FastForward),
            "clean_replay" => Ok(Self::CleanReplay),
            "ai_mediated" => Ok(Self::AiMediated),
            "manual_mediated" => Ok(Self::ManualMediated),
            other => anyhow::bail!("unknown replay kind {other:?}"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    Pending,
    Running,
    Passed,
    Failed,
}

impl CheckStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Passed => "passed",
            Self::Failed => "failed",
        }
    }

    pub fn parse(raw: &str) -> anyhow::Result<Self> {
        match raw {
            "pending" => Ok(Self::Pending),
            "running" => Ok(Self::Running),
            "passed" => Ok(Self::Passed),
            "failed" => Ok(Self::Failed),
            other => anyhow::bail!("unknown check status {other:?}"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreviewKind {
    Pairwise,
    QueuePrefix,
}

impl PreviewKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pairwise => "pairwise",
            Self::QueuePrefix => "queue_prefix",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreviewMergeStatus {
    Clean,
    Conflicted,
    Error,
}

impl PreviewMergeStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Clean => "clean",
            Self::Conflicted => "conflicted",
            Self::Error => "error",
        }
    }

    pub fn parse(raw: &str) -> anyhow::Result<Self> {
        match raw {
            "clean" => Ok(Self::Clean),
            "conflicted" => Ok(Self::Conflicted),
            "error" => Ok(Self::Error),
            other => anyhow::bail!("unknown preview merge status {other:?}"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BaseHunk {
    pub start: u32,
    pub len: u32,
}

impl BaseHunk {
    pub fn end_inclusive(self) -> u32 {
        self.start.saturating_add(self.len.max(1).saturating_sub(1))
    }

    pub fn distance_to(self, other: Self) -> u32 {
        let a_end = self.end_inclusive();
        let b_end = other.end_inclusive();
        if self.start <= b_end && other.start <= a_end {
            0
        } else if a_end < other.start {
            other.start - a_end
        } else {
            self.start - b_end
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ObservedFileChange {
    pub path: String,
    pub touch: Touch,
    #[serde(default)]
    pub base_hunks: Vec<BaseHunk>,
    #[serde(default)]
    pub symbols: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CoordProjectMeta {
    pub project_id: String,
    pub common_dir: String,
    pub default_approval_policy: ApprovalPolicy,
    pub max_concurrent_runs: u32,
    pub default_ticket_wake_stage: TicketWakeStage,
    pub default_triage_mode: TriageMode,
    pub created_at_ms: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CoordRunRecord {
    pub run_uuid: String,
    pub source_ticket_id: Option<i64>,
    pub db_path: PathBuf,
    pub project_root: PathBuf,
    pub base_oid: String,
    pub target_ref: Option<String>,
    pub request_summary: String,
    pub relation_mode: RunRelationMode,
    pub alternative_group: Option<String>,
    pub run_status: String,
    pub candidate_task_id: Option<i64>,
    pub candidate_oid: Option<String>,
    pub candidate_revision: Option<i64>,
    pub last_observed_ms: i64,
    pub created_at_ms: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CoordTicketDep {
    pub ticket_id: i64,
    pub depends_on_kind: TicketDepKind,
    pub depends_on_id: String,
    pub dep_reason: TicketDepReason,
    pub trigger_stage: TicketWakeStage,
    pub state: TicketDepState,
    pub resolved_oid: Option<String>,
    pub created_at_ms: i64,
    pub resolved_at_ms: Option<i64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CoordTicketRecord {
    pub ticket_id: i64,
    pub title: String,
    pub request: String,
    pub target_ref: Option<String>,
    pub pipeline_json: Option<String>,
    pub dispatch_json: Option<String>,
    pub checks: Vec<String>,
    pub capsule_json: Option<String>,
    pub source_agent: Option<String>,
    pub source_session_id: Option<String>,
    pub explicit_expected_paths: Vec<String>,
    pub predicted_expected_paths: Vec<String>,
    pub allowed_paths: Vec<String>,
    pub exclusive_resources: Vec<String>,
    pub priority: TicketPriority,
    pub triage_mode: TriageMode,
    pub triage_tier: Option<TriageTier>,
    pub triage_decision: Option<TriageDecision>,
    pub triage_evidence: Option<serde_json::Value>,
    pub state: TicketState,
    pub bound_run_uuid: Option<String>,
    pub merged_into_ticket_id: Option<i64>,
    pub deps: Vec<CoordTicketDep>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CoordCollisionParticipant {
    pub run_uuid: String,
    pub task_id: i64,
    pub attempt: u32,
    pub agent: String,
    pub status: String,
    pub touch: Touch,
    #[serde(default)]
    pub base_hunks: Vec<BaseHunk>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CoordCollisionRecord {
    pub collision_id: String,
    pub scope: CollisionScope,
    pub detection_level: DetectionLevel,
    pub severity: CoordSeverity,
    pub state: CollisionState,
    pub path: String,
    pub symbol: Option<String>,
    pub participants: Vec<CoordCollisionParticipant>,
    pub merge_tree_conflict: bool,
    pub first_seen_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CoordDeliveryAttempt {
    pub entry_id: i64,
    pub attempt: u32,
    pub expected_target_oid: String,
    pub worktree_path: Option<PathBuf>,
    pub pinned_ref: Option<String>,
    pub replay_kind: ReplayKind,
    pub candidate_oid: Option<String>,
    pub resolver_agent: Option<String>,
    pub conflicted_paths: Vec<String>,
    pub remerge_diff_excerpt: Option<String>,
    pub remerge_diff_truncated: bool,
    pub check_status: CheckStatus,
    pub check_log_path: Option<PathBuf>,
    pub reapproved_at_ms: Option<i64>,
    pub started_at_ms: i64,
    pub ended_at_ms: Option<i64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CoordDeliveryEntry {
    pub entry_id: i64,
    pub target_ref: String,
    pub position: i64,
    pub run_uuid: String,
    pub source_task_id: i64,
    pub source_commit_oid: String,
    pub source_review_revision: i64,
    pub delivery_mode: String,
    pub squash_message: Option<String>,
    pub approval_policy: ApprovalPolicy,
    pub approved_to_queue_at_ms: Option<i64>,
    pub state: DeliveryQueueState,
    pub active_attempt: u32,
    pub paused: bool,
    pub last_error: Option<String>,
    pub attempts: Vec<CoordDeliveryAttempt>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CoordLandedContract {
    pub id: i64,
    pub target_ref: String,
    pub source_run_uuid: String,
    pub delivered_commit_oid: String,
    pub patterns: Vec<String>,
    pub literal_paths: Vec<String>,
    pub active: bool,
    pub landed_at_ms: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CoordEvent {
    pub seq: i64,
    pub kind: String,
    pub run_uuid: Option<String>,
    pub ref_id: Option<String>,
    pub payload: serde_json::Value,
    pub created_at_ms: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CoordDaemonStatus {
    pub state: String,
    pub pid: Option<u32>,
    pub started_at: Option<u64>,
    pub ended_at: Option<u64>,
    pub error: Option<String>,
    pub log: PathBuf,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BriefRunItem {
    pub run_uuid: String,
    pub request_summary: String,
    pub run_status: String,
    pub relation_mode: RunRelationMode,
    pub target_ref: Option<String>,
    pub expected_paths: Vec<String>,
    pub observed_paths: Vec<String>,
    pub locked_contracts: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BriefTicketItem {
    pub ticket_id: i64,
    pub title: String,
    pub state: TicketState,
    pub priority: TicketPriority,
    pub expected_paths: Vec<String>,
    pub waiting_on: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CoordBriefResponse {
    pub project_id: String,
    pub common_dir: String,
    pub head_oid: String,
    pub head_branch: Option<String>,
    pub active_runs: Vec<BriefRunItem>,
    pub unlanded_runs: Vec<BriefRunItem>,
    pub pending_tickets: Vec<BriefTicketItem>,
    pub landed_contracts: Vec<CoordLandedContract>,
    #[serde(default)]
    pub active_leases: Vec<CoordLeaseRecord>,
    pub open_collisions: usize,
    pub markdown: String,
    pub truncated: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CoordLeaseState {
    Active,
    ReleasedUnlanded,
    Free,
}

impl CoordLeaseState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::ReleasedUnlanded => "released_unlanded",
            Self::Free => "free",
        }
    }

    pub fn parse(raw: &str) -> anyhow::Result<Self> {
        match raw {
            "active" => Ok(Self::Active),
            "released_unlanded" => Ok(Self::ReleasedUnlanded),
            "free" => Ok(Self::Free),
            other => anyhow::bail!("unknown lease state {other:?}"),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CoordLeaseRecord {
    pub resource_key: String,
    pub holder_run_uuid: Option<String>,
    pub holder_task_id: Option<i64>,
    pub holder_attempt: Option<u32>,
    pub fence_token: i64,
    pub state: CoordLeaseState,
    pub expires_at_ms: Option<i64>,
    #[serde(default)]
    pub associated_globs: Vec<String>,
    pub updated_at_ms: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CoordSemanticFinding {
    pub severity: String,
    pub title: String,
    pub detail: String,
    #[serde(default)]
    pub files: Vec<String>,
    #[serde(default)]
    pub runs: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CoordSemanticReviewResponse {
    pub project_id: String,
    pub target_ref: Option<String>,
    pub target_tip_oid: String,
    pub runs: Vec<String>,
    pub reviewer_agent: Option<String>,
    pub verdict: String,
    pub summary: String,
    #[serde(default)]
    pub findings: Vec<CoordSemanticFinding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collision_id: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CoordRunDep {
    pub child_run_uuid: String,
    pub parent_run_uuid: String,
    pub dep_mode: String,
    pub pinned_parent_oid: Option<String>,
    pub stale: bool,
    pub created_at_ms: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CoordRequestDeliveryMode {
    SidecarAdvisory,
    McpStructured,
    BoundaryHandoff,
}

impl CoordRequestDeliveryMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SidecarAdvisory => "sidecar_advisory",
            Self::McpStructured => "mcp_structured",
            Self::BoundaryHandoff => "boundary_handoff",
        }
    }

    pub fn parse(raw: &str) -> anyhow::Result<Self> {
        match raw {
            "sidecar_advisory" => Ok(Self::SidecarAdvisory),
            "mcp_structured" => Ok(Self::McpStructured),
            "boundary_handoff" => Ok(Self::BoundaryHandoff),
            other => anyhow::bail!("unknown delivery mode {other:?}"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CoordRequestKind {
    AvoidPath,
    AvoidSymbol,
    DeferTask,
    RebaseRequired,
}

impl CoordRequestKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AvoidPath => "avoid_path",
            Self::AvoidSymbol => "avoid_symbol",
            Self::DeferTask => "defer_task",
            Self::RebaseRequired => "rebase_required",
        }
    }

    pub fn parse(raw: &str) -> anyhow::Result<Self> {
        match raw {
            "avoid_path" => Ok(Self::AvoidPath),
            "avoid_symbol" => Ok(Self::AvoidSymbol),
            "defer_task" => Ok(Self::DeferTask),
            "rebase_required" => Ok(Self::RebaseRequired),
            other => anyhow::bail!("unknown coordination request kind {other:?}"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CoordRequestStatus {
    Pending,
    Delivered,
    Accepted,
    CannotAvoid,
    TimedOut,
    Superseded,
}

impl CoordRequestStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Delivered => "delivered",
            Self::Accepted => "accepted",
            Self::CannotAvoid => "cannot_avoid",
            Self::TimedOut => "timed_out",
            Self::Superseded => "superseded",
        }
    }

    pub fn parse(raw: &str) -> anyhow::Result<Self> {
        match raw {
            "pending" => Ok(Self::Pending),
            "delivered" => Ok(Self::Delivered),
            "accepted" => Ok(Self::Accepted),
            "cannot_avoid" => Ok(Self::CannotAvoid),
            "timed_out" => Ok(Self::TimedOut),
            "superseded" => Ok(Self::Superseded),
            other => anyhow::bail!("unknown coordination request status {other:?}"),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CoordRequestRecord {
    pub request_id: String,
    pub collision_id: String,
    pub target_run_uuid: String,
    pub target_task_id: i64,
    pub target_attempt: u32,
    pub delivery_mode: CoordRequestDeliveryMode,
    pub request_kind: CoordRequestKind,
    pub payload: serde_json::Value,
    pub status: CoordRequestStatus,
    pub response: Option<serde_json::Value>,
    pub created_at_ms: i64,
    pub expires_at_ms: Option<i64>,
    pub updated_at_ms: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CoordStatusResponse {
    pub meta: CoordProjectMeta,
    pub daemon: CoordDaemonStatus,
    pub active_runs: usize,
    pub unlanded_runs: usize,
    pub pending_tickets: usize,
    pub open_collisions: usize,
    pub high_collisions: usize,
    pub queue_depth: usize,
    pub runs: Vec<CoordRunRecord>,
    #[serde(default)]
    pub run_deps: Vec<CoordRunDep>,
    #[serde(default)]
    pub leases: Vec<CoordLeaseRecord>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CoordCollisionsResponse {
    pub project_id: String,
    pub checked_at: String,
    pub collisions: Vec<CoordCollisionRecord>,
    pub scanned_runs: Vec<String>,
    pub unreadable_runs: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CoordQueueResponse {
    pub project_id: String,
    pub target_ref: Option<String>,
    pub entries: Vec<CoordDeliveryEntry>,
    pub daemon: CoordDaemonStatus,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PreviewInputItem {
    pub run_uuid: String,
    pub tree_oid: String,
    pub is_final: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CoordPreviewResponse {
    pub project_id: String,
    pub target_ref: Option<String>,
    pub target_tip_oid: String,
    pub merge_status: PreviewMergeStatus,
    pub merged_tree_oid: Option<String>,
    pub conflicted_paths: Vec<String>,
    pub inputs: Vec<PreviewInputItem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify_log_path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify_error: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CoordEventsResponse {
    pub next_cursor: i64,
    pub events: Vec<CoordEvent>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TicketSubmitResponse {
    pub dry_run: bool,
    pub decision: TriageDecision,
    pub triage_tier: TriageTier,
    pub evidence: serde_json::Value,
    pub ticket: Option<CoordTicketRecord>,
    pub dispatched_run_uuid: Option<String>,
    pub dispatched_db_path: Option<PathBuf>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CoordExpandScopeResponse {
    pub task_id: i64,
    pub allowed_paths: Vec<String>,
    pub expanded_paths: Vec<String>,
    pub commit: String,
    pub status: String,
}
