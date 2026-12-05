use crate::{backend, background, git};
use anyhow::{Context, Result, bail, ensure};
use qiao_core::{
    Inbox,
    crypto::{constant_time_eq, random_hex, sha256_hex},
    view::CodingStatus,
};
use qiao_mcp::{
    ClaimCode, CodeStatus, CoordinationRespondArgs, FinishCode, LocalCodingHost, PreviewCodeDiff,
    ProjectBoardArgs, SubmitTicketArgs, library, sessions::SessionRegistry,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs::{self, DirBuilder, OpenOptions},
    io::{ErrorKind, Read},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

enum Host {
    Fixed {
        db: PathBuf,
        identity: (u64, u64),
        work_dir: PathBuf,
    },
    Library(PathBuf),
}

pub(crate) fn serve_fixed(agent: &str, db: &Path, work_dir: PathBuf) -> Result<()> {
    ensure!(
        work_dir.is_absolute(),
        "expected an absolute --coding-work-dir"
    );
    Inbox::open_read_only(db)?;
    let db = db.canonicalize()?;
    qiao_mcp::serve_coding(
        agent,
        Host::Fixed {
            db: db.clone(),
            identity: database_identity(&db)?,
            work_dir,
        },
        SessionRegistry::for_database(&db)?,
        false,
    )
}

pub(crate) fn serve_library(agent: &str, path: PathBuf, unified: bool) -> Result<()> {
    ensure!(path.is_absolute(), "expected an absolute run library path");
    let path = path.canonicalize().context("resolve run library")?;
    ensure!(path.is_dir(), "expected a coding run library directory");
    let registry = SessionRegistry::for_library(&path)?;
    qiao_mcp::serve_coding(agent, Host::Library(path), registry, unified)
}

impl Host {
    fn run_paths(&self, run: Option<&str>) -> Result<(PathBuf, PathBuf)> {
        match self {
            Self::Fixed {
                db,
                identity,
                work_dir,
            } => {
                ensure!(
                    run.is_none_or(|name| db
                        .parent()
                        .and_then(Path::file_name)
                        .is_some_and(|n| n == name)),
                    "run does not match this fixed coding host"
                );
                ensure!(
                    database_identity(db)? == *identity,
                    "the fixed run database was replaced"
                );
                Ok((db.clone(), work_dir.clone()))
            }
            Self::Library(library) => library::run_paths(
                library,
                run.context("name exactly one run in the coding library")?,
            ),
        }
    }

    fn resolve_coord_project(&self, run: Option<&str>, project: Option<&str>) -> Result<PathBuf> {
        if let Some(proj) = project.filter(|p| !p.trim().is_empty()) {
            return git::project_root(Path::new(proj));
        }
        if let Some(run_name) = run.filter(|r| !r.trim().is_empty()) {
            let (db, _) = self.run_paths(Some(run_name))?;
            let proj = Inbox::open_read_only(&db)?
                .project()?
                .with_context(|| format!("run {run_name:?} has no pinned Git project"))?;
            return Ok(proj.root);
        }
        let dbs = self.databases(None)?;
        let mut roots = std::collections::BTreeSet::new();
        for (_, db) in dbs {
            if let Ok(inbox) = Inbox::open_read_only(&db)
                && let Ok(Some(proj)) = inbox.project()
            {
                roots.insert(proj.root);
            }
        }
        if roots.len() == 1 {
            return Ok(roots.into_iter().next().unwrap());
        }
        bail!("pass `run` or `project` to identify the target Git repository")
    }

    fn library_root(&self) -> Option<PathBuf> {
        match self {
            Self::Library(path) => Some(path.clone()),
            Self::Fixed { .. } => None,
        }
    }
}

#[derive(Deserialize, Serialize)]
struct Binding {
    receipt_hash: String,
    tree: git::ManagedTree,
}

fn database_identity(db: &Path) -> Result<(u64, u64)> {
    let metadata = fs::symlink_metadata(db)?;
    ensure!(
        metadata.is_file() && metadata.nlink() == 1 && metadata.mode() & 0o077 == 0,
        "expected a private run database"
    );
    Ok((metadata.dev(), metadata.ino()))
}

fn binding_path(db: &Path, agent: &str, id: i64, attempt: u32) -> Result<PathBuf> {
    let dir = background::existing_directory(db)?;
    let (device, inode) = database_identity(db)?;
    Ok(dir.join(format!("{agent}-{device:x}-{inode:x}-{id}-{attempt}.json")))
}

fn bind(path: &Path, binding: &Binding) -> Result<()> {
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    serde_json::to_writer(&file, binding)?;
    file.sync_all()?;
    Ok(())
}

fn read_binding(path: &Path, receipt_hash: &str) -> Result<Binding> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(path)
        .context("no managed coding worktree for this run, task and attempt")?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file()
            && metadata.mode() & 0o077 == 0
            && metadata.nlink() == 1
            && metadata.len() <= 65536,
        "invalid managed coding worktree evidence"
    );
    let binding: Binding = serde_json::from_reader(file.take(65537))?;
    ensure!(
        constant_time_eq(binding.receipt_hash.as_bytes(), receipt_hash.as_bytes()),
        "claim receipt does not match the managed coding attempt"
    );
    Ok(binding)
}

