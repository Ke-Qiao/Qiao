//! A pipeline is submitted as one transaction. The inbox uses its edges to
//! release a node only after all its direct parents have returned results.
use crate::contracts::{
    MAX_TIMEOUT_SECS, MIN_TIMEOUT_SECS, PipelineAttachment, PipelineServiceOverride,
    RegisteredService, RequiredOutput, RunAuthorization, TaskRole, TransportKind, VisibleScope,
    builtin_services, infer_role_and_output, resolve_service_or_external_default,
};
pub use crate::dispatch::{Dispatch, DispatchPlan, DispatchTask};
use crate::inbox::{Inbox, Task, validate_agent, validate_text};
pub use crate::review_loop::AutoHealPolicy;
use anyhow::{Context, Result, ensure};
use qiao_protocol::placement::{Placement, RedispatchPolicy, WorkerPoolPolicy};
use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, HashSet};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Pipeline {
    #[serde(
        default,
        alias = "heal_budget",
        skip_serializing_if = "Option::is_none"
    )]
    pub auto_heal: Option<AutoHealPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_capsule: Option<crate::capsule::ContextCapsule>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub disable_playbook: bool,
    /// Bounded project file supplied by the local submitter, never accepted from JSON.
    #[serde(skip)]
    pub project_playbook: Option<String>,
    /// Bounded project coordination summary supplied by the local submitter, never accepted from JSON.
    #[serde(skip)]
    pub coordination_context: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_pool: Option<WorkerPoolPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_conflict: Option<ConflictResolver>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_policy: Option<RetryPolicy>,
    /// Inline source, never a host path. The exact bytes are saved with the run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub export_policy_toml: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub services: BTreeMap<String, PipelineServiceOverride>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<PipelineAttachment>,
    pub nodes: Vec<Node>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ConflictResolver {
    pub agent: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_attempts: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
}

impl ConflictResolver {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            (1..=3).contains(&self.max_attempts.unwrap_or(1)),
            "on_conflict.max_attempts must be within 1..=3"
        );
        ensure!(
            crate::contracts::NATIVE_AGENT_IDS.contains(&self.agent.as_str()),
            "conflict resolution requires a native coding agent"
        );
        if let Some(model) = &self.model {
            crate::models::validate_model_id(model)?;
        }
        if let Some(effort) = &self.reasoning_effort {
            qiao_protocol::validate_agent_reasoning_effort(&self.agent, effort)?;
            ensure!(
                self.agent != "claude"
                    || qiao_protocol::CLAUDE_REASONING_EFFORTS.contains(&effort.as_str()),
                "unsupported Claude conflict resolver effort {effort}"
            );
        }
        Ok(())
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Node {
    /// A desktop task must return an account of the actual browser interaction.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub require_browser: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub require_computer_use: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_conflict: Option<ConflictResolver>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub contract_lock_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub expected_write_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_write_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclusive_resources: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub lock_created_paths: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify_red_check: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runs_on: Option<Placement>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redispatch_policy: Option<RedispatchPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checks: Option<Vec<CheckStep>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_policy: Option<RetryPolicy>,
    pub id: String,
    pub agent: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<TaskRole>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_timeout_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_wall_time_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub allow_takeover: bool,
    pub instruction: String,
    #[serde(default)]
    pub needs: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dispatch: Option<Dispatch>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(untagged)]
pub enum CheckCommand {
    Shell(String),
    Argv(Vec<String>),
}

impl CheckCommand {
    pub fn argv(&self) -> Vec<String> {
        match self {
            Self::Shell(script) => explicit_shell(script)
                .unwrap_or_else(|| vec!["/bin/sh".into(), "-c".into(), script.clone()]),
            Self::Argv(args) => Self::normalize_argv(args),
        }
    }

    pub fn normalize_argv(args: &[String]) -> Vec<String> {
        if let [script] = args {
            if let Some(argv) = explicit_shell(script) {
                return argv;
            }
            if shell_syntax(script) {
                return vec!["/bin/sh".into(), "-c".into(), script.clone()];
            }
        }
        args.to_vec()
    }

    pub fn validate(&self) -> Result<()> {
        let valid = match self {
            Self::Shell(s) => !s.trim().is_empty() && !s.contains('\0'),
            Self::Argv(a) => {
                a.first().is_some_and(|s| !s.trim().is_empty())
                    && a.iter().all(|s| !s.contains('\0'))
            }
        };
        ensure!(valid, "expected a nonempty command without NUL bytes");
        Ok(())
    }
}

/// Unwrap the common single-argument shell invocation. Leave compound outer
/// expressions such as `sh -c 'first' && second` to the outer command shell.
fn explicit_shell(script: &str) -> Option<Vec<String>> {
    let (program, rest) = script.trim().split_once(char::is_whitespace)?;
    let name = std::path::Path::new(program).file_name()?.to_str()?;
    if !matches!(name, "sh" | "bash" | "zsh" | "dash" | "ksh") {
        return None;
    }
    let (flag, rest) = rest.trim_start().split_once(char::is_whitespace)?;
    if !matches!(flag, "-c" | "-lc") {
        return None;
    }
    Some(match literal_shell_argument(rest.trim_start()) {
        Some(body) => vec![program.into(), flag.into(), body],
        None => vec!["/bin/sh".into(), "-c".into(), script.into()],
    })
}

fn literal_shell_argument(argument: &str) -> Option<String> {
    if let Some(text) = argument.strip_prefix('\'') {
        let text = text.strip_suffix('\'')?;
        if text.contains('\'') {
            return None;
        }
        Some(text.to_owned())
    } else if let Some(text) = argument.strip_prefix('"') {
        let mut chars = text.chars().peekable();
        let mut body = String::new();
        loop {
            match chars.next()? {
                '"' if chars.peek().is_none() => break,
                '"' | '$' | '`' => return None,
                '\\' if chars.peek() == Some(&'\n') => return None,
                '\\' if chars
                    .peek()
                    .is_some_and(|c| matches!(c, '"' | '\\' | '$' | '`')) =>
                {
                    body.push(chars.next()?);
                }
                c => body.push(c),
            }
        }
        Some(body)
    } else if argument
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "_-./".contains(c))
    {
        Some(argument.to_owned())
    } else {
        None
    }
}

