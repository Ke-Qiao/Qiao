use crate::{RunOptions, background, driver_project, git, process_tree, project_for, runner};
use anyhow::{Context, Result, ensure};
use qiao_core::contracts::{RequiredOutput, TaskRole};
use qiao_core::retry::{ModelChoice, NativeLineage, ProcessCheck, ReasoningEffortChoice};
use qiao_core::review::{DeliveryMode, DeliveryOptions, DeliveryReceipt};
use qiao_core::{
    Inbox, Task,
    pipeline::{Pipeline, Project},
};
use std::{collections::BTreeMap, path::Path};

pub(crate) fn resolve_conflict(
    db: &Path,
    id: i64,
    expected: Option<u32>,
    resolver: Option<qiao_core::pipeline::ConflictResolver>,
) -> Result<Task> {
    let task = runner::resolve_conflict(db, id, expected, resolver)?;
    let driver = background::status(db)?;
    if driver.mode.as_deref() == Some("background") && driver.state == "failed" {
        let inbox = Inbox::open_read_only(db)?;
        if inbox
            .inventory_tasks()?
            .1
            .iter()
            .any(|t| t.status == "queued")
            && (runner::has_ready_work(&inbox)? || !inbox.external_ready_attempts()?.is_empty())
        {
            resume(db)?;
        }
    }
    Ok(task)
}

pub fn existing(db: &Path) -> Result<Inbox> {
    ensure!(db.is_file(), "select an existing run database");
    Inbox::open_existing(db)
}

pub fn answer_question(
    db: &Path,
    question_id: i64,
    answers: Vec<qiao_protocol::questions::QuestionAnswer>,
    skipped: bool,
) -> Result<qiao_core::questions::TaskQuestionCard> {
    existing(db)?.answer_question(question_id, answers, skipped)
}

pub fn continue_task(
    db: &Path,
    parent: i64,
    message: &str,
    agent: Option<&str>,
    start_driver: bool,
) -> Result<Task> {
    let mut inbox = existing(db)?;
    let task = inbox.continue_standalone_task(parent, message, agent)?;
    if start_driver && is_local(Some(&inbox), &task.agent)? {
        start_conversation_driver(db).with_context(|| {
            format!("reply task {} was queued; start its driver to run it", task.id)
        })?;
    }
    Ok(task)
}

fn start_conversation_driver(db: &Path) -> Result<background::DriverStatus> {
    if let Some(driver) = background::wake_active(db)? {
        return Ok(driver);
    }
    if background::saved_config(db)?.is_some() {
        return resume(db);
    }
    let options = RunOptions {
        work_dir: Some(db.with_extension("worktrees")),
        ..RunOptions::default()
    };
    start(db, &options).or_else(|error| background::wake_active(db)?.ok_or(error))
}

pub fn select_model(
    db: &Path,
    task: i64,
    expected_attempt: u32,
    model: Option<&str>,
    default_model: bool,
    effort: Option<&str>,
    default_effort: bool,
) -> Result<Task> {
    ensure!(
        model.is_none() || !default_model,
        "select one model or the native default"
    );
    ensure!(
        effort.is_none() || !default_effort,
        "select one reasoning effort or the native default"
    );
    ensure!(
        model.is_some() || default_model || effort.is_some() || default_effort,
        "select a model, a reasoning effort, or a default"
    );
    let mut inbox = existing(db)?;
    let model_choice = model_choice(&inbox, task, model, default_model)?;
    let effort_choice = effort_choice(effort, default_effort)?;
    inbox.select_model_and_effort(task, expected_attempt, model_choice, effort_choice)
}

