//! Read-only overview of a project in one operator-selected run library.
use crate::{background, git};
use anyhow::{Context, Result, ensure};
use qiao_core::{Inbox, activity::RunUsage};
use serde::Serialize;
use std::{
    collections::BTreeMap,
    fs,
    io::ErrorKind,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    time::Duration,
};

const ENTRY_LIMIT: usize = 4096;
const DATABASE_LIMIT: usize = 128;

#[derive(Serialize)]
pub struct Overview<T> {
    pub project: PathBuf,
    pub library: PathBuf,
    pub runs: Vec<T>,
    pub skipped: usize,
    other_projects: usize,
    unbound: usize,
    pub truncated: bool,
}

#[derive(Serialize)]
pub struct Run {
    #[serde(flatten)]
    metadata: qiao_core::view::ProjectRunMetadata,
    database: PathBuf,
    base: String,
    branch: Option<String>,
    status: &'static str,
    task_counts: BTreeMap<String, u64>,
    driver_state: Option<String>,
    live_sessions: Option<usize>,
    usage: Option<RunUsage>,
}

impl<T> Overview<T> {
    fn scan_directory(
        &mut self,
        dir: &Path,
        remaining: &mut usize,
        databases: &mut Vec<PathBuf>,
    ) -> Result<Vec<PathBuf>> {
        ensure!(
            fs::symlink_metadata(dir)?.is_dir() && dir.canonicalize()? == dir,
            "run directory changed"
        );
        let mut children = Vec::new();
        for entry in fs::read_dir(dir)? {
            if *remaining == 0 {
                self.truncated = true;
                break;
            }
            *remaining -= 1;
            let (path, kind) = match entry.and_then(|e| Ok((e.path(), e.file_type()?))) {
                Ok(entry) => entry,
                Err(_) => {
                    self.skipped += 1;
                    continue;
                }
            };
            if kind.is_dir() {
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                if dir == self.library
                    && !name.starts_with('.')
                    && !name.ends_with(".driver")
                    && !matches!(name.as_ref(), "work" | "worktrees")
                {
                    match fs::symlink_metadata(path.join(".git")) {
                        Ok(_) => {}
                        Err(e) if e.kind() == ErrorKind::NotFound => children.push(path),
                        Err(_) => self.skipped += 1,
                    }
                }
            } else if path.extension().is_some_and(|e| {
                ["db", "sqlite", "sqlite3"]
                    .iter()
                    .any(|ext| e.eq_ignore_ascii_case(ext))
            }) {
                if kind.is_file() {
                    databases.push(path);
                } else {
                    self.skipped += 1;
                }
            }
        }
        children.sort();
        Ok(children)
    }

    fn inspect(
        &mut self,
        path: PathBuf,
        read: &impl Fn(&Path, &Inbox, qiao_core::pipeline::Project) -> Result<T>,
    ) -> Result<()> {
        let metadata = fs::symlink_metadata(&path)?;
        ensure!(
            metadata.is_file() && metadata.nlink() == 1 && path.canonicalize()? == path,
            "expected an unaliased database"
        );
        let db = Inbox::open_read_only_with_timeout(&path, Duration::from_millis(20))?;
        let Some(pinned) = db.project()? else {
            self.unbound += 1;
            return Ok(());
        };
        // Pipelines submitted by the backend pin their canonical project root.
        if pinned.root != self.project {
            self.other_projects += 1;
            return Ok(());
        }
        self.runs.push(read(&path, &db, pinned)?);
        Ok(())
    }
}

pub fn scan<T>(
    project: &Path,
    library: &Path,
    read: impl Fn(&Path, &Inbox, qiao_core::pipeline::Project) -> Result<T>,
) -> Result<Overview<T>> {
    let project = git::project(project)?.root;
    ensure!(
        fs::symlink_metadata(library)
            .context("open run library")?
            .is_dir(),
        "run library must be a directory"
    );
    let library = library.canonicalize()?;
    let mut result = Overview {
        project,
        library: library.clone(),
        runs: Vec::new(),
        skipped: 0,
        other_projects: 0,
        unbound: 0,
        truncated: false,
    };
    let mut remaining = ENTRY_LIMIT;
    let mut databases = Vec::new();
    let children = result.scan_directory(&library, &mut remaining, &mut databases)?;
    for child in children {
        if remaining == 0 {
            result.truncated = true;
            break;
        }
        if result
            .scan_directory(&child, &mut remaining, &mut databases)
            .is_err()
        {
            result.skipped += 1;
        }
    }
    databases.sort();
    result.truncated |= databases.len() > DATABASE_LIMIT;
    for path in databases.into_iter().take(DATABASE_LIMIT) {
        if result.inspect(path, &read).is_err() {
            result.skipped += 1;
        }
    }
    Ok(result)
}

pub fn list(project: &Path, library: &Path) -> Result<Overview<Run>> {
    let mut result = scan(project, library, |path, db, pinned| {
        let (status, task_counts) = db.task_counts()?;
        Ok(Run {
            metadata: db.project_run_metadata()?,
            driver_state: background::status(path).ok().map(|s| s.state),
            live_sessions: qiao_mcp::sessions::live_count(path).ok(),
            usage: db.usage().ok(),
            database: path.to_owned(),
            base: pinned.base,
            branch: pinned.branch,
            status,
            task_counts,
        })
    })?;
    result.runs.sort_by(|a, b| {
        b.metadata
            .latest_activity
            .cmp(&a.metadata.latest_activity)
            .then_with(|| a.database.cmp(&b.database))
    });
    Ok(result)
}
