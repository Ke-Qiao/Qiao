mod adversarial_review;
mod analytics;
mod api;
mod backend;
mod background;
mod check_log;
mod checks;
mod coding_host;
mod collisions;
mod config;
mod coord;
mod delivery_ext;
mod diff_attribution;
mod gc;
mod git;
mod inventory;
mod output;
mod playbook;
mod process_tree;
mod project_runs;
mod qiaorun;
mod runner;
mod service_queries;
mod setup;
mod steering;
mod templates;
mod visual_gate;

use anyhow::{Context, Result, ensure};
use checks::CheckMode;
use clap::{Parser, Subcommand};
use qiao_core::Inbox;
use qiao_core::pipeline::{Pipeline, Project};
use qiao_core::review::{DeliveryMode, DeliveryOptions};
use serde::Serialize;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

#[derive(Parser)]
#[command(
    version,
    about = "Local agent pipelines with native workers and MCP hosts"
)]
struct Cli {
    /// Private run database. Use the same absolute path in the MCP host.
    #[arg(long, global = true)]
    db: Option<PathBuf>,
    #[command(subcommand)]
    command: Action,
}

#[derive(Subcommand)]
enum Action {
    /// Connect a desktop agent to the private local task queue.
    App(qiao::app::Options),
    /// Replay recorded queue, work and dependency timing for this run.
    Timeline,
    /// Aggregate attempt outcomes, timing and token usage for a project.
    Analytics {
        #[arg(long)]
        project: PathBuf,
        #[arg(long)]
        library: PathBuf,
    },
    /// Read or distill this project's Markdown guardrails.
    Playbook {
        #[command(subcommand)]
        command: playbook::Command,
    },
    /// Export a scrubbed, self-contained run archive to a new file.
    ExportBundle {
        #[arg(long)]
        out: PathBuf,
    },
    /// Verify and print a portable run archive.
    InspectBundle { file: PathBuf },
    /// Manage the worker registry and issue one-time pairing invitations.
    #[command(subcommand)]
    Hub(qiao::hub::CommandLine),
    /// Manage the zero-trust blind TCP/TLS Relay server for cross-LAN workers.
    #[command(subcommand)]
    Relay(qiao::relay::CommandLine),
    /// Pair a worker or maintain its heartbeat.
    #[command(subcommand)]
    Worker(qiao::worker::CommandLine),
    /// Browse and validate pipeline recipes.
    #[command(subcommand)]
    Recipes(qiao::recipes::CommandLine),
    /// Project-level coordination: active board, cross-run radar, pre-merge preview and delivery queue.
    #[command(subcommand)]
    Coord(Box<coord::CoordCommand>),
    /// Project ticket pool: admission triage, dependency wait queues and automatic wake-up.
    #[command(subcommand)]
    Ticket(Box<coord::TicketCommand>),
    #[command(flatten)]
    ServiceQuery(service_queries::Query),
    /// Diagnose worker executables, optional login status and run-library permissions.
    Doctor {
        #[arg(long)]
        check_auth: bool,
        #[arg(long)]
        library: Option<PathBuf>,
    },
    /// Show agent versions, optional login status, MCP setup and live sessions.
    Agents {
        #[arg(long)]
        check_auth: bool,
        #[arg(long)]
        library: Option<PathBuf>,
    },
    /// Prepare and smoke-test the MCP configuration for a host.
    Setup {
        host: setup::Host,
        #[arg(long)]
        library: Option<PathBuf>,
        /// Override the host's default MCP routing role.
        #[arg(long)]
        agent: Option<String>,
        /// Merge Qiao into the host's configuration after a successful smoke check.
        #[arg(long, conflicts_with = "dry_run")]
        write: bool,
        /// Preview the configuration and smoke-test a temporary library.
        #[arg(long)]
        dry_run: bool,
        /// Remove Qiao's server entry from this host's configuration.
        #[arg(long, conflicts_with_all = ["write", "dry_run", "agent"])]
        remove: bool,
    },
    /// Show installed tools and the sessions and task states visible in this run.
    Inventory {
        /// Include online connections across this run library.
        #[arg(long, conflicts_with = "db")]
        library: Option<PathBuf>,
    },
    /// Create a private run, submit its pipeline and start the background driver.
    Run(Box<templates::Run>),
    /// List the built-in and personal pipeline templates.
    Templates {
        #[arg(long, value_enum, default_value = "json")]
        format: output::Format,
    },
    /// Preview or remove artifacts of inactive runs. SQLite history is retained.
    #[command(visible_alias = "cleanup")]
    Gc(gc::Options),
    /// Submit the automatic planning template to this database.
    SubmitAuto {
        /// Desktop planner and reporter. Also the default coding pool when selected.
        #[arg(long)]
        planner: Option<String>,
        #[arg(long)]
        capsule: Option<PathBuf>,
        #[arg(long)]
        disable_playbook: bool,
        #[arg(long)]
        no_coord: bool,
        #[arg(long)]
        relation: Option<String>,
        #[arg(long)]
        alternative_group: Option<String>,
        #[arg(long)]
        depends_on_run: Option<String>,
        #[arg(long)]
        dep_mode: Option<String>,
        #[arg(long)]
        project: Option<PathBuf>,
        request: String,
    },
    /// Validate a pipeline JSON file.
    Validate {
        #[arg(
            value_name = "PIPELINE",
            required_unless_present = "file",
            conflicts_with = "file"
        )]
        path: Option<PathBuf>,
        #[arg(long, visible_alias = "pipeline")]
        file: Option<PathBuf>,
    },
    /// Read the original pipeline from the run database.
    PipelineTemplate,
    /// List runs in the selected library, optionally filtered by Git project.
    ProjectRuns {
        #[arg(long)]
        project: Option<PathBuf>,
        #[arg(long)]
        library: Option<PathBuf>,
        #[arg(long, value_enum, default_value = "json")]
        format: output::Format,
    },
    /// List models offered to this agent in the current environment.
    Models { agent: String },
    /// Inspect the run policy or choose whether native workers wait for an operator decision.
    ModelPolicy { mode: Option<ChoiceMode> },
    /// Choose a model and/or reasoning effort (or native defaults) before a coding attempt is claimed.
    SelectModel {
        task: i64,
        #[arg(long)]
        expected_attempt: u32,
        #[arg(
            long,
            conflicts_with = "default_model",
            required_unless_present_any = ["default_model", "effort", "default_effort"]
        )]
        model: Option<String>,
        #[arg(long)]
        default_model: bool,
        /// Reasoning effort override (none, low, medium, high, xhigh, ultra, max).
        #[arg(long, conflicts_with = "default_effort")]
        effort: Option<String>,
        /// Clear any reasoning effort override and use the native CLI default.
        #[arg(long)]
        default_effort: bool,
    },
    /// Enqueue one task for a native worker or an MCP role.
    Submit {
        #[arg(long)]
        agent: String,
        instruction: String,
    },
    /// Submit a DAG as a single run, optionally pinning a Git baseline.
    Pipeline {
        #[arg(long)]
        capsule: Option<PathBuf>,
        #[arg(long)]
        disable_playbook: bool,
        #[arg(long)]
        no_coord: bool,
        #[arg(long)]
        relation: Option<String>,
        #[arg(long)]
        alternative_group: Option<String>,
        #[arg(long)]
        depends_on_run: Option<String>,
        #[arg(long)]
        dep_mode: Option<String>,
        #[arg(long)]
        file: PathBuf,
        /// Read the export policy once at submission; cannot also set pipeline.export_policy_toml.
        #[arg(long)]
        export_policy: Option<PathBuf>,
        #[arg(long)]
        project: Option<PathBuf>,
        request: String,
    },
    /// Show persisted task states and results, including failures.
    Status {
        id: Option<i64>,
        #[arg(long, value_enum, default_value = "json")]
        format: output::Format,
    },
    /// List the attempts for one task, including earlier errors.
    Attempts {
        id: i64,
        #[arg(long, value_enum, default_value = "json")]
        format: output::Format,
    },
    /// Show the named assignments and dependencies published by a dispatch planner.
    DispatchPlan { task: i64 },
    /// Show unmet dependencies, model choices and the next assignment for each role.
    Readiness,
    /// Page through one attempt's recorded native worker activity.
    Activity {
        task: i64,
        #[arg(long)]
        attempt: u32,
        #[arg(long, default_value_t = 0)]
        after: i64,
        #[arg(long, default_value_t = 100)]
        limit: usize,
        #[arg(long, short = 'f')]
        follow: bool,
    },
    /// Show token counts reported by native workers across attempts in this run.
    Usage {
        #[arg(long, value_enum, default_value = "json")]
        format: output::Format,
    },
    /// Read a page of integration test output for one attempt, even while it runs.
    CheckLog {
        task: i64,
        #[arg(long)]
        attempt: u32,
        #[arg(long, default_value_t = 0)]
        offset: u64,
        #[arg(long, default_value_t = 4096)]
        limit: usize,
        /// Write the bytes in this page directly to stdout.
        #[arg(long)]
        raw: bool,
        #[arg(long, short = 'f')]
        follow: bool,
    },
    /// Inspect file overlaps between independent coding attempts.
    Collisions,
    /// Send operator guidance to a task.
    Steer(steering::Steer),
    /// Queue a new coding agent for this task.
    Takeover(steering::Takeover),
    /// Publish changes in a retained worktree as a human candidate.
    HumanPatch(steering::HumanPatch),
    /// List guidance and its delivery receipts. Optional text sends persistent guidance.
    Guidance { task: i64, text: Option<String> },
    /// Stop this claimed task and leave it available for retry.
    CancelTask { task: i64 },
    /// Show the latest recorded merge conflict and its resolution evidence.
    ConflictInfo { task: i64 },
    /// List contract locks, Red check exit codes and rejected paths.
    ContractLocks,
    /// Resolve a failed integration merge with a native coding agent and run its checks.
    ResolveConflict {
        task: i64,
        #[arg(long)]
        agent: String,
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        effort: Option<String>,
        #[arg(long)]
        expected_attempt: Option<u32>,
    },
    /// Verify the merge committed in the retained worktree and run its integration checks.
    ContinueIntegration {
        task: i64,
        #[arg(long)]
        expected_attempt: Option<u32>,
    },
    /// Rotate a lost external coding receipt and retain its existing worktree.
    Reclaim {
        task: i64,
        #[arg(long, required = true)]
        keep_worktree: bool,
        #[arg(long)]
        expected_attempt: Option<u32>,
    },
    /// Retry a failed task, retaining prior results and worktrees.
    Retry {
        id: i64,
        #[arg(long)]
        feedback: Option<String>,
        /// Reclaim a stranded task after verifying its old worker has stopped.
        #[arg(long)]
        abandon_claim: bool,
        #[arg(long)]
        expected_attempt: Option<u32>,
        #[arg(long, conflicts_with = "default_model", requires = "expected_attempt")]
        model: Option<String>,
        #[arg(long, requires = "expected_attempt")]
        default_model: bool,
        /// Reasoning effort override (none, low, medium, high, xhigh, ultra, max).
        #[arg(long, conflicts_with = "default_effort", requires = "expected_attempt")]
        effort: Option<String>,
        /// Clear any reasoning effort override and use the native CLI default.
        #[arg(long, requires = "expected_attempt")]
        default_effort: bool,
    },
    /// Serve the interactive question tool for a single claimed native attempt.
    McpAsk {
        #[arg(long)]
        task: i64,
        #[arg(long)]
        attempt: u32,
        #[arg(long)]
        token: String,
    },
    /// Start the stdio MCP server bound to one role.
    Mcp {
        #[arg(long)]
        agent: String,
        /// Enable the coding tools for one --db, using this absolute worktree directory.
        #[arg(long, conflicts_with_all = ["coding_library", "library"])]
        coding_work_dir: Option<PathBuf>,
        /// Enable the coding tools for explicitly named runs in this absolute directory.
        #[arg(long)]
        coding_library: Option<PathBuf>,
        /// Serve both inbox and coding tools for runs in this directory.
        #[arg(long, conflicts_with = "coding_library")]
        library: Option<PathBuf>,
    },
    /// Execute the next ready native task. Pass a new worktree path for edits.
    Work {
        #[command(flatten)]
        proxy: config::WorkerProxyFlags,
        #[arg(long)]
        agent: String,
        #[arg(long)]
        project: PathBuf,
        #[arg(long)]
        worktree: Option<PathBuf>,
    },
    /// Integrate completed parent changes in a new worktree and run a check after --.
    Integrate {
        #[command(flatten)]
        visual: visual_gate::Options,
        #[arg(long)]
        project: PathBuf,
        #[arg(long)]
        worktree: PathBuf,
        /// Idle timeout in seconds for the integration check (1..=86400).
        #[arg(long)]
        check_idle_timeout_secs: Option<u64>,
        /// Wall-time timeout cap in seconds for the integration check (1..=86400).
        #[arg(long)]
        check_wall_timeout_secs: Option<u64>,
        #[arg(last = true, num_args = 1..)]
        check: Vec<String>,
    },
    /// Run ready native workers in parallel. External roles claim tasks over MCP.
    Drive {
        #[command(flatten)]
        proxy: config::WorkerProxyFlags,
        #[command(flatten)]
        visual: visual_gate::Options,
        #[arg(long)]
        project: Option<PathBuf>,
        /// New worktrees are created here and retained for review.
        #[arg(long)]
        work_dir: Option<PathBuf>,
        /// Maximum simultaneous local tasks across all agents (default 2).
        #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
        concurrency: Option<u32>,
        /// Seconds to wait for an external worker when no native task is ready.
        #[arg(long, default_value_t = 0)]
        wait: u64,
        /// Idle timeout in seconds for integration checks (1..=86400).
        #[arg(long)]
        check_idle_timeout_secs: Option<u64>,
        /// Wall-time timeout cap in seconds for integration checks (1..=86400).
        #[arg(long)]
        check_wall_timeout_secs: Option<u64>,
        #[arg(long, value_enum)]
        check_mode: Option<CheckMode>,
        /// Operator-selected test command for integrator nodes.
        #[arg(last = true, num_args = 1..)]
        check: Vec<String>,
    },
    /// Versioned JSON-lines API on stdin/stdout, bound to this run.
    Api,
    /// Show a consistent graph snapshot and a cursor for later events.
    Snapshot,
    /// Show structured model reviews for every recorded attempt.
    ReviewVerdicts,
    /// Show the run's revision budget, token usage and automatic revisions.
    HealStatus,
    /// List live MCP connections for this run or across a library.
    Sessions {
        #[arg(long, conflicts_with = "db")]
        library: Option<PathBuf>,
    },
    /// Read persisted events after an exclusive cursor.
    Events {
        #[arg(long, default_value_t = 0)]
        after: i64,
        #[arg(long, default_value_t = 100)]
        limit: usize,
        #[arg(long, short = 'f')]
        follow: bool,
    },
    /// Tail the driver log.
    DriverLog {
        #[arg(long, short = 'n', default_value_t = 100)]
        lines: usize,
        #[arg(long, short = 'f')]
        follow: bool,
    },
    /// Stop scheduling and let running workers finish. Resume continues the same run.
    Stop,
    /// Start a detached driver for the selected run.
    Start {
        #[command(flatten)]
        opts: RunOptions,
        #[command(flatten)]
        proxy: config::WorkerProxyFlags,
    },
    /// Continue this run with its last background work directory and check command.
    Resume,
    /// Show this run's saved background settings, or null before its first start.
    RunConfig,
    /// Inspect the driver's state and log path.
    Driver,
    /// Permanently cancel unfinished work in this run.
    Cancel,
    /// Attribute candidate diff lines to upstream coding attempts.
    DiffAttribution { task: i64 },
    /// Reopen the coding tasks responsible for a JSON array of inline comments.
    ReviseComments {
        integration_task: i64,
        #[arg(long)]
        file: PathBuf,
        #[arg(long)]
        model: Option<String>,
        #[arg(long, alias = "reasoning-effort")]
        effort: Option<String>,
    },
    /// List private baseline/candidate image pairs for an integration attempt.
    PreviewArtifacts {
        task: i64,
        #[arg(long)]
        attempt: Option<u32>,
    },
    /// Inspect the pinned delivery branch and checkout.
    DeliveryStatus(delivery_ext::Target),
    /// Replay a reviewed diff on a new head and repeat its checks.
    RebaseVerify(delivery_ext::Rebase),
    /// Generate an evidence-linked Markdown PR draft.
    PrDraft(delivery_ext::Draft),
    /// Preview branch delivery, or push and open a draft PR with --push.
    CreatePr(delivery_ext::Create),
    /// Read the actual candidate diff and integration check log.
    Review { task: i64 },
    /// Write the full, git-apply compatible patch for a tested integration task to stdout.
    ExportPatch {
        #[arg(
            value_name = "TASK",
            required_unless_present = "task",
            conflicts_with = "task"
        )]
        task_id: Option<i64>,
        #[arg(long, value_name = "TASK")]
        task: Option<i64>,
    },
    /// Request changes from a completed coding task and invalidate affected downstream results.
    Revise {
        task: i64,
        #[arg(long)]
        expected_attempt: u32,
        feedback: String,
        #[arg(long, conflicts_with = "default_model")]
        model: Option<String>,
        #[arg(long)]
        default_model: bool,
        /// Reasoning effort override (none, low, medium, high, xhigh, ultra, max).
        #[arg(long, conflicts_with = "default_effort")]
        effort: Option<String>,
        /// Clear any reasoning effort override and use the native CLI default.
        #[arg(long)]
        default_effort: bool,
    },
    #[command(name = "__drive-service", hide = true)]
    Service {
        #[arg(long)]
        resume: bool,
    },
    #[command(name = "__external-ready", hide = true)]
    ExternalReady,
    #[command(name = "__run-attempt", hide = true)]
    RunAttempt {
        agent: String,
        task: i64,
        attempt: u32,
    },
    /// Deliver the reviewed integration candidate.
    Approve {
        #[arg(long)]
        project: PathBuf,
        #[arg(long)]
        task: i64,
        #[arg(long)]
        expect: String,
        /// Candidate revision from the same review response as --expect.
        #[arg(long)]
        review_revision: i64,
        /// Defaults to apply for ordinary folders and ff-only for Git.
        #[arg(long)]
        mode: Option<DeliveryMode>,
        /// Absolute destination for folder export.
        #[arg(long)]
        target_dir: Option<PathBuf>,
        /// Local branch name for branch or squash delivery.
        #[arg(long)]
        target_branch: Option<String>,
        /// Commit message for squash delivery.
        #[arg(long)]
        message: Option<String>,
        /// Clean this run after a successful delivery.
        #[arg(long, num_args=0..=1, require_equals=true, default_missing_value="true")]
        cleanup: Option<bool>,
    },
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum ChoiceMode {
    Automatic,
    Manual,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, clap::Args, Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct RunOptions {
    #[command(flatten)]
    #[serde(flatten)]
    visual: visual_gate::Options,
    /// Maximum simultaneous local tasks across all agents (default 2).
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    concurrency: Option<u32>,
    #[arg(long)]
    project: Option<PathBuf>,
    #[arg(long)]
    work_dir: Option<PathBuf>,
    #[arg(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    checks: Option<Vec<qiao_core::pipeline::CheckStep>>,
    #[arg(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    worktree_setup: Option<config::WorktreeSetup>,
    /// Idle timeout in seconds for integration checks (1..=86400).
    #[arg(long)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    check_idle_timeout_secs: Option<u64>,
    /// Wall-time timeout cap in seconds for integration checks (1..=86400).
    #[arg(long)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    check_wall_timeout_secs: Option<u64>,
    /// Select automatic detection, AI review only, or a custom integration check.
    #[arg(long, value_enum)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    check_mode: Option<CheckMode>,
    /// Opt out of project-level coordination registration for this run.
    #[arg(long)]
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    no_coord: bool,
    #[arg(last=true, num_args=1..)]
    #[serde(default, deserialize_with = "checks::deserialize_command")]
    check: Vec<String>,
}

impl RunOptions {
    fn apply_config(&mut self, cfg: config::Config, db: &Path) {
        if self.work_dir.is_none() {
            self.work_dir = Some(
                cfg.default_work_dir
                    .unwrap_or_else(|| db.with_extension("worktrees")),
            );
        }
        self.visual.fill(cfg.visual);
        self.concurrency = self.concurrency.or(cfg.concurrency);
        self.check_mode = self.check_mode.or(cfg.check_mode);
        if self.checks.is_none() && self.check.is_empty() {
            self.checks = cfg.checks;
        }
        if let Some(mut base) = cfg.worktree_setup {
            if let Some(explicit) = self.worktree_setup.take() {
                if explicit.command.is_some() {
                    base.command = explicit.command;
                }
                base.cache_env.extend(explicit.cache_env);
            }
            self.worktree_setup = Some(base);
        }
    }

    fn work_dir(&self) -> Result<&Path> {
        self.work_dir.as_deref().context("missing work directory")
    }

    fn validate(&self) -> Result<()> {
        ensure!(self.concurrency != Some(0), "concurrency must be positive");
        ensure!(
            self.checks.is_none() || self.check.is_empty(),
            "choose check or checks"
        );
        if !self.check.is_empty() {
            qiao_core::pipeline::CheckCommand::Argv(self.check.clone()).validate()?;
        }
        if let Some(steps) = &self.checks {
            qiao_core::pipeline::validate_checks(steps)?;
        }
        if let Some(setup) = &self.worktree_setup {
            setup.validate()?;
        }
        self.visual.validate()?;
        self.check_timeouts().validate("check")
    }

    fn check_timeouts(&self) -> runner::TimeoutOverrides {
        runner::TimeoutOverrides {
            idle_secs: self.check_idle_timeout_secs,
            wall_secs: self.check_wall_timeout_secs,
        }
    }
}

fn print_json(value: &impl Serialize) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}