/// Aggregate local CLI model catalog with models advertised by currently online remote Hub nodes.
pub fn models_catalog(agent: &str) -> Result<qiao_agents::models::ModelCatalog> {
    let remote = qiao::network::state_dir(None, "Hub")
        .ok()
        .and_then(|dir| {
            qiao_core::hub_store::HubStore::inspect_online_models(
                &dir,
                agent,
                qiao::network::now_ms(),
            )
            .ok()
        })
        .unwrap_or_default();
    match qiao_agents::models::catalog_with_proxy(
        agent,
        &crate::config::worker_proxy()?,
        &|| Ok(false),
    ) {
        Ok(mut catalog) => {
            for m in remote {
                if !catalog.models.contains(&m) {
                    catalog.models.push(m);
                }
            }
            Ok(catalog)
        }
        Err(_) if !remote.is_empty() => Ok(qiao_agents::models::ModelCatalog {
            agent: agent.to_owned(),
            source: "remote_hub",
            models: remote,
        }),
        Err(err) => Err(err),
    }
}

pub(crate) fn model_choice<'a>(
    inbox: &Inbox,
    task: i64,
    model: Option<&'a str>,
    default_model: bool,
) -> Result<ModelChoice<'a>> {
    ensure!(
        model.is_none() || !default_model,
        "select one model or the native default"
    );
    Ok(match model {
        Some(model) => {
            let agent = inbox.get(task)?.agent;
            let local_ok = qiao_agents::models::ensure_available_with_proxy(
                &agent,
                model,
                &crate::config::worker_proxy()?,
                &|| Ok(false),
            );
            if let Err(err) = local_ok {
                qiao_agents::models::validate_model_id(model)?;
                let remote_has = qiao::network::state_dir(None, "Hub")
                    .ok()
                    .and_then(|dir| {
                        qiao_core::hub_store::HubStore::inspect_online_models(
                            &dir,
                            &agent,
                            qiao::network::now_ms(),
                        )
                        .ok()
                    })
                    .is_some_and(|list| list.iter().any(|m| m == model));
                if !remote_has {
                    return Err(err);
                }
            }
            ModelChoice::Set(model)
        }
        None if default_model => ModelChoice::Default,
        None => ModelChoice::Inherit,
    })
}

pub(crate) fn effort_choice<'a>(
    effort: Option<&'a str>,
    default_effort: bool,
) -> Result<ReasoningEffortChoice<'a>> {
    ensure!(
        effort.is_none() || !default_effort,
        "select one reasoning effort or the native default"
    );
    Ok(match effort {
        Some(effort) => {
            qiao_agents::models::validate_reasoning_effort(effort)?;
            ReasoningEffortChoice::Set(effort)
        }
        None if default_effort => ReasoningEffortChoice::Default,
        None => ReasoningEffortChoice::Inherit,
    })
}

pub fn retry(
    db: &Path,
    task: i64,
    abandon_claim: bool,
    expected_attempt: Option<u32>,
    model: Option<&str>,
    default_model: bool,
    effort: Option<&str>,
    default_effort: bool,
    feedback: Option<&str>,
) -> Result<Task> {
    let mut inbox = existing(db)?;
    let choice = model_choice(&inbox, task, model, default_model)?;
    let effort = effort_choice(effort, default_effort)?;
    let _guard = if abandon_claim {
        let record = inbox.get(task)?;
        let owns_worktree = if is_local(Some(&inbox), &record.agent)? {
            true
        } else if inbox
            .service_adapter(&record.agent)?
            .is_some_and(|adapter| {
                adapter.transport == qiao_core::contracts::TransportKind::McpStdio
            })
        {
            let contract = inbox.task_contract(task)?;
            contract.required_role == TaskRole::Code
                && contract.required_output == RequiredOutput::GitCandidate
        } else {
            false
        };
        if owns_worktree {
            Some(background::try_task_guard(db, task)?.context(
                "a local worker still owns this task; wait for it to release the attempt",
            )?)
        } else {
            None
        }
    } else {
        None
    };
    inbox.retry_with_feedback(
        task,
        abandon_claim,
        expected_attempt,
        choice,
        effort,
        feedback,
        check_native_processes,
    )
}

