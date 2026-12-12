//! Versioned local IPC for trusted desktop clients. A connection is bound to
//! one run by the spawning process. Dropping the pipe does not stop a driver.
use crate::{RunOptions, backend, background, check_log, inventory, setup};
use anyhow::{Context, Result, ensure};
use qiao_core::{
    Inbox,
    pipeline::{Dispatch, Pipeline},
    review::{DeliveryMode, DeliveryOptions},
};
use serde::Deserialize;
use serde_json::{Value, json, to_value};
use std::io::{self, BufRead, Read, Write};
use std::path::{Path, PathBuf};

const FRAME_MAX: usize = 2 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    v: u32,
    id: u64,
    request: Value,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Operation {
    ReviewVerdicts,
    HealStatus,
    ContextCapsule,
    PlaybookRead {
        project: PathBuf,
    },
    PlaybookDistill {
        project: PathBuf,
        library: PathBuf,
        #[serde(default)]
        write: bool,
    },
    Timeline,
    Analytics {
        project: PathBuf,
        library: PathBuf,
    },
    ExportBundle {
        out: PathBuf,
    },
    InspectBundle {
        #[serde(alias = "path")]
        file: PathBuf,
    },
    SnapshotTree { auth: qiao_core::snapshot_read::SnapshotReadAuth, snapshot_id: i64 },
    SnapshotReadFile { auth: qiao_core::snapshot_read::SnapshotReadAuth, snapshot_id: i64, path: String, start_line: usize, end_line: usize },
    SnapshotSearch { auth: qiao_core::snapshot_read::SnapshotReadAuth, snapshot_id: i64, query: String, path_prefix: Option<String>, max_matches: usize },
    SnapshotReadArtifact { auth: qiao_core::snapshot_read::SnapshotReadAuth, snapshot_id: i64, target_task_id: i64, target_attempt: u32, kind: qiao_core::snapshot_read::ArtifactKind, offset: usize, limit: usize },
    PollServiceEvents { service_token: String, after_seq: Option<i64>, limit: usize },
    AckServiceEvents { service_token: String, acked_seq: i64 },
    PostFollowUp { service_token: String, request_id: String, task_id: Option<i64>, severity: String, summary: String, external_ref: Option<String> },
    FollowUps { after_id: i64, limit: usize },
    HubRoute {
        task: i64,
        state_dir: Option<PathBuf>,
    },
    HubNodes { state_dir: Option<PathBuf> },
    HubStatus {
        state_dir: Option<PathBuf>,
    },
    HubStart {
        state_dir: Option<PathBuf>,
        bind: Option<String>,
        #[serde(default)]
        advertise_mdns: bool,
        #[serde(default)]
        relay: Option<String>,
    },
    HubStop {
        state_dir: Option<PathBuf>,
    },
    HubEnroll {
        state_dir: Option<PathBuf>,
        ttl_secs: Option<u32>,
        host: Option<String>,
        port: Option<u16>,
    },
    HubScan {
        state_dir: Option<PathBuf>,
        #[serde(default)]
        timeout_ms: Option<u64>,
        #[serde(default)]
        discovery_port: Option<u16>,
    },
    HubConnectLan {
        state_dir: Option<PathBuf>,
        ip: String,
        offer_port: u16,
        #[serde(default)]
        device_id: Option<String>,
        #[serde(default)]
        hub_host: Option<String>,
    },
    HubConnectAssist {
        state_dir: Option<PathBuf>,
        assist_code: String,
        #[serde(default)]
        passcode: Option<String>,
        #[serde(default)]
        relay: Option<String>,
    },
    Recipes { project: Option<PathBuf> },
    Doctor,
    Inventory,
    AgentEnvironment {
        #[serde(default)]
        library: Option<PathBuf>,
        #[serde(default)]
        check_auth: bool,
    },
    SetupHost {
        host: setup::Host,
        #[serde(default)]
        library: Option<PathBuf>,
        #[serde(default)]
        agent: Option<String>,
        #[serde(default)]
        write: bool,
        #[serde(default)]
        dry_run: bool,
    },
    RemoveHostSetup {
        host: setup::Host,
        #[serde(default)]
        library: Option<PathBuf>,
    },
    ProjectRuns {
        project: Option<PathBuf>,
        library: Option<PathBuf>,
    },
    Models {
        agent: String,
    },
    ModelPolicy,
    SetModelPolicy {
        require_choice: bool,
    },
    SelectModel {
        task: i64,
        expected_attempt: u32,
        #[serde(default)]
        model: Option<String>,
        #[serde(default)]
        default_model: bool,
        #[serde(default)]
        reasoning_effort: Option<String>,
        #[serde(default)]
        default_effort: bool,
    },
    Validate {
        pipeline: Pipeline,
    },
    Submit {
        pipeline: Pipeline,
        request: String,
        project: Option<PathBuf>,
        context_capsule: Option<qiao_core::capsule::ContextCapsule>,
        #[serde(default)]
        disable_playbook: bool,
        #[serde(default)]
        disable_coordination: bool,
        #[serde(default)]
        relation_mode: qiao_protocol::coordination::RunRelationMode,
        #[serde(default)]
        alternative_group: Option<String>,
        #[serde(default)]
        depends_on_run: Option<String>,
        #[serde(default)]
        dep_mode: Option<String>,
    },
    SubmitAuto {
        planner: Option<String>,
        request: String,
        project: Option<PathBuf>,
        dispatch: Option<Dispatch>,
        context_capsule: Option<qiao_core::capsule::ContextCapsule>,
        #[serde(default)]
        disable_playbook: bool,
        #[serde(default)]
        disable_coordination: bool,
        #[serde(default)]
        relation_mode: qiao_protocol::coordination::RunRelationMode,
        #[serde(default)]
        alternative_group: Option<String>,
        #[serde(default)]
        depends_on_run: Option<String>,
        #[serde(default)]
        dep_mode: Option<String>,
    },
    Enqueue {
        agent: String,
        instruction: String,
    },
    ContinueTask {
        task: i64,
        message: String,
        #[serde(default)]
        agent: Option<String>,
        #[serde(default = "default_true")]
        start_driver: bool,
    },
    Snapshot,
    Questions {
        #[serde(default)]
        task: Option<i64>,
    },
    AnswerQuestion {
        question_id: i64,
        #[serde(default)]
        answers: Vec<qiao_protocol::questions::QuestionAnswer>,
        #[serde(default)]
        skipped: bool,
    },
    Status {
        #[serde(alias = "id")]
        task: Option<i64>,
    },
    PipelineTemplate,
    Readiness,
    DispatchPlan {
        task: i64,
    },
    Sessions,
    Events {
        after: i64,
        limit: usize,
    },
    Driver,
    Stop,
    Templates,
    #[serde(alias = "gc")]
    Cleanup(crate::gc::Options),
    Start(RunOptions),
    Resume {},
    RunConfig {},
    Cancel,
    Attempts {
        task: i64,
    },
    Activity {
        task: i64,
        attempt: u32,
        #[serde(default)]
        after: i64,
        limit: Option<usize>,
    },
    Usage,
    CheckLog {
        task: i64,
        attempt: u32,
        #[serde(default)]
        offset: u64,
        limit: Option<usize>,
    },
    Collisions,
    Steer(crate::steering::Steer),
    Takeover(crate::steering::Takeover),
    HumanPatch(crate::steering::HumanPatch),
    Guidance {
        task: i64,
        #[serde(alias = "content")]
        text: Option<String>,
    },
    CancelTask {
        task: i64,
    },
    ConflictInfo {
        task: i64,
    },
    ContractLocks,
    ResolveConflict {
        task: i64,
        agent: String,
        model: Option<String>,
        #[serde(alias = "effort")]
        reasoning_effort: Option<String>,
        expected_attempt: Option<u32>,
    },
    ContinueIntegration {
        task: i64,
        expected_attempt: Option<u32>,
    },
    Reclaim {
        task: i64,
        #[serde(default)]
        keep_worktree: bool,
        #[serde(default)]
        expected_attempt: Option<u32>,
    },
    Retry {
        task: i64,
        #[serde(default)]
        feedback: Option<String>,
        #[serde(default)]
        abandon_claim: bool,
        expected_attempt: Option<u32>,
        #[serde(default)]
        model: Option<String>,
        #[serde(default)]
        default_model: bool,
        #[serde(default)]
        reasoning_effort: Option<String>,
        #[serde(default)]
        default_effort: bool,
    },
    DiffAttribution {
        task: i64,
    },
    ReviseComments {
        integration_task: i64,
        comments: Vec<crate::diff_attribution::Comment>,
        model: Option<String>,
        reasoning_effort: Option<String>,
    },
    PreviewArtifacts {
        task: i64,
        attempt: Option<u32>,
    },
    DeliveryStatus(crate::delivery_ext::Target),
    RebaseVerify(crate::delivery_ext::Rebase),
    PrDraft(crate::delivery_ext::Draft),
    #[serde(alias = "deliver_pr")]
    CreatePr(crate::delivery_ext::Create),
    Review {
        task: i64,
    },
    ExportPatch {
        task: i64,
    },
    Revise {
        task: i64,
        expected_attempt: u32,
        feedback: String,
        #[serde(default)]
        model: Option<String>,
        #[serde(default)]
        default_model: bool,
        #[serde(default)]
        reasoning_effort: Option<String>,
        #[serde(default)]
        default_effort: bool,
    },
    Approve {
        project: PathBuf,
        task: i64,
        expect: String,
        review_revision: i64,
        mode: Option<DeliveryMode>,
        target_dir: Option<PathBuf>,
        target_branch: Option<String>,
        message: Option<String>,
        cleanup: Option<bool>,
    },
    CoordBrief {
        project: PathBuf,
    },
    CoordStatus {
        project: PathBuf,
    },
    CoordCollisions {
        project: PathBuf,
        #[serde(default)]
        run_uuid: Option<String>,
    },
    CoordPreview {
        project: PathBuf,
        #[serde(default)]
        runs: Option<Vec<String>>,
        #[serde(default)]
        target_ref: Option<String>,
        #[serde(default)]
        verify: bool,
        #[serde(default)]
        check: Vec<String>,
        #[serde(default)]
        force: bool,
    },
    CoordQueue {
        project: PathBuf,
        #[serde(default)]
        target_ref: Option<String>,
        #[serde(default)]
        include_terminal: bool,
    },
    CoordEnqueue {
        #[serde(default)]
        project: Option<PathBuf>,
        task: i64,
        expect: String,
        review_revision: i64,
        #[serde(default)]
        mode: Option<DeliveryMode>,
        #[serde(default)]
        target_branch: Option<String>,
        #[serde(default)]
        message: Option<String>,
        #[serde(default)]
        approval_policy: Option<qiao_protocol::coordination::ApprovalPolicy>,
        #[serde(default)]
        no_daemon: bool,
    },
    CoordReorder {
        project: PathBuf,
        target_ref: String,
        order: Vec<i64>,
    },
    CoordReapprove {
        project: PathBuf,
        entry: i64,
        attempt: u32,
        expect: String,
        #[serde(default)]
        no_daemon: bool,
    },
    CoordResolve {
        project: PathBuf,
        entry: i64,
        #[serde(default)]
        agent: Option<String>,
        #[serde(default)]
        model: Option<String>,
        #[serde(default, alias = "effort")]
        reasoning_effort: Option<String>,
    },
    CoordPause {
        project: PathBuf,
        entry: i64,
        paused: bool,
    },
    CoordCancelDelivery {
        project: PathBuf,
        entry: i64,
    },
    CoordMarkOverlap {
        project: PathBuf,
        collision: String,
        #[serde(default = "default_true")]
        intentional: bool,
    },
    CoordExpandScope {
        task: i64,
        #[serde(default)]
        paths: Vec<String>,
        #[serde(default)]
        allow_all: bool,
    },
    CoordRefreshDep {
        project: PathBuf,
        child_run_uuid: String,
        parent_run_uuid: String,
        #[serde(default)]
        oid: Option<String>,
    },
    CoordNegotiate {
        project: PathBuf,
    },
    CoordRequests {
        project: PathBuf,
        #[serde(default)]
        run_uuid: Option<String>,
        #[serde(default)]
        active_only: bool,
    },
    CoordRespond {
        project: PathBuf,
        request_id: String,
        decision: String,
        #[serde(default)]
        revised_write_paths: Vec<String>,
        #[serde(default)]
        reason: Option<String>,
    },
    CoordLeases {
        project: PathBuf,
        #[serde(default)]
        include_free: bool,
    },
    CoordLeaseAcquire {
        project: PathBuf,
        resource_key: String,
        run_uuid: String,
        #[serde(default)]
        task_id: Option<i64>,
        #[serde(default)]
        attempt: Option<u32>,
        #[serde(default)]
        ttl_ms: Option<i64>,
        #[serde(default)]
        associated_globs: Vec<String>,
    },
    CoordLeaseRenew {
        project: PathBuf,
        resource_key: String,
        run_uuid: String,
        fence_token: i64,
        #[serde(default)]
        ttl_ms: Option<i64>,
    },
    CoordLeaseRelease {
        project: PathBuf,
        resource_key: String,
        #[serde(default)]
        run_uuid: Option<String>,
        #[serde(default)]
        fence_token: Option<i64>,
        #[serde(default)]
        unlanded: bool,
    },
    CoordSemanticReview {
        project: PathBuf,
        #[serde(default)]
        runs: Option<Vec<String>>,
        #[serde(default)]
        target_ref: Option<String>,
        #[serde(default)]
        agent: Option<String>,
    },
    CoordEvents {
        project: PathBuf,
        #[serde(default)]
        after: i64,
        #[serde(default)]
        limit: Option<usize>,
    },
    CoordTick {
        project: PathBuf,
        #[serde(default)]
        no_start: bool,
    },
    CoordEnsure {
        project: PathBuf,
    },
    CoordStop {
        project: PathBuf,
    },
    TicketSubmit(crate::coord::tickets::SubmitTicketRequest),
    TicketList {
        project: PathBuf,
        #[serde(default)]
        include_terminal: bool,
    },
    TicketShow {
        project: PathBuf,
        ticket_id: i64,
    },
    TicketResolve {
        project: PathBuf,
        ticket_id: i64,
        action: qiao_protocol::coordination::TicketResolveAction,
        #[serde(default)]
        after: Option<String>,
        #[serde(default)]
        dep_reason: qiao_protocol::coordination::TicketDepReason,
        #[serde(default)]
        wake_on: qiao_protocol::coordination::TicketWakeStage,
        #[serde(default)]
        into: Option<i64>,
        #[serde(default)]
        no_start: bool,
    },
    TicketCancel {
        project: PathBuf,
        ticket_id: i64,
    },
}

