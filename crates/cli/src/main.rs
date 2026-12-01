mod api;
mod backend;
mod background;
mod check_log;
mod coding_host;
mod git;
mod inventory;
mod process_tree;
mod project_runs;
mod runner;
mod service_queries;
mod setup;

use anyhow::{Context, Result, ensure};
use clap::{Parser, Subcommand};
use qiao_core::Inbox;
use qiao_core::pipeline::{Pipeline, Project};
use qiao_core::review::{DeliveryMode, DeliveryOptions};
use serde::Serialize;
use std::fs;
use std::io::{Read, Write};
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
    /// List runs for one Git project in the selected run library.
    ProjectRuns {
        #[arg(long)]
        project: PathBuf,
        #[arg(long)]
        library: PathBuf,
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
    Status { id: Option<i64> },
    /// List the attempts for one task, including earlier errors.
    Attempts { id: i64 },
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
    },
    /// Show token counts reported by native workers across attempts in this run.
    Usage,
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
    },
    /// Give this task guidance for its current supported session or its next attempt.
    Guidance { task: i64, text: String },
    /// Stop this claimed task and leave it available for retry.
    CancelTask { task: i64 },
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
        #[arg(last = true, required = true, num_args = 1..)]
        check: Vec<String>,
    },
    /// Run ready native workers in parallel. External roles claim tasks over MCP.
    Drive {
        #[arg(long)]
        project: Option<PathBuf>,
        /// New worktrees are created here and retained for review.
        #[arg(long)]
        work_dir: PathBuf,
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
    },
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
        #[command(flatten)]
        options: RunOptions,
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
    work_dir: PathBuf,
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
        Action::ProjectRuns { project, library } => {
            print_json(&project_runs::list(&project, &library)?)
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
            print_json(&backend::submit(&db, &flow, &request, project.as_deref())?)
        }
        Action::Status { id } => {
            let inbox = Inbox::open_read_only(&db)?;
            if let Some(id) = id {
                print_json(&inbox.get(id)?)
            } else {
                print_json(&inbox.list()?)
            }
        }
        Action::Guidance { task, text } => {
            print_json(&backend::existing(&db)?.operator_guidance(task, &text)?)
        }
        Action::CancelTask { task } => print_json(&backend::cancel_task(&db, task)?),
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
        Action::Attempts { id } => print_json(&Inbox::open_read_only(&db)?.attempts(id)?),
        Action::DispatchPlan { task } => {
            print_json(&Inbox::open_read_only(&db)?.dispatch_plan(task)?)
        }
        Action::Readiness => print_json(&Inbox::open_read_only(&db)?.readiness()?),
        Action::Activity {
            task,
            attempt,
            after,
            limit,
        } => print_json(&Inbox::open_read_only(&db)?.activity(task, attempt, after, limit)?),
        Action::Usage => print_json(&Inbox::open_read_only(&db)?.usage()?),
        Action::CheckLog {
            task,
            attempt,
            offset,
            limit,
            raw,
        } => {
            let page = check_log::read(&db, task, attempt, offset, limit)?;
            if raw {
                std::io::stdout().lock().write_all(&page.data)?;
                Ok(())
            } else {
                print_json(&page)
            }
        }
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
            let _driver = background::foreground_guard(&db)?;
            let complete = runner::drive(
                &db,
                project.as_ref(),
                &work_dir,
                Some(Duration::from_secs(wait)),
                concurrency,
                &check,
                runner::TimeoutOverrides {
                    idle_secs: check_idle_timeout_secs,
                    wall_secs: check_wall_timeout_secs,
                },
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
        Action::Events { after, limit } => {
            print_json(&Inbox::open_read_only(&db)?.events(after, limit)?)
        }
        Action::Driver => print_json(&background::status(&db)?),
        Action::Start(opts) => print_json(&backend::start(&db, &opts)?),
        Action::Resume => print_json(&backend::resume(&db)?),
        Action::RunConfig => print_json(&background::saved_config(&db)?),
        Action::Service { resume, options } => background::serve(&db, &options, resume, || {
            let project = driver_project(&backend::existing(&db)?, options.project.as_deref())?;
            runner::drive(
                &db,
                project.as_ref(),
                &options.work_dir,
                None,
                options.concurrency,
                &options.check,
                options.check_timeouts(),
            )
            .map(|_| ())
        }),
        Action::ExternalReady => runner::external_ready_hook(),
        Action::RunAttempt {
            agent,
            task,
            attempt,
        } => runner::run_attempt(&db, &agent, task, attempt),
        Action::Cancel => {
            print_json(&serde_json::json!({"changed": backend::existing(&db)?.cancel_run()?}))
        }
        Action::Review { task } => print_json(&backend::review(&db, task)?),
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
        } => {
            let approved = backend::approve(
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
            )?;
            if let Some(delivery) = approved.delivery {
                println!(
                    "Approved {expect} (review revision {review_revision}) on {} at {}",
                    delivery.target_branch, delivery.delivered_commit
                );
            } else {
                println!("Approved {expect} (review revision {review_revision})");
            }
            Ok(())
        }
    }?;
    Ok(ExitCode::SUCCESS)
}
