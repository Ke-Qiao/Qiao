//! Re-verify a detached replay and prepare evidence-linked branch delivery.
use crate::{backend, background, config, git, visual_gate};
use anyhow::{Context, Result, bail, ensure};
use qiao_core::{
    Inbox, Task,
    crypto::sha256_hex,
    pipeline::{CheckStep, Project},
    review::{DeliveryMode, DeliveryOptions},
    review_evidence::ReviewPin,
};
use qiao_sys::supervisor::ExecutionTimeouts;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fmt::Write as _,
    fs::File,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

#[derive(Debug, Serialize, Deserialize)]
pub struct Checks {
    #[serde(default)]
    pub check_mode: crate::CheckMode,
    pub command: Vec<String>,
    pub steps: Vec<CheckStep>,
    pub setup: Option<config::WorktreeSetup>,
    pub cache: Option<PathBuf>,
    pub idle: Option<u64>,
    pub wall: u64,
    #[serde(default)]
    pub visual: visual_gate::Options,
}
impl Checks {
    pub fn effective(argv: &[String], options: &git::IntegrateOptions<'_>) -> Self {
        Self {
            check_mode: options.check_mode,
            command: argv.to_vec(),
            steps: options.steps.to_vec(),
            setup: options.setup.cloned(),
            cache: options.build_cache_dir.map(Path::to_owned),
            idle: options.timeouts.idle.map(|d| d.as_secs()),
            wall: options.timeouts.wall.as_secs(),
            visual: options
                .visual
                .map(|v| v.settings.clone())
                .unwrap_or_default(),
        }
    }
    pub fn options<'a>(
        &'a self,
        db: &'a Path,
        task: i64,
        attempt: u32,
    ) -> git::IntegrateOptions<'a> {
        git::IntegrateOptions {
            check_mode: self.check_mode,
            timeouts: ExecutionTimeouts {
                idle: self.idle.map(Duration::from_secs),
                wall: Duration::from_secs(self.wall),
            },
            build_cache_dir: self.cache.as_deref(),
            steps: &self.steps,
            setup: self.setup.as_ref(),
            visual: Some(visual_gate::Gate {
                db,
                task,
                attempt,
                settings: &self.visual,
            }),
            ..Default::default()
        }
    }
}

pub(crate) struct AttemptResult {
    pub text: String,
    pub verification: Option<qiao_core::review_evidence::Verification>,
    pub artifacts: Option<tempfile::TempDir>,
}

impl From<String> for AttemptResult {
    fn from(text: String) -> Self {
        Self {
            text,
            verification: None,
            artifacts: None,
        }
    }
}
impl AttemptResult {
    pub fn verified(change: git::Change) -> Result<Self> {
        Ok(Self {
            text: serde_json::to_string(&change)?,
            verification: Some(
                change
                    .verification
                    .context("missing verification evidence")?,
            ),
            artifacts: change.artifacts,
        })
    }
    pub fn finish(self, inbox: &mut Inbox, task: &Task, token: &str) -> Result<Task> {
        if let Some(evidence) = &self.verification {
            let finished = inbox.finish_verified(task.id, token, &self.text, evidence)?;
            if finished.status == "completed"
                && let Some(dir) = self.artifacts
            {
                let _ = dir.keep();
            }
            Ok(finished)
        } else {
            inbox.finish_local_worker(task.id, token, &self.text)
        }
    }
}

fn log_bytes(file: File) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    // The worker can append its final diagnostic after the 16 MiB command-output cap.
    const LIMIT: u64 = 20 * 1024 * 1024;
    file.take(LIMIT + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= LIMIT,
        "integration log exceeds 20 MiB"
    );
    Ok(bytes)
}
pub fn log_hash(file: File) -> Result<String> {
    Ok(sha256_hex(&log_bytes(file)?))
}