fn attempt_binding(
    inbox: &Inbox,
    db: &Path,
    agent: &str,
    id: i64,
    attempt: u32,
    token: &str,
) -> Result<Binding> {
    let (original, hash) = inbox.external_binding_key(id, attempt, token)?;
    read_binding(&binding_path(db, agent, id, original)?, &hash)
}

pub(crate) fn reclaim(
    db: &Path,
    id: i64,
    keep_worktree: bool,
    expected_attempt: Option<u32>,
) -> Result<Value> {
    ensure!(keep_worktree, "reclaim requires --keep-worktree");
    let mut inbox = backend::existing(db)?;
    let _guard = background::try_task_guard(db, id)?.context("coding attempt is busy")?;
    let project = inbox
        .project()?
        .context("coding requires a pinned project")?;
    let key = inbox.task_contract(id)?.node_slug;
    let (mut task, attempt, path) = inbox.reclaim_external_code(
        id,
        expected_attempt,
        |agent, original, hash, path, base| {
            let binding = read_binding(&binding_path(db, agent, id, original)?, hash)?;
            ensure!(
                binding.tree.base == base && binding.tree.checked_path(&project)? == path,
                "retained worktree does not match its original binding"
            );
            Ok(())
        },
    )?;
    let token = task.token.as_deref().context("missing reclaimed receipt")?;
    if let Err(error) = deliver_prompt(&inbox, id, token, &mut task.instruction) {
        inbox.fail(
            id,
            token,
            &format!("could not deliver reclaimed prompt: {error:#}"),
        )?;
        return Err(error);
    }
    let mut task = serde_json::to_value(task)?;
    task["attempt"] = json!(attempt);
    task["key"] = json!(key);
    Ok(json!({"task":task,"worktree":path}))
}

fn deliver_prompt(inbox: &Inbox, id: i64, token: &str, instruction: &mut String) -> Result<()> {
    let ids = inbox.operator_prompt(id, token, instruction)?;
    inbox.record_operator_delivery(id, token, &ids, true)
}

fn resolve_working_area(dir: &Path, project: &Path) -> Result<PathBuf> {
    let dir = if dir.try_exists()? {
        dir.canonicalize()?
    } else {
        dir.parent()
            .context("expected a worktree directory parent")?
            .canonicalize()?
            .join(
                dir.file_name()
                    .context("expected a worktree directory name")?,
            )
    };
    ensure!(
        !git::folder::within(&dir, project)?,
        "worktrees must be outside the source checkout"
    );
    match fs::symlink_metadata(&dir) {
        Ok(meta) => ensure!(meta.is_dir(), "expected a worktree directory"),
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    Ok(dir)
}

fn create_working_area(dir: &Path) -> Result<()> {
    match DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error.into()),
    }
    ensure!(
        fs::symlink_metadata(dir)?.is_dir() && dir.canonicalize()? == dir,
        "managed worktree directory changed"
    );
    Ok(())
}

