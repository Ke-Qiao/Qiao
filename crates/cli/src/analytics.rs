//! Replay uses only persisted clocks. Dependency waiting is measured separately
//! from active work so parallel branches do not inflate the critical path.
use crate::project_runs;
use anyhow::{Context, Result, ensure};
use chrono::{DateTime, SecondsFormat, Utc};
use qiao_core::{
    Inbox, RunEvent,
    activity::AttemptObservation,
    retry::{Attempt, ConflictResolution},
    view::{Edge, Snapshot},
};
use serde::{Deserialize, Serialize};
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

pub(super) struct History {
    pub snapshot: Snapshot,
    pub events: Vec<RunEvent>,
    pub attempts: BTreeMap<i64, Vec<Attempt>>,
    observations: BTreeMap<(i64, u32), AttemptObservation>,
}

impl History {
    pub fn read(db: &Inbox) -> Result<Self> {
        let snapshot = db.snapshot()?;
        let mut events = Vec::new();
        let mut after = 0;
        while after < snapshot.cursor {
            let page = db.events(after, 1000)?;
            after = page.last().context("incomplete run journal")?.seq;
            events.extend(page.into_iter().take_while(|e| e.seq <= snapshot.cursor));
        }
        let mut attempts = BTreeMap::new();
        for task in &snapshot.tasks {
            attempts.insert(task.id, db.attempts(task.id)?);
        }
        Ok(Self {
            snapshot,
            events,
            attempts,
            observations: db.attempt_observations()?,
        })
    }

    pub fn timeline(&self) -> Result<Timeline> {
        let mut by_task = BTreeMap::<i64, Vec<&RunEvent>>::new();
        let mut first = None;
        let mut last = None;
        for event in &self.events {
            if event.kind != "snapshot" {
                extend_range(&mut first, &mut last, millis(&event.timestamp)?);
            }
            if let Some(id) = event.task_id {
                by_task.entry(id).or_default().push(event);
            }
        }
        let mut spans = Vec::new();
        for task in &self.snapshot.tasks {
            let attempts = &self.attempts[&task.id];
            let takeovers = attempts.iter().enumerate().filter_map(|(index, a)| {
                self.observations
                    .get(&(task.id, a.number))
                    .filter(|o| o.takeover)
                    .map(|_| index)
            });
            let marks = transitions(
                by_task.remove(&task.id).unwrap_or_default(),
                attempts,
                takeovers,
            )?;
            for (attempt, mark) in attempts.iter().zip(marks) {
                let observation = self.observations.get(&(task.id, attempt.number));
                let activity_time = |s: Option<&String>| s.map(|s| millis(s)).transpose();
                let first_activity =
                    activity_time(observation.and_then(|o| o.first_activity.as_ref()))?;
                let last_activity =
                    activity_time(observation.and_then(|o| o.last_activity.as_ref()))?;
                let started = mark.started.or(attempt.started_at_ms).or(first_activity);
                let ended = mark.ended.or(attempt.ended_at_ms);
                for t in [mark.queued, started, ended, last_activity]
                    .into_iter()
                    .flatten()
                {
                    extend_range(&mut first, &mut last, t);
                }
                let resolver = attempt.resolution.as_ref().and_then(|r| match &r.action {
                    ConflictResolution::Agent(agent) => Some(agent),
                    _ => None,
                });
                let agent = resolver
                    .map(|a| &a.agent)
                    .or_else(|| observation.and_then(|o| o.executor.as_ref()))
                    .unwrap_or(&task.agent);
                let model = resolver
                    .and_then(|a| a.model.clone())
                    .or_else(|| observation.and_then(|o| o.model.clone()))
                    .or_else(|| attempt.requested_model.clone());
                let reasoning_effort = resolver
                    .and_then(|a| a.reasoning_effort.clone())
                    .or_else(|| attempt.requested_reasoning_effort.clone());
                let usage = attempt.usage.unwrap_or_default();
                spans.push(Span {
                    task_id: task.id,
                    node_slug: task.node_key.clone().unwrap_or_else(|| task.id.to_string()),
                    agent: agent.clone(),
                    attempt: attempt.number,
                    model,
                    reasoning_effort,
                    status: attempt.status.clone(),
                    queued_at: iso(mark.queued),
                    started_at: iso(started),
                    ended_at: iso(ended),
                    wait_ms: elapsed(mark.queued, started.or(ended)),
                    active_ms: elapsed(started, ended),
                    input_tokens: usage.input_tokens,
                    output_tokens: usage.output_tokens,
                    activity_count: observation.map_or(0, |o| o.activity_count),
                    cache_read_tokens: usage.cache_read_tokens,
                    revisions: mark.revisions,
                });
            }
        }
        let mut weights = BTreeMap::new();
        for span in &mut spans {
            if span.status == "claimed" && span.ended_at.is_none() {
                span.active_ms = elapsed(span.started_at.as_deref().map(millis).transpose()?, last);
            } else if span.status == "queued" {
                span.wait_ms = elapsed(span.queued_at.as_deref().map(millis).transpose()?, last);
            }
            let total = weights.entry(span.task_id).or_insert(0u64);
            *total = total.saturating_add(span.active_ms);
        }
        let bottleneck_task_id = weights
            .iter()
            .filter(|(_, w)| **w > 0)
            .max_by_key(|(id, w)| (*w, Reverse(*id)))
            .map(|(&id, _)| id);
        let terminal = self.snapshot.status == "cancelled"
            || (!spans.is_empty()
                && self
                    .snapshot
                    .tasks
                    .iter()
                    .all(|t| !matches!(t.status.as_str(), "queued" | "claimed")));
        Ok(Timeline {
            run_started_at: iso(first),
            run_ended_at: iso(if terminal { last } else { None }),
            total_duration_ms: elapsed(first, last),
            critical_path_task_ids: critical_path(&weights, &self.snapshot.edges)?,
            bottleneck_task_id,
            spans,
        })
    }
}