pub fn cancel_task(db: &Path, id: i64) -> Result<Task> {
    use std::time::{Duration, Instant};
    let mut inbox = existing(db)?;
    let attempt = inbox.attempt_number(id)?;
    let local = is_local(Some(&inbox), &inbox.get(id)?.agent)?;
    inbox.request_task_cancellation(id, attempt)?;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(_guard) = background::try_task_guard(db, id)? {
            if local && inbox.get(id)?.status == "claimed" {
                let lineage = inbox.native_lineage(id, attempt)?.context(
                    "native claim has no supervisor or recorded process identity to confirm that it stopped",
                )?;
                if let Some(reason) = check_native_processes(&lineage)?.refusal {
                    anyhow::bail!("cannot confirm process cleanup: {reason}");
                }
            }
            return inbox.complete_task_cancellation(id, attempt);
        }
        ensure!(
            Instant::now() < deadline,
            "cancellation requested; the task supervisor is still cleaning up"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

pub(crate) fn check_native_processes(lineage: &NativeLineage) -> Result<ProcessCheck> {
    ensure!(
        process_tree::host_id()? == lineage.host,
        "cannot verify a native attempt launched on another host"
    );
    if process_tree::boot_id()? != lineage.boot {
        return Ok(ProcessCheck {
            observed: Vec::new(),
            refusal: None,
        });
    }
    ensure!(
        process_tree::observer_id()? == lineage.observer,
        "cannot verify this attempt from a different user or process namespace"
    );
    let inspection = process_tree::inspect(lineage.root, &lineage.descendants)?;
    let refusal = if let Some(process) = inspection
        .live
        .iter()
        .find(|p| **p == lineage.root)
        .or(inspection.live.first())
    {
        Some(format!(
            "retry refused: original native process or descendant still alive (PID {}, generation {}); the task retains its claim",
            process.pid, process.generation
        ))
    } else {
        inspection.unresolved.first().map(|p| {
            format!(
                "retry refused: cannot exclude a live descendant (PID {}, generation {}); the task retains its claim",
                p.pid, p.generation
            )
        })
    };
    Ok(ProcessCheck {
        observed: inspection.live,
        refusal,
    })
}

pub(crate) fn is_local(inbox: Option<&Inbox>, agent: &str) -> Result<bool> {
    use qiao_core::contracts::{NATIVE_AGENT_IDS, TransportKind};
    let desktop = qiao_protocol::DESKTOP_AGENT_IDS.contains(&agent);
    if !desktop && !NATIVE_AGENT_IDS.contains(&agent) {
        return Ok(agent == "integrator");
    }
    let adapter = inbox.map(|db| db.service_adapter(agent)).transpose()?.flatten();
    let expected = if desktop { TransportKind::DesktopApp } else { TransportKind::NativeCli };
    Ok(adapter.is_none_or(|a| a.transport == expected))
}

fn has_claimed_worker(db: &Path, inbox: &Inbox, tasks: &[Task]) -> Result<bool> {
    for task in tasks {
        if task.status == "claimed"
            && is_local(Some(inbox), &task.agent)?
            && background::try_task_guard(db, task.id)?.is_none()
        {
            return Ok(true);
        }
    }
    Ok(false)
}

#[derive(Clone, Debug, Default)]
pub struct SubmitCoordOptions<'a> {
    pub disable_coord: bool,
    pub relation_mode: qiao_protocol::coordination::RunRelationMode,
    pub alternative_group: Option<&'a str>,
    pub depends_on_run: Option<&'a str>,
    pub dep_mode: Option<&'a str>,
}

pub fn resolve_parent_dep_for_submit(
    project: &mut Project,
    parent_run_uuid: &str,
    requested_mode: Option<&str>,
) -> Result<(String, Option<String>)> {
    let (_, mut store) = crate::coord::open_store(&project.root)?;
    let parent = store
        .get_run(parent_run_uuid)?
        .with_context(|| format!("unknown --depends-on-run {parent_run_uuid}"))?;
    let _ = crate::coord::sync_run_record_if_present(&mut store, &parent.db_path);
    let parent = store.get_run(parent_run_uuid)?.unwrap_or(parent);

    let use_candidate = match requested_mode {
        Some("candidate_sha") => true,
        Some("after_delivery") => false,
        Some(other) => {
            anyhow::bail!("invalid --dep-mode {other:?}; expected after_delivery|candidate_sha")
        }
        None => parent.run_status != "delivered" && parent.candidate_oid.is_some(),
    };

    if use_candidate {
        let oid = parent
            .candidate_oid
            .clone()
            .context("parent run has no candidate commit yet for candidate_sha stacking")?;
        git::validate_commit(project, &oid)
            .with_context(|| format!("parent candidate commit {oid} is not accessible in repo"))?;
        project.base = oid.clone();
        Ok(("candidate_sha".into(), Some(oid)))
    } else {
        Ok(("after_delivery".into(), None))
    }
}

pub fn submit_with_coord_opts(
    db: &Path,
    mut flow: Pipeline,
    request: &str,
    project: Option<&Path>,
    mut opts: SubmitCoordOptions<'_>,
) -> Result<BTreeMap<String, i64>> {
    if opts.depends_on_run.is_some() {
        ensure!(
            opts.relation_mode != qiao_protocol::coordination::RunRelationMode::Alternative,
            "--depends-on-run cannot be combined with --relation alternative"
        );
        opts.relation_mode = qiao_protocol::coordination::RunRelationMode::Dependent;
    }
    if opts.relation_mode == qiao_protocol::coordination::RunRelationMode::Alternative {
        ensure!(
            opts.alternative_group.is_some_and(|g| !g.trim().is_empty()),
            "alternative relation requires --alternative-group"
        );
    }
    ensure!(
        project.is_some() || !flow.requires_project(),
        "provide a project to pin a Git baseline for coding and integration tasks"
    );
    let mut pinned = project
        .map(|path| git::project_for_run(path, db))
        .transpose()?;
    crate::config::Config::load(pinned.as_ref().map(|p| p.project.root.as_path()))?
        .apply_to(&mut flow);

    let mut parent_dep_record: Option<(String, String, Option<String>)> = None;
    if !opts.disable_coord
        && let Some(parent_uuid) = opts.depends_on_run
    {
        let proj = pinned
            .as_mut()
            .filter(|p| p.project.workspace_kind == qiao_core::pipeline::WorkspaceKind::Git)
            .map(|p| &mut p.project)
            .context("--depends-on-run requires a Git project")?;
        let (mode, oid) = resolve_parent_dep_for_submit(proj, parent_uuid, opts.dep_mode)?;
        parent_dep_record = Some((parent_uuid.to_owned(), mode, oid));
    }

    if !opts.disable_coord
        && flow.coordination_context.is_none()
        && let Some(project) = pinned
            .as_ref()
            .map(|p| &p.project)
            .filter(|p| p.workspace_kind == qiao_core::pipeline::WorkspaceKind::Git)
    {
        let preds: Vec<String> = opts
            .depends_on_run
            .map(|p| vec![p.to_owned()])
            .unwrap_or_default();
        if let Ok(Some(ctx)) =
            crate::coord::brief::planner_coordination_context(&project.root, None, &preds)
        {
            flow.coordination_context = Some(ctx);
        }
    }
    let is_git_project = pinned
        .as_ref()
        .is_some_and(|p| p.project.workspace_kind == qiao_core::pipeline::WorkspaceKind::Git);
    let ids = crate::playbook::submit(db, flow, request, pinned.as_ref().map(|p| &p.project))?;
    if let Some(p) = pinned {
        p.persist();
    }
    if opts.disable_coord {
        Inbox::open(db)?.set_coord_opt_out()?;
    } else if is_git_project {
        if opts.relation_mode != qiao_protocol::coordination::RunRelationMode::Independent
            || opts.alternative_group.is_some()
        {
            Inbox::open(db)?.set_coord_relation(opts.relation_mode, opts.alternative_group)?;
        }
        if let Some((parent_uuid, dep_mode, pinned_oid)) = &parent_dep_record {
            Inbox::open(db)?.set_coord_parent_dep(
                parent_uuid,
                dep_mode,
                pinned_oid.as_deref(),
            )?;
        }
        let _ = crate::coord::register_run_from_db(db, false);
    }
    Ok(ids)
}

pub fn start(db: &Path, options: &RunOptions) -> Result<background::DriverStatus> {
    let mut opts = options.clone();
    let project = driver_project(&existing(db)?, opts.project.as_deref())?;
    opts.apply_config(
        crate::config::Config::load(project.as_ref().map(|p| p.root.as_path()))?,
        db,
    );
    if opts.no_coord {
        existing(db)?.set_coord_opt_out()?;
    }
    let status = launch(db, &opts, false)?;
    if !opts.no_coord && project.is_some() {
        let _ = crate::coord::register_run_from_db(db, false);
    }
    Ok(status)
}

pub fn resume(db: &Path) -> Result<background::DriverStatus> {
    let options = background::saved_config(db)?.context(
        "no saved background configuration for this run; use 'start' with its project, work directory and check",
    )?;
    if let Some(driver) = background::wake_active(db)? {
        return Ok(driver);
    }
    // Another client may have started the driver since the status read.
    launch(db, &options, true).or_else(|error| background::wake_active(db)?.ok_or(error))
}

pub(super) fn launch(
    db: &Path,
    options: &RunOptions,
    resuming: bool,
) -> Result<background::DriverStatus> {
    let inbox = existing(db)?;
    let project = driver_project(&inbox, options.project.as_deref())?;
    let mut opts = options.clone();
    if !resuming && opts.check.is_empty() && opts.checks.is_none() {
        opts.check_mode.get_or_insert_default();
    }
    opts.project = project.as_ref().map(|p| p.root.clone());
    opts.validate()?;
    let snapshot = inbox.snapshot()?;
    if snapshot.status == "failed" {
        if !runner::has_ready_work(&inbox)?
            && !inbox.has_pending_auto_heal()?
            && !inbox.cancelled_branch_has_external_work()?
            && inbox.retry_wakeup_ms()?.is_none()
            && !has_claimed_worker(db, &inbox, &snapshot.tasks)?
        {
            if let Some(task) = snapshot.tasks.iter().find(|t| t.status == "failed") {
                return Err(runner::failed_task(task));
            }
            anyhow::bail!("run has blocked tasks; inspect 'qiao status'");
        }
    } else {
        if snapshot.status == "completed" && !inbox.has_pending_auto_heal()? {
            crate::adversarial_review::require_approval(&inbox)?;
        }
        ensure!(
            matches!(snapshot.status, "pending" | "running") || inbox.has_pending_auto_heal()?,
            "run is not ready to start; inspect its status"
        );
    }
    opts.work_dir = Some(runner::prepare(
        &inbox,
        project.as_ref(),
        opts.work_dir()?,
        &opts.check,
        opts.checks.as_deref(),
        opts.check_mode.unwrap_or_default(),
    )?);
    background::start(db, &opts, resuming)
}

#[derive(serde::Serialize)]
pub struct Review {
    task_id: i64,
    attempt: u32,
    commit: String,
    review_revision: Option<i64>,
    review_gate_passed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    resolution: Option<qiao_core::retry::PendingResolution>,
    #[serde(skip_serializing_if = "Option::is_none")]
    conflict_resolution: Option<qiao_core::merge_conflict::ConflictReview>,
    #[serde(flatten)]
    artifacts: git::ReviewArtifacts,
}

pub fn review_json(db: &Path, id: i64) -> Result<serde_json::Value> {
    let inbox = Inbox::open_read_only(db)?;
    if let Some(failure) = inbox.failed_conflict(id)? {
        let mut result = serde_json::json!({
            "task_id": id, "attempt": failure.attempt, "status": "failed",
            "conflict": failure.conflict, "result": failure.result,
            "commit": null, "review_revision": null
        });
        if let Some(resolution) = inbox.conflict_review(id, failure.attempt)? {
            result["conflict_resolution"] = serde_json::to_value(resolution)?;
        }
        return Ok(result);
    }
    Ok(serde_json::to_value(review(db, id)?)?)
}

pub fn review(db: &Path, id: i64) -> Result<Review> {
    let inbox = Inbox::open_read_only(db)?;
    let (project, record, attempt, review_revision, review_gate_passed) =
        inbox.review_candidate_with_gate(id)?;
    let change = task_change(&record)?;
    let artifacts = git::review_artifacts(&project, &change)?;
    Ok(Review {
        task_id: id,
        attempt,
        commit: change.commit,
        review_revision,
        review_gate_passed,
        resolution: inbox.pending_resolution(id, attempt)?,
        conflict_resolution: inbox.conflict_review(id, attempt)?,
        artifacts,
    })
}

pub(crate) fn task_change(record: &Task) -> Result<git::Change> {
    serde_json::from_str(record.result.as_deref().context("no candidate result")?)
        .context("task has no Git candidate")
}

pub(crate) fn verify_included(
    inbox: &Inbox,
    project: &Project,
    task: i64,
    expect: &str,
) -> Result<()> {
    let workers = inbox
        .coding_ancestors(task)?
        .iter()
        .map(task_change)
        .collect::<Result<Vec<_>>>()?;
    let source = inbox.inclusion_commit(task, expect)?;
    if source == expect {
        return git::ensure_included(project, expect, &workers);
    }
    git::validate_commit(project, expect)?;
    git::ensure_included(&inbox.coding_baseline(project)?, &source, &workers)
}

pub struct ExportedPatch {
    pub base: String,
    pub commit: String,
    pub review_revision: i64,
}

pub fn export_patch(
    db: &Path,
    task: i64,
    writer: &mut impl std::io::Write,
) -> Result<ExportedPatch> {
    let inbox = Inbox::open_read_only(db)?;
    let (project, record, _, revision) = inbox.review_candidate_with_revision(task)?;
    let review_revision = revision.context("select the active tested integration candidate")?;
    let change = task_change(&record)?;
    verify_included(&inbox, &project, task, &change.commit)?;
    git::export_patch(&project, &change, writer)?;
    Ok(ExportedPatch {
        base: project.base,
        commit: change.commit,
        review_revision,
    })
}

pub fn revise(
    db: &Path,
    id: i64,
    attempt: u32,
    feedback: &str,
    model: Option<&str>,
    default_model: bool,
    effort: Option<&str>,
    default_effort: bool,
) -> Result<Task> {
    let mut inbox = existing(db)?;
    let choice = model_choice(&inbox, id, model, default_model)?;
    let effort = effort_choice(effort, default_effort)?;
    inbox.revise_git_candidate(id, attempt, feedback, choice, effort, |pinned, commit| {
        ensure!(
            git::matches_project(pinned, &pinned.root)?,
            "project checkout moved"
        );
        git::validate_commit(pinned, commit)
    })
}

#[derive(serde::Serialize)]
pub struct Approved<'a> {
    approved: &'a str,
    review_revision: i64,
    #[serde(flatten)]
    pub delivery: Option<DeliveryReceipt>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cleanup: Option<crate::gc::Report>,
}