impl LocalCodingHost for Host {
    fn databases(&self, run: Option<&str>) -> Result<Vec<(String, PathBuf)>> {
        match self {
            Self::Library(root) => library::databases(root, run),
            Self::Fixed { .. } => {
                let (db, _) = self.run_paths(run)?;
                let name = db
                    .parent()
                    .and_then(Path::file_name)
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
                Ok(vec![(name, db)])
            }
        }
    }

    fn preview_diff(&self, agent: &str, args: PreviewCodeDiff) -> Result<Value> {
        let (db, _) = self.run_paths(args.run.as_deref())?;
        let inbox = Inbox::open_read_only(&db)?;
        ensure!(
            inbox.get(args.id)?.agent == agent,
            "coding attempt belongs to another role"
        );
        let base = inbox.claimed_external_code_base(args.id, args.attempt, &args.token)?;
        let binding = attempt_binding(&inbox, &db, agent, args.id, args.attempt, &args.token)?;
        ensure!(
            base == binding.tree.base,
            "worktree and frozen task input differ"
        );
        let project = inbox
            .project()?
            .context("coding requires a pinned project")?;
        let (status, diffstat) = binding.tree.preview(&project)?;
        Ok(json!({"status":status,"diffstat":diffstat}))
    }

    fn claim(&self, agent: &str, args: ClaimCode) -> Result<Value> {
        let (db, work_dir) = self.run_paths(args.run.as_deref())?;
        let mut inbox = backend::existing(&db)?;
        let id = match (args.id, args.key) {
            (Some(id), None) => id,
            (None, Some(key)) => inbox.task_id_for_key(&key)?,
            _ => bail!("provide exactly one task id or key"),
        };
        ensure!(
            id > 0 && args.attempt > 0,
            "task and attempt must be positive"
        );
        let project = inbox
            .project()?
            .context("coding requires a pinned project for this run")?;
        let key = inbox.task_contract(id)?.node_slug;
        let work_dir = resolve_working_area(&work_dir, &project.root)?;
        ensure!(
            !git::folder::within(&work_dir, project.git_root()?)?,
            "worktrees must be outside the managed Git repository"
        );
        let Some(_guard) = background::try_task_guard(&db, id)? else {
            return Ok(json!({"task":null}));
        };
        let Some(mut task) = inbox.claim_external_code_for(agent, id, args.attempt)? else {
            return Ok(json!({"task":null}));
        };
        let token = task
            .token
            .as_deref()
            .context("claimed coding attempt is missing its receipt")?;
        let mut setup = || -> Result<git::ManagedTree> {
            let base = inbox.claimed_external_code_base(id, args.attempt, token)?;
            create_working_area(&work_dir)?;
            let path = work_dir.join(format!("{agent}-{id}-{}-{}", args.attempt, random_hex(8)?));
            let tree = git::ManagedTree::create(&project, &path, base)
                .with_context(|| format!("prepare coding worktree at {}", path.display()))?;
            git::bind_owner(&inbox, id, &tree.path)?;
            let binding = Binding {
                receipt_hash: sha256_hex(token.as_bytes()),
                tree,
            };
            bind(&binding_path(&db, agent, id, args.attempt)?, &binding)
                .with_context(|| format!("bind coding worktree at {}", path.display()))?;
            inbox.record_external_worktree(id, args.attempt, token, &binding.tree.path)?;
            let setup = match background::saved_config(&db)? {
                Some(saved) => saved.worktree_setup,
                None => crate::config::Config::load(Some(&project.root))?.worktree_setup,
            };
            if let Some(setup) = setup {
                let cache = git::resolve_project_cache_dir(&project, &work_dir)?;
                let env = git::configured_cache_env(
                    &setup,
                    &project,
                    &binding.tree.path,
                    cache.as_deref(),
                )?;
                git::setup_worktree(
                    &setup,
                    &project,
                    &binding.tree.path,
                    cache.as_deref(),
                    &env,
                    &|| inbox.claim_should_stop(id, token),
                )?;
            }
            deliver_prompt(&inbox, id, token, &mut task.instruction)?;
            Ok(binding.tree)
        };
        let tree = match setup() {
            Ok(tree) => tree,
            Err(error) => {
                let reason = format!("could not set up the managed coding worktree: {error:#}");
                inbox
                    .fail(id, token, &reason)
                    .with_context(|| format!("{reason}; could not record the failed attempt"))?;
                return Err(error);
            }
        };
        let mut task = serde_json::to_value(task)?;
        task["attempt"] = json!(args.attempt);
        task["key"] = json!(key);
        let _ = crate::coord::register_run_from_db(&db, false);
        Ok(json!({"task":task,"worktree":tree.path}))
    }

