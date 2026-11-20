mod git;

use anyhow::{Context, Result, bail, ensure};
use clap::{Parser, Subcommand};
use qiao_core::inbox::{Inbox, Task};
use qiao_core::pipeline::{Pipeline, Project};
use serde::Serialize;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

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
    /// Discover installed native agent executables.
    Doctor,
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
        #[arg(long)]
        project: Option<PathBuf>,
        request: String,
    },
    /// Show persisted task states and results, including failures.
    Status { id: Option<i64> },
    /// List the attempts for one task, including earlier errors.
    Attempts { id: i64 },
    /// Retry a failed task, retaining prior results and worktrees.
    Retry {
        id: i64,
        /// Reclaim a stranded task after verifying its old worker has stopped.
        #[arg(long)]
        abandon_claim: bool,
    },
    /// Start the stdio MCP server bound to one role.
    Mcp {
        #[arg(long)]
        agent: String,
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
        #[arg(last = true, required = true, num_args = 1..)]
        check: Vec<String>,
    },
    /// Run ready native workers in parallel. External roles claim tasks over MCP.
    Drive {
        #[arg(long)]
        project: PathBuf,
        /// New worktrees are created here and retained for review.
        #[arg(long)]
        work_dir: PathBuf,
        /// Seconds to wait for an external worker when no native task is ready.
        #[arg(long, default_value_t = 0)]
        wait: u64,
        /// Operator-selected test command for integrator nodes.
        #[arg(last = true, num_args = 1..)]
        check: Vec<String>,
    },
    /// Fast-forward the reviewed project to a tested integration commit.
    Approve {
        #[arg(long)]
        project: PathBuf,
        #[arg(long)]
        task: i64,
        #[arg(long)]
        expect: String,
    },
}

fn print_json(value: &impl Serialize) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}

fn project_for(inbox: &Inbox, path: &Path) -> Result<Project> {
    let current = git::project(path)?;
    if let Some(pinned) = inbox.project()? {
        ensure!(
            pinned.root == current.root,
            "run belongs to {}",
            pinned.root.display()
        );
        Ok(pinned)
    } else {
        Ok(current)
    }
}

fn execute_claim(
    inbox: &mut Inbox,
    agent: &str,
    work: impl FnOnce(&Inbox, &Task) -> Result<String>,
) -> Result<Option<Task>> {
    let Some(task) = inbox.claim(agent)? else {
        return Ok(None);
    };
    let token = task.token.as_deref().context("missing claim receipt")?;
    let outcome = work(inbox, &task).and_then(|output| {
        ensure!(
            !output.trim().is_empty() && output.len() <= 1024 * 1024,
            "task result must fit within 1 MiB"
        );
        Ok(output)
    });
    match outcome {
        Ok(result) => Ok(Some(inbox.finish(task.id, token, &result)?)),
        Err(err) => {
            let message = format!("{err:#}").chars().take(8192).collect::<String>();
            inbox.fail(task.id, token, &message)?;
            Err(err).with_context(|| format!("task {} ({agent}) failed", task.id))
        }
    }
}

fn native(
    inbox: &mut Inbox,
    agent: &str,
    project: &Project,
    target: impl FnOnce(i64, u32) -> Option<PathBuf>,
) -> Result<Option<Task>> {
    ensure!(
        matches!(agent, "claude" | "codex"),
        "use an MCP host for role {agent}"
    );
    execute_claim(inbox, agent, |inbox, task| {
        if let Some(path) = target(
            task.id,
            inbox.claimed_attempt_number(
                task.id,
                task.token.as_deref().context("missing claim receipt")?,
            )?,
        ) {
            let dir = git::worktree(project, &path)?;
            let summary = qiao_agents::run_in_worktree(agent, &dir, &task.instruction)
                .with_context(|| format!("inspect retained worktree {}", dir.display()))?;
            return Ok(serde_json::to_string(&git::capture(
                project, &dir, &summary,
            )?)?);
        }
        qiao_agents::run(agent, &project.root, &task.instruction)
    })
}

fn integrate(
    inbox: &mut Inbox,
    project: &Project,
    target: impl FnOnce(i64, u32) -> PathBuf,
    check: &[String],
) -> Result<Option<Task>> {
    ensure!(
        !check.is_empty(),
        "provide an integration test command after --"
    );
    execute_claim(inbox, "integrator", |inbox, task| {
        let changes = inbox
            .parents(task.id)?
            .into_iter()
            .map(|parent| {
                ensure!(
                    matches!(&*parent.agent, "codex" | "claude"),
                    "integration needs local coding tasks as parents"
                );
                let output = parent.result.context("missing parent result")?;
                serde_json::from_str::<git::Change>(&output)
                    .context("parent has no Git change record; use an isolated write worktree")
            })
            .collect::<Result<Vec<_>>>()?;
        ensure!(
            !changes.is_empty(),
            "integrator requires at least one parent change"
        );
        let change = git::integrate(
            project,
            &target(
                task.id,
                inbox.claimed_attempt_number(
                    task.id,
                    task.token.as_deref().context("missing claim receipt")?,
                )?,
            ),
            &changes,
            check,
        )?;
        Ok(serde_json::to_string(&change)?)
    })
}

fn work_directory(dir: &Path, project: &Path) -> Result<PathBuf> {
    let dir = if dir.try_exists()? {
        dir.canonicalize()?
    } else {
        let parent = dir
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        parent
            .canonicalize()
            .context("work directory parent must exist")?
            .join(dir.file_name().context("expected a work directory name")?)
    };
    ensure!(
        !dir.starts_with(project),
        "work directory must be outside the source checkout"
    );
    fs::create_dir_all(&dir)?;
    ensure!(dir.is_dir(), "expected a work directory");
    Ok(dir)
}