fn default_true() -> bool {
    true
}

pub(super) fn dispatch(db: &Path, op: Operation) -> Result<Value> {
    Ok(match op {
        Operation::Questions { task } => to_value(Inbox::open_read_only(db)?.list_questions(task)?)?,
        Operation::AnswerQuestion { question_id, answers, skipped } => {
            to_value(backend::answer_question(db, question_id, answers, skipped)?)?
        }
        Operation::ContextCapsule => to_value(Inbox::open_read_only(db)?.context_capsule()?)?,
        Operation::PlaybookRead { project } => to_value(crate::playbook::show(&project)?)?,
        Operation::PlaybookDistill {
            project,
            library,
            write,
        } => to_value(crate::playbook::distill(&project, &library, write)?)?,
        Operation::Timeline => to_value(crate::analytics::timeline(db)?)?,
        Operation::Analytics { project, library } => {
            to_value(crate::analytics::project(&project, &library)?)?
        }
        Operation::ExportBundle { out } => to_value(crate::qiaorun::export(db, &out)?)?,
        Operation::InspectBundle { file } => to_value(crate::qiaorun::inspect(&file)?)?,
        Operation::SnapshotTree{auth,snapshot_id}=>to_value(Inbox::open_read_only(db)?.snapshot_tree(&auth,snapshot_id)?)?,
        Operation::SnapshotReadFile{auth,snapshot_id,path,start_line,end_line}=>to_value(Inbox::open_read_only(db)?.snapshot_read_file(&auth,snapshot_id,&path,start_line,end_line)?)?,
        Operation::SnapshotSearch{auth,snapshot_id,query,path_prefix,max_matches}=>to_value(Inbox::open_read_only(db)?.snapshot_search(&auth,snapshot_id,&query,path_prefix.as_deref(),max_matches)?)?,
        Operation::SnapshotReadArtifact{auth,snapshot_id,target_task_id,target_attempt,kind,offset,limit}=>to_value(Inbox::open_read_only(db)?.snapshot_read_artifact(&auth,snapshot_id,target_task_id,target_attempt,kind,offset,limit)?)?,
        Operation::PollServiceEvents{service_token,after_seq,limit}=>to_value(Inbox::open_read_only(db)?.poll_service_events(&service_token,after_seq,limit)?)?,
        Operation::AckServiceEvents{service_token,acked_seq}=>to_value(backend::existing(db)?.ack_service_events(&service_token,acked_seq)?)?,
        Operation::PostFollowUp{service_token,request_id,task_id,severity,summary,external_ref}=>to_value(backend::existing(db)?.post_follow_up(&service_token,&request_id,task_id,&severity,&summary,external_ref.as_deref())?)?,
        Operation::FollowUps{after_id,limit}=>to_value(Inbox::open_read_only(db)?.list_follow_ups(after_id,limit)?)?,
        Operation::HubRoute { task, state_dir } => qiao::hub::route(db, state_dir.as_deref(), task)?,
        Operation::HubNodes { state_dir } => qiao::hub::nodes(state_dir.as_deref())?,
        Operation::HubStatus { state_dir } => qiao::hub::status(state_dir.as_deref())?,
        Operation::HubStart {
            state_dir,
            bind,
            advertise_mdns,
            relay,
        } => {
            let bind_addr: std::net::SocketAddr = bind
                .as_deref()
                .unwrap_or("0.0.0.0:7443")
                .parse()
                .context("invalid Hub bind address")?;
            qiao::hub::start_background(
                state_dir.as_deref(),
                bind_addr,
                advertise_mdns,
                relay.as_deref(),
            )?
        }
        Operation::HubStop { state_dir } => qiao::hub::stop_background(state_dir.as_deref())?,
        Operation::HubEnroll { state_dir, ttl_secs, host, port } => qiao::hub::enroll(
            state_dir.as_deref(),
            ttl_secs.unwrap_or(qiao::hub::DEFAULT_TTL),
            host.as_deref().unwrap_or("127.0.0.1"),
            port,
        )?,
        Operation::HubScan {
            state_dir,
            timeout_ms,
            discovery_port,
        } => {
            let port = discovery_port
                .or_else(|| {
                    std::env::var("QIAO_LAN_DISCOVERY_PORT")
                        .ok()
                        .and_then(|s| s.parse().ok())
                })
                .unwrap_or(qiao_protocol::discovery::LAN_DISCOVERY_PORT);
            qiao::hub::scan(state_dir.as_deref(), timeout_ms.unwrap_or(2000), port)?
        }
        Operation::HubConnectLan {
            state_dir,
            ip,
            offer_port,
            device_id,
            hub_host,
        } => qiao::hub::connect_lan(
            state_dir.as_deref(),
            &ip,
            offer_port,
            device_id.as_deref(),
            hub_host.as_deref(),
        )?,
        Operation::HubConnectAssist {
            state_dir,
            assist_code,
            passcode,
            relay,
        } => qiao::hub::connect_assist(
            state_dir.as_deref(),
            &assist_code,
            passcode.as_deref(),
            relay.as_deref(),
        )?,
        Operation::Recipes { project } => qiao::recipes::list(project.as_deref())?,
        Operation::Doctor => to_value(qiao_agents::discover())?,
        Operation::Inventory => to_value(inventory::inspect(db)?)?,
        Operation::AgentEnvironment {
            library,
            check_auth,
        } => inventory::agent_environment(Some(db), library.as_deref(), check_auth)?,
        Operation::SetupHost {
            host,
            library,
            agent,
            write,
            dry_run,
        } => {
            ensure!(!(write && dry_run), "write and dry_run are mutually exclusive");
            setup::run(
                host,
                crate::library_or_default(library)?,
                agent,
                write,
                dry_run,
            )?
        }
        Operation::RemoveHostSetup { host, library } => {
            setup::remove(host, &crate::library_or_default(library)?)?
        }
        Operation::ProjectRuns { project, library } => {
            let library = crate::project_library(project.as_deref(), library)?;
            to_value(crate::project_runs::list(project.as_deref(), &library)?)?
        }
        Operation::Models { agent } => to_value(backend::models_catalog(&agent)?)?,
        Operation::ModelPolicy => to_value(Inbox::open_read_only(db)?.model_policy()?)?,
        Operation::SetModelPolicy { require_choice } => {
            let mut inbox = backend::existing(db)?;
            inbox.set_model_policy(require_choice)?;
            to_value(inbox.model_policy()?)?
        }
        Operation::SelectModel {
            task,
            expected_attempt,
            model,
            default_model,
            reasoning_effort,
            default_effort,
        } => to_value(backend::select_model(
            db,
            task,
            expected_attempt,
            model.as_deref(),
            default_model,
            reasoning_effort.as_deref(),
            default_effort,
        )?)?,
        Operation::Validate { pipeline } => {
            pipeline.validate()?;
            json!({"valid": true})
        }
        Operation::Submit {
            mut pipeline,
            request,
            project,
            context_capsule,
            disable_playbook,
            disable_coordination,
            relation_mode,
            alternative_group,
            depends_on_run,
            dep_mode,
        } => {
            pipeline.set_handoff(context_capsule, disable_playbook)?;
            to_value(backend::submit_with_coord_opts(
                db,
                pipeline,
                &request,
                project.as_deref(),
                backend::SubmitCoordOptions {
                    disable_coord: disable_coordination,
                    relation_mode,
                    alternative_group: alternative_group.as_deref(),
                    depends_on_run: depends_on_run.as_deref(),
                    dep_mode: dep_mode.as_deref(),
                },
            )?)?
        }
        Operation::SubmitAuto {
            planner,
            request,
            project,
            dispatch,
            context_capsule,
            disable_playbook,
            disable_coordination,
            relation_mode,
            alternative_group,
            depends_on_run,
            dep_mode,
        } => {
            let mut pipeline = crate::templates::auto_with_planner(project.is_some(), planner.as_deref())?;
            if let Some(dispatch) = dispatch {
                let limits = pipeline
                    .nodes
                    .iter_mut()
                    .find_map(|node| node.dispatch.as_mut())
                    .context("automatic dispatch settings require a project")?;
                *limits = dispatch;
            }
            pipeline.set_handoff(context_capsule, disable_playbook)?;
            to_value(backend::submit_with_coord_opts(
                db,
                pipeline,
                &request,
                project.as_deref(),
                backend::SubmitCoordOptions {
                    disable_coord: disable_coordination,
                    relation_mode,
                    alternative_group: alternative_group.as_deref(),
                    depends_on_run: depends_on_run.as_deref(),
                    dep_mode: dep_mode.as_deref(),
                },
            )?)?
        }
        Operation::Enqueue { agent, instruction } => {
            to_value(Inbox::open(db)?.enqueue(&agent, &instruction)?)?
        }
        Operation::ContinueTask { task, message, agent, start_driver } => {
            to_value(backend::continue_task(db, task, &message, agent.as_deref(), start_driver)?)?
        }
        Operation::Snapshot => to_value(Inbox::open_read_only(db)?.snapshot()?)?,
        Operation::ReviewVerdicts => to_value(Inbox::open_read_only(db)?.review_verdicts()?)?,
        Operation::HealStatus => to_value(Inbox::open_read_only(db)?.heal_status()?)?,
        Operation::Status { task } => {
            let inbox = Inbox::open_read_only(db)?;
            match task {
                Some(id) => to_value(inbox.get(id)?)?,
                None => to_value(inbox.list()?)?,
            }
        }
        Operation::PipelineTemplate => to_value(Inbox::open_read_only(db)?.pipeline_template()?)?,
        Operation::Readiness => to_value(Inbox::open_read_only(db)?.readiness()?)?,
        Operation::DispatchPlan { task } => to_value(Inbox::open_read_only(db)?.dispatch_plan(task)?)?,
        Operation::Sessions => to_value(qiao_mcp::sessions::list(db)?)?,
        Operation::Events { after, limit } => {
            let events = Inbox::open_read_only(db)?.events(after, limit)?;
            json!({"next_cursor": events.last().map_or(after, |event| event.seq), "events": events})
        }
        Operation::Cleanup(opts) => to_value(crate::gc::clean(db, &opts)?)?,
        Operation::Templates => to_value(crate::templates::list()?)?,
        Operation::Stop => to_value(background::stop(db)?)?,
        Operation::Driver => to_value(background::status(db)?)?,
        Operation::Start(options) => to_value(backend::start(db, &options)?)?,
        Operation::Resume {} => to_value(backend::resume(db)?)?,
        Operation::RunConfig {} => to_value(background::saved_config(db)?)?,
        Operation::Cancel => {
            let changed = backend::existing(db)?.cancel_run()?;
            let _ = crate::coord::register_run_from_db(db, false);
            json!({"changed": changed})
        }
        Operation::Attempts { task } => to_value(Inbox::open_read_only(db)?.attempts(task)?)?,
        Operation::Activity {
            task,
            attempt,
            after,
            limit,
        } => to_value(Inbox::open_read_only(db)?.activity(
            task,
            attempt,
            after,
            limit.unwrap_or(100),
        )?)?,
        Operation::Usage => to_value(Inbox::open_read_only(db)?.usage()?)?,
        Operation::CheckLog {
            task,
            attempt,
            offset,
            limit,
        } => to_value(check_log::read(
            db,
            task,
            attempt,
            offset,
            limit.unwrap_or(4096),
        )?)?,
        Operation::Collisions => to_value(crate::collisions::report(db)?)?,
        Operation::Steer(op) => crate::steering::steer(db, op)?,
        Operation::Takeover(op) => crate::steering::takeover(db, op)?,
        Operation::HumanPatch(op) => crate::steering::human_patch(db, op)?,
        Operation::Guidance { task, text } => crate::steering::guidance(db, task, text)?,
        Operation::CancelTask { task } => to_value(backend::cancel_task(db, task)?)?,
        Operation::ConflictInfo { task } => {
            to_value(Inbox::open_read_only(db)?.conflict_info(task)?)?
        }
        Operation::ContractLocks => to_value(Inbox::open_read_only(db)?.contract_locks()?)?,
        Operation::ResolveConflict {
            task,
            agent,
            model,
            reasoning_effort,
            expected_attempt,
        } => to_value(backend::resolve_conflict(
            db,
            task,
            expected_attempt,
            Some(qiao_core::pipeline::ConflictResolver {
                agent,
                max_attempts: None,
                model,
                reasoning_effort,
            }),
        )?)?,
        Operation::ContinueIntegration {
            task,
            expected_attempt,
        } => to_value(backend::resolve_conflict(db, task, expected_attempt, None)?)?,
        Operation::Reclaim {
            task,
            keep_worktree,
            expected_attempt,
        } => crate::coding_host::reclaim(db, task, keep_worktree, expected_attempt)?,
        Operation::Retry {
            task,
            feedback,
            abandon_claim,
            expected_attempt,
            model,
            default_model,
            reasoning_effort,
            default_effort,
        } => to_value(backend::retry(
            db,
            task,
            abandon_claim,
            expected_attempt,
            model.as_deref(),
            default_model,
            reasoning_effort.as_deref(),
            default_effort,
            feedback.as_deref(),
        )?)?,
        Operation::DiffAttribution { task } => to_value(crate::diff_attribution::read(db, task)?)?,
        Operation::ReviseComments {
            integration_task,
            comments,
            model,
            reasoning_effort,
        } => crate::diff_attribution::revise(
            db,
            integration_task,
            &comments,
            model.as_deref(),
            reasoning_effort.as_deref(),
        )?,
        Operation::PreviewArtifacts { task, attempt } => {
            crate::visual_gate::preview(db, task, attempt)?
        }
        Operation::DeliveryStatus(args) => crate::delivery_ext::status(db, &args)?,
        Operation::RebaseVerify(args) => crate::delivery_ext::rebase(db, &args)?,
        Operation::PrDraft(args) => crate::delivery_ext::draft(db, &args)?,
        Operation::CreatePr(args) => crate::delivery_ext::create(db, &args)?,
        Operation::Review { task } => backend::review_json(db, task)?,
        Operation::ExportPatch { task } => {
            let mut bytes = Vec::new();
            let export = backend::export_patch(db, task, &mut bytes)?;
            let mut result = json!({
                "task_id": task,
                "base": export.base,
                "commit": export.commit,
                "review_revision": export.review_revision,
                "patch": null
            });
            match String::from_utf8(bytes) {
                Ok(patch) => result["patch"] = Value::String(patch),
                Err(bytes) => result["patch_bytes"] = to_value(bytes.into_bytes())?,
            }
            result
        }
        Operation::Revise {
            task,
            expected_attempt,
            feedback,
            model,
            default_model,
            reasoning_effort,
            default_effort,
        } => to_value(backend::revise(
            db,
            task,
            expected_attempt,
            &feedback,
            model.as_deref(),
            default_model,
            reasoning_effort.as_deref(),
            default_effort,
        )?)?,
        Operation::Approve {
            project,
            task,
            expect,
            review_revision,
            mode,
            target_dir,
            target_branch,
            message,
            cleanup,
        } => to_value(backend::approve_and_cleanup(
            db,
            &project,
            task,
            &expect,
            review_revision,
            DeliveryOptions {
                mode: backend::approval_mode(db, mode)?,
                target_dir,
                target_branch,
                message,
            },
            cleanup,
        )?)?,
        Operation::CoordBrief { project } => to_value(crate::coord::brief::build_brief(&project)?)?,
        Operation::CoordStatus { project } => to_value(crate::coord::status(&project)?)?,
        Operation::CoordCollisions { project, run_uuid } => {
            to_value(crate::coord::radar::scan(&project, run_uuid.as_deref())?)?
        }
        Operation::CoordPreview {
            project,
            runs,
            target_ref,
            verify,
            check,
            force,
        } => to_value(crate::coord::preview(
            &project,
            runs.as_deref(),
            target_ref.as_deref(),
            verify,
            &check,
            force,
        )?)?,
        Operation::CoordQueue {
            project,
            target_ref,
            include_terminal,
        } => to_value(crate::coord::queue::list(
            &project,
            target_ref.as_deref(),
            include_terminal,
        )?)?,
        Operation::CoordEnqueue {
            project,
            task,
            expect,
            review_revision,
            mode,
            target_branch,
            message,
            approval_policy,
            no_daemon,
        } => to_value(crate::coord::queue::enqueue(
            crate::coord::queue::EnqueueRequest {
                db: db.to_owned(),
                project,
                task,
                expect,
                review_revision,
                mode: mode.unwrap_or_default(),
                target_branch,
                message,
                approval_policy,
                no_daemon,
            },
        )?)?,
        Operation::CoordReorder {
            project,
            target_ref,
            order,
        } => to_value(crate::coord::queue::reorder(&project, &target_ref, &order)?)?,
        Operation::CoordReapprove {
            project,
            entry,
            attempt,
            expect,
            no_daemon,
        } => to_value(crate::coord::queue::reapprove(
            &project, entry, attempt, &expect, no_daemon,
        )?)?,
        Operation::CoordResolve {
            project,
            entry,
            agent,
            model,
            reasoning_effort,
        } => {
            if let Some(agent) = agent {
                let resolver = qiao_core::pipeline::ConflictResolver {
                    agent,
                    max_attempts: Some(1),
                    model,
                    reasoning_effort,
                };
                to_value(crate::coord::queue::resolve_with_agent(
                    &project, entry, resolver,
                )?)?
            } else {
                to_value(crate::coord::queue::continue_manual_resolution(
                    &project, entry,
                )?)?
            }
        }
        Operation::CoordPause {
            project,
            entry,
            paused,
        } => to_value(crate::coord::queue::set_paused(&project, entry, paused)?)?,
        Operation::CoordCancelDelivery { project, entry } => {
            to_value(crate::coord::queue::cancel(&project, entry)?)?
        }
        Operation::CoordMarkOverlap {
            project,
            collision,
            intentional,
        } => to_value(crate::coord::mark_overlap(&project, &collision, intentional)?)?,
        Operation::CoordExpandScope {
            task,
            paths,
            allow_all,
        } => to_value(crate::coord::expand_scope(db, task, &paths, allow_all)?)?,
        Operation::CoordRefreshDep {
            project,
            child_run_uuid,
            parent_run_uuid,
            oid,
        } => to_value(crate::coord::refresh_dep(
            &project,
            &child_run_uuid,
            &parent_run_uuid,
            oid.as_deref(),
        )?)?,
        Operation::CoordNegotiate { project } => {
            to_value(crate::coord::negotiator::coordinate_open_collisions(&project)?)?
        }
        Operation::CoordRequests {
            project,
            run_uuid,
            active_only,
        } => to_value(crate::coord::negotiator::list_requests(
            &project,
            run_uuid.as_deref(),
            active_only,
        )?)?,
        Operation::CoordRespond {
            project,
            request_id,
            decision,
            revised_write_paths,
            reason,
        } => to_value(crate::coord::negotiator::respond(
            &project,
            &request_id,
            &decision,
            &revised_write_paths,
            reason.as_deref(),
        )?)?,
        Operation::CoordLeases {
            project,
            include_free,
        } => to_value(crate::coord::leases::list(&project, include_free)?)?,
        Operation::CoordLeaseAcquire {
            project,
            resource_key,
            run_uuid,
            task_id,
            attempt,
            ttl_ms,
            associated_globs,
        } => to_value(crate::coord::leases::acquire(
            &project,
            &resource_key,
            &run_uuid,
            task_id,
            attempt,
            ttl_ms,
            &associated_globs,
        )?)?,
        Operation::CoordLeaseRenew {
            project,
            resource_key,
            run_uuid,
            fence_token,
            ttl_ms,
        } => to_value(crate::coord::leases::renew(
            &project,
            &resource_key,
            &run_uuid,
            fence_token,
            ttl_ms,
        )?)?,
        Operation::CoordLeaseRelease {
            project,
            resource_key,
            run_uuid,
            fence_token,
            unlanded,
        } => to_value(crate::coord::leases::release(
            &project,
            &resource_key,
            run_uuid.as_deref(),
            fence_token,
            unlanded,
        )?)?,
        Operation::CoordSemanticReview {
            project,
            runs,
            target_ref,
            agent,
        } => to_value(crate::coord::semantic_review::run_semantic_review(
            crate::coord::semantic_review::SemanticReviewRequest {
                project_root: &project,
                run_uuids: runs.as_deref(),
                target_ref: target_ref.as_deref(),
                agent: agent.as_deref(),
            },
        )?)?,
        Operation::CoordEvents {
            project,
            after,
            limit,
        } => to_value(crate::coord::events(&project, after, limit.unwrap_or(100))?)?,
        Operation::CoordTick { project, no_start } => {
            json!({"progressed": crate::coord::daemon::tick_once(&project, no_start)?})
        }
        Operation::CoordEnsure { project } => to_value(crate::coord::daemon::ensure(&project)?)?,
        Operation::CoordStop { project } => to_value(crate::coord::daemon::stop(&project)?)?,
        Operation::TicketSubmit(req) => to_value(crate::coord::tickets::submit(req)?)?,
        Operation::TicketList {
            project,
            include_terminal,
        } => json!({"tickets": crate::coord::tickets::list(&project, include_terminal)?}),
        Operation::TicketShow { project, ticket_id } => {
            to_value(crate::coord::tickets::show(&project, ticket_id)?)?
        }
        Operation::TicketResolve {
            project,
            ticket_id,
            action,
            after,
            dep_reason,
            wake_on,
            into,
            no_start,
        } => to_value(crate::coord::tickets::resolve(
            &project,
            ticket_id,
            action,
            after.as_deref(),
            dep_reason,
            wake_on,
            into,
            no_start,
        )?)?,
        Operation::TicketCancel { project, ticket_id } => {
            to_value(crate::coord::tickets::cancel(&project, ticket_id)?)?
        }
    })
}