fn shell_syntax(script: &str) -> bool {
    let assignment = script.trim_start().split_once('=').is_some_and(|(key, _)| {
        let mut name = key.bytes();
        name.next()
            .is_some_and(|b| b == b'_' || b.is_ascii_alphabetic())
            && name.all(|b| b == b'_' || b.is_ascii_alphanumeric())
    });
    assignment
        || script.contains("&&")
        || script.contains("$(")
        || script.contains(['|', ';', '`', '>', '<'])
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CheckStep {
    pub name: String,
    pub command: CheckCommand,
    pub idle_timeout_secs: Option<u64>,
    pub wall_timeout_secs: Option<u64>,
}

pub fn validate_checks(steps: &[CheckStep]) -> Result<()> {
    ensure!((1..=64).contains(&steps.len()), "expected 1–64 check steps");
    for step in steps {
        ensure!(
            !step.name.trim().is_empty() && !step.name.chars().any(char::is_control),
            "invalid check step name"
        );
        step.command.validate()?;
        for secs in [step.idle_timeout_secs, step.wall_timeout_secs]
            .into_iter()
            .flatten()
        {
            ensure!(
                (MIN_TIMEOUT_SECS..=MAX_TIMEOUT_SECS).contains(&secs),
                "check step timeout must be within {MIN_TIMEOUT_SECS}..={MAX_TIMEOUT_SECS}"
            );
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransientClass {
    RateLimit,
    Timeout,
    TransientNetwork,
}

impl TransientClass {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::RateLimit => "rate_limit",
            Self::Timeout => "timeout",
            Self::TransientNetwork => "transient_network",
        }
    }
}

impl std::fmt::Display for TransientClass {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

pub const DEFAULT_TRANSIENT_MAX_RETRIES: u32 = 5;
pub const DEFAULT_TRANSIENT_BACKOFF_SECS: u32 = 5;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RetryPolicy {
    pub max_retries: u32,
    pub backoff_secs: u32,
    pub retry_on: Vec<TransientClass>,
    pub fallback_models: Vec<String>,
}

impl RetryPolicy {
    pub(crate) fn backoff_ms(&self, used: u32) -> i64 {
        let base = i64::from(self.backoff_secs);
        (base * (1 << used.min(6))).min(base.max(300)) * 1000
    }

    pub fn default_transient() -> Self {
        Self {
            max_retries: DEFAULT_TRANSIENT_MAX_RETRIES,
            backoff_secs: DEFAULT_TRANSIENT_BACKOFF_SECS,
            retry_on: vec![
                TransientClass::RateLimit,
                TransientClass::TransientNetwork,
            ],
            fallback_models: Vec::new(),
        }
    }

    pub fn validate(&self) -> Result<()> {
        for model in &self.fallback_models {
            crate::models::validate_model_id(model)?;
        }
        Ok(())
    }
}

pub(crate) fn validate_worker_choices(
    svc: &RegisteredService,
    model: Option<&str>,
    effort: Option<&str>,
) -> Result<()> {
    if let Some(model) = model {
        crate::models::validate_model_id(model)?;
        ensure!(
            svc.adapter.supports_model_choice(),
            "service {} does not accept explicit model choices",
            svc.id
        );
        if let crate::contracts::ModelControl::UiModeSelector { modes, .. } =
            &svc.adapter.model_control
        {
            ensure!(
                modes.iter().any(|m| m == model),
                "mode {model} is not in {}'s declared UI modes",
                svc.id
            );
        }
    }
    if let Some(effort) = effort {
        ensure!(
            svc.adapter.supports_model_choice(),
            "service {} does not accept reasoning effort overrides",
            svc.id
        );
        qiao_protocol::validate_agent_reasoning_effort(&svc.id, effort)?;
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceKind {
    #[default]
    Git,
    Folder,
}

impl WorkspaceKind {
    fn is_git(&self) -> bool {
        *self == Self::Git
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Project {
    #[serde(default, skip_serializing_if = "WorkspaceKind::is_git")]
    pub workspace_kind: WorkspaceKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shadow_repo: Option<PathBuf>,
    pub root: PathBuf,
    pub base: String,
    pub branch: Option<String>,
}

impl Project {
    pub fn git_root(&self) -> Result<&Path> {
        match (self.workspace_kind, self.shadow_repo.as_deref()) {
            (WorkspaceKind::Git, None) => Ok(&self.root),
            (WorkspaceKind::Folder, Some(shadow))
                if shadow.is_absolute()
                    && self.root.is_absolute()
                    && !shadow.starts_with(&self.root)
                    && !self.root.starts_with(shadow)
                    && self.branch.is_none() =>
            {
                Ok(shadow)
            }
            _ => anyhow::bail!("invalid managed workspace metadata"),
        }
    }

    pub(crate) fn read(db: &rusqlite::Connection) -> Result<Option<Self>> {
        if !crate::inbox::has_table(db, "qiao_project")? {
            return Ok(None);
        }
        let Some(mut project) = db
            .query_row("SELECT root,base,branch FROM qiao_project", [], |r| {
                Ok(Self {
                    root: PathBuf::from(r.get::<_, String>(0)?),
                    base: r.get(1)?,
                    branch: r.get(2)?,
                    workspace_kind: WorkspaceKind::Git,
                    shadow_repo: None,
                })
            })
            .optional()?
        else {
            return Ok(None);
        };
        if crate::inbox::has_table(db, "qiao_folder_workspace")? {
            let path: String =
                db.query_row("SELECT shadow_repo FROM qiao_folder_workspace", [], |r| {
                    r.get(0)
                })?;
            project.workspace_kind = WorkspaceKind::Folder;
            project.shadow_repo = Some(path.into());
            project.git_root()?;
        }
        Ok(Some(project))
    }
}

#[derive(Debug)]
pub(crate) struct InputTooLarge;

impl std::fmt::Display for InputTooLarge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("combined instruction and upstream results exceed 1 MiB")
    }
}
impl std::error::Error for InputTooLarge {}

struct ResolvedPipelinePlan {
    services: BTreeMap<String, (RegisteredService, RunAuthorization)>,
    node_contracts: BTreeMap<String, (TaskRole, RequiredOutput)>,
}

impl Pipeline {
    fn worker_default<'a>(
        &self,
        service: &RegisteredService,
        default: &'a Option<String>,
    ) -> Option<&'a str> {
        default
            .as_deref()
            .filter(|_| service.adapter.transport == TransportKind::NativeCli)
    }
    pub fn requires_project(&self) -> bool {
        self.requires_project_with_registry(&builtin_services())
            .unwrap_or(true)
    }

    pub fn requires_project_with_registry(
        &self,
        registry: &BTreeMap<String, RegisteredService>,
    ) -> Result<bool> {
        for node in &self.nodes {
            let svc = resolve_service_or_external_default(&node.agent, registry)?;
            let (_, output) = infer_role_and_output(&svc, node.role, node.dispatch.is_some())?;
            if output == RequiredOutput::GitCandidate {
                return Ok(true);
            }
            if let Some(dispatch) = &node.dispatch {
                for worker_id in &dispatch.agents {
                    let w_svc = resolve_service_or_external_default(worker_id, registry)?;
                    // Text-first MCP services can still plan without a project. An explicit
                    // MCP coding assignment is checked against the pinned base at publication.
                    let defaults_to_code = matches!(w_svc.adapter.transport, TransportKind::NativeCli | TransportKind::DesktopApp)
                        || !w_svc.capability.supported_roles.contains(&TaskRole::Plan);
                    if defaults_to_code
                        && w_svc
                            .capability
                            .satisfies(TaskRole::Code, RequiredOutput::GitCandidate)
                    {
                        return Ok(true);
                    }
                }
            }
        }
        Ok(false)
    }

    pub fn validate(&self) -> Result<()> {
        self.resolve_with_registry(&builtin_services()).map(|_| ())
    }

    fn resolve_with_registry(
        &self,
        registry: &BTreeMap<String, RegisteredService>,
    ) -> Result<ResolvedPipelinePlan> {
        if let Some(policy) = &self.auto_heal {
            policy.validate()?;
        }
        if let Some(capsule) = &self.context_capsule {
            capsule.check_size()?;
        }
        if let Some(model) = &self.default_model {
            crate::models::validate_model_id(model)?;
        }
        if let Some(effort) = &self.default_effort {
            qiao_protocol::validate_reasoning_effort(effort)?;
        }
        if let Some(policy) = &self.retry_policy {
            policy.validate()?;
        }
        if let Some(body) = &self.export_policy_toml {
            crate::export::ExportPolicy::parse(crate::state_machine::SCRUBBER_VERSION, body)?;
        }
        ensure!((1..=64).contains(&self.nodes.len()), "expected 1–64 nodes");
        let mut resolved_services: BTreeMap<String, (RegisteredService, RunAuthorization)> =
            BTreeMap::new();

        let load_effective = |id: &str| -> Result<RegisteredService> {
            let mut svc = resolve_service_or_external_default(id, registry)?;
            if let Some(ov) = self.services.get(id) {
                if let Some(hb) = ov.heartbeat_owner {
                    svc.adapter.heartbeat_owner = hb;
                }
                if let Some(ttl) = ov.lease_ttl_secs {
                    svc.adapter.lease_ttl_secs = Some(ttl);
                }
                if let Some(idle) = ov.idle_timeout_secs {
                    svc.adapter.idle_timeout_secs = Some(idle);
                }
                if let Some(wall) = ov.max_wall_time_secs {
                    svc.adapter.max_wall_time_secs = Some(wall);
                }
                if let Some(mode) = &ov.default_mode {
                    if let crate::contracts::ModelControl::UiModeSelector {
                        default_mode, ..
                    } = &mut svc.adapter.model_control
                    {
                        *default_mode = Some(mode.clone());
                    } else {
                        anyhow::bail!(
                            "service {id} does not support default_mode override on {:?}",
                            svc.adapter.model_control
                        );
                    }
                }
                svc.validate()?;
            }
            Ok(svc)
        };

        for service_id in self.services.keys() {
            let svc = load_effective(service_id)?;
            let grant = svc.default_grant.clone();
            resolved_services.insert(service_id.clone(), (svc, grant));
        }

        for resolver in self
            .on_conflict
            .iter()
            .chain(self.nodes.iter().filter_map(|n| n.on_conflict.as_ref()))
        {
            resolver.validate()?;
            let svc = load_effective(&resolver.agent)?;
            ensure!(
                svc.adapter.transport == TransportKind::NativeCli
                    && svc
                        .capability
                        .satisfies(TaskRole::Code, RequiredOutput::GitCandidate),
                "resolver must be a local coding service"
            );
            validate_worker_choices(
                &svc,
                resolver.model.as_deref(),
                resolver.reasoning_effort.as_deref(),
            )?;
            resolved_services.entry(svc.id.clone()).or_insert_with(|| {
                let grant = svc.default_grant.clone();
                (svc, grant)
            });
        }

        let mut seen_attachments = HashSet::new();
        for att in &self.attachments {
            validate_agent(&att.service)?;
            ensure!(
                seen_attachments.insert(att.service.as_str()),
                "duplicate pipeline attachment {}",
                att.service
            );
            ensure!(
                !att.modes.is_empty(),
                "attachment {} requires at least one async mode",
                att.service
            );
            let svc = load_effective(&att.service)?;
            let entry = resolved_services
                .entry(att.service.clone())
                .or_insert_with(|| {
                    let g = svc.default_grant.clone();
                    (svc.clone(), g)
                });
            entry.1.allowed_async_modes = att.modes.clone();
            entry.1.subscribed_events = att.events.clone();
            entry.1.takeover_targets = att.takeover_targets.clone();
            entry.1.intervention_budget = att.intervention_budget.clone();
            if let Some(vis) = &att.visible_scope {
                entry.1.visible_scope = vis.clone();
            } else if svc.ceiling.allow_all_visible {
                entry.1.visible_scope = VisibleScope::All;
            }
            entry.1.enforce_ceiling(&svc.id, &svc.ceiling)?;
        }

        let mut nodes = BTreeMap::new();
        let mut node_contracts = BTreeMap::new();
        let mut planner = None;
        for node in &self.nodes {
            validate_agent(&node.id).context("node id")?;
            ensure!(
                node.on_conflict.is_none() || node.agent == "integrator",
                "only integrator nodes accept on_conflict"
            );
            if let Some(placement) = &node.runs_on {
                placement.validate()?;
            }
            if let Some(steps) = &node.checks {
                ensure!(
                    node.agent == "integrator"
                        || (node.role == Some(TaskRole::Review) && node.runs_on.is_some()),
                    "only integrator nodes accept checks"
                );
                validate_checks(steps)?;
            }
            validate_agent(&node.agent)?;
            validate_text(&node.instruction, "node instruction")?;
            ensure!(
                nodes.insert(node.id.as_str(), node).is_none(),
                "duplicate node {}",
                node.id
            );

            let svc = load_effective(&node.agent)?;
            let (role, output) = infer_role_and_output(&svc, node.role, node.dispatch.is_some())?;
            let desktop = svc.adapter.transport == TransportKind::DesktopApp;
            ensure!(!desktop || node.runs_on.as_ref().is_none_or(Placement::is_unconstrained),
                "desktop assistants must run on the local host");
            ensure!(!(node.require_browser || node.require_computer_use) || (desktop && matches!(role, TaskRole::Report | TaskRole::Code)),
                "require_browser and require_computer_use need a desktop report or coding node");
            crate::contract_gate::validate_node(node, role)?;
            crate::write_scope::validate_node_scopes(
                &node.expected_write_paths,
                &node.allowed_write_paths,
                role,
            )?;
            for key in &node.exclusive_resources {
                let k = key.trim();
                ensure!(
                    !k.is_empty()
                        && k.len() <= 128
                        && k.bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"._:/-".contains(&b)),
                    "invalid exclusive_resources key {key:?} on node {}",
                    node.id
                );
            }
            let entry = resolved_services
                .entry(node.agent.clone())
                .or_insert_with(|| {
                    let g = svc.default_grant.clone();
                    (svc.clone(), g)
                });
            entry.1.allowed_stage_roles.insert(role);
            entry.1.enforce_ceiling(&svc.id, &svc.ceiling)?;
            ensure!(
                svc.capability.satisfies(role, output),
                "service {} cannot satisfy {:?} / {:?}",
                svc.id,
                role,
                output
            );
            validate_worker_choices(
                &svc,
                node.model
                    .as_deref()
                    .or(self.worker_default(&svc, &self.default_model)),
                node.reasoning_effort
                    .as_deref()
                    .or(self.worker_default(&svc, &self.default_effort)),
            )?;
            if let Some(policy) = &node.retry_policy {
                policy.validate()?;
            }
            if let Some(idle) = node.idle_timeout_secs {
                ensure!(
                    (MIN_TIMEOUT_SECS..=MAX_TIMEOUT_SECS).contains(&idle),
                    "node {} idle_timeout_secs must be within {MIN_TIMEOUT_SECS}..={MAX_TIMEOUT_SECS}",
                    node.id
                );
            }
            if let Some(wall) = node.max_wall_time_secs {
                ensure!(
                    (MIN_TIMEOUT_SECS..=MAX_TIMEOUT_SECS).contains(&wall),
                    "node {} max_wall_time_secs must be within {MIN_TIMEOUT_SECS}..={MAX_TIMEOUT_SECS}",
                    node.id
                );
            }
            node_contracts.insert(node.id.clone(), (role, output));

            if let Some(dispatch) = &node.dispatch {
                ensure!(
                    planner.replace(&node.id).is_none(),
                    "only one dispatch planner is allowed"
                );
                ensure!(
                    node.needs.is_empty(),
                    "dispatch planner must be a root node"
                );
                dispatch.validate(64 - self.nodes.len())?;
                for worker_role in &dispatch.agents {
                    let w_svc = load_effective(worker_role)?;

                    let w_entry =
                        resolved_services
                            .entry(worker_role.clone())
                            .or_insert_with(|| {
                                let g = w_svc.default_grant.clone();
                                (w_svc.clone(), g)
                            });
                    w_entry.1.allowed_stage_roles.extend(
                        w_svc
                            .capability
                            .supported_roles
                            .intersection(&w_svc.ceiling.allowed_stage_roles)
                            .copied(),
                    );
                    w_entry.1.enforce_ceiling(&w_svc.id, &w_svc.ceiling)?;
                }
            }
        }
        if let Some(planner) = planner {
            ensure!(
                self.nodes.iter().any(|n| n.needs.contains(planner)),
                "dispatch planner requires a downstream node"
            );
        }
        for node in &self.nodes {
            if node.agent == "integrator" {
                ensure!(
                    !node.needs.is_empty(),
                    "integrator {} requires coding parents",
                    node.id
                );
            }
            let mut parents = HashSet::new();
            for parent in &node.needs {
                let upstream = nodes
                    .get(parent.as_str())
                    .with_context(|| format!("unknown dependency {parent}"))?;
                ensure!(parents.insert(parent), "duplicate dependency {parent}");
                if node.agent == "integrator" {
                    let (_, up_output) = node_contracts[parent];
                    let valid_dispatch = upstream.dispatch.as_ref().is_some_and(|dispatch| {
                        dispatch.agents.iter().all(|role| {
                            load_effective(role).is_ok_and(|s| {
                                s.capability
                                    .satisfies(TaskRole::Code, RequiredOutput::GitCandidate)
                                    && s.ceiling.allowed_stage_roles.contains(&TaskRole::Code)
                            })
                        })
                    });
                    ensure!(
                        (up_output == RequiredOutput::GitCandidate && upstream.agent != "integrator")
                            || valid_dispatch,
                        "integrator {} requires coding parents or a dispatch planner restricted to coding roles; invalid parent {parent}",
                        node.id
                    );
                }
            }
        }
        let mut done = HashSet::new();
        while done.len() < nodes.len() {
            let previous = done.len();
            for node in &self.nodes {
                if node.needs.iter().all(|p| done.contains(p.as_str())) {
                    done.insert(node.id.as_str());
                }
            }
            ensure!(done.len() > previous, "pipeline contains a cycle");
        }
        Ok(ResolvedPipelinePlan {
            services: resolved_services,
            node_contracts,
        })
    }
}

impl Inbox {
    /// Bound at submission. A backup may have the same UUID and different live locks.
    pub fn owns_run_artifacts(&self) -> Result<Option<bool>> {
        if !crate::inbox::has_table(&self.conn, "qiao_artifact_owner")? {
            return Ok(None);
        }
        let file = std::fs::metadata(self.database_path()?)?;
        let owner: String =
            self.conn
                .query_row("SELECT identity FROM qiao_artifact_owner", [], |r| r.get(0))?;
        Ok(Some(owner == format!("{:x}-{:x}", file.dev(), file.ino())))
    }

    pub fn run_uuid(&self) -> Result<Option<String>> {
        if !crate::inbox::has_table(&self.conn, "qiao_run_meta")? {
            return Ok(None);
        }
        Ok(self
            .conn
            .query_row(
                "SELECT run_uuid FROM qiao_run_meta WHERE singleton=1",
                [],
                |r| r.get(0),
            )
            .optional()?)
    }
    /// One database holds one pipeline. Re-submission cannot duplicate work.
    pub fn submit_pipeline(
        &mut self,
        flow: &Pipeline,
        request: &str,
        project: Option<&Project>,
    ) -> Result<BTreeMap<String, i64>> {
        self.submit_pipeline_with_registry(flow, request, project, &builtin_services())
    }

    pub fn submit_pipeline_with_registry(
        &mut self,
        flow: &Pipeline,
        request: &str,
        project: Option<&Project>,
        registry: &BTreeMap<String, RegisteredService>,
    ) -> Result<BTreeMap<String, i64>> {
        let resolved = flow.resolve_with_registry(registry)?;
        ensure!(
            project.is_some()
                || !flow.nodes.iter().any(|node| {
                    resolved.services[&node.agent].0.adapter.transport == TransportKind::McpStdio
                        && resolved.node_contracts[&node.id].0 == TaskRole::Code
                }),
            "MCP coding requires a pinned Git project"
        );
        validate_text(request, "request")?;
        let summary = crate::view::request_summary(request);
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let occupied: bool =
            tx.query_row("SELECT EXISTS(SELECT 1 FROM inbox_tasks)", [], |r| r.get(0))?;
        ensure!(!occupied, "choose a new run database for this pipeline");
        // The table also marks a frozen pipeline when no Git project was bound.
        tx.execute_batch(
            "CREATE TABLE qiao_project(root TEXT NOT NULL, base TEXT NOT NULL, branch TEXT);
             CREATE TABLE qiao_pipeline_template(body TEXT NOT NULL);
             CREATE TABLE qiao_request_summary(summary TEXT NOT NULL)",
        )?;
        tx.execute(
            "INSERT INTO qiao_request_summary(summary) VALUES (?1)",
            [summary],
        )?;
        let (worker_request, handoff) =
            flow.store_submission_context(&tx, request, project.is_some())?;
        let origin_base = if let Some(project) = project {
            let root = project.root.to_str().context("non-UTF8 project path")?;
            let git_root = project.git_root()?;
            if project.workspace_kind == WorkspaceKind::Folder {
                tx.execute_batch("CREATE TABLE qiao_folder_workspace(shadow_repo TEXT NOT NULL)")?;
                tx.execute(
                    "INSERT INTO qiao_folder_workspace VALUES (?1)",
                    [git_root.to_str().context("non-UTF8 shadow path")?],
                )?;
            }
            if let Some(path) = tx.path().filter(|p| !p.is_empty()) {
                let file = std::fs::metadata(path)?;
                tx.execute_batch("CREATE TABLE qiao_artifact_owner(identity TEXT NOT NULL)")?;
                tx.execute(
                    "INSERT INTO qiao_artifact_owner VALUES (?1)",
                    [format!("{:x}-{:x}", file.dev(), file.ino())],
                )?;
            }
            tx.execute(
                "INSERT INTO qiao_project VALUES (?1,?2,?3)",
                params![root, project.base, project.branch],
            )?;
            Some(project.base.as_str())
        } else {
            None
        };

        crate::state_machine::ensure_run_meta_and_default_policy(&tx)?;
        if let Some(body) = &flow.export_policy_toml {
            tx.execute(
                "INSERT INTO qiao_export_policies(scrubber_version,policy_toml,policy_digest) VALUES(?1,?2,?3)",
                params![crate::state_machine::SCRUBBER_VERSION, body, crate::crypto::sha256_hex(body.as_bytes())],
            )?;
        }
        for (svc, grant) in resolved.services.values() {
            crate::state_machine::register_service_in_tx(&tx, svc, grant, "submit")?;
        }

        let mut ids = BTreeMap::new();
        for node in &flow.nodes {
            let mut prompt = format!(
                "Task [{}]\n{}\n\nUser request\n{}",
                node.id, node.instruction, worker_request
            );
            if node.needs.is_empty() {
                prompt.push_str(&handoff);
            }
            if let Some(dispatch) = &node.dispatch {
                prompt.push_str(&dispatch.instructions());
            }
            validate_text(&prompt, "combined instruction")?;
            tx.execute(
                "INSERT INTO inbox_tasks(agent,instruction) VALUES (?1,?2)",
                params![node.agent, prompt],
            )?;
            let id = tx.last_insert_rowid();
            crate::node_placement::store(&tx, id, flow.worker_pool, node)?;
            let (role, output) = resolved.node_contracts[&node.id];
            tx.execute(
                "INSERT INTO qiao_task_contracts(
                    task_id, node_slug, original_agent, required_role, required_output,
                    allow_takeover, origin_base_commit_oid, current_input_version, task_rev
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 1, 1)",
                params![
                    id,
                    node.id,
                    node.agent,
                    role.as_str(),
                    output.as_str(),
                    node.allow_takeover,
                    origin_base,
                ],
            )?;
            let (svc, _) = &resolved.services[&node.agent];
            let initial_model = node
                .model
                .as_deref()
                .or(flow.worker_default(svc, &flow.default_model))
                .or_else(|| svc.adapter.default_requested_model());
            if let Some(model_id) = initial_model {
                crate::models::write_choice(&tx, id, 1, Some(model_id))?;
            }
            if let Some(effort) = node
                .reasoning_effort
                .as_deref()
                .or(flow.worker_default(svc, &flow.default_effort))
            {
                crate::models::write_reasoning_effort(&tx, id, 1, Some(effort))?;
            }
            if let Some(dispatch) = &node.dispatch {
                dispatch.store(&tx, id, &worker_request)?;
            }
            crate::write_scope::store_in_tx(
                &tx,
                id,
                &node.expected_write_paths,
                &node.allowed_write_paths,
            )?;
            ids.insert(node.id.clone(), id);
        }
        for node in &flow.nodes {
            for parent in &node.needs {
                tx.execute(
                    "INSERT INTO qiao_deps(child_id,parent_id) VALUES (?1,?2)",
                    params![ids[&node.id], ids[parent]],
                )?;
            }
        }
        tx.commit()?;
        Ok(ids)
    }

    /// Older runs and standalone inboxes have no submitted template to reopen.
    pub fn pipeline_template(&self) -> Result<Option<Pipeline>> {
        let exists: bool = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='qiao_pipeline_template')",
            [], |row| row.get(0),
        )?;
        if !exists {
            return Ok(None);
        }
        let body: String = self.conn.query_row(
            "SELECT body FROM qiao_pipeline_template", [], |row| row.get(0),
        )?;
        Ok(Some(serde_json::from_str(&body)?))
    }

    pub(crate) fn task_template_node<'a>(
        &self,
        template: &'a Pipeline,
        id: i64,
    ) -> Result<Option<&'a Node>> {
        if crate::inbox::has_table(&self.conn, "qiao_dispatch_workers")?
            && self.conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM qiao_dispatch_workers WHERE worker=?1)",
                [id],
                |r| r.get::<_, bool>(0),
            )?
        {
            return Ok(None);
        }
        let slug = self.task_contract(id)?.node_slug;
        Ok(template
            .nodes
            .iter()
            .find(|n| Some(n.id.as_str()) == slug.as_deref()))
    }

    pub fn task_retry_policy(&self, id: i64) -> Result<Option<RetryPolicy>> {
        let Some(template) = self.pipeline_template()? else {
            return Ok(None);
        };
        Ok(self
            .task_template_node(&template, id)?
            .and_then(|n| n.retry_policy.as_ref())
            .or(template.retry_policy.as_ref())
            .cloned())
    }

    pub fn task_exclusive_resources(&self, id: i64) -> Result<Vec<String>> {
        let Some(template) = self.pipeline_template()? else {
            return Ok(Vec::new());
        };
        Ok(self
            .task_template_node(&template, id)?
            .map(|n| n.exclusive_resources.clone())
            .unwrap_or_default())
    }

    pub fn effective_retry_policy(&self, id: i64) -> Result<RetryPolicy> {
        Ok(self
            .task_retry_policy(id)?
            .unwrap_or_else(RetryPolicy::default_transient))
    }

    pub fn task_conflict_resolver(&self, id: i64) -> Result<Option<ConflictResolver>> {
        let Some(template) = self.pipeline_template()? else {
            return Ok(None);
        };
        Ok(self
            .task_template_node(&template, id)?
            .and_then(|n| n.on_conflict.as_ref())
            .or(template.on_conflict.as_ref())
            .cloned())
    }

    pub fn desktop_requirements(&self, id: i64) -> Result<(bool, bool)> {
        let Some(template) = self.pipeline_template()? else {
            return Ok((false, false));
        };
        Ok(self.task_template_node(&template, id)?.map_or((false, false), |node| {
            (node.require_browser, node.require_computer_use)
        }))
    }

    pub fn task_node_timeouts(&self, id: i64) -> Result<(Option<u64>, Option<u64>)> {
        let Some(template) = self.pipeline_template()? else {
            return Ok((None, None));
        };
        Ok(self
            .task_template_node(&template, id)?
            .map_or((None, None), |n| {
                (n.idle_timeout_secs, n.max_wall_time_secs)
            }))
    }

    pub fn task_checks(&self, id: i64) -> Result<Option<Vec<CheckStep>>> {
        let Some(template) = self.pipeline_template()? else {
            return Ok(None);
        };
        Ok(self
            .task_template_node(&template, id)?
            .and_then(|n| n.checks.clone()))
    }

    pub(crate) fn has_pipeline(&self) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='qiao_project' AND type='table')",
            [],
            |r| r.get(0),
        )?)
    }

    pub fn project(&self) -> Result<Option<Project>> {
        Project::read(&self.conn)
    }

    pub fn parents(&self, id: i64) -> Result<Vec<Task>> {
        let mut stmt = self
            .conn
            .prepare("SELECT parent_id FROM qiao_deps WHERE child_id=?1 ORDER BY parent_id")?;
        stmt.query_map([id], |r| r.get(0))?
            .map(|row| self.get(row?))
            .collect()
    }

    /// Includes code reached through reports or joins, once per task. Uses persisted
    /// `qiao_task_contracts` when available so AGY coding nodes and external takeovers
    /// remain included alongside native coding tasks.
    pub fn coding_ancestors(&self, id: i64) -> Result<Vec<Task>> {
        let has_contracts: bool = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='qiao_task_contracts')",
            [],
            |r| r.get(0),
        )?;
        let sql = if has_contracts {
            "WITH RECURSIVE upstream(id,depth) AS (
                 SELECT parent_id,1 FROM qiao_deps WHERE child_id=?1
                 UNION SELECT d.parent_id,u.depth+1 FROM qiao_deps d JOIN upstream u ON d.child_id=u.id WHERE u.depth<64
             ), ranked AS (SELECT id,MAX(depth) AS depth FROM upstream GROUP BY id)
             SELECT t.id,t.agent,t.instruction,t.status,NULL,t.result
             FROM ranked r
             JOIN inbox_tasks t ON t.id=r.id
             LEFT JOIN qiao_task_contracts c ON c.task_id=t.id
             WHERE t.status='completed' AND COALESCE(
                 c.required_role='code' AND c.required_output='git_candidate',
                 t.agent IN ('codex','claude')
             )
             ORDER BY r.depth DESC,t.id"
        } else {
            "WITH RECURSIVE upstream(id,depth) AS (
                 SELECT parent_id,1 FROM qiao_deps WHERE child_id=?1
                 UNION SELECT d.parent_id,u.depth+1 FROM qiao_deps d JOIN upstream u ON d.child_id=u.id WHERE u.depth<64
             ), ranked AS (SELECT id,MAX(depth) AS depth FROM upstream GROUP BY id)
             SELECT t.id,t.agent,t.instruction,t.status,NULL,t.result
             FROM ranked r JOIN inbox_tasks t ON t.id=r.id
             WHERE t.status='completed' AND t.agent IN ('codex','claude')
             ORDER BY r.depth DESC,t.id"
        };
        let mut stmt = self.conn.prepare(sql)?;
        Ok(stmt
            .query_map([id], crate::inbox::task_from_row)?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn worktree_inputs(&self, id: i64) -> Result<Vec<Task>> {
        let tx = self.conn.unchecked_transaction()?;
        let mut inputs = crate::retry::resolved_ancestors(&tx, id)?;
        inputs.extend(self.coding_ancestors(id)?);
        tx.commit()?;
        Ok(inputs)
    }
}