fn drive(
    db: &Path,
    project: &Project,
    dir: &Path,
    wait: Duration,
    check: &[String],
) -> Result<bool> {
    let mut reader = Inbox::open(db)?;
    let existing = reader.list()?;
    ensure!(!existing.is_empty(), "submit a pipeline or task first");
    if existing
        .iter()
        .any(|t| t.agent == "integrator" && t.status == "queued")
    {
        ensure!(
            !check.is_empty(),
            "integrator requires a test command after --"
        );
    }
    let dir = work_directory(dir, &project.root)?;
    let mut idle_since = Instant::now();
    loop {
        let mut progress = false;
        let workers = std::thread::scope(|scope| {
            ["codex", "claude"]
                .map(|agent| {
                    let directory = &dir;
                    scope.spawn(move || {
                        let mut inbox = Inbox::open(db)?;
                        native(&mut inbox, agent, project, |id, attempt| {
                            Some(directory.join(format!("{id}-{agent}-{attempt}")))
                        })
                    })
                })
                .map(|handle| {
                    handle
                        .join()
                        .unwrap_or_else(|_| Err(anyhow::anyhow!("worker panicked")))
                })
        });
        for worker in workers {
            if let Some(task) = worker? {
                eprintln!("{}: {} {}", task.id, task.agent, task.status);
                progress = true;
            }
        }
        if !check.is_empty() {
            progress |= integrate(
                &mut reader,
                project,
                |id, attempt| dir.join(format!("{id}-integration-{attempt}")),
                check,
            )?
            .is_some();
        }
        let tasks = reader.list()?;
        if tasks.iter().all(|t| t.status == "completed") {
            print_json(&tasks)?;
            return Ok(true);
        }
        if tasks
            .iter()
            .any(|t| matches!(t.status.as_str(), "failed" | "blocked"))
        {
            bail!("run has failed or blocked tasks; inspect 'qiao status'");
        }
        if progress {
            idle_since = Instant::now();
            continue;
        }
        if idle_since.elapsed() >= wait {
            eprintln!("Waiting for an external worker. Re-run drive to continue.");
            print_json(&tasks)?;
            return Ok(false);
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

fn main() -> Result<ExitCode> {
    let Cli { db, command } = Cli::parse();
    let db = db.unwrap_or_else(git::default_database);
    match command {
        Action::Doctor => print_json(&qiao_agents::discover()),
        Action::Mcp { agent } => {
            ensure!(
                !matches!(agent.as_str(), "codex" | "claude" | "integrator"),
                "codex, claude and integrator are reserved for local workers; choose a separate MCP role"
            );
            qiao_mcp::serve(&db, &agent)
        }
        Action::Submit { agent, instruction } => {
            print_json(&Inbox::open(&db)?.enqueue(&agent, &instruction)?)
        }
        Action::Pipeline {
            file,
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
            let flow: Pipeline = serde_json::from_slice(&bytes).context("parse pipeline JSON")?;
            ensure!(
                project.is_some()
                    || !flow
                        .nodes
                        .iter()
                        .any(|n| matches!(n.agent.as_str(), "codex" | "claude" | "integrator")),
                "provide --project to pin a Git baseline for native pipeline workers"
            );
            let pinned = project.as_deref().map(git::project).transpose()?;
            print_json(&Inbox::open(&db)?.submit_pipeline(&flow, &request, pinned.as_ref())?)
        }
        Action::Status { id } => {
            let inbox = Inbox::open_read_only(&db)?;
            if let Some(id) = id {
                print_json(&inbox.get(id)?)
            } else {
                print_json(&inbox.list()?)
            }
        }
        Action::Retry { id, abandon_claim } => {
            print_json(&Inbox::open(&db)?.retry(id, abandon_claim)?)
        }
        Action::Attempts { id } => print_json(&Inbox::open_read_only(&db)?.attempts(id)?),
        Action::Work {
            agent,
            project,
            worktree,
        } => {
            let mut inbox = Inbox::open(&db)?;
            ensure!(
                worktree.is_some() || inbox.project()?.is_none(),
                "provide --worktree for a coding pipeline or run drive"
            );
            let project = project_for(&inbox, &project)?;
            print_json(&native(&mut inbox, &agent, &project, |_, _| worktree)?)
        }
        Action::Integrate {
            project,
            worktree,
            check,
        } => {
            let mut inbox = Inbox::open(&db)?;
            let project = project_for(&inbox, &project)?;
            print_json(&integrate(&mut inbox, &project, |_, _| worktree, &check)?)
        }
        Action::Drive {
            project,
            work_dir,
            wait,
            check,
        } => {
            let project = project_for(&Inbox::open(&db)?, &project)?;
            let complete = drive(&db, &project, &work_dir, Duration::from_secs(wait), &check)?;
            return Ok(if complete {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(2)
            });
        }
        Action::Approve {
            project,
            task,
            expect,
        } => {
            let inbox = Inbox::open(&db)?;
            let project = project_for(&inbox, &project)?;
            let record = inbox.get(task)?;
            ensure!(
                record.agent == "integrator" && record.status == "completed",
                "expected a successful integration task"
            );
            ensure!(
                inbox.list()?.iter().all(|t| t.status == "completed"),
                "finish the pipeline before approving"
            );
            let change = serde_json::from_str(&record.result.context("no integration result")?)?;
            git::approve(&project, &change, &expect)?;
            println!("Approved {expect}");
            Ok(())
        }
    }?;
    Ok(ExitCode::SUCCESS)
}
