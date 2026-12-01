//! Discover declarative recipes relative to opened directory descriptors. Loading a catalog
//! never executes a command or follows a project-controlled link.
use anyhow::{Context, Result, ensure};
use clap::Subcommand;
use nix::{
    dir::Dir,
    errno::Errno,
    fcntl::{OFlag, openat},
    sys::stat::Mode,
};
use qiao_core::pipeline::{CheckCommand, Pipeline};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs::File,
    io::Read,
    os::fd::{AsRawFd, FromRawFd},
    path::{Path, PathBuf},
};

const MAX_FILE: usize = 256 * 1024;
const MAX_CATALOG: usize = 1024 * 1024;

#[derive(Subcommand)]
pub enum CommandLine {
    List {
        #[arg(long)]
        project: Option<PathBuf>,
    },
    Validate {
        #[arg(long)]
        project: PathBuf,
    },
    Show {
        id: String,
        #[arg(long)]
        project: Option<PathBuf>,
    },
}
impl CommandLine {
    pub fn run(self) -> Result<Value> {
        match self {
            Self::List { project } => list(project.as_deref()),
            Self::Validate { project } => {
                Ok(json!({"valid":true,"count":catalog(Some(&project))?.len()}))
            }
            Self::Show { id, project } => {
                ensure!(valid_id(&id), "invalid recipe ID");
                Ok(serde_json::to_value(
                    catalog(project.as_deref())?
                        .remove(&id)
                        .context("unknown recipe ID")?,
                )?)
            }
        }
    }
}

#[derive(Deserialize, Serialize, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "lowercase")]
enum Source {
    Builtin,
    Repo,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Recipe {
    id: String,
    name: String,
    description: String,
    tags: Vec<String>,
    source: Source,
    pipeline: Pipeline,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    recommended_check: Option<Vec<String>>,
}
fn valid_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id.as_bytes()[0].is_ascii_alphanumeric()
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
}
fn text(s: &str, limit: usize) -> bool {
    !s.trim().is_empty() && s.len() <= limit && !s.contains('\0')
}

fn insert(catalog: &mut BTreeMap<String, Recipe>, r: Recipe, source: Source) -> Result<()> {
    ensure!(
        r.source == source && valid_id(&r.id),
        "invalid recipe source or ID"
    );
    ensure!(
        text(&r.name, 192)
            && text(&r.description, 4096)
            && r.tags.len() <= 32
            && r.tags.iter().all(|s| text(s, 64)),
        "invalid metadata for recipe {}",
        r.id
    );
    if let Some(args) = &r.recommended_check {
        ensure!(
            args.len() <= 128 && args.iter().all(|s| s.len() <= 4096),
            "recommended_check too large"
        );
        CheckCommand::Argv(args.clone()).validate()?;
    }
    r.pipeline
        .validate()
        .with_context(|| format!("invalid pipeline in recipe {}", r.id))?;
    ensure!(!catalog.contains_key(&r.id), "duplicate recipe ID {}", r.id);
    catalog.insert(r.id.clone(), r);
    Ok(())
}

fn repo(catalog: &mut BTreeMap<String, Recipe>, project: &Path) -> Result<()> {
    let flags = OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC;
    let mut dir = Dir::open(
        &project.canonicalize().context("open recipe project")?,
        flags,
        Mode::empty(),
    )?;
    for part in [".qiao", "recipes"] {
        dir = match Dir::openat(Some(dir.as_raw_fd()), part, flags, Mode::empty()) {
            Ok(dir) => dir,
            Err(Errno::ENOENT) => return Ok(()),
            Err(e) => return Err(e).context("recipe path must be a directory inside the project"),
        };
    }
    let fd = dir.as_raw_fd();
    let mut count = 0;
    let mut size = 0;
    for (i, entry) in dir.iter().enumerate() {
        ensure!(i < 4096, "too many recipe directory entries");
        let entry = entry?;
        let name = entry.file_name();
        if !name.to_bytes().ends_with(b".json") {
            continue;
        }
        count += 1;
        ensure!(count <= 128, "too many repository recipes");
        let handle = openat(
            Some(fd),
            name,
            OFlag::O_RDONLY | OFlag::O_NONBLOCK | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC,
            Mode::empty(),
        )
        .with_context(|| format!("open recipe {}", name.to_string_lossy()))?;
        // openat returned a new, uniquely owned descriptor.
        let file = unsafe { File::from_raw_fd(handle) };
        ensure!(file.metadata()?.is_file(), "recipe must be a regular file");
        let mut bytes = Vec::new();
        file.take(MAX_FILE as u64 + 1).read_to_end(&mut bytes)?;
        size += bytes.len();
        ensure!(
            bytes.len() <= MAX_FILE && size <= MAX_CATALOG,
            "recipe catalog exceeds byte limit"
        );
        let r = serde_json::from_slice(&bytes)
            .with_context(|| format!("parse recipe {}", name.to_string_lossy()))?;
        insert(catalog, r, Source::Repo)?;
    }
    Ok(())
}

fn catalog(project: Option<&Path>) -> Result<BTreeMap<String, Recipe>> {
    let mut catalog = BTreeMap::new();
    for r in serde_json::from_str::<Vec<Recipe>>(include_str!("recipes/builtins.json"))? {
        insert(&mut catalog, r, Source::Builtin)?;
    }
    if let Some(p) = project {
        repo(&mut catalog, p)?;
    }
    Ok(catalog)
}

pub fn list(project: Option<&Path>) -> Result<Value> {
    Ok(json!({"recipes":catalog(project)?.into_values().collect::<Vec<_>>()}))
}
