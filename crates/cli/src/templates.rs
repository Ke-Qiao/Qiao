use crate::{RunOptions, backend, config, git, setup};
use anyhow::{Context, Result, ensure};
use qiao_core::pipeline::{CheckCommand, Pipeline};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    fs,
    io::ErrorKind,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
};

const BUILTINS: &[(&str, &str)] = &[
    ("agy-app", include_str!("../../../examples/agy-app.json")),
    ("agy-code", include_str!("../../../examples/agy-code.json")),
    ("dispatch", include_str!("../../../examples/dispatch.json")),
    ("review", include_str!("../../../examples/review.json")),
    ("team", include_str!("../../../examples/team.json")),
];

#[derive(Serialize)]
pub struct Template {
    name: String,
    source: &'static str,
    path: Option<PathBuf>,
}

pub fn list() -> Result<Vec<Template>> {
    let mut entries: Vec<_> = BUILTINS
        .iter()
        .map(|(n, _)| Template {
            name: (*n).into(),
            source: "builtin",
            path: None,
        })
        .collect();
    if let Some(dir) = config::user_dir().map(|d| d.join("templates")) {
        match fs::read_dir(dir) {
            Ok(files) => {
                for entry in files {
                    let entry = entry?;
                    let path = entry.path();
                    if entry.file_type()?.is_file()
                        && path.extension().is_some_and(|ext| ext == "json")
                        && let Some(name) = path.file_stem().and_then(|s| s.to_str())
                    {
                        entries.push(Template {
                            name: name.into(),
                            source: "user",
                            path: Some(path),
                        });
                    }
                }
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    entries.sort_by(|a, b| (&a.name, a.source).cmp(&(&b.name, b.source)));
    Ok(entries)
}

pub fn read(path: &Path) -> Result<Pipeline> {
    let body = qiao_sys::fs_private::read_regular_bounded(path, 1024 * 1024)
        .with_context(|| format!("read pipeline {}", path.display()))?;
    serde_json::from_slice(&body).context("parse pipeline JSON")
}

fn named(name: &str, project: &Path) -> Result<Pipeline> {
    if name.contains('/') || name.ends_with(".json") {
        let path = Path::new(name);
        if path.is_absolute() || path.try_exists()? {
            return read(path);
        }
        return read(&project.join(path));
    }
    if let Some(path) = config::user_dir().map(|p| p.join("templates").join(format!("{name}.json")))
        && path.try_exists()?
    {
        return read(&path);
    }
    if let Some((_, body)) = BUILTINS.iter().find(|(n, _)| *n == name) {
        return Ok(serde_json::from_str(body)?);
    }
    read(&project.join("examples").join(format!("{name}.json")))
        .with_context(|| format!("load project template {name}"))
}

pub fn auto_with_planner(project: bool, planner: Option<&str>) -> Result<Pipeline> {
    let mut flow = auto(project)?;
    let Some(planner) = planner.filter(|id| *id != "agy-cli") else {
        return Ok(flow);
    };
    ensure!(qiao_protocol::DESKTOP_AGENT_IDS.contains(&planner), "expected a desktop planner or agy-cli");
    for node in &mut flow.nodes {
        if node.agent == "agy-cli" {
            node.agent = planner.to_owned();
        }
        if let Some(dispatch) = &mut node.dispatch {
            dispatch.agents = vec![planner.to_owned()];
        }
    }
    Ok(flow)
}

pub fn auto(project: bool) -> Result<Pipeline> {
    if project {
        Ok(serde_json::from_str(include_str!(
            "../../../examples/dispatch.json"
        ))?)
    } else {
        Ok(serde_json::from_value(
            json!({"nodes":[{"id":"auto","agent":"agy-cli","role":"plan",
        "instruction":format!("根据用户描述的目标自主规划步骤并完成文本交付。\n{}", qiao_core::PLANNING_QUESTION_GUIDANCE)}]}),
        )?)
    }
}

#[derive(clap::Args)]
pub struct Run {
    #[arg(long)]
    pub project: PathBuf,
    #[arg(long, conflicts_with = "auto")]
    template: Option<String>,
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
    auto: bool,
    /// Desktop planner and reporter. Also the default coding pool when selected.
    #[arg(long, requires = "auto")]
    planner: Option<String>,
    #[arg(long)]
    library: Option<PathBuf>,
    #[arg(long)]
    check: Option<String>,
    #[arg(long, value_enum)]
    check_mode: Option<crate::CheckMode>,
    /// Default model for native nodes that do not specify one.
    #[arg(long)]
    model: Option<String>,
    #[arg(long)]
    effort: Option<String>,
    #[arg(long, value_parser=clap::value_parser!(u32).range(1..))]
    concurrency: Option<u32>,
    #[arg(long, short = 'f')]
    pub follow: bool,
    request: String,
}

impl Run {
    pub fn start(self) -> Result<(PathBuf, Value)> {
        let root = git::workspace_root(&self.project)?;
        let cfg = config::Config::load(Some(&root))?;
        let template = self
            .template
            .or(cfg.default_template.clone())
            .unwrap_or_else(|| "dispatch".into());
        let mut flow = if self.auto {
            auto_with_planner(true, self.planner.as_deref())?
        } else {
            named(&template, &root)?
        };
        if self.model.is_some() {
            flow.default_model = self.model;
        }
        if self.effort.is_some() {
            flow.default_effort = self.effort;
        }
        cfg.apply_to(&mut flow);
        flow.disable_playbook |= self.disable_playbook;
        flow.validate()?;
        ensure!(!self.request.trim().is_empty(), "provide a request");
        let check = self.check.map(CheckCommand::Shell);
        if let Some(cmd) = &check {
            cmd.validate()?;
        }
        let library = self
            .library
            .or(cfg.library.clone())
            .or(cfg.default_work_dir.clone())
            .map_or_else(setup::default_library, Ok)?;
        let library = git::destination(&library)?;
        ensure!(
            !git::folder::within(&library, &root)?,
            "run library must be outside the source project"
        );
        let work_root = cfg
            .default_work_dir
            .as_deref()
            .map(git::destination)
            .transpose()?;
        ensure!(
            match &work_root {
                Some(r) => !git::folder::within(r, &root)?,
                None => true,
            },
            "work directory must be outside the source checkout"
        );
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&library)?;
        ensure!(
            fs::symlink_metadata(&library)?.is_dir(),
            "expected a real run library directory"
        );

        let slug = self
            .request
            .split(|c: char| !c.is_alphanumeric())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("-");
        let slug: String = slug.chars().take(40).flat_map(char::to_lowercase).collect();
        let name = format!(
            "{}-{}-{}",
            chrono::Utc::now().format("%Y%m%dT%H%M%SZ"),
            if slug.is_empty() { "run" } else { &slug },
            qiao_protocol::crypto::random_hex(6)?
        );
        let dir = library.join(&name);
        fs::DirBuilder::new().mode(0o700).create(&dir)?;
        let db = dir.join("run.sqlite");
        let mut pending = git::project_for_run(&self.project, &db)?;
        let project_root = pending.project.root.clone();
        let is_git_project =
            pending.project.workspace_kind == qiao_core::pipeline::WorkspaceKind::Git;
        let work = if let Some(root) = work_root {
            let parent = root.join(&name);
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&parent)?;
            parent.join("worktrees")
        } else {
            dir.join("worktrees")
        };
        let mut opts = RunOptions {
            visual: cfg.visual,
            project: Some(project_root),
            work_dir: Some(work),
            check: check.map(|c| c.argv()).unwrap_or_default(),
            checks: cfg.checks,
            check_mode: self.check_mode.or(cfg.check_mode),
            worktree_setup: cfg.worktree_setup,
            concurrency: self.concurrency.or(cfg.concurrency),
            check_idle_timeout_secs: None,
            check_wall_timeout_secs: None,
            no_coord: self.no_coord,
        };
        if !opts.check.is_empty() {
            opts.checks = None;
        }
        let mut relation_mode = self
            .relation
            .as_deref()
            .map(qiao_protocol::coordination::RunRelationMode::parse)
            .transpose()?
            .unwrap_or_default();
        if self.depends_on_run.is_some() {
            ensure!(
                relation_mode != qiao_protocol::coordination::RunRelationMode::Alternative,
                "--depends-on-run cannot be combined with --relation alternative"
            );
            relation_mode = qiao_protocol::coordination::RunRelationMode::Dependent;
        }
        if relation_mode == qiao_protocol::coordination::RunRelationMode::Alternative {
            ensure!(
                self.alternative_group
                    .as_deref()
                    .is_some_and(|g| !g.trim().is_empty()),
                "alternative relation requires --alternative-group"
            );
        }
        let mut parent_dep_record: Option<(String, String, Option<String>)> = None;
        if !self.no_coord
            && let Some(parent_uuid) = self.depends_on_run.as_deref()
        {
            ensure!(is_git_project, "--depends-on-run requires a Git project");
            let (mode, oid) = backend::resolve_parent_dep_for_submit(
                &mut pending.project,
                parent_uuid,
                self.dep_mode.as_deref(),
            )?;
            parent_dep_record = Some((parent_uuid.to_owned(), mode, oid));
        }
        if !self.no_coord && is_git_project && flow.coordination_context.is_none() {
            let preds: Vec<String> = self
                .depends_on_run
                .as_deref()
                .map(|p| vec![p.to_owned()])
                .unwrap_or_default();
            if let Ok(Some(ctx)) = crate::coord::brief::planner_coordination_context(
                &pending.project.root,
                None,
                &preds,
            ) {
                flow.coordination_context = Some(ctx);
            }
        }
        let tasks = crate::playbook::submit(&db, flow, &self.request, Some(&pending.project))?;
        pending.persist();
        if self.no_coord {
            qiao_core::Inbox::open(&db)?.set_coord_opt_out()?;
        } else if is_git_project {
            if relation_mode != qiao_protocol::coordination::RunRelationMode::Independent
                || self.alternative_group.is_some()
            {
                qiao_core::Inbox::open(&db)?
                    .set_coord_relation(relation_mode, self.alternative_group.as_deref())?;
            }
            if let Some((parent_uuid, dep_mode, pinned_oid)) = &parent_dep_record {
                qiao_core::Inbox::open(&db)?.set_coord_parent_dep(
                    parent_uuid,
                    dep_mode,
                    pinned_oid.as_deref(),
                )?;
            }
            let _ = crate::coord::register_run_from_db(&db, false);
        }
        let driver = backend::launch(&db, &opts, false)
            .with_context(|| format!("start run at {}", db.display()))?;
        let started = json!({"run":name,"database":db,"work_dir":opts.work_dir,"tasks":tasks,"driver":driver,"check":opts.check,"checks":opts.checks,"check_mode":opts.check_mode.unwrap_or_default(),
            "template":if self.auto {"auto"} else {&template}});
        Ok((db, started))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_automation_is_explicit_and_does_not_mix_in_cli_workers() -> Result<()> {
        assert_eq!(auto_with_planner(true, None)?.nodes[0].agent, "agy-cli");
        assert!(auto_with_planner(true, Some("other")).is_err());
        for id in qiao_protocol::DESKTOP_AGENT_IDS {
            let plan = auto_with_planner(true, Some(id))?;
            plan.validate()?;
            assert_eq!(plan.nodes[0].agent, id);
            assert_eq!(plan.nodes[0].dispatch.as_ref().unwrap().agents, [id]);
            assert_eq!(plan.nodes[2].agent, id);
            let text = auto_with_planner(false, Some(id))?;
            text.validate()?;
            assert_eq!(text.nodes[0].agent, id);
            assert!(!text.requires_project());
        }
        let example: Pipeline = serde_json::from_str(include_str!("../../../examples/agy-app.json"))?;
        example.validate()?;
        assert!(example.nodes[2].require_browser);
        Ok(())
    }

    #[test]
    fn resolves_project_examples_by_name_and_by_relative_path() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let examples = tmp.path().join("examples");
        fs::create_dir(&examples)?;
        let body = r#"{"nodes":[{"id":"report","agent":"external","instruction":"report"}]}"#;
        let name = format!("project-{}", qiao_protocol::crypto::random_hex(8)?);
        fs::write(examples.join(format!("{name}.json")), body)?;
        for spec in [name.clone(), format!("examples/{name}.json")] {
            let pipeline = named(&spec, tmp.path())?;
            pipeline.validate()?;
            assert_eq!(pipeline.nodes[0].id, "report");
        }
        Ok(())
    }
}