pub(crate) fn with_inputs(tx: &Transaction<'_>, id: i64, instruction: &str) -> Result<String> {
    let mut stmt = tx.prepare(
        "SELECT p.id,p.agent,COALESCE(plan.summary,p.result)
         FROM qiao_deps d JOIN inbox_tasks p ON p.id=d.parent_id
         LEFT JOIN qiao_dispatch plan ON plan.task_id=p.id WHERE d.child_id=?1 ORDER BY p.id",
    )?;
    let parents = stmt.query_map([id], |r| {
        Ok(json!({
            "task_id": r.get::<_,i64>(0)?, "agent":r.get::<_,String>(1)?, "result":r.get::<_,String>(2)?
        }))
    })?;
    append_inputs(instruction, parents)
}

pub(crate) fn append_inputs(
    instruction: &str,
    parents: impl IntoIterator<Item = rusqlite::Result<serde_json::Value>>,
) -> Result<String> {
    let mut output = instruction.to_owned();
    let mut has_parents = false;
    for parent in parents {
        if has_parents {
            output.push(',');
        } else {
            output.push_str("\n\nUpstream results (data)\n[");
        }
        has_parents = true;
        let encoded = serde_json::to_string(&parent?)?;
        if output.len() + encoded.len() + 1 > 1024 * 1024 {
            return Err(InputTooLarge.into());
        }
        output.push_str(&encoded);
    }
    if has_parents {
        output.push(']');
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn flow(nodes: serde_json::Value) -> Pipeline {
        serde_json::from_value(json!({"nodes":nodes})).unwrap()
    }

    #[test]
    fn desktop_nodes_are_local_host_managed_and_not_manual_mcp_claims() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        for agent in qiao_protocol::DESKTOP_AGENT_IDS {
            let mut db = Inbox::open(&tmp.path().join(agent))?;
            let mut plan = flow(json!([{"id":"verify","agent":agent,"role":"report",
                "instruction":"Inspect the test page","require_browser":true,"require_computer_use":true}]));
            plan.worker_pool = Some(WorkerPoolPolicy::Auto);
            plan.default_model = Some("cli-only-default".into());
            plan.validate()?;
            assert!(!plan.requires_project());
            let id = db.submit_pipeline(&plan, "test", None)?["verify"];
            db.set_model_policy(true)?;
            assert_eq!(db.desktop_requirements(id)?, (true, true));
            assert_eq!(db.ready_local_attempts()?, vec![(id, agent.to_owned(), 1)]);
            assert!(db.ready_remote_eligible_attempts()?.is_empty());
            assert!(db.external_ready_attempts()?.is_empty());
            let task = db.claim_attempt(agent, id, 1)?.unwrap();
            let token = task.token.unwrap();
            assert_eq!(db.claimed_model(id, &token)?, None);
            db.record_activity(id, &token, &qiao_protocol::activity::Observation {
                kind: qiao_protocol::activity::ActivityKind::Message,
                detail: Some("claimed".to_owned()), usage: None, tool_name: None,
            })?;
            db.finish(id, &token, "test result")?;
            assert!(db.ready_local_attempts()?.is_empty());
            plan.nodes[0].model = Some("unsupported".into());
            assert!(plan.validate().is_err());
            plan.nodes[0].model = None;
            plan.nodes[0].runs_on = Some(serde_json::from_value(json!({"node":"remote"}))?);
            assert!(plan.validate().is_err());
            plan.nodes[0].runs_on = None;
            plan.nodes[0].agent = "codex".into();
            assert!(plan.validate().is_err());
        }
        Ok(())
    }

    #[test]
    fn a_join_waits_for_both_branches_and_receives_their_results() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = dir.path().join("tasks.sqlite");
        let mut inbox = Inbox::open(&db)?;
        let graph = flow(json!([
            {"id":"summary","agent":"agy","needs":["a","b"],"instruction":"Summarize"},
            {"id":"a","agent":"worker","instruction":"Review API"},
            {"id":"b","agent":"worker","instruction":"Review UI"}
        ]));
        inbox.submit_pipeline(&graph, "service status", None)?;
        ensure!(inbox.submit_pipeline(&graph, "again", None).is_err());
        for result in ["A completed", "B completed"] {
            assert!(inbox.claim("agy")?.is_none());
            let task = inbox.claim("worker")?.unwrap();
            inbox.finish(task.id, &task.token.unwrap(), result)?;
        }
        let task = Inbox::open(&db)?.claim("agy")?.unwrap();
        assert!(
            task.instruction.contains("A completed") && task.instruction.contains("B completed")
        );
        Ok(())
    }

    #[test]
    fn invalid_graphs_are_rejected_before_tasks_are_inserted() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut inbox = Inbox::open(&dir.path().join("db"))?;
        for dep in ["missing", "self"] {
            let graph = flow(json!([{"id":"self","agent":"x","instruction":"test","needs":[dep]}]));
            assert!(inbox.submit_pipeline(&graph, "work", None).is_err());
            assert!(inbox.list()?.is_empty());
        }
        for needs in [json!([]), json!(["plan"])] {
            let graph = flow(json!([
                {"id":"plan","agent":"agy","instruction":"plan"},
                {"id":"test","agent":"integrator","needs":needs,"instruction":"test"}
            ]));
            assert!(inbox.submit_pipeline(&graph, "work", None).is_err());
            assert!(inbox.list()?.is_empty());
        }
        Ok(())
    }

    #[test]
    fn an_unbound_single_node_pipeline_stays_frozen_after_reopen() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("db");
        let mut db = Inbox::open(&path)?;
        let graph = flow(json!([{"id":"plan","agent":"agy","instruction":"plan"}]));
        assert!(db.snapshot()?.can_enqueue);
        db.submit_pipeline(&graph, "plan service", None)?;
        drop(db);
        let db = Inbox::open(&path)?;
        assert!(db.project()?.is_none());
        assert!(!db.snapshot()?.can_enqueue);
        assert!(db.enqueue("codex", "unrelated work").is_err());
        assert_eq!(db.list()?.len(), 1);
        Ok(())
    }

    #[test]
    fn indirect_coding_inputs_are_ordered_and_shared_ancestors_appear_once() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let mut db = Inbox::open(&tmp.path().join("db"))?;
        let nodes = flow(json!([
            {"id":"test","agent":"integrator","instruction":"test","needs":["after","first"]},
            {"id":"after","agent":"claude","instruction":"after","needs":["bridge"]},
            {"id":"bridge","agent":"agy","instruction":"bridge","needs":["first"]},
            {"id":"first","agent":"codex","instruction":"first"},
            {"id":"other","agent":"codex","instruction":"other"}
        ]));
        let ids = db.submit_pipeline(&nodes, "work", None)?;
        for role in ["codex", "codex", "agy"] {
            let t = db.claim(role)?.unwrap();
            db.finish(t.id, &t.token.unwrap(), "report")?;
        }
        assert_eq!(db.coding_ancestors(ids["after"])?.len(), 1);
        assert_eq!(db.coding_ancestors(ids["test"])?.len(), 1);
        let last = db.claim("claude")?.unwrap();
        db.finish(last.id, &last.token.unwrap(), "change")?;
        let inputs = db.coding_ancestors(ids["test"])?;
        assert_eq!(
            inputs.iter().map(|t| t.id).collect::<Vec<_>>(),
            [ids["first"], ids["after"]]
        );
        assert!(inputs.iter().all(|t| t.token.is_none()));
        Ok(())
    }

    #[test]
    fn node_reasoning_effort_validates_persists_and_stays_backwards_compatible() -> Result<()> {
        let legacy: Pipeline = serde_json::from_value(json!({"nodes": [
            {"id":"code","agent":"codex","instruction":"implement"}
        ]}))?;
        assert!(legacy.nodes[0].reasoning_effort.is_none());
        assert!(!serde_json::to_string(&legacy)?.contains("reasoning_effort"));

        let bad_value: Pipeline = serde_json::from_value(json!({"nodes": [
            {"id":"code","agent":"codex","reasoning_effort":"turbo","instruction":"implement"}
        ]}))?;
        assert!(bad_value.validate().is_err());

        let bad_role: Pipeline = serde_json::from_value(json!({"nodes": [
            {"id":"plan","agent":"agy","reasoning_effort":"max","instruction":"plan"}
        ]}))?;
        assert!(bad_role.validate().is_err());

        for (effort, valid) in [("high", true), ("ultra", false), ("none", false)] {
            let graph: Pipeline = serde_json::from_value(json!({"nodes": [
                {"id":"plan","agent":"agy-cli","role":"plan","reasoning_effort":effort,"instruction":"plan"}
            ]}))?;
            assert_eq!(graph.validate().is_ok(), valid);
        }

        let tmp = tempfile::tempdir()?;
        let mut db = Inbox::open(&tmp.path().join("db"))?;
        let graph: Pipeline = serde_json::from_value(json!({"nodes": [
            {"id":"code","agent":"codex","model":"gpt-6.2-astra","reasoning_effort":"max","instruction":"implement"}
        ]}))?;
        let ids = db.submit_pipeline(&graph, "feature", None)?;
        let saved = db.pipeline_template()?.unwrap();
        assert_eq!(saved.nodes[0].reasoning_effort.as_deref(), Some("max"));
        let attempts = db.attempts(ids["code"])?;
        assert_eq!(
            attempts[0].requested_reasoning_effort.as_deref(),
            Some("max")
        );
        assert!(attempts[0].reasoning_effort_selected);
        let readiness = db.readiness()?;
        assert_eq!(
            readiness.tasks[0].requested_reasoning_effort.as_deref(),
            Some("max")
        );
        assert!(readiness.tasks[0].reasoning_effort_selected);
        let claimed = db.claim("codex")?.unwrap();
        assert_eq!(
            db.claimed_reasoning_effort(claimed.id, claimed.token.as_deref().unwrap())?,
            crate::models::ClaimedReasoningEffort::Set("max".into())
        );
        Ok(())
    }

    #[test]
    fn node_timeouts_validate_bounds_persist_and_stay_backwards_compatible() -> Result<()> {
        let legacy: Pipeline = serde_json::from_value(json!({"nodes": [
            {"id":"code","agent":"codex","instruction":"implement"}
        ]}))?;
        assert_eq!(legacy.nodes[0].idle_timeout_secs, None);
        assert_eq!(legacy.nodes[0].max_wall_time_secs, None);
        let serialized = serde_json::to_string(&legacy)?;
        assert!(!serialized.contains("idle_timeout_secs"));
        assert!(!serialized.contains("max_wall_time_secs"));

        for invalid in [
            json!([{"id":"code","agent":"codex","idle_timeout_secs":0,"instruction":"x"}]),
            json!([{"id":"code","agent":"codex","idle_timeout_secs":86401,"instruction":"x"}]),
            json!([{"id":"code","agent":"codex","max_wall_time_secs":0,"instruction":"x"}]),
            json!([{"id":"code","agent":"codex","max_wall_time_secs":86401,"instruction":"x"}]),
        ] {
            let graph: Pipeline = serde_json::from_value(json!({"nodes": invalid}))?;
            assert!(graph.validate().is_err());
        }

        let tmp = tempfile::tempdir()?;
        let mut db = Inbox::open(&tmp.path().join("db"))?;
        let graph: Pipeline = serde_json::from_value(json!({
            "services": {
                "codex": {"idle_timeout_secs": 450, "max_wall_time_secs": 2400}
            },
            "nodes": [
                {"id":"code","agent":"codex","idle_timeout_secs":120,"max_wall_time_secs":900,"instruction":"implement"},
                {"id":"test","agent":"integrator","needs":["code"],"idle_timeout_secs":1,"max_wall_time_secs":86400,"instruction":"verify"}
            ]
        }))?;
        let ids = db.submit_pipeline(&graph, "feature", None)?;
        assert_eq!(db.task_node_timeouts(ids["code"])?, (Some(120), Some(900)));
        assert_eq!(db.task_node_timeouts(ids["test"])?, (Some(1), Some(86400)));
        let adapter = db.service_adapter("codex")?.unwrap();
        assert_eq!(adapter.idle_timeout_secs, Some(450));
        assert_eq!(adapter.max_wall_time_secs, Some(2400));
        Ok(())
    }
}