pub fn approval_mode(db: &Path, supplied: Option<DeliveryMode>) -> Result<DeliveryMode> {
    if let Some(mode) = supplied {
        return Ok(mode);
    }
    let folder = Inbox::open_read_only(db)?
        .project()?
        .is_some_and(|p| p.workspace_kind == qiao_core::pipeline::WorkspaceKind::Folder);
    Ok(if folder {
        DeliveryMode::Apply
    } else {
        DeliveryMode::FfOnly
    })
}

pub fn approve_and_cleanup<'a>(
    db: &Path,
    path: &Path,
    id: i64,
    expect: &'a str,
    review_revision: i64,
    options: DeliveryOptions,
    cleanup: Option<bool>,
) -> Result<Approved<'a>> {
    let cleanup = match cleanup {
        Some(flag) => flag,
        None => crate::config::Config::load(Some(&git::workspace_root(path)?))?
            .cleanup_on_approve
            .unwrap_or(false),
    };
    let mut result = approve(db, path, id, expect, review_revision, options)?;
    if cleanup {
        result.cleanup = Some(crate::gc::clean(db, &Default::default())?);
    }
    Ok(result)
}

pub fn approve<'a>(
    db: &Path,
    path: &Path,
    id: i64,
    expect: &'a str,
    review_revision: i64,
    options: DeliveryOptions,
) -> Result<Approved<'a>> {
    let approved = approve_skip_coord_hook(db, path, id, expect, review_revision, options)?;
    let _ = crate::coord::register_run_from_db(db, false);
    Ok(approved)
}