#[derive(clap::Args, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Target {
    #[arg(long)]
    pub project: PathBuf,
    #[arg(long)]
    pub task: i64,
}
#[derive(clap::Args, Deserialize)]
pub struct Rebase {
    #[command(flatten)]
    #[serde(flatten)]
    pub target: Target,
    #[arg(long)]
    expect: String,
    #[arg(long)]
    review_revision: i64,
    #[arg(long)]
    onto: Option<String>,
}
#[derive(clap::Args, Deserialize)]
pub struct Draft {
    #[command(flatten)]
    #[serde(flatten)]
    pub target: Target,
    #[arg(long)]
    title: Option<String>,
}
#[derive(clap::Args, Deserialize)]
pub struct Create {
    #[command(flatten)]
    #[serde(flatten)]
    pub target: Target,
    #[arg(long)]
    expect: String,
    #[arg(long)]
    review_revision: i64,
    #[arg(long)]
    target_branch: String,
    #[arg(long)]
    base_branch: Option<String>,
    #[arg(long)]
    #[serde(default)]
    push: bool,
    #[arg(long)]
    #[serde(default)]
    dry_run: bool,
}

pub(crate) struct Candidate {
    pub project: Project,
    pub change: git::Change,
    pub attempt: u32,
    pub revision: i64,
}
impl Candidate {
    pub(crate) fn read(inbox: &Inbox, target: &Target) -> Result<Self> {
        let (project, task, attempt, revision) =
            inbox.review_candidate_with_revision(target.task)?;
        ensure!(
            git::matches_project(&project, &target.project)?,
            "run belongs to {}",
            project.root.display()
        );
        ensure!(
            project.workspace_kind == qiao_core::pipeline::WorkspaceKind::Git,
            "branch and pull request operations require a Git project; use approve with apply or export for this folder"
        );
        let revision = revision.context("select the active tested integration candidate")?;
        let change = backend::task_change(&task)?;
        Ok(Self {
            project,
            change,
            attempt,
            revision,
        })
    }
    pub(crate) fn pin(&self, expect: &str, rev: i64) -> Result<()> {
        ensure!(
            rev == self.revision && expect == self.change.commit,
            "stale review_revision or expected commit"
        );
        Ok(())
    }
    pub(crate) fn checks(&self, inbox: &Inbox, task: i64) -> Result<(Checks, String)> {
        git::tested_candidate(&self.project, &self.change, &self.change.commit)?;
        let bound_log = |identity: &qiao_core::retry::CheckLogIdentity| {
            ensure!(
                self.change.check_log.as_ref() == Some(&identity.path),
                "check log does not belong to this integration worktree"
            );
            qiao_core::snapshot_read::open_bound_check_log(&self.project, identity)
        };
        if let Some((recipe, identity, saved)) =
            inbox.verification(task, self.attempt, &self.change.commit)?
        {
            let hash = log_hash(bound_log(&identity)?)?;
            ensure!(
                hash == saved,
                "check log SHA-256 differs from the verified attempt"
            );
            return Ok((serde_json::from_str(&recipe)?, hash));
        }
        // In older single-command logs the worker wrote the argv and step label before
        // releasing the child. Never interpret the child's stdout as a command.
        let attempt = inbox.check_log_attempt(task, self.attempt)?;
        let file = match &attempt.log {
            Some(identity) => bound_log(identity)?,
            None => attempt
                .open(&self.project)?
                .context("missing attempt-bound legacy check log")?,
        };
        let log = log_bytes(file)?;
        let digest = sha256_hex(&log);
        let mut lines = log.split(|b| *b == b'\n');
        let first = lines.next().unwrap_or_default();
        let header = if first.starts_with(b"Qiao check ") {
            lines.next().unwrap_or_default()
        } else {
            first
        };
        let argv: Vec<String> = serde_json::from_slice(
            header
                .strip_prefix(b"Command ")
                .context("no recorded check command")?,
        )?;
        let mut checks = Checks::effective(&argv, &Default::default());
        let step_label = lines.next();
        let extra_headers: Vec<_> = lines
            .filter_map(|line| line.strip_prefix(b"Command "))
            .collect();
        if !extra_headers.is_empty()
            || (first.starts_with(b"Qiao check ")
                && step_label != Some(b"=== check ===".as_slice()))
        {
            let saved = background::saved_config(inbox.database_path()?)?;
            checks.command = saved.as_ref().map(|s| s.check.clone()).unwrap_or_default();
            checks.steps = inbox
                .task_checks(task)?
                .or_else(|| saved.as_ref().and_then(|s| s.checks.clone()))
                .unwrap_or_default();
            checks.setup = saved.and_then(|s| s.worktree_setup);
            let mut plan = Vec::new();
            if let Some(command) = checks.setup.as_ref().and_then(|s| s.command.as_ref()) {
                plan.push(command.argv());
            }
            if checks.command.is_empty() {
                plan.extend(checks.steps.iter().map(|s| s.command.argv()));
            } else {
                plan.push(checks.command.clone());
            }
            // Only execute argv from the saved plan. Extra header-like output makes a
            // legacy multi-step log unverifiable, including if a later step is missing.
            ensure!(
                plan.first() == Some(&argv)
                    && plan.len() == extra_headers.len() + 1
                    && plan
                        .iter()
                        .skip(1)
                        .zip(extra_headers)
                        .all(|(cmd, line)| serde_json::to_vec(cmd).is_ok_and(|v| v == line)),
                "complete legacy check plan unavailable or differs from the verified log"
            );
        }
        Ok((checks, digest))
    }
}

