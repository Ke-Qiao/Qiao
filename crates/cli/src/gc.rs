use crate::{background, git};
use anyhow::{Context, Result, ensure};
use chrono::{DateTime, Utc};
use qiao_core::{Inbox, pipeline::Project};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::ErrorKind,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Default, clap::Args, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Options {
    /// Clean a single run database.
    #[arg(long, conflicts_with = "library")]
    pub run: Option<PathBuf>,
    /// Scan named run directories and loose run databases in this library.
    #[arg(long)]
    pub library: Option<PathBuf>,
    /// Minimum number of days since the last run activity.
    #[arg(long)]
    #[serde(alias = "older_than_days")]
    pub older_than: Option<u32>,
    #[arg(long)]
    pub keep_latest_attempt: bool,
    #[arg(long)]
    pub dry_run: bool,
}

#[derive(Default, Serialize)]
pub struct Report {
    dry_run: bool,
    removed_worktrees: Vec<PathBuf>,
    pruned_refs: Vec<String>,
    removed_logs: Vec<PathBuf>,
    reclaimed_bytes: u64,
    planned_worktrees: Vec<PathBuf>,
    planned_refs: Vec<String>,
    planned_logs: Vec<PathBuf>,
    planned_bytes: u64,
    skipped_active_runs: Vec<PathBuf>,
    skipped_runs: BTreeMap<PathBuf, String>,
    pub errors: BTreeMap<PathBuf, String>,
}

pub fn clean(bound: &Path, opts: &Options) -> Result<Report> {
    ensure!(
        opts.library.is_none() || opts.run.is_none(),
        "choose run or library"
    );
    let mut report = Report {
        dry_run: opts.dry_run,
        ..Default::default()
    };
    let mut databases = Vec::new();
    if let Some(lib) = &opts.library {
        ensure!(
            fs::symlink_metadata(lib)?.is_dir(),
            "expected a real library directory"
        );
        databases.extend(
            qiao_mcp::library::databases(lib, None)?
                .into_iter()
                .map(|(_, p)| p),
        );
        for e in fs::read_dir(lib)? {
            let e = e?;
            let p = e.path();
            if e.file_type()?.is_file()
                && matches!(
                    p.extension().and_then(|x| x.to_str()),
                    Some("db" | "sqlite" | "sqlite3")
                )
                && Inbox::open_read_only_with_timeout(&p, Duration::ZERO).is_ok()
            {
                databases.push(p);
            }
        }
    } else {
        databases.push(opts.run.as_deref().unwrap_or(bound).to_owned());
    }
    databases.sort();
    for db in databases {
        if let Err(err) = clean_one(&db, opts, &mut report) {
            report.errors.insert(db, format!("{err:#}"));
        }
    }
    Ok(report)
}

fn clean_one(db: &Path, opts: &Options, report: &mut Report) -> Result<()> {
    let inbox = Inbox::open_read_only(db)?;
    let meta = fs::symlink_metadata(db)?;
    ensure!(meta.nlink() == 1, "refusing aliased database");
    let db = db.canonicalize()?;
    let owner = inbox.owns_run_artifacts()?;
    if owner == Some(false) {
        report.skipped_runs.insert(db, "copied_database".into());
        return Ok(());
    }
    let legacy_verified =
        owner.is_some() || inbox.project()?.is_none() || background::legacy_artifact_owner(&db)?;
    let mut inspect = || -> Result<()> {
        let ids: Vec<_> = inbox
            .inventory_tasks()?
            .1
            .into_iter()
            .map(|t| t.id)
            .collect();
        let Some(_locks) = background::cleanup_locks(&db, &ids, opts.dry_run || !legacy_verified)?
        else {
            report.skipped_active_runs.push(db.clone());
            return Ok(());
        };
        let (status, counts) = inbox.task_counts()?;
        if counts.get("claimed").copied().unwrap_or(0) > 0
            || inbox.approval_state()?.is_some_and(|s| s.0 == "applying")
        {
            report.skipped_active_runs.push(db.clone());
            return Ok(());
        }
        if !legacy_verified {
            report
                .skipped_runs
                .insert(db.clone(), "unverified_legacy_database".into());
            return Ok(());
        }
        let current = fs::symlink_metadata(&db)?;
        ensure!(
            current.dev() == meta.dev() && current.ino() == meta.ino(),
            "run database was replaced during cleanup"
        );
        if !matches!(status, "completed" | "cancelled" | "failed")
            || (status == "failed" && counts.contains_key("queued"))
        {
            report.skipped_runs.insert(db.clone(), status.into());
            return Ok(());
        }
        if let Some(days) = opts.older_than.filter(|d| *d > 0) {
            let latest = match inbox.project_run_metadata()?.latest_activity {
                Some(stamp) => DateTime::parse_from_rfc3339(&stamp)?.to_utc(),
                None => DateTime::<Utc>::from(meta.modified()?),
            };
            if Utc::now().signed_duration_since(latest).num_days() < i64::from(days) {
                report
                    .skipped_runs
                    .insert(db.clone(), "younger_than_cutoff".into());
                return Ok(());
            }
        }
        let pinned = inbox.project()?;
        if let Some(project) = &pinned {
            ensure!(
                git::project_root(project.git_root()?)? == project.git_root()?,
                "project checkout moved"
            );
            // RFC 4.5 / C10: never prune runs protected by active delivery queue entries,
            // pending ticket dependencies, or active child run dependencies.
            if let Ok(Some(prot)) = crate::coord::gc_protection_for_project(&project.root) {
                let protected_uuid = inbox
                    .run_uuid()?
                    .is_some_and(|u| prot.protected_run_uuids.contains(&u));
                if protected_uuid || prot.protected_db_paths.contains(&db) {
                    report.skipped_active_runs.push(db.clone());
                    return Ok(());
                }
            }
        }
        clean_git(&inbox, &db, pinned.as_ref(), opts, report)?;
        if !opts.keep_latest_attempt
            && let Some(log) = background::read_log(&db)?
        {
            let bytes = log.metadata()?.len();
            let path = background::existing_directory(&db)?.join("driver.log");
            report.planned_bytes += bytes;
            report.planned_logs.push(path.clone());
            if !opts.dry_run {
                fs::remove_file(&path)?;
                report.removed_logs.push(path);
                report.reclaimed_bytes += bytes;
            }
        }
        Ok(())
    };
    if opts.dry_run {
        inspect()?;
    } else if inbox.with_cleanup_reservation(inspect)?.is_none() {
        report.skipped_active_runs.push(db);
    }
    Ok(())
}

