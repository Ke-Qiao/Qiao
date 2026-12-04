use crate::{backend, background, git, process_tree};
use anyhow::{Context, Result, ensure};
use clap::{Args, ValueEnum};
use qiao_core::{
    Inbox,
    operator_steering::{OperatorAttempt, TakeoverTarget},
    pipeline::Project,
    retry::{NativeLineage, ProcessCheck, ProcessInstance},
    state_machine::GuidanceEffectMode,
};
use serde::Deserialize;
use serde_json::{Value, json, to_value};
use std::{
    cell::RefCell,
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Default, Deserialize, ValueEnum)]
#[serde(rename_all = "snake_case")]
#[value(rename_all = "snake_case")]
pub(crate) enum Mode {
    #[default]
    NextTurn,
    CurrentTurn,
}

#[derive(Args, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Steer {
    task: i64,
    #[arg(long)]
    expected_attempt: Option<u32>,
    #[arg(long, value_enum, default_value = "next_turn")]
    #[serde(default)]
    mode: Mode,
    #[arg(long)]
    #[serde(default)]
    invalidate_in_flight: bool,
    #[serde(alias = "text", alias = "content")]
    message: String,
}

#[derive(Args, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Takeover {
    task: i64,
    #[arg(long)]
    to: String,
    #[arg(long)]
    expected_attempt: u32,
    #[arg(long)]
    model: Option<String>,
    #[arg(long)]
    #[serde(alias = "reasoning_effort")]
    effort: Option<String>,
    #[arg(long)]
    reason: Option<String>,
    #[arg(long)]
    #[serde(default)]
    preserve_worktree: bool,
    #[arg(long)]
    #[serde(default)]
    force_stop: bool,
}

#[derive(Args, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct HumanPatch {
    task: i64,
    #[arg(long)]
    expected_attempt: u32,
    #[arg(long)]
    summary: Option<String>,
}

pub(crate) fn steer(db: &Path, op: Steer) -> Result<Value> {
    let mode = match op.mode {
        Mode::NextTurn => GuidanceEffectMode::NextAttempt,
        Mode::CurrentTurn => GuidanceEffectMode::SupplementInFlight,
    };
    Ok(to_value(backend::existing(db)?.operator_inject_guidance(
        op.task,
        op.expected_attempt,
        &op.message,
        mode,
        op.invalidate_in_flight,
    )?)?)
}

pub(crate) fn guidance(db: &Path, task: i64, legacy_text: Option<String>) -> Result<Value> {
    match legacy_text {
        Some(text) => Ok(to_value(
            backend::existing(db)?.operator_guidance(task, &text)?,
        )?),
        None => Ok(to_value(Inbox::open_read_only(db)?.list_guidance(task)?)?),
    }
}

/// Only the worker holding the attempt lock writes this file. Its cancellation
/// poll also runs when a native CLI produces no output.
pub(crate) struct NativeGuidance {
    path: PathBuf,
    published: RefCell<(i64, String)>,
}
impl NativeGuidance {
    pub fn new(cwd: &Path) -> Result<Self> {
        Ok(Self {
            path: git::admin(cwd)?.join("qiao-guidance.md"),
            published: RefCell::new((0, String::new())),
        })
    }
    pub fn describe(&self, prompt: &mut String) {
        prompt.push_str("\n\nDuring this attempt, check this private file for operator guidance: ");
        prompt.push_str(&self.path.to_string_lossy());
    }
    pub fn refresh(&self, inbox: &Inbox, task: i64, token: &str) -> Result<()> {
        let mut published = self.published.borrow_mut();
        let entries = inbox.operator_sidecar_items(task, token, published.0)?;
        if entries.is_empty() && !published.1.is_empty() {
            return Ok(());
        }
        let mut body = published.1.clone();
        if body.is_empty() {
            body.push_str("# Operator guidance\n");
        }
        for item in &entries {
            body.push_str(&format!("\n## {}\n\n{}\n", item.guidance_id, item.content));
        }
        let mut file = tempfile::NamedTempFile::new_in(
            self.path.parent().context("missing Git admin directory")?,
        )?;
        file.write_all(body.as_bytes())?;
        file.persist(&self.path)?;
        let ids: Vec<_> = entries.iter().map(|i| i.guidance_id).collect();
        inbox.record_operator_delivery(task, token, &ids, false)?;
        *published = (ids.last().copied().unwrap_or(published.0), body);
        Ok(())
    }
}