pub(crate) fn resolve_ref(project: &Project, reference: &str) -> Result<String> {
    ensure!(!reference.trim().is_empty(), "expected a Git ref");
    git::git(
        &project.root,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{reference}^{{commit}}"),
        ],
    )
}

pub fn status(db: &Path, target: &Target) -> Result<Value> {
    let inbox = Inbox::open_read_only(db)?;
    let c = Candidate::read(&inbox, target)?;
    let checkout = git::project(&c.project.root)?;
    let head = resolve_ref(&c.project, c.project.branch.as_deref().unwrap_or("HEAD"))?;
    let behind: u32 = git::git(
        &c.project.root,
        &[
            "rev-list",
            "--count",
            &format!("{}..{head}", c.project.base),
        ],
    )?
    .parse()?;
    let clean = git::git_bytes(
        &c.project.root,
        &[
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--ignore-submodules=none",
        ],
    )?
    .is_empty();
    Ok(
        json!({"head_diverged":head!=c.project.base,"current_head":head,"behind_commits":behind,
        "can_fast_forward":c.project.branch.is_some() && checkout.branch==c.project.branch && (head==c.project.base || head==c.change.commit)
            && git::is_ancestor(&c.project.root,&head,&c.change.commit)?,"worktree_clean":clean}),
    )
}