    fn finish(&self, agent: &str, args: FinishCode) -> Result<Value> {
        ensure!(
            args.id > 0 && args.attempt > 0,
            "task and attempt must be positive"
        );
        ensure!(
            !args.summary.trim().is_empty() && args.summary.len() <= 1024 * 1024,
            "provide a summary within 1 MiB"
        );
        ensure!(
            args.token.len() == 64 && args.token.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid claim receipt"
        );
        let (db, _) = self.run_paths(args.run.as_deref())?;
        let mut inbox = backend::existing(&db)?;
        let _guard = background::try_task_guard(&db, args.id)?
            .context("coding attempt is busy; retry shortly")?;
        let binding = attempt_binding(&inbox, &db, agent, args.id, args.attempt, &args.token)?;
        let task = inbox.get(args.id)?;
        ensure!(
            task.agent == agent && inbox.attempt_number(args.id)? == args.attempt,
            "coding attempt is no longer current"
        );
        if args.failed {
            let task = inbox.fail(args.id, &args.token, &args.summary)?;
            return Ok(json!({"id":task.id,"status":task.status,"worktree":binding.tree.path}));
        }
        let result = if task.status == "completed" {
            let result = task
                .result
                .context("completed coding attempt has no result")?;
            let change: git::Change = serde_json::from_str(&result)?;
            ensure!(
                change.summary == args.summary,
                "coding attempt already has a different result"
            );
            result
        } else {
            let base = inbox.claimed_external_code_base(args.id, args.attempt, &args.token)?;
            ensure!(
                base == binding.tree.base,
                "worktree and frozen task input differ"
            );
            let project = inbox
                .project()?
                .context("coding requires a pinned project for this run")?;
            let change = binding
                .tree
                .capture(&project, &args.summary)
                .with_context(|| {
                    format!(
                        "cannot capture managed worktree at {}",
                        binding.tree.path.display()
                    )
                })?;
            if let Some(gate) = inbox.contract_gate(args.id)?
                && let Err(error) =
                    git::verify_contract_capture(gate, &inbox, args.id, &args.token, &base, &change)
            {
                inbox.fail(args.id, &args.token, &format!("{error:#}"))?;
                return Err(error);
            }
            let change_json = serde_json::to_string(&change)?;
            if let Err(error) = inbox.verify_write_scope(
                args.id,
                &args.token,
                &project,
                &base,
                &change.commit,
                &change.worktree,
                &change_json,
            ) {
                let _ = crate::coord::register_run_from_db(&db, false);
                inbox.fail(args.id, &args.token, &format!("{error:#}"))?;
                return Err(error);
            }
            change_json
        };
        let task = inbox.finish_external_code(args.id, args.attempt, &args.token, &result)?;
        let _ = crate::coord::register_run_from_db(&db, false);
        let change = serde_json::from_str::<Value>(&result)?;
        Ok(json!({"id":task.id,"status":task.status,"change":change}))
    }