fn clean_git(
    inbox: &Inbox,
    db: &Path,
    pinned: Option<&Project>,
    opts: &Options,
    report: &mut Report,
) -> Result<()> {
    let mut trees = BTreeMap::new();
    let mut keep = BTreeSet::new();
    let mut latest = BTreeMap::new();
    for t in inbox.inventory_tasks()?.1 {
        let candidate = inbox.task_contract(t.id)?.required_output
            == qiao_core::contracts::RequiredOutput::GitCandidate;
        let attempts = inbox.attempts(t.id)?;
        let last = attempts.last().context("missing current attempt")?.number;
        latest.insert(t.id, last);
        for a in attempts {
            // Standalone text workers also record a cwd. Only a Git candidate task owns a tree.
            if !candidate {
                continue;
            }
            let path = a
                .worktree
                .or_else(|| pinned.and(a.native_process).map(|p| p.cwd.into()));
            if let Some(path) = path
                && pinned.is_none_or(|p| path != p.root)
            {
                if opts.keep_latest_attempt && a.number == last {
                    keep.insert(path.clone());
                }
                trees.insert(path, (t.id, a.number));
            }
        }
    }
    let require_owner = pinned.is_none() || inbox.owns_run_artifacts()?.is_some();
    let mut plans = Vec::new();
    for (path, (task, attempt)) in trees {
        if keep.contains(&path) {
            continue;
        }
        match fs::symlink_metadata(&path) {
            Err(e) if e.kind() == ErrorKind::NotFound && pinned.is_none() => continue,
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            result => {
                result?;
            }
        }
        let project = match pinned {
            Some(p) => inbox.attempt_project(p, task, attempt)?,
            None => git::worktree_origin(&path)?,
        };
        let Some(admin) = git::cleanup_tree(&project, db, task, &path, require_owner)? else {
            continue;
        };
        let bytes = if path.try_exists()? {
            tree_bytes(&path)?
        } else {
            0
        } + tree_bytes(&admin)?;
        plans.push((project, path, task, bytes));
    }
    let mut refs = Vec::new();
    if let Some(project) = pinned
        && let Some(uuid) = inbox.run_uuid()?
    {
        for (name, oid) in git::run_refs(project, &uuid)? {
            if opts.keep_latest_attempt {
                // Unknown ref kinds may protect the retained attempt. Only release known older snapshots.
                let suffix = name.strip_prefix(&format!("refs/qiao/runs/{uuid}/snapshots/"));
                let old = suffix
                    .and_then(|s| s.split_once('/'))
                    .and_then(|(t, s)| {
                        Some((
                            t.parse::<i64>().ok()?,
                            s.split_once("-v")?.0.parse::<u32>().ok()?,
                        ))
                    })
                    .is_some_and(|(t, n)| latest.get(&t).is_some_and(|last| n < *last));
                if !old {
                    continue;
                }
            }
            refs.push((name, oid));
        }
    }
    let mut pruned = BTreeSet::new();
    for (project, path, task, bytes) in &plans {
        report.planned_worktrees.push(path.clone());
        report.planned_bytes += bytes;
        if !opts.dry_run {
            git::cleanup_tree(project, db, *task, path, require_owner)?
                .context("worktree registration changed before removal")?;
            git::remove_worktree(project, path)?;
            report.removed_worktrees.push(path.clone());
            report.reclaimed_bytes += bytes;
            pruned.insert(project.git_root()?);
        }
    }
    for root in pruned {
        git::prune_worktrees(root)?;
    }
    for (name, oid) in refs {
        report.planned_refs.push(name.clone());
        if !opts.dry_run {
            git::remove_run_ref(
                pinned.context("ref requires a pinned project")?,
                &name,
                &oid,
            )?;
            report.pruned_refs.push(name);
        }
    }
    Ok(())
}

fn tree_bytes(path: &Path) -> Result<u64> {
    let mut pending = vec![path.to_owned()];
    let mut bytes = 0;
    while let Some(p) = pending.pop() {
        let m = fs::symlink_metadata(&p)?;
        if m.is_dir() {
            for child in fs::read_dir(p)? {
                pending.push(child?.path());
            }
        } else if m.nlink() == 1 {
            bytes += m.len();
        }
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn size_excludes_shared_file_contents_and_never_follows_a_link() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let tree = tmp.path().join("tree");
        fs::create_dir(&tree)?;
        let outside = tmp.path().join("outside");
        fs::write(&outside, vec![0; 8192])?;
        fs::write(tree.join("one"), b"123")?;
        fs::hard_link(&outside, tree.join("shared"))?;
        let link = tree.join("alias");
        std::os::unix::fs::symlink(&outside, &link)?;
        assert_eq!(tree_bytes(&tree)?, 3 + fs::symlink_metadata(link)?.len());
        Ok(())
    }
}
