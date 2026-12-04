//! Git observations only. All commands use GIT_OPTIONAL_LOCKS=0, including status.
use crate::git;
use anyhow::{Result, ensure};
use qiao_core::{Inbox, pipeline::Project, radar::RadarTask};
use qiao_protocol::collisions::{CollisionReport, CollisionTask, Overlap, Severity, Touch};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

#[derive(Default)]
struct Observed {
    tracked_dirty: bool,
    untracked: bool,
    committed: bool,
}

impl Observed {
    fn strong(&self) -> bool {
        self.committed || self.tracked_dirty
    }

    fn touch(&self) -> Touch {
        match (self.committed, self.tracked_dirty || self.untracked) {
            (true, true) => Touch::Both,
            (true, false) => Touch::Committed,
            _ => Touch::Dirty,
        }
    }
}

type Paths = BTreeMap<String, Observed>;

fn diff_names(root: &Path, args: &[&str]) -> Result<Vec<String>> {
    let mut cmd = vec![
        "diff",
        "--name-only",
        "--no-renames",
        "--no-ext-diff",
        "--no-textconv",
        "-z",
    ];
    cmd.extend_from_slice(args);
    cmd.push("--");
    git::git_bytes(root, &cmd)?
        .split(|b| *b == 0)
        .filter(|p| !p.is_empty())
        .map(|p| Ok(std::str::from_utf8(p)?.to_owned()))
        .collect()
}

fn working_paths(project: &Project, tree: &Path) -> Result<Paths> {
    let mut paths = Paths::new();
    ensure!(
        tree.canonicalize()? == git::project_root(tree)?
            && git::common_dir(tree)? == git::common_dir(project.git_root()?)?,
        "unexpected worktree"
    );
    let dirty = git::git_bytes(
        tree,
        &[
            "status",
            "--porcelain=v1",
            "-uall",
            "-z",
            "--no-renames",
            "--ignore-submodules=none",
        ],
    )?;
    for entry in dirty.split(|b| *b == 0).filter(|e| !e.is_empty()) {
        ensure!(
            entry.len() > 3 && entry[2] == b' ',
            "invalid porcelain record"
        );
        let path = std::str::from_utf8(&entry[3..])?.to_owned();
        let seen = paths.entry(path).or_default();
        if entry.starts_with(b"?? ") {
            seen.untracked = true;
        } else {
            seen.tracked_dirty = true;
        }
    }
    // A working file can revert an earlier commit, disappearing from the net diff.
    for path in diff_names(tree, &[&project.base, "HEAD"])? {
        paths.entry(path).or_default().committed = true;
    }
    for path in diff_names(tree, &[&project.base])? {
        let seen = paths.entry(path).or_default();
        if !seen.committed {
            seen.tracked_dirty = true;
        }
    }
    Ok(paths)
}

fn observe(project: &Project, task: &RadarTask) -> (Paths, bool) {
    let mut paths = Paths::new();
    let mut readable = true;
    let pinned = task.commit.as_ref().filter(|_| task.status == "completed");
    if let Some(commit) = pinned {
        match git::validate_commit(project, commit)
            .and_then(|()| diff_names(project.git_root()?, &[&project.base, commit]))
        {
            Ok(names) => {
                for name in names {
                    paths.entry(name).or_default().committed = true;
                }
            }
            Err(_) => readable = false,
        }
    }
    // A pinned candidate remains observable after its worktree disappears.
    // A recorded native cwd can also contain edits made after the commit.
    let worktree = task.native_cwd.as_deref().or_else(|| {
        if pinned.is_none() {
            task.worktree.as_deref()
        } else {
            None
        }
    });
    if let Some(tree) = worktree {
        match working_paths(project, tree) {
            Ok(working) => {
                for (name, seen) in working {
                    let out = paths.entry(name).or_default();
                    out.committed |= seen.committed;
                    out.tracked_dirty |= seen.tracked_dirty;
                    out.untracked |= seen.untracked;
                }
            }
            Err(_) => readable = false,
        }
    } else if pinned.is_none() {
        readable = false;
    }
    (paths, readable)
}

pub(crate) fn report(db: &Path) -> Result<CollisionReport> {
    let inbox = Inbox::open_read_only(db)?;
    let project = inbox.project()?;
    let inputs = inbox.radar_inputs()?;
    let parallel = |a, b| {
        a != b && !inputs.dependencies.contains(&(a, b)) && !inputs.dependencies.contains(&(b, a))
    };
    let mut report = CollisionReport {
        checked_at: chrono::Utc::now().to_rfc3339(),
        parallel_tasks: Vec::new(),
        unreadable_tasks: Vec::new(),
        overlaps: Vec::new(),
    };
    let mut files: BTreeMap<String, Vec<(&RadarTask, Observed)>> = BTreeMap::new();
    for task in &inputs.tasks {
        if !inputs.tasks.iter().any(|other| parallel(task.id, other.id)) {
            continue;
        }
        report.parallel_tasks.push(task.id);
        let (paths, readable) = project
            .as_ref()
            .map(|p| observe(p, task))
            .unwrap_or_default();
        if !readable {
            report.unreadable_tasks.push(task.id);
        }
        for (path, touch) in paths {
            files.entry(path).or_default().push((task, touch));
        }
    }
    report.overlaps = files
        .into_iter()
        .filter_map(|(path, rows)| overlap(path, rows, &parallel))
        .collect();
    Ok(report)
}

fn overlap(
    path: String,
    rows: Vec<(&RadarTask, Observed)>,
    parallel: &impl Fn(i64, i64) -> bool,
) -> Option<Overlap> {
    let mut participants = BTreeSet::new();
    let mut high = false;
    for (i, (task, seen)) in rows.iter().enumerate() {
        for (peer, other) in &rows[i + 1..] {
            if parallel(task.id, peer.id) {
                participants.extend([task.id, peer.id]);
                high |= seen.strong() && other.strong();
            }
        }
    }
    if participants.is_empty() {
        return None;
    }
    let tasks = rows
        .into_iter()
        .filter(|(task, _)| participants.contains(&task.id))
        .map(|(t, seen)| CollisionTask {
            task_id: t.id,
            attempt: t.attempt,
            agent: t.agent.clone(),
            status: t.status.clone(),
            touch: seen.touch(),
        })
        .collect();
    Some(Overlap {
        path,
        tasks,
        severity: if high {
            Severity::High
        } else {
            Severity::Warning
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_related_commits_and_an_untracked_peer_are_only_a_warning() {
        let task = |id| RadarTask {
            id,
            agent: "test".into(),
            attempt: 1,
            status: "claimed".into(),
            commit: None,
            worktree: None,
            native_cwd: None,
        };
        let (a, b, c) = (task(1), task(2), task(3));
        let committed = || Observed {
            committed: true,
            ..Observed::default()
        };
        let dirty = Observed {
            untracked: true,
            ..Observed::default()
        };
        let parallel = |a, b| a == 3 || b == 3;
        assert!(
            overlap(
                "shared".into(),
                vec![(&a, committed()), (&b, committed())],
                &parallel
            )
            .is_none()
        );
        let overlap = overlap(
            "shared".into(),
            vec![(&a, committed()), (&b, committed()), (&c, dirty)],
            &parallel,
        )
        .unwrap();
        assert!(matches!(overlap.severity, Severity::Warning));
        assert_eq!(overlap.tasks.len(), 3);
    }
}
