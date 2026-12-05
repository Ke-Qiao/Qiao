//! Project-wide collision radar: scans intra-run and cross-run coding attempts (L1 + L2 + L4-A).
use super::{merge_tree, open_store, sync_run_record_if_present};
use crate::git;
use anyhow::Result;
use qiao_core::{Inbox, crypto::sha256_hex, pipeline::Project, radar::RadarTask, state_machine::now_epoch_ms};
use qiao_protocol::{
    collisions::Touch,
    coordination::*,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

#[derive(Default, Clone)]
struct ObservedPath {
    tracked_dirty: bool,
    untracked: bool,
    committed: bool,
}

impl ObservedPath {
    fn touch(&self) -> Touch {
        match (self.committed, self.tracked_dirty || self.untracked) {
            (true, true) => Touch::Both,
            (true, false) => Touch::Committed,
            _ => Touch::Dirty,
        }
    }

    fn is_committed_or_tracked(&self) -> bool {
        self.committed || self.tracked_dirty
    }
}

struct UnitSnapshot {
    run_uuid: String,
    relation_mode: RunRelationMode,
    alternative_group: Option<String>,
    base_oid: String,
    task_id: i64,
    attempt: u32,
    agent: String,
    status: String,
    is_final: bool,
    snapshot_commit: Option<String>,
    paths: BTreeMap<String, ObservedPath>,
    expected_paths: BTreeSet<String>,
}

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

fn working_paths(project: &Project, tree: &Path) -> Result<BTreeMap<String, ObservedPath>> {
    let mut paths: BTreeMap<String, ObservedPath> = BTreeMap::new();
    anyhow::ensure!(
        tree.canonicalize()? == git::project_root(tree)?
            && git::common_dir(tree)? == git::common_dir(&project.root)?,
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
        if entry.len() <= 3 || entry[2] != b' ' {
            continue;
        }
        let path = std::str::from_utf8(&entry[3..])?.to_owned();
        let seen = paths.entry(path).or_default();
        if entry.starts_with(b"?? ") {
            seen.untracked = true;
        } else {
            seen.tracked_dirty = true;
        }
    }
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

fn observe_task(
    project: &Project,
    task: &RadarTask,
) -> (BTreeMap<String, ObservedPath>, Option<String>, bool) {
    let mut paths: BTreeMap<String, ObservedPath> = BTreeMap::new();
    let mut readable = true;
    let mut snapshot_commit = None;

    let pinned = task.commit.as_ref().filter(|_| task.status == "completed");
    if let Some(commit) = pinned {
        match git::validate_commit(project, commit)
            .and_then(|()| diff_names(&project.root, &[&project.base, commit]))
        {
            Ok(names) => {
                for name in names {
                    paths.entry(name).or_default().committed = true;
                }
                snapshot_commit = Some(commit.clone());
            }
            Err(_) => readable = false,
        }
    }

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
                if let Ok(ephemeral) = merge_tree::capture_ephemeral_commit(project, tree) {
                    snapshot_commit = Some(ephemeral);
                }
            }
            Err(_) => readable = false,
        }
    } else if pinned.is_none() {
        readable = false;
    }
    (paths, snapshot_commit, readable)
}

fn collision_id_for(scope: CollisionScope, path: &str, participants: &[(String, i64)]) -> String {
    let mut sorted: Vec<String> = participants
        .iter()
        .map(|(r, t)| format!("{r}:{t}"))
        .collect();
    sorted.sort();
    sorted.dedup();
    let raw = format!("{}:{}:{}", scope.as_str(), path, sorted.join(","));
    format!("col_{}", &sha256_hex(raw.as_bytes())[..16])
}