fn failure(id: Option<u64>, code: &str, message: &str) -> Value {
    json!({"v":1,"id":id,"error":{"code":code,"message":message}})
}

fn reply(db: &Path, bytes: &[u8]) -> Value {
    let req: Request = match serde_json::from_slice(bytes) {
        Ok(req) => req,
        Err(e) => return failure(None, "invalid_request", &e.to_string()),
    };
    if req.v != 1 {
        return failure(
            Some(req.id),
            "unsupported_version",
            "supported version is 1",
        );
    }
    let op = match serde_json::from_value(req.request) {
        Ok(op) => op,
        Err(e) => return failure(Some(req.id), "invalid_request", &e.to_string()),
    };
    match dispatch(db, op) {
        Ok(value) => json!({"v":1,"id":req.id,"result":value}),
        Err(e) => failure(Some(req.id), "operation_failed", &format!("{e:#}")),
    }
}

pub fn serve(db: &Path) -> Result<()> {
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let mut bytes = Vec::new();
    loop {
        bytes.clear();
        if (&mut input)
            .take((FRAME_MAX + 1) as u64)
            .read_until(b'\n', &mut bytes)?
            == 0
        {
            return Ok(());
        }
        let response = if bytes.len() > FRAME_MAX {
            if !bytes.ends_with(b"\n") {
                input.skip_until(b'\n')?;
            }
            failure(None, "frame_too_large", "request exceeds 2 MiB")
        } else {
            reply(db, &bytes)
        };
        let result = (|| -> io::Result<()> {
            serde_json::to_writer(&mut output, &response)?;
            output.write_all(b"\n")?;
            output.flush()
        })();
        if let Err(e) = result {
            ensure!(e.kind() == io::ErrorKind::BrokenPipe, "{e}");
            return Ok(());
        }
    }
}