pub fn rebase(db: &Path, args: &Rebase) -> Result<Value> {
    let id = args.target.task;
    let mut inbox = backend::existing(db)?;
    let _guard =
        background::try_task_guard(db, id)?.context("another worker owns the integration task")?;
    let c = Candidate::read(&inbox, &args.target)?;
    c.pin(&args.expect, args.review_revision)?;
    ensure!(
        inbox.approval_state()?.is_none(),
        "run is entering or has completed approval"
    );
    let pin = ReviewPin {
        task: id,
        commit: &args.expect,
        revision: c.revision,
    };
    inbox.preview_delivery(&pin, &DeliveryOptions::default())?;
    ensure!(
        inbox.owns_run_artifacts()? != Some(false),
        "run worktrees belong to another database"
    );
    backend::verify_included(&inbox, &c.project, id, &args.expect)?;
    let (checks, _) = c.checks(&inbox, id)?;
    let reference = args.onto.as_deref().unwrap_or("HEAD");
    if args.onto.is_none() {
        ensure!(
            git::project(&c.project.root)?.branch == c.project.branch,
            "checkout is no longer the pinned branch; select --onto explicitly"
        );
    }
    let onto = resolve_ref(&c.project, reference)?;
    let project = Project {
        base: onto.clone(),
        ..c.project.clone()
    };
    let parent = c
        .change
        .worktree
        .parent()
        .context("missing worktree parent")?;
    let path = parent.join(format!(
        "{id}-rebase-{:032x}",
        qiao_core::crypto::random_u128()?
    ));
    let path = git::worktree_at(&project, &path, &onto)?;
    let started = qiao_core::state_machine::now_epoch_ms();
    let outcome = (|| {
        git::bind_owner(&inbox, id, &path)?;
        // A synthetic single-parent commit makes cherry-pick use precisely base..candidate,
        // including the resolutions of any merges inside the original integration.
        let tree = git::git(&path, &["rev-parse", &format!("{}^{{tree}}", args.expect)])?;
        let patch = git::git(
            &path,
            &[
                "commit-tree",
                &tree,
                "-p",
                &c.project.base,
                "-m",
                "Replay reviewed Qiao changes",
            ],
        )?;
        if let Err(e) = git::git(&path, &["cherry-pick", "--no-commit", &patch]) {
            let paths = git::git_bytes(
                &path,
                &["diff", "--name-only", "-z", "--diff-filter=U", "--"],
            )?;
            let names: Vec<_> = paths
                .split(|b| *b == 0)
                .filter(|s| !s.is_empty())
                .map(String::from_utf8_lossy)
                .collect();
            bail!(
                "replay failed; conflicting paths {}: {e:#}",
                serde_json::to_string(&names)?
            );
        }
        git::git(
            &path,
            &[
                "commit",
                "--allow-empty",
                "-m",
                &format!("Rebase Qiao review r{} ({})", c.revision, args.expect),
            ],
        )?;
        let active = || {
            Ok(!inbox
                .active_review_candidate()?
                .is_some_and(|v| v.review_revision == c.revision)
                || inbox.approval_state()?.is_some())
        };
        let replayed = git::git(&path, &["rev-parse", "HEAD"])?;
        let tested = git::verify_worktree(
            &project,
            path.clone(),
            &replayed,
            &checks.command,
            checks.options(db, id, c.attempt + 1),
            &active,
            &|_, _, _| Ok(()),
        )?;
        ensure!(
            resolve_ref(&project, reference)? == onto,
            "target moved during re-verification"
        );
        let (attempt, rev) = inbox.publish_rebase(
            &pin,
            &c.project,
            &project,
            &serde_json::to_string(&tested)?,
            &path,
            started,
            tested
                .verification
                .as_ref()
                .context("missing check evidence")?,
        )?;
        if let Some(dir) = tested.artifacts {
            let _ = dir.keep();
        }
        Ok(
            json!({"task_id":id,"attempt":attempt,"commit":tested.commit,"base":onto,"review_revision":rev}),
        )
    })();
    if outcome.is_err() {
        git::remove_worktree(&project, &path)?;
    }
    outcome
}

fn cell(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('|', "&#124;")
        .replace(['\r', '\n'], " ")
}

