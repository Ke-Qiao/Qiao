//! Route reviewed new-side lines using Git objects and the coding DAG.
use crate::{backend, git};
use anyhow::{Context, Result, ensure};
use qiao_core::{Inbox, pipeline::Project, review_evidence::RoutedRevision};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write,
    path::Path,
};

#[derive(Clone, Serialize)]
struct Owner {
    task_id: i64,
    node_slug: String,
    agent: String,
    attempt: u32,
}
struct Worker {
    owner: Owner,
    commit: String,
    paths: BTreeSet<String>,
    own_commits: BTreeSet<String>,
    ancestors: BTreeSet<i64>,
}
#[derive(Serialize)]
struct Hunk {
    new_start: u32,
    new_count: u32,
    attributed_task_id: Option<i64>,
    attributed_agent: Option<String>,
    ambiguous: bool,
}
#[derive(Serialize)]
struct FileDiff {
    path: String,
    owners: Vec<Owner>,
    hunks: Vec<Hunk>,
    #[serde(skip)]
    line_count: u32,
    #[serde(skip)]
    edits: Vec<Edit>,
}
#[derive(Serialize)]
pub struct Attribution {
    task_id: i64,
    commit: String,
    files: Vec<FileDiff>,
    #[serde(skip)]
    attempt: u32,
    #[serde(skip)]
    workers: Vec<Worker>,
}

fn paths(root: &Path, base: &str, commit: &str) -> Result<BTreeSet<String>> {
    git::git_bytes(
        root,
        &[
            "diff",
            "--no-ext-diff",
            "--no-renames",
            "--name-only",
            "-z",
            base,
            commit,
            "--",
        ],
    )?
    .split(|b| *b == 0)
    .filter(|s| !s.is_empty())
    .map(|s| Ok(std::str::from_utf8(s)?.to_owned()))
    .collect()
}

// Git prints one-based starts for nonempty ranges and zero-based anchors for empty ranges.
#[derive(Clone, Copy)]
struct Span {
    start: u32,
    len: u32,
}
impl Span {
    fn parse(raw: &str) -> Result<Self> {
        let (start, len) = raw.split_once(',').unwrap_or((raw, "1"));
        let len = len.parse()?;
        let start: u32 = start.parse()?;
        let off = start
            .checked_sub(u32::from(len != 0))
            .context("invalid Git hunk offset")?;
        off.checked_add(len)
            .context("Git line number exceeds u32")?;
        Ok(Self { start: off, len })
    }
    fn contains(self, pos: u32) -> bool {
        pos >= self.start && pos < self.start + self.len
    }
    fn covers(self, other: Span) -> bool {
        other.start >= self.start && other.start + other.len <= self.start + self.len
    }
}
struct Edit {
    old: Span,
    new: Span,
    lines: Vec<String>,
}
fn edits(root: &Path, a: &str, b: &str, path: &str, keep_text: bool) -> Result<Vec<Edit>> {
    let bytes = git::git_bytes(
        root,
        &[
            "--literal-pathspecs",
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            "--no-color",
            "--unified=0",
            "--inter-hunk-context=0",
            a,
            b,
            "--",
            path,
        ],
    )?;
    let mut changes = Vec::new();
    for line in String::from_utf8_lossy(&bytes).lines() {
        if let Some(header) = line.strip_prefix("@@ -") {
            let (old, tail) = header.split_once(" +").context("invalid Git hunk")?;
            let (new, _) = tail.split_once(" @@").context("invalid Git hunk range")?;
            changes.push(Edit {
                old: Span::parse(old)?,
                new: Span::parse(new)?,
                lines: Vec::new(),
            });
        } else if keep_text
            && let Some(edit) = changes.last_mut()
            && line.starts_with(['+', '-'])
        {
            edit.lines.push(line.to_owned());
        }
    }
    Ok(changes)
}