fn project_for(inbox: &Inbox, path: &Path) -> Result<Project> {
    if let Some(pinned) = inbox.project()? {
        ensure!(
            git::matches_project(&pinned, path)?,
            "run belongs to {}",
            pinned.root.display()
        );
        Ok(pinned)
    } else {
        git::project(path)
    }
}

fn driver_project(inbox: &Inbox, path: Option<&Path>) -> Result<Option<Project>> {
    match path {
        Some(path) => Ok(Some(project_for(inbox, path)?)),
        None => inbox.project(),
    }
}

fn validate_mcp_role(agent: &str) -> Result<()> {
    qiao_core::inbox::validate_agent(agent)?;
    ensure!(
        !backend::is_local(None, agent)?,
        "{agent} is reserved for local workers; choose a separate MCP role"
    );
    Ok(())
}

fn library_or_default(path: Option<PathBuf>) -> Result<PathBuf> {
    path.map_or_else(setup::default_library, Ok)
}

fn project_library(project: Option<&Path>, library: Option<PathBuf>) -> Result<PathBuf> {
    match library {
        Some(lib) => Ok(lib),
        None => {
            let root = project.map(git::workspace_root).transpose()?;
            let cfg = config::Config::load(root.as_deref())?;
            library_or_default(cfg.library.or(cfg.default_work_dir))
        }
    }
}