fn bundle(inbox: &Inbox, id: i64, c: &Candidate, title: Option<&str>) -> Result<Value> {
    backend::verify_included(inbox, &c.project, id, &c.change.commit)?;
    let (checks, hash) = c.checks(inbox, id)?;
    let summary = inbox
        .project_run_metadata()?
        .request_summary
        .unwrap_or_else(|| "Qiao integration".into());
    let title = title.unwrap_or(&summary);
    ensure!(
        !title.trim().is_empty() && !title.contains(['\0', '\n', '\r']),
        "expected a single-line PR title"
    );
    let mut body = format!(
        "## Request\n\n{}\n\n## DAG nodes\n\n| Task | Node | Depends on | Agent | Requested model | Reasoning effort | Attempts |\n| --- | --- | --- | --- | --- | --- | ---: |\n",
        cell(&summary)
    );
    let graph = inbox.snapshot()?;
    for task in graph.tasks {
        let a = inbox.attempts(task.id)?.pop().context("missing attempt")?;
        let slug = inbox.task_contract(task.id)?.node_slug.unwrap_or_default();
        let parents = graph
            .edges
            .iter()
            .filter(|e| e.to == task.id)
            .map(|e| e.from.to_string())
            .collect::<Vec<_>>()
            .join(", ");
        writeln!(
            body,
            "| {} | {} | {} | {} | {} | {} | {} |",
            task.id,
            cell(&slug),
            parents,
            cell(&task.agent),
            cell(
                a.requested_model
                    .as_deref()
                    .unwrap_or("default / unrecorded")
            ),
            cell(
                a.requested_reasoning_effort
                    .as_deref()
                    .unwrap_or("default / unrecorded")
            ),
            a.number
        )?;
    }
    let uuid = inbox.run_uuid()?.context("missing run identifier")?;
    writeln!(
        body,
        "\n## Verification\n\n- Candidate commit: {}\n- Baseline commit: {}\n- Run: `{uuid}`\n- Integration task: {id}, attempt {}\n- review_revision: {}\n- Check log SHA-256: `{hash}`\n\nRead the evidence from this run:\n\n    qiao --db \"$DB\" check-log {id} --attempt {} --raw --follow\n\nCheck command (argv):\n",
        c.change.commit, c.project.base, c.attempt, c.revision, c.attempt
    )?;
    let mut commands = Vec::new();
    if let Some(setup) = checks.setup.and_then(|v| v.command) {
        commands.push(("worktree setup".to_owned(), setup.argv()));
    }
    if checks.command.is_empty() {
        commands.extend(checks.steps.into_iter().map(|s| (s.name, s.command.argv())));
    } else {
        commands.push(("check".into(), checks.command));
    }
    if let Some(cmd) = checks.visual.preview_command {
        commands.push(("runtime preview".into(), cmd));
    }
    if let Some(cmd) = checks.visual.snapshot_command {
        commands.push(("visual snapshot".into(), cmd));
    }
    for (name, argv) in commands {
        writeln!(
            body,
            "    {} {}",
            serde_json::to_string(&name)?,
            serde_json::to_string(&argv)?
        )?;
    }
    let pairs = visual_gate::pairs(inbox, id, Some(c.attempt))?;
    if !pairs.is_empty() {
        writeln!(
            body,
            "\n## Visual artifacts\n\nRead the paired images: `qiao --db \"$DB\" preview-artifacts {id} --attempt {}`\n\n| Image | Status | Baseline SHA-256 | Candidate SHA-256 |\n| --- | --- | --- | --- |",
            c.attempt
        )?;
        for p in pairs {
            writeln!(
                body,
                "| {} | {} | {} | {} |",
                cell(&p.name),
                p.status,
                p.baseline_sha256.as_deref().unwrap_or("—"),
                p.candidate_sha256.as_deref().unwrap_or("—")
            )?;
        }
    }
    body.push_str("\n## Token usage\n\n| Agent | Reported / total attempts | Input | Output | Cache read | Cache write |\n| --- | ---: | ---: | ---: | ---: | ---: |\n");
    let count = |n: Option<u64>| {
        n.map(|v| v.to_string())
            .unwrap_or_else(|| "unreported".into())
    };
    for u in inbox.usage()?.agents {
        let t = u.tokens;
        writeln!(
            body,
            "| {} | {} / {} | {} | {} | {} | {} |",
            cell(&u.agent),
            u.reported_attempts,
            u.attempts,
            count(t.input_tokens),
            count(t.output_tokens),
            count(t.cache_read_tokens),
            count(t.cache_write_tokens)
        )?;
    }
    ensure!(
        inbox
            .active_review_candidate()?
            .is_some_and(|v| v.review_revision == c.revision),
        "review changed while preparing evidence"
    );
    Ok(
        json!({"title":title,"body":body,"task_id":id,"commit":c.change.commit,"review_revision":c.revision,"check_log_sha256":hash}),
    )
}

pub fn draft(db: &Path, args: &Draft) -> Result<Value> {
    let inbox = Inbox::open_read_only(db)?;
    let c = Candidate::read(&inbox, &args.target)?;
    bundle(&inbox, args.target.task, &c, args.title.as_deref())
}