// Project an unchanged line on the right back to its line number on the left.
fn before(changes: &[Edit], line: u32) -> Option<u32> {
    let i = changes.partition_point(|e| e.new.start <= line);
    if i == 0 {
        return Some(line);
    }
    let e = &changes[i - 1];
    if e.new.contains(line) {
        return None;
    }
    (e.old.start + e.old.len).checked_add(line - (e.new.start + e.new.len))
}

type Blame = BTreeMap<u32, (u32, String)>;
fn blame(root: &Path, commit: &str, path: &str) -> Result<Blame> {
    let entry = git::git_bytes(
        root,
        &["--literal-pathspecs", "ls-tree", "-z", commit, "--", path],
    )?;
    if entry.split(|b| *b == b' ').nth(1) != Some(b"blob") {
        return Ok(BTreeMap::new());
    }
    let bytes = git::git_bytes(
        root,
        &[
            "--literal-pathspecs",
            "blame",
            "--incremental",
            commit,
            "--",
            path,
        ],
    )?;
    let mut lines = Blame::new();
    for line in bytes.split(|b| *b == b'\n') {
        let mut fields = line.split(|b| *b == b' ');
        let oid = fields.next().unwrap_or_default();
        if !matches!(oid.len(), 40 | 64) || !oid.iter().all(u8::is_ascii_hexdigit) {
            continue;
        }
        let mut number = || -> Result<u32> {
            Ok(std::str::from_utf8(fields.next().context("invalid Git blame record")?)?.parse()?)
        };
        let _original = number()?;
        let start = number()?.checked_sub(1).context("invalid blame offset")?;
        let end = start
            .checked_add(number()?)
            .context("invalid blame count")?;
        lines.insert(start, (end, std::str::from_utf8(oid)?.to_owned()));
    }
    Ok(lines)
}
fn origin(blame: &Blame, line: u32) -> Option<&String> {
    blame
        .range(..=line)
        .next_back()
        .filter(|(_, v)| line < v.0)
        .map(|(_, v)| &v.1)
}

struct ParentDiff<'a> {
    worker: &'a Worker,
    edits: Vec<Edit>,
    to_candidate: Vec<Edit>,
    blame: Blame,
}
fn analyze(
    project: &Project,
    coding: &Project,
    commit: &str,
    path: String,
    workers: &[Worker],
) -> Result<FileDiff> {
    let root = project.git_root()?;
    let changes = edits(root, &project.base, commit, &path, true)?;
    let merged = blame(root, commit, &path)?;
    let base_moves = if coding.base != project.base {
        edits(root, &coding.base, &project.base, &path, false)?
    } else {
        Vec::new()
    };
    let mut parents = Vec::new();
    for w in workers.iter().filter(|w| w.paths.contains(&path)) {
        parents.push(ParentDiff {
            worker: w,
            edits: edits(root, &coding.base, &w.commit, &path, false)?,
            to_candidate: edits(root, &w.commit, commit, &path, false)?,
            blame: blame(root, &w.commit, &path)?,
        });
    }
    let mut hunks = Vec::new();
    let mut file_ids = BTreeSet::new();
    for e in &changes {
        let mut ranges: Vec<Hunk> = Vec::new();
        for offset in 0..e.new.len.max(1) {
            let pos = e.new.start + offset;
            let mut owners = Vec::new();
            for p in &parents {
                let owns = if e.new.len == 0 {
                    // A deletion is evidenced on the original base side. A worker
                    // inheriting an upstream deletion does not become its author.
                    let first = before(&base_moves, e.old.start);
                    let last = before(&base_moves, e.old.start + e.old.len - 1);
                    first.zip(last).is_some_and(|(start, end)| {
                        end.checked_sub(start) == Some(e.old.len - 1)
                            && p.edits.iter().any(|v| {
                                v.new.len == 0
                                    && v.old.covers(Span {
                                        start,
                                        len: e.old.len,
                                    })
                            })
                            && !owners
                                .iter()
                                .any(|w: &&Worker| p.worker.ancestors.contains(&w.owner.task_id))
                    })
                } else {
                    origin(&merged, pos).is_some_and(|oid| p.worker.own_commits.contains(oid))
                        || before(&p.to_candidate, pos).is_some_and(|n| {
                            p.edits.iter().any(|v| v.new.contains(n))
                                && (origin(&p.blame, n)
                                    .is_some_and(|oid| p.worker.own_commits.contains(oid))
                                    || (p.worker.ancestors.is_empty()
                                        && p.edits
                                            .iter()
                                            .any(|v| v.old.len == 0 && v.new.contains(n))))
                        })
                };
                if owns {
                    owners.push(p.worker);
                }
            }
            file_ids.extend(owners.iter().map(|w| w.owner.task_id));
            let single = match owners.as_slice() {
                [w] => Some(&w.owner),
                _ => None,
            };
            let task = single.map(|w| w.task_id);
            if let Some(prev) = ranges.last_mut()
                && prev.attributed_task_id == task
                && e.new.len > 0
            {
                prev.new_count += 1;
            } else {
                ranges.push(Hunk {
                    new_start: pos + u32::from(e.new.len > 0),
                    new_count: u32::from(e.new.len > 0),
                    attributed_task_id: task,
                    attributed_agent: single.map(|o| o.agent.clone()),
                    ambiguous: single.is_none(),
                });
            }
        }
        hunks.extend(ranges);
    }
    // Binary files, mode changes and merge-only text can have no attributable new lines.
    if file_ids.is_empty() {
        file_ids.extend(parents.iter().map(|p| p.worker.owner.task_id));
    }
    let owners = workers
        .iter()
        .filter(|w| file_ids.contains(&w.owner.task_id))
        .map(|w| w.owner.clone())
        .collect();
    let line_count = merged.last_key_value().map_or(0, |(_, v)| v.0);
    Ok(FileDiff {
        path,
        owners,
        hunks,
        line_count,
        edits: changes,
    })
}

