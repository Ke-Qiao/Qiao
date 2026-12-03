//! Read-only discovery within one operator-selected run library.
use crate::{background, git};
use anyhow::{Context, Result, ensure};
use qiao_core::{Inbox, activity::RunUsage, pipeline::Project};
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
    pub library: PathBuf,
    pub runs: Vec<T>,
    pub skipped: usize,
    other_projects: usize,
    unbound: usize,
    pub truncated: bool,
}

#[derive(Serialize)]
pub struct Listing {
    project: Option<PathBuf>,
    #[serde(flatten)]
    overview: Overview<Run>,
}

#[derive(Serialize)]
struct Run {
    #[serde(flatten)]
    metadata: qiao_core::view::ProjectRunMetadata,
    database: PathBuf,
    project: Option<PathBuf>,
    base: Option<String>,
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
        project: Option<&Path>,
        read: &impl Fn(&Path, &Inbox, Option<Project>) -> Result<T>,
    ) -> Result<()> {
        let metadata = fs::symlink_metadata(&path)?;
        ensure!(
            metadata.is_file() && metadata.nlink() == 1 && path.canonicalize()? == path,
            "expected an unaliased database"
        );
        let db = Inbox::open_read_only_with_timeout(&path, Duration::from_millis(20))?;
        let pinned = db.project()?;
        if let Some(filter) = project {
            match &pinned {
                None => {
                    self.unbound += 1;
                    return Ok(());
                }
                Some(pinned) if pinned.root != filter => {
                    self.other_projects += 1;
                    return Ok(());
                }
                _ => {}
            }
        }
        let unbound = pinned.is_none();
        self.runs.push(read(&path, &db, pinned)?);
        self.unbound += usize::from(unbound);
        Ok(())
    }
}

/// When supplied, `project` is the canonical Git root used when the run was submitted.
pub fn scan<T>(
    project: Option<&Path>,
    library: &Path,
    read: impl Fn(&Path, &Inbox, Option<Project>) -> Result<T>,
) -> Result<Overview<T>> {
    ensure!(
        fs::symlink_metadata(library)
            .context("open run library")?
            .is_dir(),
        "run library must be a directory"
    );
    let library = library.canonicalize()?;
    let mut result = Overview {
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
        if result.inspect(path, project, &read).is_err() {
            result.skipped += 1;
        }
    }
    Ok(result)
}

pub fn list(project: Option<&Path>, library: &Path) -> Result<Listing> {
    let project = project.map(git::project).transpose()?.map(|p| p.root);
    let mut overview = scan(project.as_deref(), library, |path, db, pinned| {
        let (status, task_counts) = db.task_counts()?;
        let (project, base, branch) = match pinned {
            Some(p) => (Some(p.root), Some(p.base), p.branch),
            None => (None, None, None),
        };
        Ok(Run {
            metadata: db.project_run_metadata()?,
            driver_state: background::status(path).ok().map(|s| s.state),
            live_sessions: qiao_mcp::sessions::live_count(path).ok(),
            usage: db.usage().ok(),
            database: path.to_owned(),
            project,
            base,
            branch,
            status,
            task_counts,
        })
    })?;
    overview.runs.sort_by(|a, b| {
        b.metadata
            .latest_activity
            .cmp(&a.metadata.latest_activity)
            .then_with(|| a.database.cmp(&b.database))
    });
    Ok(Listing { project, overview })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn library_wide_discovery_shares_one_database_limit_across_directories() -> Result<()> {
        let library = tempfile::tempdir()?;
        for child in ["a", "b"] {
            let dir = library.path().join(child);
            fs::create_dir(&dir)?;
            for i in 0..DATABASE_LIMIT / 2 {
                fs::write(dir.join(format!("{i}.db")), b"invalid")?;
            }
        }
        Inbox::open(&library.path().join("z.sqlite"))?;
        let overview = list(None, library.path())?.overview;
        assert!(overview.truncated);
        assert_eq!(overview.skipped, DATABASE_LIMIT);
        assert!(overview.runs.is_empty());
        Ok(())
    }
}