fn takeover_guard(
    db: &Path,
    inbox: &mut Inbox,
    state: &OperatorAttempt,
    target: &TakeoverTarget,
    force: bool,
) -> Result<File> {
    if let Some(guard) = background::try_task_guard(db, state.task_id)? {
        return Ok(guard);
    }
    ensure!(
        force && state.native && state.status == "claimed",
        "attempt is busy; a local worker still owns this task"
    );
    inbox.request_takeover_stop(state, target, backend::check_native_processes)?;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(guard) = background::try_task_guard(db, state.task_id)? {
            return Ok(guard);
        }
        ensure!(
            Instant::now() < deadline,
            "force-stop requested; the supervisor still owns the attempt"
        );
        thread::sleep(Duration::from_millis(25));
    }
}

fn kill_verified(process: ProcessInstance, group: bool) -> Result<()> {
    use nix::{
        errno::Errno,
        sys::signal::{Signal, kill, killpg},
        unistd::{Pid, getpgid},
    };
    let pid = Pid::from_raw(i32::try_from(process.pid)?);
    ensure!(pid.as_raw() > 1, "invalid native process ID");
    let identity = if group {
        match getpgid(Some(pid)) {
            Ok(pgid) if pgid == pid => {}
            Ok(_) | Err(Errno::ESRCH) => return Ok(()),
            Err(err) => return Err(err.into()),
        }
        process_tree::identify_native(process.pid)?
    } else {
        process_tree::identify_descendant(process.pid)?
    };
    if identity != Some(process) {
        return Ok(());
    }
    let result = if group {
        killpg(pid, Signal::SIGKILL)
    } else {
        kill(pid, Signal::SIGKILL)
    };
    match result {
        Ok(()) | Err(Errno::ESRCH) => Ok(()),
        Err(err) => Err(err.into()),
    }
}

fn stop_orphan(
    lineage: &NativeLineage,
    mut check_processes: impl FnMut(&NativeLineage) -> Result<ProcessCheck>,
) -> Result<ProcessCheck> {
    let mut known = lineage.clone();
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut last_signal_error = None;
    loop {
        let mut check = check_processes(&known).unwrap_or_else(|err| ProcessCheck {
            observed: Vec::new(),
            refusal: Some(format!("cannot verify native process cleanup: {err:#}")),
        });
        let Some(reason) = &mut check.refusal else {
            return Ok(check);
        };
        known
            .descendants
            .extend(check.observed.iter().copied().filter(|p| *p != known.root));
        known.descendants.sort_unstable();
        known.descendants.dedup();
        if Instant::now() >= deadline {
            if let Some(err) = last_signal_error {
                reason.push_str(&format!(" (last signal error: {err:#})"));
            }
            // The core guard remembers these identities if takeover is refused.
            check.observed.extend(known.descendants);
            check.observed.sort_unstable();
            check.observed.dedup();
            return Ok(check);
        }
        // A group number can outlive its leader. In that case each surviving
        // descendant needs an individual identity check and signal.
        let group = check.observed.contains(&known.root);
        let targets = if group {
            std::slice::from_ref(&known.root)
        } else {
            check.observed.as_slice()
        };
        for &target in targets {
            if let Err(err) = kill_verified(target, group) {
                last_signal_error = Some(err);
            }
        }
        thread::sleep(
            Duration::from_millis(25).min(deadline.saturating_duration_since(Instant::now())),
        );
    }
}

pub(crate) fn prior_change(inbox: &Inbox, task: i64, attempt: u32) -> Result<Option<git::Change>> {
    let raw = match inbox.attempt_handoff(task, attempt)? {
        Some(handoff) => Some(handoff),
        None => inbox
            .attempts(task)?
            .into_iter()
            .rev()
            .find(|a| a.status == "completed")
            .map(|a| a.result.context("prior attempt has no Git candidate"))
            .transpose()?,
    };
    raw.map(|s| Ok(serde_json::from_str(&s)?)).transpose()
}