pub fn read(db: &Path, id: i64) -> Result<Attribution> {
    let inbox = Inbox::open_read_only(db)?;
    let (project, record, attempt, revision) = inbox.review_candidate_with_revision(id)?;
    ensure!(record.agent == "integrator", "select an integration task");
    let change = backend::task_change(&record)?;
    let commit = change.commit;
    backend::verify_included(&inbox, &project, id, &commit)?;
    let coding = inbox.coding_baseline(&project)?;
    let mut workers = Vec::new();
    for task in inbox.coding_ancestors(id)? {
        let source = backend::task_change(&task)?;
        let mut excluded = vec![format!("^{}", coding.base)];
        let mut ancestors = BTreeSet::new();
        for upstream in inbox.coding_ancestors(task.id)? {
            excluded.push(format!("^{}", backend::task_change(&upstream)?.commit));
            ancestors.insert(upstream.id);
        }
        let mut args = vec!["rev-list", source.commit.as_str()];
        args.extend(excluded.iter().map(String::as_str));
        let own_commits = git::git(project.git_root()?, &args)?
            .lines()
            .map(str::to_owned)
            .collect();
        let owner = Owner {
            task_id: task.id,
            attempt: inbox.attempt_number(task.id)?,
            node_slug: inbox
                .task_contract(task.id)?
                .node_slug
                .unwrap_or_else(|| task.id.to_string()),
            agent: task.agent,
        };
        workers.push(Worker {
            owner,
            paths: paths(project.git_root()?, &coding.base, &source.commit)?,
            commit: source.commit,
            own_commits,
            ancestors,
        });
    }
    let files = paths(project.git_root()?, &project.base, &commit)?
        .into_iter()
        .map(|path| analyze(&project, &coding, &commit, path, &workers))
        .collect::<Result<_>>()?;
    let (_, latest, n, r) = inbox.review_candidate_with_revision(id)?;
    ensure!(
        attempt == n && r == revision && backend::task_change(&latest)?.commit == commit,
        "integration changed during attribution"
    );
    Ok(Attribution {
        task_id: id,
        commit,
        files,
        attempt,
        workers,
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Comment {
    file: String,
    line_start: u32,
    line_end: u32,
    body: String,
    override_task_id: Option<i64>,
}

impl FileDiff {
    fn target(&self, c: &Comment) -> Result<i64> {
        ensure!(
            c.line_end <= self.line_count.max(1),
            "comment extends beyond the reviewed file"
        );
        let mut owner = None;
        let mut next = u64::from(c.line_start);
        let mut touched = false;
        let mut ambiguous = false;
        for h in &self.hunks {
            let start = u64::from(h.new_start.max(1));
            let end = start + u64::from(h.new_count.max(1)) - 1;
            if end < u64::from(c.line_start) || start > u64::from(c.line_end) {
                continue;
            }
            touched = true;
            ambiguous |=
                h.ambiguous || next < start || owner.is_some() && owner != h.attributed_task_id;
            owner = h.attributed_task_id;
            next = next.max(end + 1);
        }
        ensure!(
            touched,
            "comment must intersect a changed line in {}",
            self.path
        );
        if let Some(id) = c.override_task_id {
            return Ok(id);
        }
        ensure!(
            !ambiguous && next > u64::from(c.line_end),
            "ambiguous comment in {}; specify override_task_id",
            self.path
        );
        owner.context("ambiguous comment requires override_task_id")
    }

    fn excerpt(&self, c: &Comment) -> String {
        let mut out = String::new();
        let mut listed = 0;
        for edit in &self.edits {
            let mut pos = edit.new.start;
            for line in &edit.lines {
                let relevant = if line.starts_with('+') {
                    pos += 1;
                    (c.line_start..=c.line_end).contains(&pos)
                } else {
                    edit.new.len == 0 && (c.line_start..=c.line_end).contains(&pos.max(1))
                };
                if relevant {
                    if listed == 8 {
                        out.push_str("…\n");
                        return out;
                    }
                    let _ = writeln!(out, "{}", line.chars().take(240).collect::<String>());
                    listed += 1;
                }
            }
        }
        out
    }
}

pub fn revise(
    db: &Path,
    id: i64,
    comments: &[Comment],
    model: Option<&str>,
    effort: Option<&str>,
) -> Result<Value> {
    ensure!(!comments.is_empty(), "provide at least one inline comment");
    let attribution = read(db, id)?;
    let mut inbox = backend::existing(db)?;
    let effort = backend::effort_choice(effort, false)?;
    let mut groups = BTreeMap::<i64, (String, usize)>::new();
    for c in comments {
        ensure!(
            c.line_start > 0 && c.line_end >= c.line_start && !c.body.trim().is_empty(),
            "invalid comment range or empty feedback"
        );
        let file = attribution
            .files
            .iter()
            .find(|f| f.path == c.file)
            .context("comment file is not in the reviewed diff")?;
        let target = file.target(c)?;
        ensure!(
            attribution
                .workers
                .iter()
                .any(|w| w.owner.task_id == target),
            "override_task_id must be an upstream coding task"
        );
        let (feedback, count) = groups.entry(target).or_default();
        writeln!(
            feedback,
            "{}:L{}-L{}\n{}\n{}",
            file.path,
            c.line_start,
            c.line_end,
            c.body.trim(),
            file.excerpt(c)
        )?;
        *count += 1;
    }
    let mut revisions = Vec::new();
    let mut result = Vec::new();
    // Descendants first: reopening an ancestor also invalidates its descendants.
    for w in attribution.workers.iter().rev() {
        let task = w.owner.task_id;
        if let Some((feedback, count)) = groups.remove(&task) {
            revisions.push(RoutedRevision {
                task,
                attempt: w.owner.attempt,
                feedback,
                model: backend::model_choice(&inbox, task, model, false)?,
            });
            result.push(
                json!({"task_id":task,"new_attempt":w.owner.attempt+1,"comment_count":count}),
            );
        }
    }
    inbox.revise_group(
        id,
        attribution.attempt,
        &attribution.commit,
        &revisions,
        effort,
        git::validate_commit,
    )?;
    result.sort_by_key(|v| v["task_id"].as_i64());
    Ok(json!({"revised_tasks":result}))
}
