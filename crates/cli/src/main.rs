mod api;
mod backend;
mod background;
mod check_log;
mod coding_host;
mod config;
mod gc;
mod git;
mod inventory;
mod output;
mod process_tree;
mod project_runs;
mod runner;
mod service_queries;
mod setup;
mod templates;

use anyhow::{Context, Result, ensure};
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
    #[command(flatten)]
    ServiceQuery(service_queries::Query),
    /// Diagnose worker executables, optional login status and run-library permissions.
    Doctor {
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
    },
    /// Show installed tools and the sessions and task states visible in this run.
    Inventory {
        /// Include online connections across this run library.
        #[arg(long, conflicts_with = "db")]
        library: Option<PathBuf>,
    },
    /// Create a private run, submit its pipeline and start the background driver.
    Run(templates::Run),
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
    /// List runs for one Git project in the selected run library.
    ProjectRuns {
        #[arg(long)]
        project: PathBuf,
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
    /// Give this task guidance for its current supported session or its next attempt.
    Guidance { task: i64, text: String },
    /// Stop this claimed task and leave it available for retry.
    CancelTask { task: i64 },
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
        #[arg(long)]
        agent: String,
        #[arg(long)]
        project: PathBuf,
        #[arg(long)]
        worktree: Option<PathBuf>,
    },
    /// Integrate completed parent changes in a new worktree and run a check after --.
    Integrate {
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
        /// Operator-selected test command for integrator nodes.
        #[arg(last = true, num_args = 1..)]
        check: Vec<String>,
    },
    /// Versioned JSON-lines API on stdin/stdout, bound to this run.
    Api,
    /// Show a consistent graph snapshot and a cursor for later events.
    Snapshot,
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
    Start(RunOptions),
    /// Continue this run with its last background work directory and check command.
    Resume,
    /// Show this run's saved background settings, or null before its first start.
    RunConfig,
    /// Inspect the driver's state and log path.
    Driver,
    /// Permanently cancel unfinished work in this run.
    Cancel,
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
        /// Delivery mode: ff-only, branch or squash.
        #[arg(long, default_value = "ff-only")]
        mode: DeliveryMode,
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

#[derive(Clone, Debug, PartialEq, Eq, clap::Args, Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct RunOptions {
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
    #[arg(last=true, num_args=1..)]
    #[serde(default)]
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
        self.concurrency = self.concurrency.or(cfg.concurrency);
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
        if let Some(steps) = &self.checks {
            qiao_core::pipeline::validate_checks(steps)?;
        }
        if let Some(setup) = &self.worktree_setup {
            setup.validate()?;
        }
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
            pinned.root == git::project_root(path)?,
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

fn project_library(project: &Path, library: Option<PathBuf>) -> Result<PathBuf> {
    match library {
        Some(lib) => Ok(lib),
        None => {
            let cfg = config::Config::load(Some(&git::project_root(project)?))?;
            library_or_default(cfg.library.or(cfg.default_work_dir))
        }
    }
}

fn main() -> Result<ExitCode> {
    let Cli { db, command } = Cli::parse();
    let explicit_db = db.is_some();
    let db = std::cell::LazyCell::new(|| db.unwrap_or_else(git::default_database));
    match command {
        Action::Doctor {
            check_auth,
            library,
        } => print_json(&serde_json::json!({
            "tools": qiao_agents::doctor(check_auth)?,
            "runs": setup::library_diagnostic(&library_or_default(library)?),
        })),
        Action::Setup {
            host,
            library,
            agent,
            write,
            dry_run,
        } => print_json(&setup::run(
            host,
            library_or_default(library)?,
            agent,
            write,
            dry_run,
        )?),
        Action::Inventory { library } => {
            let live = inventory::visible_sessions(&db, explicit_db, library.as_deref())?;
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
        Action::SubmitAuto { project, request } => print_json(&api::dispatch(
            &db,
            api::Operation::SubmitAuto { project, request },
        )?),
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
            let library = project_library(&project, library)?;
            output::show(
                &project_runs::list(&project, &library)?,
                format,
                Some("runs"),
                &["database", "status", "request_summary", "latest_activity"],
            )
        }
        Action::Models { agent } => print_json(&qiao_agents::models::catalog(&agent)?),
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
        Action::Mcp {
            agent,
            coding_work_dir,
            coding_library,
            library,
        } => {
            qiao_core::inbox::validate_agent(&agent)?;
            let inbox = (agent == "agy-cli"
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
            export_policy,
            project,
            request,
        } => {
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
            print_json(&backend::submit(&db, flow, &request, project.as_deref())?)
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
        Action::Guidance { task, text } => {
            print_json(&backend::existing(&db)?.operator_guidance(task, &text)?)
        }
        Action::CancelTask { task } => print_json(&backend::cancel_task(&db, task)?),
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
            agent,
            project,
            worktree,
        } => {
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
            )?)
        }
        Action::Drive {
            project,
            work_dir,
            concurrency,
            wait,
            check_idle_timeout_secs,
            check_wall_timeout_secs,
            check,
        } => {
            let project = driver_project(&Inbox::open(&db)?, project.as_deref())?;
            let mut options = RunOptions {
                project: project.as_ref().map(|p| p.root.clone()),
                work_dir,
                check,
                checks: None,
                worktree_setup: None,
                concurrency,
                check_idle_timeout_secs,
                check_wall_timeout_secs,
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
        Action::Sessions { library } => print_json(&inventory::visible_sessions(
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
        Action::Start(opts) => print_json(&backend::start(&db, &opts)?),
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
            print_json(&serde_json::json!({"changed": backend::existing(&db)?.cancel_run()?}))
        }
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
                mode,
                target_branch,
                message,
            },
            cleanup,
        )?),
    }?;
    Ok(ExitCode::SUCCESS)
}
