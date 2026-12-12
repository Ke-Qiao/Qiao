//! Four-part service contracts, built-in host defaults, operator ceilings and
//! permission intersection (`OperatorCeiling ∩ Capability ∩ Grant ∩ TaskContract`).

use crate::crypto::sha256_hex;
use crate::inbox::validate_agent;
use anyhow::{Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskRole {
    Plan,
    Code,
    Review,
    Report,
    Integrate,
}

impl TaskRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Plan => "plan",
            Self::Code => "code",
            Self::Review => "review",
            Self::Report => "report",
            Self::Integrate => "integrate",
        }
    }

    pub fn from_db(raw: &str) -> Result<Self> {
        match raw {
            "plan" => Ok(Self::Plan),
            "code" => Ok(Self::Code),
            "review" => Ok(Self::Review),
            "report" => Ok(Self::Report),
            "integrate" => Ok(Self::Integrate),
            other => bail!("unknown task role {other}"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputFormat {
    Text,
    DispatchPlan,
    GitPatch,
    GitWorktree,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequiredOutput {
    Text,
    DispatchPlan,
    GitCandidate,
}

impl RequiredOutput {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::DispatchPlan => "dispatch_plan",
            Self::GitCandidate => "git_candidate",
        }
    }

    pub fn from_db(raw: &str) -> Result<Self> {
        match raw {
            "text" => Ok(Self::Text),
            "dispatch_plan" => Ok(Self::DispatchPlan),
            "git_candidate" => Ok(Self::GitCandidate),
            other => bail!("unknown required output {other}"),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveSteeringSupport {
    #[default]
    None,
    PollOnHeartbeat,
    PushInFlight,
}

/// 1. Service Capability: what the service objectively supports.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServiceCapability {
    pub supported_roles: BTreeSet<TaskRole>,
    pub supported_outputs: BTreeSet<OutputFormat>,
    #[serde(default)]
    pub live_steering: LiveSteeringSupport,
    #[serde(default)]
    pub supports_snapshot_read: bool,
}

impl ServiceCapability {
    pub fn satisfies(&self, role: TaskRole, output: RequiredOutput) -> bool {
        if !self.supported_roles.contains(&role) {
            return false;
        }
        match output {
            RequiredOutput::Text => self.supported_outputs.contains(&OutputFormat::Text),
            RequiredOutput::DispatchPlan => {
                self.supported_outputs.contains(&OutputFormat::DispatchPlan)
            }
            RequiredOutput::GitCandidate => {
                self.supported_outputs.contains(&OutputFormat::GitWorktree)
                    || self.supported_outputs.contains(&OutputFormat::GitPatch)
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionLocus {
    LocalProcess,
    LocalBrowser,
    LocalPairedAgent,
    CloudViaRelay,
    RemoteMcp,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransportKind {
    NativeCli,
    DesktopApp,
    Builtin,
    McpStdio,
    LoopbackHttp,
    McpStreamableHttp,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WakeupMode {
    LocalSpawn,
    AppSidecar,
    McpEventsWebhook,
    ConnectorPoll,
    ManualTrigger,
    Unverified,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HeartbeatOwner {
    SessionSupervisor,
    BrowserBridge,
    None,
}

impl HeartbeatOwner {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SessionSupervisor => "session_supervisor",
            Self::BrowserBridge => "browser_bridge",
            Self::None => "none",
        }
    }

    pub fn from_db(raw: &str) -> Result<Self> {
        match raw {
            "session_supervisor" => Ok(Self::SessionSupervisor),
            "browser_bridge" => Ok(Self::BrowserBridge),
            "none" => Ok(Self::None),
            other => bail!("unknown heartbeat owner {other}"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum ModelControl {
    NativeCatalog,
    UiModeSelector {
        modes: Vec<String>,
        default_mode: Option<String>,
    },
    HostManaged,
    None,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelSelectionStatus {
    Confirmed,
    HostManaged,
    Unavailable,
    #[default]
    Unverified,
}

impl ModelSelectionStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Confirmed => "confirmed",
            Self::HostManaged => "host_managed",
            Self::Unavailable => "unavailable",
            Self::Unverified => "unverified",
        }
    }

    pub fn from_db(raw: &str) -> Result<Self> {
        match raw {
            "confirmed" => Ok(Self::Confirmed),
            "host_managed" => Ok(Self::HostManaged),
            "unavailable" => Ok(Self::Unavailable),
            "unverified" => Ok(Self::Unverified),
            other => bail!("unknown model selection status {other}"),
        }
    }
}

pub use qiao_protocol::NATIVE_AGENT_IDS;
pub const DEFAULT_NATIVE_IDLE_TIMEOUT_SECS: u64 = 600;
pub const DEFAULT_NATIVE_WALL_TIMEOUT_SECS: u32 = 3600;
pub const DEFAULT_INTEGRATOR_IDLE_TIMEOUT_SECS: u64 = 300;
pub const DEFAULT_INTEGRATOR_WALL_TIMEOUT_SECS: u32 = 1800;
pub const MIN_TIMEOUT_SECS: u64 = 1;
pub const MAX_TIMEOUT_SECS: u64 = 86_400;

/// 2. Adapter Binding: how and where the service runs, and who owns lease renewal.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdapterBinding {
    pub locus: ExecutionLocus,
    pub transport: TransportKind,
    pub wakeup_mode: WakeupMode,
    pub heartbeat_owner: HeartbeatOwner,
    pub model_control: ModelControl,
    pub lease_ttl_secs: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_timeout_secs: Option<u64>,
    pub max_wall_time_secs: Option<u32>,
    pub max_initial_input_bytes: usize,
}

impl AdapterBinding {
    pub fn validate(&self, service_id: &str) -> Result<()> {
        ensure!(
            (16 * 1024..=1024 * 1024).contains(&self.max_initial_input_bytes),
            "service {service_id} max_initial_input_bytes must be within 16 KiB..=1 MiB"
        );
        if self.heartbeat_owner == HeartbeatOwner::None {
            ensure!(
                self.lease_ttl_secs.is_none(),
                "service {service_id} has heartbeat_owner=none and cannot set a timed lease_ttl_secs"
            );
        }
        if let Some(ttl) = self.lease_ttl_secs {
            ensure!(ttl > 0, "service {service_id} lease_ttl_secs must be positive");
        }
        if let Some(idle) = self.idle_timeout_secs {
            ensure!(
                (MIN_TIMEOUT_SECS..=MAX_TIMEOUT_SECS).contains(&idle),
                "service {service_id} idle_timeout_secs must be within {MIN_TIMEOUT_SECS}..={MAX_TIMEOUT_SECS}"
            );
        }
        if let Some(max_wall) = self.max_wall_time_secs {
            ensure!(
                max_wall > 0,
                "service {service_id} max_wall_time_secs must be positive"
            );
            if let Some(ttl) = self.lease_ttl_secs {
                ensure!(
                    ttl <= max_wall,
                    "service {service_id} lease_ttl_secs cannot exceed max_wall_time_secs"
                );
            }
        }
        if let ModelControl::UiModeSelector {
            modes,
            default_mode,
        } = &self.model_control
        {
            ensure!(
                !modes.is_empty(),
                "service {service_id} ui_mode_selector requires at least one mode"
            );
            if let Some(default) = default_mode {
                ensure!(
                    modes.contains(default),
                    "service {service_id} default_mode {default} is not in modes"
                );
            }
        }
        Ok(())
    }

    pub fn default_requested_model(&self) -> Option<&str> {
        match &self.model_control {
            ModelControl::UiModeSelector { default_mode, .. } => default_mode.as_deref(),
            _ => None,
        }
    }

    pub fn supports_model_choice(&self) -> bool {
        matches!(
            self.model_control,
            ModelControl::NativeCatalog | ModelControl::UiModeSelector { .. }
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AsyncMode {
    FollowUp,
    InjectContext,
    InjectAction,
    Takeover,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InterventionBudget {
    #[serde(default)]
    pub max_auto_retries: u32,
    #[serde(default)]
    pub max_auto_revises: u32,
    #[serde(default)]
    pub max_takeovers: u32,
    #[serde(default)]
    pub cooldown_secs: u32,
}

impl InterventionBudget {
    pub fn fits_within(&self, ceiling: &Self) -> bool {
        self.max_auto_retries <= ceiling.max_auto_retries
            && self.max_auto_revises <= ceiling.max_auto_revises
            && self.max_takeovers <= ceiling.max_takeovers
            && (self.max_auto_retries == 0
                && self.max_auto_revises == 0
                && self.max_takeovers == 0
                || self.cooldown_secs >= ceiling.cooldown_secs)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "scope", content = "targets", rename_all = "snake_case")]
pub enum VisibleScope {
    #[default]
    AssignedOnly,
    NodeSlugs(BTreeSet<String>),
    All,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "scope", content = "targets", rename_all = "snake_case")]
pub enum TakeoverTargets {
    #[default]
    None,
    NodeSlugs(BTreeSet<String>),
    AllAllowing,
}

impl TakeoverTargets {
    pub fn matches(&self, node_slug: Option<&str>) -> bool {
        match self {
            Self::None => false,
            Self::AllAllowing => true,
            Self::NodeSlugs(slugs) => node_slug.is_some_and(|slug| slugs.contains(slug)),
        }
    }
}

/// Operator-controlled local upper bound: pipelines and planners can narrow, never escalate.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperatorCeiling {
    pub allowed_stage_roles: BTreeSet<TaskRole>,
    pub allowed_async_modes: BTreeSet<AsyncMode>,
    pub max_budget: InterventionBudget,
    pub allow_all_visible: bool,
}

/// 3. Run Authorization: what this service is granted in a specific run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunAuthorization {
    pub allowed_stage_roles: BTreeSet<TaskRole>,
    #[serde(default)]
    pub allowed_async_modes: BTreeSet<AsyncMode>,
    #[serde(default)]
    pub visible_scope: VisibleScope,
    #[serde(default)]
    pub takeover_targets: TakeoverTargets,
    #[serde(default)]
    pub subscribed_events: BTreeSet<String>,
    #[serde(default)]
    pub intervention_budget: InterventionBudget,
}

impl RunAuthorization {
    pub fn enforce_ceiling(&self, service_id: &str, ceiling: &OperatorCeiling) -> Result<()> {
        ensure!(
            self.allowed_stage_roles
                .is_subset(&ceiling.allowed_stage_roles),
            "service {service_id} requests stage roles outside its operator ceiling"
        );
        ensure!(
            self.allowed_async_modes
                .is_subset(&ceiling.allowed_async_modes),
            "service {service_id} requests async modes outside its operator ceiling"
        );
        if matches!(self.visible_scope, VisibleScope::All) {
            ensure!(
                ceiling.allow_all_visible,
                "service {service_id} is not permitted global run visibility by operator ceiling"
            );
        }
        ensure!(
            self.intervention_budget.fits_within(&ceiling.max_budget),
            "service {service_id} intervention_budget exceeds its operator ceiling"
        );
        if !self.allowed_async_modes.contains(&AsyncMode::Takeover) {
            ensure!(
                matches!(self.takeover_targets, TakeoverTargets::None),
                "service {service_id} sets takeover_targets without takeover mode"
            );
        }
        Ok(())
    }
}

/// 4. Task Contract: persisted obligation of one node/task across retries and takeovers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskContract {
    pub task_id: i64,
    pub node_slug: Option<String>,
    pub original_agent: String,
    pub required_role: TaskRole,
    pub required_output: RequiredOutput,
    pub allow_takeover: bool,
    pub origin_base_commit_oid: Option<String>,
    pub current_input_version: i64,
    pub task_rev: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegisteredService {
    pub id: String,
    pub display_name: String,
    pub builtin: bool,
    pub capability: ServiceCapability,
    pub adapter: AdapterBinding,
    pub ceiling: OperatorCeiling,
    pub default_grant: RunAuthorization,
}

impl RegisteredService {
    pub fn validate(&self) -> Result<()> {
        validate_agent(&self.id)?;
        ensure!(
            !self.display_name.trim().is_empty(),
            "service display_name cannot be empty"
        );
        self.adapter.validate(&self.id)?;
        if self.id == "integrator" {
            ensure!(
                self.adapter.transport == TransportKind::Builtin
                    && self.capability.supported_roles == BTreeSet::from([TaskRole::Integrate]),
                "integrator builtin contract cannot be altered"
            );
        } else {
            ensure!(
                self.adapter.transport != TransportKind::Builtin
                    && !self.capability.supported_roles.contains(&TaskRole::Integrate),
                "builtin integrate role is reserved for integrator"
            );
        }
        if self.adapter.transport == TransportKind::NativeCli {
            ensure!(
                NATIVE_AGENT_IDS.contains(&self.id.as_str()),
                "native_cli transport requires a supported local adapter"
            );
            ensure!(
                self.adapter.heartbeat_owner == HeartbeatOwner::None
                    && self.adapter.lease_ttl_secs.is_none(),
                "native_cli workers are governed by NativeLineage, not timed leases"
            );
        }
        if self.adapter.transport == TransportKind::DesktopApp {
            ensure!(
                qiao_protocol::DESKTOP_AGENT_IDS.contains(&self.id.as_str())
                    && self.adapter.locus == ExecutionLocus::LocalPairedAgent
                    && self.adapter.model_control == ModelControl::HostManaged
                    && self.adapter.heartbeat_owner == HeartbeatOwner::None
                    && self.adapter.lease_ttl_secs.is_none(),
                "desktop_app requires a supported, local, host-managed desktop service"
            );
        }
        self.default_grant.enforce_ceiling(&self.id, &self.ceiling)?;
        ensure!(
            self.default_grant
                .allowed_stage_roles
                .is_subset(&self.capability.supported_roles),
            "service {} default_grant exceeds its declared capabilities",
            self.id
        );
        Ok(())
    }

    pub fn canonical_digest(&self) -> Result<String> {
        let encoded = serde_json::to_vec(&(&self.capability, &self.adapter))?;
        Ok(sha256_hex(&encoded))
    }
}

/// Optional per-service adapter tuning inside a `Pipeline` JSON template.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PipelineServiceOverride {
    pub default_mode: Option<String>,
    pub lease_ttl_secs: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_timeout_secs: Option<u64>,
    pub max_wall_time_secs: Option<u32>,
    pub heartbeat_owner: Option<HeartbeatOwner>,
}

/// Non-DAG async companion service attached to a pipeline.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PipelineAttachment {
    pub service: String,
    pub modes: BTreeSet<AsyncMode>,
    #[serde(default)]
    pub events: BTreeSet<String>,
    #[serde(default)]
    pub visible_scope: Option<VisibleScope>,
    #[serde(default)]
    pub takeover_targets: TakeoverTargets,
    #[serde(default)]
    pub intervention_budget: InterventionBudget,
}

/// Evaluates `OperatorCeiling ∩ ServiceCapability ∩ RunAuthorization ∩ TaskContract ∩ Credential`.
pub struct EffectivePermission<'a> {
    pub service: &'a RegisteredService,
    pub grant: &'a RunAuthorization,
    pub credential_active: bool,
}

impl<'a> EffectivePermission<'a> {
    pub fn can_execute_stage(&self, contract: &TaskContract) -> bool {
        self.credential_active
            && self
                .service
                .ceiling
                .allowed_stage_roles
                .contains(&contract.required_role)
            && self
                .grant
                .allowed_stage_roles
                .contains(&contract.required_role)
            && self
                .service
                .capability
                .satisfies(contract.required_role, contract.required_output)
    }

    pub fn can_takeover(&self, contract: &TaskContract) -> bool {
        self.credential_active
            && contract.allow_takeover
            && self
                .service
                .ceiling
                .allowed_async_modes
                .contains(&AsyncMode::Takeover)
            && self.grant.allowed_async_modes.contains(&AsyncMode::Takeover)
            && self
                .grant
                .takeover_targets
                .matches(contract.node_slug.as_deref())
            && self
                .service
                .capability
                .satisfies(contract.required_role, contract.required_output)
    }

    pub fn can_inject_context(&self, contract: &TaskContract) -> bool {
        self.credential_active
            && self
                .service
                .ceiling
                .allowed_async_modes
                .contains(&AsyncMode::InjectContext)
            && self
                .grant
                .allowed_async_modes
                .contains(&AsyncMode::InjectContext)
            && self.can_view_task(contract, false)
    }

    pub fn can_inject_action(&self, contract: &TaskContract) -> bool {
        self.credential_active
            && self
                .service
                .ceiling
                .allowed_async_modes
                .contains(&AsyncMode::InjectAction)
            && self
                .grant
                .allowed_async_modes
                .contains(&AsyncMode::InjectAction)
            && self.can_view_task(contract, false)
    }

    pub fn can_view_task(&self, contract: &TaskContract, is_assigned: bool) -> bool {
        if !self.credential_active {
            return false;
        }
        match &self.grant.visible_scope {
            VisibleScope::AssignedOnly => is_assigned,
            VisibleScope::NodeSlugs(slugs) => {
                is_assigned
                    || contract
                        .node_slug
                        .as_deref()
                        .is_some_and(|s| slugs.contains(s))
            }
            VisibleScope::All => self.service.ceiling.allow_all_visible,
        }
    }
}

pub fn builtin_services() -> BTreeMap<String, RegisteredService> {
    let mut map = BTreeMap::new();
    for svc in [
        spec_native("codex", "Codex CLI", true),
        spec_native("claude", "Claude Code", true),
        spec_native("agy-cli", "Antigravity CLI", true),
        spec_desktop("agy-app", "Antigravity App"),
        spec_desktop("codex-app", "Codex Desktop"),
        spec_desktop("claude-app", "Claude Desktop"),
        spec_integrator(),
        spec_agy(),
        spec_chatgpt_web(),
        spec_dot(),
        spec_grok_bot(),
    ] {
        map.insert(svc.id.clone(), svc);
    }
    map
}

pub fn resolve_service_or_external_default(
    id: &str,
    registry: &BTreeMap<String, RegisteredService>,
) -> Result<RegisteredService> {
    validate_agent(id)?;
    if id == "aider" {
        bail!("role 'aider' is discovery-only and cannot execute pipeline tasks");
    }
    if let Some(found) = registry.get(id) {
        return Ok(found.clone());
    }
    Ok(default_custom_mcp_service(id))
}

/// Used only for runs created before service contracts were stored.
pub(crate) fn legacy_service(agent: &str) -> RegisteredService {
    match agent {
        "codex" => spec_native("codex", "Codex CLI", false),
        "claude" => spec_native("claude", "Claude Code", false),
        "agy-cli" | "agy-app" | "codex-app" | "claude-app" => default_custom_mcp_service(agent),
        _ => builtin_services()
            .remove(agent)
            .unwrap_or_else(|| default_custom_mcp_service(agent)),
    }
}

fn spec_desktop(id: &str, name: &str) -> RegisteredService {
    let mut service = spec_native(id, name, true);
    let adapter = &mut service.adapter;
    adapter.transport = TransportKind::DesktopApp;
    adapter.locus = ExecutionLocus::LocalPairedAgent;
    adapter.model_control = ModelControl::HostManaged;
    adapter.wakeup_mode = if id == "agy-app" {
        WakeupMode::AppSidecar
    } else {
        WakeupMode::ConnectorPoll
    };
    adapter.idle_timeout_secs = None;
    service
}

fn spec_native(id: &str, name: &str, supports_planning: bool) -> RegisteredService {
    let mut roles = BTreeSet::from([TaskRole::Code, TaskRole::Review]);
    let mut outputs = BTreeSet::from([OutputFormat::GitWorktree, OutputFormat::Text]);
    if supports_planning {
        roles.extend([TaskRole::Plan, TaskRole::Report]);
        outputs.insert(OutputFormat::DispatchPlan);
    }
    RegisteredService {
        id: id.into(),
        display_name: name.into(),
        builtin: true,
        capability: ServiceCapability {
            supported_roles: roles.clone(),
            supported_outputs: outputs,
            live_steering: LiveSteeringSupport::None,
            supports_snapshot_read: false,
        },
        adapter: AdapterBinding {
            locus: ExecutionLocus::LocalProcess,
            transport: TransportKind::NativeCli,
            wakeup_mode: WakeupMode::LocalSpawn,
            heartbeat_owner: HeartbeatOwner::None,
            model_control: ModelControl::NativeCatalog,
            lease_ttl_secs: None,
            idle_timeout_secs: Some(DEFAULT_NATIVE_IDLE_TIMEOUT_SECS),
            max_wall_time_secs: Some(DEFAULT_NATIVE_WALL_TIMEOUT_SECS),
            max_initial_input_bytes: 1024 * 1024,
        },
        ceiling: OperatorCeiling {
            allowed_stage_roles: roles.clone(),
            allowed_async_modes: BTreeSet::new(),
            max_budget: InterventionBudget::default(),
            allow_all_visible: false,
        },
        default_grant: RunAuthorization {
            allowed_stage_roles: roles,
            allowed_async_modes: BTreeSet::new(),
            visible_scope: VisibleScope::AssignedOnly,
            takeover_targets: TakeoverTargets::None,
            subscribed_events: BTreeSet::new(),
            intervention_budget: InterventionBudget::default(),
        },
    }
}

fn spec_integrator() -> RegisteredService {
    let roles = BTreeSet::from([TaskRole::Integrate]);
    RegisteredService {
        id: "integrator".into(),
        display_name: "Qiao Integrator".into(),
        builtin: true,
        capability: ServiceCapability {
            supported_roles: roles.clone(),
            supported_outputs: BTreeSet::from([OutputFormat::GitWorktree]),
            live_steering: LiveSteeringSupport::None,
            supports_snapshot_read: false,
        },
        adapter: AdapterBinding {
            locus: ExecutionLocus::LocalProcess,
            transport: TransportKind::Builtin,
            wakeup_mode: WakeupMode::LocalSpawn,
            heartbeat_owner: HeartbeatOwner::None,
            model_control: ModelControl::None,
            lease_ttl_secs: None,
            idle_timeout_secs: Some(DEFAULT_INTEGRATOR_IDLE_TIMEOUT_SECS),
            max_wall_time_secs: Some(DEFAULT_INTEGRATOR_WALL_TIMEOUT_SECS),
            max_initial_input_bytes: 1024 * 1024,
        },
        ceiling: OperatorCeiling {
            allowed_stage_roles: roles.clone(),
            allowed_async_modes: BTreeSet::new(),
            max_budget: InterventionBudget::default(),
            allow_all_visible: false,
        },
        default_grant: RunAuthorization {
            allowed_stage_roles: roles,
            allowed_async_modes: BTreeSet::new(),
            visible_scope: VisibleScope::AssignedOnly,
            takeover_targets: TakeoverTargets::None,
            subscribed_events: BTreeSet::new(),
            intervention_budget: InterventionBudget::default(),
        },
    }
}

fn spec_agy() -> RegisteredService {
    let mut service = default_custom_mcp_service("agy");
    service.display_name = "Antigravity (MCP)".into();
    service.builtin = true;
    service
}

fn spec_chatgpt_web() -> RegisteredService {
    let roles = BTreeSet::from([TaskRole::Plan, TaskRole::Review, TaskRole::Report]);
    RegisteredService {
        id: "chatgpt-web".into(),
        display_name: "ChatGPT Web Bridge".into(),
        builtin: true,
        capability: ServiceCapability {
            supported_roles: roles.clone(),
            supported_outputs: BTreeSet::from([OutputFormat::Text, OutputFormat::DispatchPlan]),
            live_steering: LiveSteeringSupport::PollOnHeartbeat,
            supports_snapshot_read: true,
        },
        adapter: AdapterBinding {
            locus: ExecutionLocus::LocalBrowser,
            transport: TransportKind::LoopbackHttp,
            wakeup_mode: WakeupMode::ConnectorPoll,
            heartbeat_owner: HeartbeatOwner::BrowserBridge,
            model_control: ModelControl::UiModeSelector {
                modes: vec!["pro".into(), "thinking".into(), "standard".into()],
                default_mode: Some("pro".into()),
            },
            lease_ttl_secs: Some(180),
            idle_timeout_secs: None,
            max_wall_time_secs: Some(2400),
            max_initial_input_bytes: 256 * 1024,
        },
        ceiling: OperatorCeiling {
            allowed_stage_roles: roles.clone(),
            allowed_async_modes: BTreeSet::from([AsyncMode::FollowUp]),
            max_budget: InterventionBudget::default(),
            allow_all_visible: false,
        },
        default_grant: RunAuthorization {
            allowed_stage_roles: roles,
            allowed_async_modes: BTreeSet::new(),
            visible_scope: VisibleScope::AssignedOnly,
            takeover_targets: TakeoverTargets::None,
            subscribed_events: BTreeSet::new(),
            intervention_budget: InterventionBudget::default(),
        },
    }
}

fn spec_dot() -> RegisteredService {
    let roles = BTreeSet::from([
        TaskRole::Plan,
        TaskRole::Code,
        TaskRole::Review,
        TaskRole::Report,
    ]);
    let async_modes = BTreeSet::from([
        AsyncMode::FollowUp,
        AsyncMode::InjectContext,
        AsyncMode::InjectAction,
        AsyncMode::Takeover,
    ]);
    RegisteredService {
        id: "dot".into(),
        display_name: "OpenAI Dots".into(),
        builtin: true,
        capability: ServiceCapability {
            supported_roles: roles.clone(),
            supported_outputs: BTreeSet::from([
                OutputFormat::Text,
                OutputFormat::DispatchPlan,
                OutputFormat::GitPatch,
            ]),
            live_steering: LiveSteeringSupport::PushInFlight,
            supports_snapshot_read: true,
        },
        adapter: AdapterBinding {
            locus: ExecutionLocus::LocalPairedAgent,
            transport: TransportKind::LoopbackHttp,
            wakeup_mode: WakeupMode::McpEventsWebhook,
            // Default to `none` until a live session_supervisor is attached (Erratum 5).
            heartbeat_owner: HeartbeatOwner::None,
            model_control: ModelControl::HostManaged,
            lease_ttl_secs: None,
            idle_timeout_secs: None,
            max_wall_time_secs: Some(1800),
            max_initial_input_bytes: 256 * 1024,
        },
        ceiling: OperatorCeiling {
            allowed_stage_roles: roles.clone(),
            allowed_async_modes: async_modes,
            max_budget: InterventionBudget {
                max_auto_retries: 3,
                max_auto_revises: 3,
                max_takeovers: 3,
                cooldown_secs: 15,
            },
            allow_all_visible: true,
        },
        default_grant: RunAuthorization {
            allowed_stage_roles: roles,
            allowed_async_modes: BTreeSet::new(),
            visible_scope: VisibleScope::AssignedOnly,
            takeover_targets: TakeoverTargets::None,
            subscribed_events: BTreeSet::new(),
            intervention_budget: InterventionBudget::default(),
        },
    }
}

fn spec_grok_bot() -> RegisteredService {
    let roles = BTreeSet::from([
        TaskRole::Plan,
        TaskRole::Code,
        TaskRole::Review,
        TaskRole::Report,
    ]);
    let async_modes = BTreeSet::from([
        AsyncMode::FollowUp,
        AsyncMode::InjectContext,
        AsyncMode::InjectAction,
        AsyncMode::Takeover,
    ]);
    RegisteredService {
        id: "grok-bot".into(),
        display_name: "xAI Grok Bot".into(),
        builtin: true,
        capability: ServiceCapability {
            supported_roles: roles.clone(),
            supported_outputs: BTreeSet::from([
                OutputFormat::Text,
                OutputFormat::DispatchPlan,
                OutputFormat::GitPatch,
            ]),
            live_steering: LiveSteeringSupport::PollOnHeartbeat,
            supports_snapshot_read: true,
        },
        adapter: AdapterBinding {
            locus: ExecutionLocus::CloudViaRelay,
            transport: TransportKind::LoopbackHttp,
            wakeup_mode: WakeupMode::Unverified,
            heartbeat_owner: HeartbeatOwner::None,
            // Verified host behavior: Grok Bot has no user model picker.
            model_control: ModelControl::HostManaged,
            lease_ttl_secs: None,
            idle_timeout_secs: None,
            max_wall_time_secs: Some(1800),
            max_initial_input_bytes: 256 * 1024,
        },
        ceiling: OperatorCeiling {
            allowed_stage_roles: roles.clone(),
            allowed_async_modes: async_modes,
            max_budget: InterventionBudget {
                max_auto_retries: 3,
                max_auto_revises: 3,
                max_takeovers: 3,
                cooldown_secs: 15,
            },
            allow_all_visible: true,
        },
        default_grant: RunAuthorization {
            allowed_stage_roles: roles,
            allowed_async_modes: BTreeSet::new(),
            visible_scope: VisibleScope::AssignedOnly,
            takeover_targets: TakeoverTargets::None,
            subscribed_events: BTreeSet::new(),
            intervention_budget: InterventionBudget::default(),
        },
    }
}

pub fn default_custom_mcp_service(id: &str) -> RegisteredService {
    let roles = BTreeSet::from([TaskRole::Plan, TaskRole::Review, TaskRole::Report]);
    let mut supported_roles = roles.clone();
    supported_roles.insert(TaskRole::Code);
    RegisteredService {
        id: id.to_owned(),
        display_name: id.to_owned(),
        builtin: false,
        capability: ServiceCapability {
            supported_roles: supported_roles.clone(),
            supported_outputs: BTreeSet::from([
                OutputFormat::Text,
                OutputFormat::DispatchPlan,
                OutputFormat::GitWorktree,
            ]),
            live_steering: LiveSteeringSupport::None,
            supports_snapshot_read: true,
        },
        adapter: AdapterBinding {
            locus: ExecutionLocus::LocalProcess,
            transport: TransportKind::McpStdio,
            wakeup_mode: WakeupMode::ManualTrigger,
            heartbeat_owner: HeartbeatOwner::None,
            model_control: ModelControl::HostManaged,
            lease_ttl_secs: None,
            idle_timeout_secs: None,
            max_wall_time_secs: None,
            max_initial_input_bytes: 1024 * 1024,
        },
        ceiling: OperatorCeiling {
            allowed_stage_roles: supported_roles,
            allowed_async_modes: BTreeSet::from([AsyncMode::FollowUp, AsyncMode::InjectContext]),
            max_budget: InterventionBudget::default(),
            allow_all_visible: true,
        },
        default_grant: RunAuthorization {
            allowed_stage_roles: roles,
            allowed_async_modes: BTreeSet::new(),
            visible_scope: VisibleScope::AssignedOnly,
            takeover_targets: TakeoverTargets::None,
            subscribed_events: BTreeSet::new(),
            intervention_budget: InterventionBudget::default(),
        },
    }
}

pub fn infer_role_and_output(
    service: &RegisteredService,
    explicit_role: Option<TaskRole>,
    has_dispatch: bool,
) -> Result<(TaskRole, RequiredOutput)> {
    if service.id == "integrator" {
        ensure!(
            !has_dispatch && explicit_role.is_none_or(|r| r == TaskRole::Integrate),
            "integrator only supports integrate role"
        );
        return Ok((TaskRole::Integrate, RequiredOutput::GitCandidate));
    }
    if has_dispatch {
        let role = explicit_role.unwrap_or(TaskRole::Plan);
        ensure!(
            role == TaskRole::Plan,
            "dispatch nodes must use the plan role"
        );
        return Ok((TaskRole::Plan, RequiredOutput::DispatchPlan));
    }
    let role = match explicit_role {
        Some(role) => role,
        None if matches!(service.adapter.transport, TransportKind::NativeCli | TransportKind::DesktopApp) => TaskRole::Code,
        None if service.capability.supported_roles.contains(&TaskRole::Plan) => TaskRole::Plan,
        None if service.capability.supported_roles.contains(&TaskRole::Code) => TaskRole::Code,
        None => TaskRole::Report,
    };
    let output = match role {
        TaskRole::Code | TaskRole::Integrate => RequiredOutput::GitCandidate,
        TaskRole::Plan | TaskRole::Review | TaskRole::Report => RequiredOutput::Text,
    };
    ensure!(
        service.capability.satisfies(role, output),
        "service {} does not satisfy role {:?} with output {:?}",
        service.id,
        role,
        output
    );
    Ok((role, output))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_services_validate_and_grok_bot_remains_host_managed() -> Result<()> {
        let map = builtin_services();
        assert_eq!(map.len(), 8 + qiao_protocol::DESKTOP_AGENT_IDS.len());
        for id in qiao_protocol::DESKTOP_AGENT_IDS {
            assert_eq!(map[id].adapter.transport, TransportKind::DesktopApp);
            assert_eq!(map[id].adapter.model_control, ModelControl::HostManaged);
            assert_eq!(legacy_service(id).adapter.transport, TransportKind::McpStdio);
        }
        for svc in map.values() {
            svc.validate()?;
        }
        assert_eq!(map["grok-bot"].adapter.model_control, ModelControl::HostManaged);
        assert_eq!(map["grok-bot"].adapter.wakeup_mode, WakeupMode::Unverified);
        assert_eq!(
            map["chatgpt-web"].adapter.default_requested_model(),
            Some("pro")
        );
        assert!(resolve_service_or_external_default("aider", &map).is_err());
        Ok(())
    }

    #[test]
    fn existing_runs_keep_their_original_native_service_grants() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("run.sqlite");
        let old = legacy_service("codex");
        assert_eq!(old.capability.supported_roles, BTreeSet::from([TaskRole::Code, TaskRole::Review]));
        let mut db = crate::Inbox::open(&path)?;
        db.register_run_service(&old, &old.default_grant)?;
        drop(db);

        let mut reopened = crate::Inbox::open(&path)?;
        let current = builtin_services().remove("codex").unwrap();
        assert!(current.capability.supported_roles.contains(&TaskRole::Plan));
        assert!(reopened.register_run_service(&current, &current.default_grant).is_err());
        reopened.register_run_service(&old, &old.default_grant)?;
        Ok(())
    }

    #[test]
    fn operator_ceiling_blocks_pipeline_privilege_escalation() {
        let map = builtin_services();
        let web = &map["chatgpt-web"];
        let mut escalated = web.default_grant.clone();
        escalated.allowed_async_modes.insert(AsyncMode::Takeover);
        escalated.takeover_targets = TakeoverTargets::AllAllowing;
        assert!(escalated.enforce_ceiling(&web.id, &web.ceiling).is_err());
    }

    #[test]
    fn default_timeouts_and_legacy_adapter_json_deserialization() -> Result<()> {
        let map = builtin_services();
        for id in NATIVE_AGENT_IDS {
            assert_eq!(map[id].adapter.idle_timeout_secs, Some(600));
            assert_eq!(map[id].adapter.max_wall_time_secs, Some(3600));
        }
        assert_eq!(map["integrator"].adapter.idle_timeout_secs, Some(300));
        assert_eq!(map["integrator"].adapter.max_wall_time_secs, Some(1800));

        // Legacy persisted adapter_json without idle_timeout_secs must deserialize cleanly.
        let legacy_json = r#"{
            "locus": "local_process",
            "transport": "native_cli",
            "wakeup_mode": "local_spawn",
            "heartbeat_owner": "none",
            "model_control": {"mode": "native_catalog"},
            "lease_ttl_secs": null,
            "max_wall_time_secs": 300,
            "max_initial_input_bytes": 1048576
        }"#;
        let adapter: AdapterBinding = serde_json::from_str(legacy_json)?;
        assert_eq!(adapter.idle_timeout_secs, None);
        assert_eq!(adapter.max_wall_time_secs, Some(300));
        adapter.validate("codex")?;

        // Bounds check on idle_timeout_secs.
        let mut bad = adapter.clone();
        bad.idle_timeout_secs = Some(0);
        assert!(bad.validate("codex").is_err());
        bad.idle_timeout_secs = Some(86_401);
        assert!(bad.validate("codex").is_err());
        bad.idle_timeout_secs = Some(86_400);
        bad.validate("codex")?;
        Ok(())
    }
}