struct Capture {
    project: Project,
    uuid: String,
    db: PathBuf,
    require_owner: bool,
    native_inputs: Vec<git::Change>,
}
impl Capture {
    fn new(inbox: &Inbox, state: &OperatorAttempt) -> Result<Self> {
        let mut native_inputs = Vec::new();
        if state.native {
            native_inputs.extend(prior_change(inbox, state.task_id, state.attempt)?);
            for task in inbox.worktree_inputs(state.task_id)? {
                native_inputs.push(serde_json::from_str(
                    &task.result.context("missing upstream Git candidate")?,
                )?);
            }
        }
        let uuid = inbox.run_uuid()?.context("missing run UUID")?;
        ensure!(
            uuid.len() == 36 && uuid.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-'),
            "invalid run UUID"
        );
        let owns = inbox.owns_run_artifacts()?;
        ensure!(owns != Some(false), "database does not own these worktrees");
        Ok(Self {
            native_inputs,
            project: inbox
                .project()?
                .context("coding requires a pinned Git project")?,
            uuid,
            db: inbox.database_path()?.to_owned(),
            require_owner: owns.unwrap_or(false),
        })
    }
    fn worktree<'a>(&'a self, state: &'a OperatorAttempt) -> Result<(&'a Path, &'a str, PathBuf)> {
        let tree = state
            .worktree
            .as_deref()
            .context("attempt has no preserved worktree")?;
        ensure!(tree.is_dir(), "preserved worktree is missing");
        let admin = git::cleanup_tree(
            &self.project,
            &self.db,
            state.task_id,
            tree,
            self.require_owner,
        )?
        .context("missing worktree registration")?;
        ensure!(
            !admin.join("MERGE_HEAD").try_exists()?
                && git::git_bytes(tree, &["ls-files", "-u", "-z"])?.is_empty(),
            "resolve the unfinished merge before capturing this worktree"
        );
        let base = state.input_base.as_deref().unwrap_or(&self.project.base);
        git::validate_commit(&self.project, base)?;
        let head = git::git(tree, &["rev-parse", "HEAD"])?;
        if state.native {
            // Native Git may have merged the same parents under a different merge OID
            // to the frozen export tree. Verify every real input is still present.
            git::ensure_included(&self.project, &head, &self.native_inputs)?;
        } else {
            git::check_ancestor(tree, base, &head)?;
        }
        Ok((tree, base, admin))
    }
    fn pin(&self, state: &OperatorAttempt, kind: &str, commit: &str) -> Result<()> {
        git::validate_commit(&self.project, commit)?;
        let name = format!(
            "refs/qiao/runs/{}/{kind}/{}/{}-{commit}",
            self.uuid, state.task_id, state.attempt
        );
        git::git(
            self.project.git_root()?,
            &["update-ref", "--no-deref", &name, commit],
        )?;
        Ok(())
    }
    fn handoff(&self, state: &OperatorAttempt, reason: Option<&str>) -> Result<Option<String>> {
        let (tree, base, admin) = self.worktree(state)?;
        // Start from the actual index so staged additions (including explicitly
        // added ignored files) are represented. Never rewrite the original index/HEAD.
        let dir = tempfile::tempdir_in(&admin)?;
        let index = dir.path().join("index");
        fs::copy(admin.join("index"), &index)?;
        let private_git = |args: &[&str]| -> Result<String> {
            let out = git::git_command(tree, args)
                .env("GIT_INDEX_FILE", &index)
                .output()?;
            ensure!(
                out.status.success(),
                "Git handoff capture failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            Ok(String::from_utf8(out.stdout)?.trim_end().to_owned())
        };
        private_git(&["add", "-A", "--", "."])?;
        ensure!(
            private_git(&[
                "diff-files",
                "--name-only",
                "--ignore-submodules=none",
                "--"
            ])?
            .is_empty(),
            "worktree contains changes that Git cannot store in the handoff"
        );
        let tree_oid = private_git(&["write-tree"])?;
        let head = git::git(tree, &["rev-parse", "HEAD"])?;
        let head_tree = git::git(tree, &["rev-parse", "HEAD^{tree}"])?;
        let commit = if tree_oid == head_tree {
            if tree_oid == git::git(tree, &["rev-parse", &format!("{base}^{{tree}}")])? {
                return Ok(None);
            }
            head
        } else {
            // A working edit may undo a partial commit. Keep the commit as a
            // parent even when the visible files once again match the input.
            git::git(
                tree,
                &[
                    "commit-tree",
                    &tree_oid,
                    "-p",
                    &head,
                    "-m",
                    "Preserve Qiao operator handoff",
                ],
            )?
        };
        self.pin(state, "handoffs", &commit)?;
        let diffstat = git::git(
            tree,
            &["diff", "--no-ext-diff", "--stat", base, &commit, "--"],
        )?;
        let summary = format!(
            "Handoff from {} attempt {} at {}. {}",
            state.agent,
            state.attempt,
            commit,
            reason.unwrap_or("Continue the preserved changes.")
        );
        Ok(Some(serde_json::to_string(&git::Change {
            project: self.project.clone(),
            worktree: tree.to_owned(),
            commit,
            summary,
            diffstat,
            check_log: None,
            verification: None,
            artifacts: None,
        })?))
    }
    fn human(&self, state: &OperatorAttempt, summary: &str) -> Result<String> {
        let (tree, base, _) = self.worktree(state)?;
        // Reject an empty final tree before touching the user's staged changes.
        let tracked = git::git_bytes(
            tree,
            &[
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--name-only",
                "-z",
                base,
                "--",
            ],
        )?;
        ensure!(
            !tracked.is_empty()
                || !git::git_bytes(tree, &["ls-files", "--others", "--exclude-standard", "-z"])?
                    .is_empty(),
            "no Git changes against this task's frozen input"
        );
        let change = git::capture_changes(&self.project, tree.to_owned(), summary, Some(base))?;
        self.pin(state, "human-patches", &change.commit)?;
        let mut result = to_value(change)?;
        result["actor"] = json!("human");
        Ok(result.to_string())
    }
}