pub(crate) fn approve_skip_coord_hook<'a>(
    db: &Path,
    path: &Path,
    id: i64,
    expect: &'a str,
    review_revision: i64,
    mut options: DeliveryOptions,
) -> Result<Approved<'a>> {
    let mut inbox = existing(db)?;
    let project = project_for(&inbox, path)?;
    if options.mode == DeliveryMode::Branch && options.target_branch.is_none() {
        options.target_branch = Some(inbox.default_delivery_branch()?);
    }
    let folder = project.workspace_kind == qiao_core::pipeline::WorkspaceKind::Folder;
    if folder {
        git::folder::validate_options(&options)?;
    } else {
        git::validate_delivery_options(&project.root, &options)?;
    }
    let delivery = inbox.approve_with_delivery(
        id,
        expect,
        review_revision,
        &options,
        |record| {
            let change = task_change(record)?;
            if folder {
                git::tested_candidate(&project, &change, expect)?;
                git::folder::prepare(&project, db, expect, &options).map(Some)
            } else {
                git::prepare_delivery(&project, &change, expect, &options)
            }
        },
        |record, receipt, recovering| {
            verify_included(&Inbox::open_read_only(db)?, &project, id, expect)?;
            if folder {
                git::tested_candidate(&project, &task_change(record)?, expect)?;
                return git::folder::deliver(
                    &project,
                    db,
                    expect,
                    receipt.context("missing folder receipt")?,
                    recovering,
                );
            }
            git::deliver(
                &project,
                &task_change(record)?,
                expect,
                &options,
                receipt,
                recovering,
            )
        },
    )?;
    Ok(Approved {
        approved: expect,
        cleanup: None,
        review_revision,
        delivery,
    })
}

#[cfg(test)]
mod approval_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use qiao_core::retry::ProcessInstance;

    #[test]
    fn proves_a_previous_boot_only_on_the_original_host() -> Result<()> {
        let mut launch = NativeLineage {
            host: "different-host".into(),
            boot: "previous-boot".into(),
            observer: "different-observer".into(),
            root: ProcessInstance {
                pid: 1,
                generation: 1,
            },
            descendants: vec![],
        };
        assert!(check_native_processes(&launch).is_err());
        launch.host = process_tree::host_id()?;
        assert!(check_native_processes(&launch)?.refusal.is_none());
        launch.boot = process_tree::boot_id()?;
        assert!(check_native_processes(&launch).is_err());
        Ok(())
    }
}