pub fn create(db: &Path, args: &Create) -> Result<Value> {
    let inbox = Inbox::open_read_only(db)?;
    let c = Candidate::read(&inbox, &args.target)?;
    c.pin(&args.expect, args.review_revision)?;
    let head = &args.target_branch;
    let base = args
        .base_branch
        .as_deref()
        .or_else(|| c.project.branch.as_deref()?.strip_prefix("refs/heads/"))
        .context("specify a base branch")?;
    ensure!(base != head, "PR head and base branches must differ");
    let branch = |s: &str| DeliveryOptions {
        mode: DeliveryMode::Branch,
        target_branch: Some(s.to_owned()),
        message: None,
        target_dir: None,
    };
    let options = branch(head);
    git::validate_delivery_options(&c.project.root, &options)?;
    git::validate_delivery_options(&c.project.root, &branch(base))?;
    git::prepare_delivery(&c.project, &c.change, &args.expect, &options)?;
    inbox.preview_delivery(
        &ReviewPin {
            task: args.target.task,
            commit: &args.expect,
            revision: args.review_revision,
        },
        &options,
    )?;
    let mut result = bundle(&inbox, args.target.task, &c, None)?;
    let title = result["title"].as_str().unwrap().to_owned();
    let refspec = format!("{}:refs/heads/{head}", args.expect);
    let push = ["push", "origin", &refspec];
    let pr = [
        "pr",
        "create",
        "--draft",
        "--base",
        base,
        "--head",
        head,
        "--title",
        &title,
        "--body-file",
        "-",
    ];
    let preview = args.dry_run || !args.push;
    let mut push_cmd = git::git_command(&c.project.root, &push);
    let mut gh = git::local_command("gh");
    gh.args(pr)
        .current_dir(&c.project.root)
        .env("GH_PROMPT_DISABLED", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let command_argv = |cmd: &std::process::Command| {
        std::iter::once(cmd.get_program())
            .chain(cmd.get_args())
            .map(|s| s.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
    };
    let mut lookup = git::local_command("gh");
    lookup
        .current_dir(&c.project.root)
        .env("GH_PROMPT_DISABLED", "1")
        .args([
            "pr",
            "view",
            head,
            "--json",
            "url,headRefName,headRefOid,baseRefName,isCrossRepository,state,body,title",
        ])
        .stdin(Stdio::null());
    result["commands"] = json!([command_argv(&push_cmd), command_argv(&gh)]);
    result["recovery_command"] = json!(command_argv(&lookup));
    result["mode"] = json!("branch");
    result["target_branch"] = json!(head);
    result["dry_run"] = json!(preview);
    if !preview {
        backend::approve(
            db,
            &args.target.project,
            args.target.task,
            &args.expect,
            args.review_revision,
            options,
        )?;
        let out = push_cmd.output().context("push delivered branch")?;
        ensure!(
            out.status.success(),
            "git push failed: {}",
            qiao_protocol::redaction::diagnostic_tail(&String::from_utf8_lossy(&out.stderr), 4096)
        );
        let mut child = gh.spawn().context("start gh pr create")?;
        let sent = child
            .stdin
            .take()
            .context("missing gh stdin")?
            .write_all(result["body"].as_str().unwrap().as_bytes());
        let out = child.wait_with_output()?;
        if out.status.success() {
            sent?;
            result["url"] = json!(String::from_utf8(out.stdout)?.trim());
        } else {
            // A previous call may have reached GitHub before its reply was lost.
            // Only accept an open PR with the very same branch, commit and evidence.
            let prior = lookup.output()?;
            let existing = serde_json::from_slice::<Value>(&prior.stdout).unwrap_or_default();
            ensure!(
                prior.status.success()
                    && existing["headRefOid"] == args.expect
                    && existing["headRefName"] == *head
                    && existing["baseRefName"] == base
                    && existing["state"] == "OPEN"
                    && existing["isCrossRepository"] == false
                    && existing["body"] == result["body"]
                    && existing["title"] == title
                    && existing["url"].as_str().is_some_and(|s| !s.is_empty()),
                "gh pr create failed: {}",
                qiao_protocol::redaction::diagnostic_tail(
                    &String::from_utf8_lossy(&out.stderr),
                    4096
                )
            );
            result["url"] = existing["url"].clone();
        }
    }
    Ok(result)
}