    fn status(&self, agent: &str, args: &CodeStatus) -> Result<CodingStatus> {
        let (db, _) = self.run_paths(args.run.as_deref())?;
        let inbox = Inbox::open_read_only(&db)?;
        let mut status = inbox.coding_status_for(agent, args.id, args.attempt, &args.token)?;
        if status.task.status == "claimed"
            && (!status.pending_guidance.is_empty() || !args.ack_guidance.is_empty())
        {
            status.pending_guidance = backend::existing(&db)?.poll_operator_guidance(
                args.id,
                &args.token,
                &args.ack_guidance,
            )?;
        }
        if let Ok(Some(project)) = inbox.project()
            && let Ok(Some(run_uuid)) = inbox.run_uuid()
            && let Ok(Some(store)) = crate::coord::open_store_read_only(&project.root)
            && let Ok(reqs) = store.list_pending_requests_for_task(&run_uuid, args.id, args.attempt)
        {
            status.pending_coordination_requests = reqs
                .into_iter()
                .filter_map(|r| serde_json::to_value(r).ok())
                .collect();
        }
        Ok(status)
    }

    fn project_board(&self, _agent: &str, args: ProjectBoardArgs) -> Result<Value> {
        let root = self.resolve_coord_project(args.run.as_deref(), args.project.as_deref())?;
        Ok(serde_json::to_value(crate::coord::brief::build_brief(&root)?)?)
    }

    fn submit_ticket(&self, agent: &str, args: SubmitTicketArgs) -> Result<Value> {
        use qiao_protocol::coordination::{TicketDepReason, TicketPriority, TriageMode};
        let root = self.resolve_coord_project(args.run.as_deref(), args.project.as_deref())?;
        let priority = match args.priority.as_deref() {
            Some(p) => TicketPriority::parse(p)?,
            None => TicketPriority::Normal,
        };
        let triage_mode = args
            .triage_mode
            .as_deref()
            .map(TriageMode::parse)
            .transpose()?;
        let res = crate::coord::tickets::submit(crate::coord::tickets::SubmitTicketRequest {
            project: root,
            title: args.title,
            request: args.request,
            expected_paths: args.expected_paths,
            allowed_paths: args.allowed_paths,
            exclusive_resources: args.exclusive_resources,
            depends_on: args.depends_on,
            dep_reason: TicketDepReason::ConflictWait,
            wake_on: None,
            priority,
            triage_mode,
            dry_run: args.dry_run,
            pipeline_json: None,
            dispatch_json: None,
            checks: Vec::new(),
            capsule_json: None,
            source_agent: Some(agent.to_owned()),
            source_session_id: None,
            library: self.library_root(),
            no_start: args.no_start,
        })?;
        Ok(serde_json::to_value(res)?)
    }

    fn respond_coordination(&self, _agent: &str, args: CoordinationRespondArgs) -> Result<Value> {
        let root = self.resolve_coord_project(args.run.as_deref(), args.project.as_deref())?;
        let rec = crate::coord::negotiator::respond(
            &root,
            &args.request_id,
            &args.decision,
            &args.revised_write_paths,
            args.reason.as_deref(),
        )?;
        Ok(serde_json::to_value(rec)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_host_never_follows_another_run_or_a_replaced_inbox() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = temp.path().canonicalize()?.join("designated");
        let db = dir.join("run.sqlite");
        Inbox::open(&db)?;
        let host = Host::Fixed {
            db: db.clone(),
            identity: database_identity(&db)?,
            work_dir: dir.join("worktrees"),
        };
        assert_eq!(host.run_paths(None)?.0, db);
        assert_eq!(host.run_paths(Some("designated"))?.0, db);
        assert!(host.run_paths(Some("other")).is_err());
        fs::rename(&db, dir.join("previous.sqlite"))?;
        Inbox::open(&db)?;
        assert!(host.run_paths(None).is_err());
        Ok(())
    }
}