pub(crate) fn takeover(db: &Path, op: Takeover) -> Result<Value> {
    let mut inbox = backend::existing(db)?;
    let target = TakeoverTarget {
        agent: &op.to,
        model: op.model.as_deref(),
        effort: op.effort.as_deref(),
        reason: op.reason.as_deref(),
    };
    let initial = inbox.operator_attempt(op.task, op.expected_attempt)?;
    inbox.check_takeover_target(op.task, &target)?;
    if let Some(model) = target.model
        && backend::is_local(Some(&inbox), target.agent)?
    {
        qiao_agents::models::ensure_available_with_proxy(
            target.agent,
            model,
            &crate::config::worker_proxy()?,
            &|| Ok(false),
        )?;
    }
    let _guard = takeover_guard(db, &mut inbox, &initial, &target, op.force_stop)?;
    let state = inbox.operator_attempt(op.task, op.expected_attempt)?;
    let capture = if op.preserve_worktree && (state.worktree.is_some() || state.status != "queued")
    {
        Some(Capture::new(&inbox, &state)?)
    } else {
        None
    };
    let inherited = if op.preserve_worktree {
        inbox.attempt_handoff(state.task_id, state.attempt)?
    } else {
        None
    };
    let (task, handoff) = inbox.operator_takeover(
        &state,
        &target,
        |lineage| {
            if op.force_stop && state.native {
                stop_orphan(lineage, backend::check_native_processes)
            } else {
                backend::check_native_processes(lineage)
            }
        },
        || {
            if let Some(capture) = capture
                && let Some(change) = capture.handoff(&state, target.reason)?
            {
                return Ok(Some(change));
            }
            // A second takeover can happen before the new agent has made an edit
            // or even claimed the task. Preserve its already pinned handoff.
            inherited
                .map(|raw| {
                    let mut change: git::Change = serde_json::from_str(&raw)?;
                    if let Some(reason) = target.reason {
                        change.summary =
                            format!("Continue preserved commit {}. {reason}", change.commit);
                    }
                    Ok(serde_json::to_string(&change)?)
                })
                .transpose()
        },
    )?;
    let mut result = to_value(task)?;
    let change = handoff
        .as_deref()
        .map(serde_json::from_str::<git::Change>)
        .transpose()?;
    result["attempt"] = json!(state.attempt + 1);
    result["handoff_commit"] = json!(change.as_ref().map(|c| &c.commit));
    result["handoff_summary"] = json!(change.as_ref().map(|c| &c.summary));
    Ok(result)
}

pub(crate) fn human_patch(db: &Path, op: HumanPatch) -> Result<Value> {
    let summary = op.summary.as_deref().unwrap_or("Human patch");
    ensure!(
        !summary.trim().is_empty() && summary.len() <= 1024 * 1024,
        "invalid human patch summary"
    );
    let mut inbox = backend::existing(db)?;
    let state = inbox.operator_attempt(op.task, op.expected_attempt)?;
    let _guard =
        background::try_task_guard(db, op.task)?.context("a worker still owns this attempt")?;
    let capture = Capture::new(&inbox, &state)?;
    let task = inbox.operator_human_patch(&state, backend::check_native_processes, || {
        capture.human(&state, summary)
    })?;
    let mut result = to_value(&task)?;
    let change: git::Change = serde_json::from_str(
        task.result
            .as_deref()
            .context("missing human patch candidate")?,
    )?;
    result["attempt"] = json!(state.attempt);
    result["commit"] = json!(change.commit);
    result["actor"] = json!("human");
    Ok(result)
}

#[cfg(test)]
mod tests;