pub fn scan(
    project_root: &Path,
    filter_run_uuid: Option<&str>,
) -> Result<CoordCollisionsResponse> {
    let root = git::project_root(project_root)?;
    let (project_id, mut store) = open_store(&root)?;

    // Refresh all registered non-terminal runs from their run.sqlite first.
    let registered = store.list_runs(false)?;
    for run in &registered {
        let _ = sync_run_record_if_present(&mut store, &run.db_path);
    }
    let runs = store.list_runs(false)?;
    let now = now_epoch_ms();

    let mut scanned_runs = Vec::new();
    let mut unreadable_runs = Vec::new();
    let mut units: Vec<UnitSnapshot> = Vec::new();
    // Track intra-run dependencies so we don't flag serial ancestor/descendant coding tasks within a run.
    let mut intra_deps: BTreeMap<String, BTreeSet<(i64, i64)>> = BTreeMap::new();

    for run in &runs {
        if matches!(
            run.run_status.as_str(),
            "delivered" | "cancelled" | "superseded"
        ) {
            continue;
        }
        let expected_paths: BTreeSet<String> = store
            .expected_paths_for_run(&run.run_uuid)?
            .into_iter()
            .collect();
        let Ok(inbox) = Inbox::open_read_only(&run.db_path) else {
            unreadable_runs.push(run.run_uuid.clone());
            continue;
        };
        let Ok(Some(project)) = inbox.project() else {
            unreadable_runs.push(run.run_uuid.clone());
            continue;
        };
        scanned_runs.push(run.run_uuid.clone());

        // If the run has a completed/verified integration candidate, represent the run by that final candidate
        // for cross-run comparison (while still observing coding tasks for intra-run comparison).
        let mut added_run_candidate = false;
        if let Some(cand_oid) = &run.candidate_oid
            && git::validate_commit(&project, cand_oid).is_ok()
            && let Ok(names) = diff_names(&project.root, &[&project.base, cand_oid])
        {
            let mut paths = BTreeMap::new();
            let mut obs_files = Vec::new();
            for name in names {
                let hunks = merge_tree::base_hunks_for_path(
                    &project.root,
                    &project.base,
                    cand_oid,
                    &name,
                )
                .unwrap_or_default();
                obs_files.push(ObservedFileChange {
                    path: name.clone(),
                    touch: Touch::Committed,
                    base_hunks: hunks,
                    symbols: vec![],
                });
                paths.insert(
                    name,
                    ObservedPath {
                        committed: true,
                        ..Default::default()
                    },
                );
            }
            let _ = store.upsert_observed_changes(
                &run.run_uuid,
                0,
                1,
                &project.base,
                Some(cand_oid),
                true,
                &obs_files,
            );
            units.push(UnitSnapshot {
                run_uuid: run.run_uuid.clone(),
                relation_mode: run.relation_mode,
                alternative_group: run.alternative_group.clone(),
                base_oid: project.base.clone(),
                task_id: run.candidate_task_id.unwrap_or(0),
                attempt: 1,
                agent: "integrator".into(),
                status: run.run_status.clone(),
                is_final: true,
                snapshot_commit: Some(cand_oid.clone()),
                paths,
                expected_paths: expected_paths.clone(),
            });
            added_run_candidate = true;
        }

        let units_before = units.len();
        if !added_run_candidate && let Ok(inputs) = inbox.radar_inputs() {
            intra_deps.insert(run.run_uuid.clone(), inputs.dependencies);
            for task in inputs.tasks {
                let (paths, snapshot_commit, readable) = observe_task(&project, &task);
                if !readable && !unreadable_runs.contains(&run.run_uuid) {
                    unreadable_runs.push(run.run_uuid.clone());
                }
                let mut obs_files = Vec::new();
                for (name, seen) in &paths {
                    let hunks = snapshot_commit
                        .as_deref()
                        .and_then(|snap| {
                            merge_tree::base_hunks_for_path(&project.root, &project.base, snap, name)
                                .ok()
                        })
                        .unwrap_or_default();
                    obs_files.push(ObservedFileChange {
                        path: name.clone(),
                        touch: seen.touch(),
                        base_hunks: hunks,
                        symbols: vec![],
                    });
                }
                let _ = store.upsert_observed_changes(
                    &run.run_uuid,
                    task.id,
                    task.attempt,
                    &project.base,
                    snapshot_commit.as_deref(),
                    task.status == "completed",
                    &obs_files,
                );
                units.push(UnitSnapshot {
                    run_uuid: run.run_uuid.clone(),
                    relation_mode: run.relation_mode,
                    alternative_group: run.alternative_group.clone(),
                    base_oid: project.base.clone(),
                    task_id: task.id,
                    attempt: task.attempt,
                    agent: task.agent,
                    status: task.status.clone(),
                    is_final: task.status == "completed",
                    snapshot_commit,
                    paths,
                    expected_paths: expected_paths.clone(),
                });
            }
        }
        if !added_run_candidate && units.len() == units_before && !expected_paths.is_empty() {
            // Run has declared expected paths before any coding task started.
            units.push(UnitSnapshot {
                run_uuid: run.run_uuid.clone(),
                relation_mode: run.relation_mode,
                alternative_group: run.alternative_group.clone(),
                base_oid: run.base_oid.clone(),
                task_id: 0,
                attempt: 1,
                agent: "planner".into(),
                status: run.run_status.clone(),
                is_final: false,
                snapshot_commit: None,
                paths: BTreeMap::new(),
                expected_paths,
            });
        }
    }

    // Pairwise analysis: L1 path overlap -> L2 common-ancestor hunks -> L4-A merge-tree
    let mut collisions: BTreeMap<String, CoordCollisionRecord> = BTreeMap::new();
    for i in 0..units.len() {
        for j in (i + 1)..units.len() {
            let a = &units[i];
            let b = &units[j];
            let same_run = a.run_uuid == b.run_uuid;
            if same_run {
                if a.task_id == b.task_id {
                    continue;
                }
                if let Some(deps) = intra_deps.get(&a.run_uuid)
                    && (deps.contains(&(a.task_id, b.task_id))
                        || deps.contains(&(b.task_id, a.task_id)))
                {
                    continue;
                }
            }
            let scope = if same_run {
                CollisionScope::IntraRun
            } else {
                CollisionScope::CrossRun
            };

            let observed_overlap: Vec<String> = a
                .paths
                .keys()
                .filter(|p| b.paths.contains_key(*p))
                .cloned()
                .collect();
            let expected_only: Vec<String> = a
                .expected_paths
                .intersection(&b.expected_paths)
                .filter(|p| !observed_overlap.contains(*p))
                .cloned()
                .collect();

            if observed_overlap.is_empty() && expected_only.is_empty() {
                continue;
            }

            let is_alternative_pair = !same_run
                && a.relation_mode == RunRelationMode::Alternative
                && b.relation_mode == RunRelationMode::Alternative
                && a.alternative_group.is_some()
                && a.alternative_group == b.alternative_group;

            // Compute common merge base & L4-A merge-tree once for the pair if observed paths overlap.
            let common_base = if a.base_oid == b.base_oid {
                Some(a.base_oid.clone())
            } else {
                merge_tree::merge_base(&root, &a.base_oid, &b.base_oid)?
            };
            let pair_merge_conflicts: BTreeSet<String> = if !observed_overlap.is_empty()
                && !is_alternative_pair
                && let (Some(base), Some(ca), Some(cb)) = (
                    common_base.as_deref(),
                    a.snapshot_commit.as_deref(),
                    b.snapshot_commit.as_deref(),
                ) {
                match merge_tree::merge_tree_check(&root, base, ca, cb)? {
                    merge_tree::MergeTreeOutcome::Conflicted { paths } => {
                        paths.into_iter().collect()
                    }
                    _ => BTreeSet::new(),
                }
            } else {
                BTreeSet::new()
            };

            for path in observed_overlap {
                let seen_a = &a.paths[&path];
                let seen_b = &b.paths[&path];
                let hunks_a = common_base
                    .as_deref()
                    .zip(a.snapshot_commit.as_deref())
                    .and_then(|(base, snap)| merge_tree::base_hunks_for_path(&root, base, snap, &path).ok())
                    .unwrap_or_default();
                let hunks_b = common_base
                    .as_deref()
                    .zip(b.snapshot_commit.as_deref())
                    .and_then(|(base, snap)| merge_tree::base_hunks_for_path(&root, base, snap, &path).ok())
                    .unwrap_or_default();
                let dist = merge_tree::min_hunk_distance(&hunks_a, &hunks_b);
                let mt_conflict = pair_merge_conflicts.contains(&path);

                let (level, severity, state) = if is_alternative_pair {
                    (
                        DetectionLevel::L1Path,
                        CoordSeverity::Info,
                        CollisionState::Intentional,
                    )
                } else if mt_conflict {
                    let sev = if a.is_final
                        || b.is_final
                        || (seen_a.is_committed_or_tracked() && seen_b.is_committed_or_tracked())
                    {
                        CoordSeverity::High
                    } else {
                        CoordSeverity::Medium
                    };
                    (DetectionLevel::L4MergeTree, sev, CollisionState::Open)
                } else if let Some(d) = dist {
                    if d <= 3 {
                        (
                            DetectionLevel::L2Hunk,
                            CoordSeverity::Medium,
                            CollisionState::Monitoring,
                        )
                    } else {
                        (
                            DetectionLevel::L2Hunk,
                            CoordSeverity::Low,
                            CollisionState::Monitoring,
                        )
                    }
                } else {
                    (
                        DetectionLevel::L1Path,
                        CoordSeverity::Low,
                        CollisionState::Monitoring,
                    )
                };

                let cid = collision_id_for(
                    scope,
                    &path,
                    &[(a.run_uuid.clone(), a.task_id), (b.run_uuid.clone(), b.task_id)],
                );
                collisions.insert(
                    cid.clone(),
                    CoordCollisionRecord {
                        collision_id: cid,
                        scope,
                        detection_level: level,
                        severity,
                        state,
                        path,
                        symbol: None,
                        participants: vec![
                            CoordCollisionParticipant {
                                run_uuid: a.run_uuid.clone(),
                                task_id: a.task_id,
                                attempt: a.attempt,
                                agent: a.agent.clone(),
                                status: a.status.clone(),
                                touch: seen_a.touch(),
                                base_hunks: hunks_a,
                            },
                            CoordCollisionParticipant {
                                run_uuid: b.run_uuid.clone(),
                                task_id: b.task_id,
                                attempt: b.attempt,
                                agent: b.agent.clone(),
                                status: b.status.clone(),
                                touch: seen_b.touch(),
                                base_hunks: hunks_b,
                            },
                        ],
                        merge_tree_conflict: mt_conflict,
                        first_seen_ms: now,
                        updated_at_ms: now,
                    },
                );
            }

            for path in expected_only {
                let cid = collision_id_for(
                    scope,
                    &path,
                    &[(a.run_uuid.clone(), a.task_id), (b.run_uuid.clone(), b.task_id)],
                );
                collisions.entry(cid.clone()).or_insert_with(|| CoordCollisionRecord {
                    collision_id: cid,
                    scope,
                    detection_level: DetectionLevel::L1Path,
                    severity: CoordSeverity::Info,
                    state: if is_alternative_pair {
                        CollisionState::Intentional
                    } else {
                        CollisionState::Monitoring
                    },
                    path,
                    symbol: None,
                    participants: vec![
                        CoordCollisionParticipant {
                            run_uuid: a.run_uuid.clone(),
                            task_id: a.task_id,
                            attempt: a.attempt,
                            agent: a.agent.clone(),
                            status: a.status.clone(),
                            touch: Touch::Dirty,
                            base_hunks: vec![],
                        },
                        CoordCollisionParticipant {
                            run_uuid: b.run_uuid.clone(),
                            task_id: b.task_id,
                            attempt: b.attempt,
                            agent: b.agent.clone(),
                            status: b.status.clone(),
                            touch: Touch::Dirty,
                            base_hunks: vec![],
                        },
                    ],
                    merge_tree_conflict: false,
                    first_seen_ms: now,
                    updated_at_ms: now,
                });
            }
        }
    }

    let records: Vec<CoordCollisionRecord> = collisions.into_values().collect();
    store.replace_collisions(&records)?;
    let persisted = store.list_collisions(filter_run_uuid, false)?;

    Ok(CoordCollisionsResponse {
        project_id,
        checked_at: chrono::Utc::now().to_rfc3339(),
        collisions: persisted,
        scanned_runs,
        unreadable_runs,
    })
}