fn millis(text: &str) -> Result<i64> {
    Ok(DateTime::parse_from_rfc3339(text)
        .context("invalid recorded timestamp")?
        .timestamp_millis())
}

fn iso(ms: Option<i64>) -> Option<String> {
    ms.and_then(DateTime::<Utc>::from_timestamp_millis)
        .map(|t| t.to_rfc3339_opts(SecondsFormat::Millis, true))
}

fn elapsed(start: Option<i64>, end: Option<i64>) -> u64 {
    start
        .zip(end)
        .map_or(0, |(s, e)| e.saturating_sub(s).max(0) as u64)
}

fn extend_range(first: &mut Option<i64>, last: &mut Option<i64>, t: i64) {
    *first = Some(first.map_or(t, |s| s.min(t)));
    *last = Some(last.map_or(t, |e| e.max(t)));
}

#[derive(Default, Clone)]
struct Marks {
    queued: Option<i64>,
    started: Option<i64>,
    ended: Option<i64>,
    revisions: u64,
}

fn transitions(
    events: Vec<&RunEvent>,
    attempts: &[Attempt],
    mut takeovers: impl Iterator<Item = usize>,
) -> Result<Vec<Marks>> {
    let mut marks = vec![Marks::default(); attempts.len()];
    let mut index = 0;
    let mut previous = "";
    for event in events {
        if event.kind == "review_requested" {
            marks[index].revisions += 1;
            continue;
        }
        if event.kind == "snapshot" {
            // A migration saved the current state, not its transition time.
            previous = &event.status;
            continue;
        }
        if !matches!(
            event.kind.as_str(),
            "task_created" | "task_status" | "task_taken_over"
        ) {
            continue;
        }
        let time = millis(&event.timestamp)?;
        let status = event.status.as_str();
        // Unblocking a dependency can requeue a task without archiving an attempt.
        let archived = index + 1 < attempts.len()
            && match previous {
                "blocked" | "failed" | "completed" => attempts[index].status == previous,
                "claimed" => matches!(
                    attempts[index].status.as_str(),
                    "abandoned" | "lease_expired"
                ),
                _ => false,
            };
        let next = if event.kind == "task_taken_over" {
            // A takeover from an already claimed state produces no task_status
            // event. A takeover from queued/failed can produce both events.
            takeovers.next().unwrap_or(index)
        } else if archived && matches!(status, "queued" | "claimed") {
            index + 1
        } else {
            index
        };
        if next > index {
            marks[index].ended.get_or_insert(time);
            index = next;
            marks[index].queued = Some(time);
        }
        let mark = &mut marks[index];
        match status {
            "queued" => {
                mark.queued.get_or_insert(time);
                mark.ended = None;
            }
            "claimed" => {
                mark.started.get_or_insert(time);
                mark.ended = None;
            }
            "completed" | "failed" | "blocked" => mark.ended = Some(time),
            _ => (),
        }
        previous = status;
    }
    Ok(marks)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Timeline {
    run_started_at: Option<String>,
    run_ended_at: Option<String>,
    total_duration_ms: u64,
    critical_path_task_ids: Vec<i64>,
    bottleneck_task_id: Option<i64>,
    pub spans: Vec<Span>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Span {
    pub task_id: i64,
    node_slug: String,
    agent: String,
    pub attempt: u32,
    model: Option<String>,
    reasoning_effort: Option<String>,
    status: String,
    queued_at: Option<String>,
    started_at: Option<String>,
    ended_at: Option<String>,
    wait_ms: u64,
    active_ms: u64,
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    activity_count: usize,
    #[serde(skip)]
    cache_read_tokens: Option<u64>,
    #[serde(skip)]
    revisions: u64,
}

fn critical_path(weights: &BTreeMap<i64, u64>, edges: &[Edge]) -> Result<Vec<i64>> {
    // Topological order handles forward references and dynamically dispatched nodes.
    let mut counts: BTreeMap<_, _> = weights.keys().map(|&id| (id, 0usize)).collect();
    let mut children = BTreeMap::<i64, Vec<i64>>::new();
    for edge in edges {
        ensure!(
            weights.contains_key(&edge.from),
            "unknown dependency parent"
        );
        *counts
            .get_mut(&edge.to)
            .context("unknown dependency child")? += 1;
        children.entry(edge.from).or_default().push(edge.to);
    }
    let mut ready: BTreeSet<_> = counts
        .iter()
        .filter(|(_, n)| **n == 0)
        .map(|(&id, _)| id)
        .collect();
    let mut best: BTreeMap<_, _> = weights.iter().map(|(&id, &w)| (id, (w, 1usize))).collect();
    let mut parent = BTreeMap::new();
    let mut visited = 0;
    while let Some(id) = ready.pop_first() {
        visited += 1;
        for &child in children.get(&id).into_iter().flatten() {
            let (cost, depth) = best[&id];
            let candidate = (cost.saturating_add(weights[&child]), depth + 1);
            if candidate > best[&child]
                || (candidate == best[&child] && Some(&id) < parent.get(&child))
            {
                best.insert(child, candidate);
                parent.insert(child, id);
            }
            let degree = counts.get_mut(&child).unwrap();
            *degree -= 1;
            if *degree == 0 {
                ready.insert(child);
            }
        }
    }
    ensure!(visited == weights.len(), "cycle in recorded dependencies");
    let mut next = best
        .iter()
        .max_by_key(|(id, score)| (*score, Reverse(*id)))
        .map(|(&id, _)| id);
    let mut path = Vec::new();
    while let Some(id) = next {
        path.push(id);
        next = parent.get(&id).copied();
    }
    path.reverse();
    Ok(path)
}

pub fn timeline(path: &Path) -> Result<Timeline> {
    let db = Inbox::open_read_only(path)?;
    db.consistent_read(|| History::read(&db)?.timeline())
}

type GroupKey = (String, Option<String>, Option<String>);

#[derive(Default, Serialize)]
struct Metrics {
    attempts: u64,
    completed_attempts: u64,
    failed_attempts: u64,
    first_pass_rate: f64,
    avg_revisions_per_task: f64,
    median_active_ms: u64,
    total_input_tokens: u64,
    total_output_tokens: u64,
    cache_read_tokens: u64,
    approved_runs: u64,
    #[serde(skip)]
    durations: Vec<u64>,
    #[serde(skip)]
    tasks: u64,
    #[serde(skip)]
    revisions: u64,
    #[serde(skip)]
    first_finished: u64,
    #[serde(skip)]
    first_passes: u64,
}

#[derive(Default, Serialize)]
struct Summary {
    total_runs: usize,
    approved_runs: usize,
    failed_runs: usize,
    total_revisions: u64,
}

#[derive(Serialize)]
struct Group {
    agent: String,
    model: Option<String>,
    reasoning_effort: Option<String>,
    #[serde(flatten)]
    metrics: Metrics,
}

#[derive(Serialize)]
pub struct Analytics {
    project: PathBuf,
    library: PathBuf,
    summary: Summary,
    groups: Vec<Group>,
    skipped: usize,
    truncated: bool,
}

pub fn project(project: &Path, library: &Path) -> Result<Analytics> {
    let project = crate::git::workspace_root(project)?;
    let scan = project_runs::scan(Some(&project), library, |_, db, _| {
        db.consistent_read(|| {
            let history = History::read(db)?;
            Ok((
                history.timeline()?.spans,
                history.snapshot.approval.is_some(),
                history.snapshot.status == "failed",
            ))
        })
    })?;
    let mut summary = Summary {
        total_runs: scan.runs.len(),
        ..Default::default()
    };
    let mut groups = BTreeMap::<GroupKey, Metrics>::new();
    for (spans, approved, failed) in scan.runs {
        summary.approved_runs += usize::from(approved);
        summary.failed_runs += usize::from(failed);
        let mut seen = BTreeSet::new();
        let mut seen_tasks = BTreeSet::new();
        let reattempted: BTreeSet<_> = spans
            .iter()
            .filter(|s| s.attempt > 1)
            .map(|s| s.task_id)
            .collect();
        for span in spans {
            let key = (span.agent, span.model, span.reasoning_effort);
            let m = groups.entry(key.clone()).or_default();
            if seen.insert(key.clone()) && approved {
                m.approved_runs += 1;
            }
            m.tasks += u64::from(seen_tasks.insert((key, span.task_id)));
            m.attempts += 1;
            m.completed_attempts += u64::from(span.status == "completed");
            let failed = matches!(
                span.status.as_str(),
                "failed" | "abandoned" | "lease_expired"
            );
            m.failed_attempts += u64::from(failed);
            if span.attempt == 1 && (failed || span.status == "completed") {
                m.first_finished += 1;
                m.first_passes +=
                    u64::from(span.status == "completed" && !reattempted.contains(&span.task_id));
            }
            m.revisions += span.revisions;
            summary.total_revisions += span.revisions;
            if span.started_at.is_some() && span.ended_at.is_some() {
                m.durations.push(span.active_ms);
            }
            for (total, amount) in [
                (&mut m.total_input_tokens, span.input_tokens),
                (&mut m.total_output_tokens, span.output_tokens),
                (&mut m.cache_read_tokens, span.cache_read_tokens),
            ] {
                *total = total
                    .checked_add(amount.unwrap_or(0))
                    .context("project token total exceeds u64")?;
            }
        }
    }
    let groups = groups
        .into_iter()
        .map(|((agent, model, reasoning_effort), mut metrics)| {
            metrics.first_pass_rate =
                metrics.first_passes as f64 / metrics.first_finished.max(1) as f64;
            metrics.avg_revisions_per_task = metrics.revisions as f64 / metrics.tasks.max(1) as f64;
            metrics.durations.sort_unstable();
            let n = metrics.durations.len();
            if n > 0 {
                metrics.median_active_ms =
                    metrics.durations[(n - 1) / 2].midpoint(metrics.durations[n / 2]);
            }
            Group {
                agent,
                model,
                reasoning_effort,
                metrics,
            }
        })
        .collect();
    Ok(Analytics {
        project,
        library: scan.library,
        summary,
        groups,
        skipped: scan.skipped,
        truncated: scan.truncated,
    })
}