fn main() -> Result<ExitCode> {
    let Cli { db, command } = Cli::parse();
    let explicit_db = db.is_some();
    let db = std::cell::LazyCell::new(|| db.unwrap_or_else(git::default_database));
    match command {
        Action::App(options) => options.run(),
        Action::Timeline => print_json(&analytics::timeline(&db)?),
        Action::Analytics { project, library } => {
            print_json(&analytics::project(&project, &library)?)
        }
        Action::ExportBundle { out } => print_json(&qiaorun::export(&db, &out)?),
        Action::InspectBundle { file } => print_json(&qiaorun::inspect(&file)?),
        Action::Playbook { command } => {
            let markdown = match command {
                playbook::Command::Show { project } => {
                    playbook::show(&project)?.markdown.unwrap_or_default()
                }
                playbook::Command::Distill {
                    project,
                    library,
                    write,
                } => playbook::distill(&project, &library, write)?.markdown,
            };
            print!("{markdown}");
            Ok(())
        }
        Action::Hub(cmd) => print_json(&cmd.run()?),
        Action::Relay(cmd) => print_json(&cmd.run()?),
        Action::Worker(cmd) => {
            let streams = cmd.streams_stdout();
            let value = cmd.run()?;
            if !streams {
                print_json(&value)?;
            }
            Ok(())
        }
        Action::Recipes(cmd) => print_json(&cmd.run()?),
        Action::Coord(cmd) => {
            if let Some(value) = coord::run_coord_command(&db, *cmd)? {
                print_json(&value)?;
            }
            Ok(())
        }
        Action::Ticket(cmd) => print_json(&coord::run_ticket_command(*cmd)?),
        Action::Doctor {
            check_auth,
            library,
        } => print_json(&serde_json::json!({
            "tools": qiao_agents::doctor(check_auth)?,
            "worker_proxy": config::worker_proxy_diagnostic()?,
            "runs": setup::library_diagnostic(&library_or_default(library)?),
        })),
        Action::Agents {
            check_auth,
            library,
        } => print_json(&inventory::agent_environment(
            explicit_db.then(|| db.as_path()),
            library.as_deref(),
            check_auth,
        )?),
        Action::Setup {
            host,
            library,
            agent,
            write,
            dry_run,
            remove,
        } => {
            let library = library_or_default(library)?;
            if remove {
                print_json(&setup::remove(host, &library)?)
            } else {
                print_json(&setup::run(host, library, agent, write, dry_run)?)
            }
        }
        Action::Inventory { library } => {
            let live = inventory::cli_sessions(&db, explicit_db, library.as_deref())?;
            print_json(&inventory::with_sessions(
                library.is_none().then_some(db.as_path()),
                live,
            )?)
        }
        Action::Run(run) => {
            ensure!(
                !explicit_db,
                "run creates a fresh database; select its parent with --library"
            );
            let follow = run.follow;
            let (database, started) = run.start()?;
            if follow {
                output::line(&serde_json::json!({"type":"run","run":started}))?;
                output::follow_run(&database)
            } else {
                print_json(&started)
            }
        }
        Action::Templates { format } => output::show(
            &templates::list()?,
            format,
            None,
            &["name", "source", "path"],
        ),
        Action::Gc(opts) => {
            ensure!(
                !explicit_db || (opts.library.is_none() && opts.run.is_none()),
                "choose --db, --run or --library"
            );
            let report = gc::clean(&db, &opts)?;
            print_json(&report)?;
            if !report.errors.is_empty() {
                return Ok(ExitCode::FAILURE);
            }
            Ok(())
        }
        Action::SubmitAuto {
            planner,
            project,
            request,
            capsule,
            disable_playbook,
            no_coord,
            relation,
            alternative_group,
            depends_on_run,
            dep_mode,
        } => {
            let relation_mode = relation
                .as_deref()
                .map(qiao_protocol::coordination::RunRelationMode::parse)
                .transpose()?
                .unwrap_or_default();
            print_json(&api::dispatch(
                &db,
                api::Operation::SubmitAuto {
                    planner,
                    project,
                    request,
                    dispatch: None,
                    context_capsule: capsule.as_deref().map(playbook::capsule_file).transpose()?,
                    disable_playbook,
                    disable_coordination: no_coord,
                    relation_mode,
                    alternative_group,
                    depends_on_run,
                    dep_mode,
                },
            )?)
        }
        Action::Validate { path, file } => {
            let path = file.or(path).context("provide a pipeline JSON file")?;
            print_json(&api::dispatch(
                &db,
                api::Operation::Validate {
                    pipeline: templates::read(&path)?,
                },
            )?)
        }
        Action::PipelineTemplate => {
            print_json(&api::dispatch(&db, api::Operation::PipelineTemplate)?)
        }
        Action::ProjectRuns {
            project,
            library,
            format,
        } => {
            let library = project_library(project.as_deref(), library)?;
            output::show(
                &project_runs::list(project.as_deref(), &library)?,
                format,
                Some("runs"),
                &["database", "status", "request_summary", "latest_activity"],
            )
        }
        Action::Models { agent } => print_json(&backend::models_catalog(&agent)?),
        Action::ModelPolicy { mode } => {
            let policy = if let Some(mode) = mode {
                let mut inbox = backend::existing(&db)?;
                inbox.set_model_policy(matches!(mode, ChoiceMode::Manual))?;
                inbox.model_policy()?
            } else {
                Inbox::open_read_only(&db)?.model_policy()?
            };
            print_json(&policy)
        }
        Action::SelectModel {
            task,
            expected_attempt,
            model,
            default_model,
            effort,
            default_effort,
        } => print_json(&backend::select_model(
            &db,
            task,
            expected_attempt,
            model.as_deref(),
            default_model,
            effort.as_deref(),
            default_effort,
        )?),
        Action::McpAsk { task, attempt, token } => {
            ensure!(explicit_db, "mcp-ask requires --db");
            qiao_mcp::serve_ask(&db, task, attempt, &token)
        }
        Action::Mcp {
            agent,
            coding_work_dir,
            coding_library,
            library,
        } => {
            qiao_core::inbox::validate_agent(&agent)?;
            let inbox = ((agent == "agy-cli" || qiao_protocol::DESKTOP_AGENT_IDS.contains(&agent.as_str()))
                && library.is_none()
                && coding_library.is_none()
                && db.is_file())
            .then(|| Inbox::open(&db))
            .transpose()?;
            ensure!(
                !backend::is_local(inbox.as_ref(), &agent)?,
                "{agent} is reserved for local workers; choose a separate MCP role"
            );
            if let Some(work_dir) = coding_work_dir {
                ensure!(explicit_db, "--coding-work-dir requires --db");
                coding_host::serve_fixed(&agent, &db, work_dir)
            } else if let Some(path) = library.as_ref().or(coding_library.as_ref()) {
                ensure!(!explicit_db, "choose a run library or --db");
                coding_host::serve_library(&agent, path.clone(), library.is_some())
            } else {
                qiao_mcp::serve(&db, &agent)
            }
        }
        Action::Submit { agent, instruction } => {
            print_json(&Inbox::open(&db)?.enqueue(&agent, &instruction)?)
        }
        Action::Pipeline {
            file,
            capsule,
            disable_playbook,
            no_coord,
            relation,
            alternative_group,
            depends_on_run,
            dep_mode,
            export_policy,
            project,
            request,
        } => {
            let relation_mode = relation
                .as_deref()
                .map(qiao_protocol::coordination::RunRelationMode::parse)
                .transpose()?
                .unwrap_or_default();
            let mut bytes = Vec::new();
            fs::File::open(&file)
                .with_context(|| format!("open {}", file.display()))?
                .take(1024 * 1024 + 1)
                .read_to_end(&mut bytes)?;
            ensure!(
                bytes.len() <= 1024 * 1024,
                "pipeline definition must fit within 1 MiB"
            );
            let mut flow: Pipeline =
                serde_json::from_slice(&bytes).context("parse pipeline JSON")?;
            flow.set_handoff(
                capsule.as_deref().map(playbook::capsule_file).transpose()?,
                disable_playbook,
            )?;
            if let Some(path) = export_policy {
                ensure!(
                    flow.export_policy_toml.is_none(),
                    "choose inline export_policy_toml or --export-policy, not both"
                );
                let mut body = String::new();
                fs::File::open(path)?
                    .take(256 * 1024 + 1)
                    .read_to_string(&mut body)?;
                ensure!(body.len() <= 256 * 1024, "export policy exceeds 256 KiB");
                flow.export_policy_toml = Some(body);
            }
            print_json(&backend::submit_with_coord_opts(
                &db,
                flow,
                &request,
                project.as_deref(),
                backend::SubmitCoordOptions {
                    disable_coord: no_coord,
                    relation_mode,
                    alternative_group: alternative_group.as_deref(),
                    depends_on_run: depends_on_run.as_deref(),
                    dep_mode: dep_mode.as_deref(),
                },
            )?)
        }
        Action::Status { id, format } => {
            let inbox = Inbox::open_read_only(&db)?;
            if let Some(id) = id {
                output::show(
                    &inbox.get(id)?,
                    format,
                    None,
                    &["id", "agent", "status", "instruction"],
                )
            } else {
                output::show(
                    &inbox.list()?,
                    format,
                    None,
                    &["id", "agent", "status", "instruction"],
                )
            }
        }
        Action::Collisions => print_json(&collisions::report(&db)?),
        Action::Steer(op) => print_json(&steering::steer(&db, op)?),
        Action::Takeover(op) => print_json(&steering::takeover(&db, op)?),
        Action::HumanPatch(op) => print_json(&steering::human_patch(&db, op)?),
        Action::Guidance { task, text } => print_json(&steering::guidance(&db, task, text)?),
        Action::CancelTask { task } => print_json(&backend::cancel_task(&db, task)?),
        Action::ConflictInfo { task } => {
            print_json(&Inbox::open_read_only(&db)?.conflict_info(task)?)
        }
        Action::ContractLocks => print_json(&Inbox::open_read_only(&db)?.contract_locks()?),
        Action::ResolveConflict {
            task,
            agent,
            model,
            effort,
            expected_attempt,
        } => print_json(&backend::resolve_conflict(
            &db,
            task,
            expected_attempt,
            Some(qiao_core::pipeline::ConflictResolver {
                agent,
                max_attempts: None,
                model,
                reasoning_effort: effort,
            }),
        )?),
        Action::ContinueIntegration {
            task,
            expected_attempt,
        } => print_json(&backend::resolve_conflict(
            &db,
            task,
            expected_attempt,
            None,
        )?),
        Action::Reclaim {
            task,
            keep_worktree,
            expected_attempt,
        } => print_json(&coding_host::reclaim(
            &db,
            task,
            keep_worktree,
            expected_attempt,
        )?),
        Action::Retry {
            id,
            feedback,
            abandon_claim,
            expected_attempt,
            model,
            default_model,
            effort,
            default_effort,
        } => print_json(&backend::retry(
            &db,
            id,
            abandon_claim,
            expected_attempt,
            model.as_deref(),
            default_model,
            effort.as_deref(),
            default_effort,
            feedback.as_deref(),
        )?),
        Action::Attempts { id, format } => output::show(
            &Inbox::open_read_only(&db)?.attempts(id)?,
            format,
            None,
            &["number", "status", "requested_model", "worktree"],
        ),
        Action::DispatchPlan { task } => {
            print_json(&Inbox::open_read_only(&db)?.dispatch_plan(task)?)
        }
        Action::Readiness => print_json(&Inbox::open_read_only(&db)?.readiness()?),
        Action::Activity {
            task,
            attempt,
            after,
            limit,
            follow,
        } => output::activity(&db, task, attempt, after, limit, follow),
        Action::Usage { format } => output::show(
            &Inbox::open_read_only(&db)?.usage()?,
            format,
            Some("agents"),
            &[
                "agent",
                "attempts",
                "reported_attempts",
                "tokens.input_tokens",
                "tokens.output_tokens",
            ],
        ),
        Action::CheckLog {
            task,
            attempt,
            offset,
            limit,
            raw,
            follow,
        } => output::check(&db, task, attempt, offset, limit, raw, follow),
        Action::Work {
            proxy,
            agent,
            project,
            worktree,
        } => {
            proxy.install()?;
            let mut inbox = Inbox::open(&db)?;
            let project = project_for(&inbox, &project)?;
            print_json(&runner::native(
                &db,
                &mut inbox,
                &agent,
                &project,
                worktree,
            )?)
        }
        Action::Integrate {
            visual,
            project,
            worktree,
            check_idle_timeout_secs,
            check_wall_timeout_secs,
            check,
        } => {
            let mut inbox = Inbox::open(&db)?;
            let project = project_for(&inbox, &project)?;
            print_json(&runner::integrate_with_timeouts(
                &db,
                &mut inbox,
                &project,
                |_, _| worktree,
                &check,
                runner::TimeoutOverrides {
                    idle_secs: check_idle_timeout_secs,
                    wall_secs: check_wall_timeout_secs,
                },
                visual,
            )?)
        }
        Action::Drive {
            proxy,
            visual,
            project,
            work_dir,
            concurrency,
            check_mode,
            wait,
            check_idle_timeout_secs,
            check_wall_timeout_secs,
            check,
        } => {
            proxy.install()?;
            let project = driver_project(&Inbox::open(&db)?, project.as_deref())?;
            let mut options = RunOptions {
                visual,
                project: project.as_ref().map(|p| p.root.clone()),
                work_dir,
                check,
                check_mode,
                checks: None,
                worktree_setup: None,
                concurrency,
                check_idle_timeout_secs,
                check_wall_timeout_secs,
                no_coord: false,
            };
            options.apply_config(config::Config::load(options.project.as_deref())?, &db);
            let _driver = background::foreground_guard(&db)?;
            let complete = runner::drive(
                &db,
                project.as_ref(),
                Some(Duration::from_secs(wait)),
                &options,
            )?;
            print_json(&Inbox::open_read_only(&db)?.list()?)?;
            if !complete {
                eprintln!(
                    "Waiting for an external worker or a model decision. Re-run drive to continue."
                );
            }
            return Ok(if complete {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(2)
            });
        }
        Action::ServiceQuery(query) => query.run(&db),
        Action::Api => api::serve(&db),
        Action::Snapshot => print_json(&Inbox::open_read_only(&db)?.snapshot()?),
        Action::ReviewVerdicts => print_json(&Inbox::open_read_only(&db)?.review_verdicts()?),
        Action::HealStatus => print_json(&Inbox::open_read_only(&db)?.heal_status()?),
        Action::Sessions { library } => print_json(&inventory::cli_sessions(
            &db,
            explicit_db,
            library.as_deref(),
        )?),
        Action::Events {
            after,
            limit,
            follow,
        } => output::events(&db, after, limit, follow),
        Action::DriverLog { lines, follow } => output::driver_log(&db, lines, follow),
        Action::Stop => print_json(&background::stop(&db)?),
        Action::Driver => print_json(&background::status(&db)?),
        Action::Start { opts, proxy } => {
            proxy.install()?;
            print_json(&backend::start(&db, &opts)?)
        }
        Action::Resume => print_json(&backend::resume(&db)?),
        Action::RunConfig => print_json(&background::saved_config(&db)?),
        Action::Service { resume } => background::serve_launch(&db, resume),
        Action::ExternalReady => runner::external_ready_hook(),
        Action::RunAttempt {
            agent,
            task,
            attempt,
        } => runner::run_attempt(&db, &agent, task, attempt),
        Action::Cancel => {
            let changed = backend::existing(&db)?.cancel_run()?;
            let _ = coord::register_run_from_db(&db, false);
            print_json(&serde_json::json!({"changed": changed}))
        }
        Action::DiffAttribution { task } => print_json(&diff_attribution::read(&db, task)?),
        Action::ReviseComments {
            integration_task,
            file,
            model,
            effort,
        } => {
            let bytes = qiao_sys::fs_private::read_regular_bounded(&file, 2 * 1024 * 1024)?;
            let comments: Vec<diff_attribution::Comment> = serde_json::from_slice(&bytes)?;
            print_json(&diff_attribution::revise(
                &db,
                integration_task,
                &comments,
                model.as_deref(),
                effort.as_deref(),
            )?)
        }
        Action::PreviewArtifacts { task, attempt } => {
            print_json(&visual_gate::preview(&db, task, attempt)?)
        }
        Action::DeliveryStatus(args) => print_json(&delivery_ext::status(&db, &args)?),
        Action::RebaseVerify(args) => print_json(&delivery_ext::rebase(&db, &args)?),
        Action::PrDraft(args) => print_json(&delivery_ext::draft(&db, &args)?),
        Action::CreatePr(args) => print_json(&delivery_ext::create(&db, &args)?),
        Action::Review { task } => print_json(&backend::review_json(&db, task)?),
        Action::ExportPatch { task_id, task } => {
            let task = task
                .or(task_id)
                .context("expected an integration task ID")?;
            backend::export_patch(&db, task, &mut std::io::stdout().lock())?;
            Ok(())
        }
        Action::Revise {
            task,
            expected_attempt,
            feedback,
            model,
            default_model,
            effort,
            default_effort,
        } => print_json(&backend::revise(
            &db,
            task,
            expected_attempt,
            &feedback,
            model.as_deref(),
            default_model,
            effort.as_deref(),
            default_effort,
        )?),
        Action::Approve {
            project,
            task,
            expect,
            review_revision,
            mode,
            target_dir,
            target_branch,
            message,
            cleanup,
        } => print_json(&backend::approve_and_cleanup(
            &db,
            &project,
            task,
            &expect,
            review_revision,
            DeliveryOptions {
                mode: backend::approval_mode(&db, mode)?,
                target_dir,
                target_branch,
                message,
            },
            cleanup,
        )?),
    }?;
    Ok(ExitCode::SUCCESS)
}
