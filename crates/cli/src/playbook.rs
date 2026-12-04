//! Project-owned Markdown. Resolve both components relative to held directory
//! descriptors so replacing a path with a symlink cannot redirect a read or write.
use crate::{analytics::History, git, project_runs};
use anyhow::{Context, Result, ensure};
use nix::{
    errno::Errno,
    fcntl::{Flock, FlockArg, OFlag, openat, renameat},
    sys::stat::{Mode, mkdirat},
    unistd::{UnlinkatFlags, unlinkat},
};
use qiao_core::{
    Inbox,
    capsule::{ContextCapsule, MAX_CAPSULE_BYTES, MAX_PLAYBOOK_BYTES as LIMIT},
    export::ExportPolicy,
    pipeline::{Pipeline, Project},
};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{File, OpenOptions},
    io::{Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::fs::OpenOptionsExt,
    },
    path::{Path, PathBuf},
};

const NAME: &str = "playbook.md";

#[derive(clap::Subcommand)]
pub enum Command {
    Show {
        #[arg(long)]
        project: PathBuf,
    },
    Distill {
        #[arg(long)]
        project: PathBuf,
        #[arg(long)]
        library: PathBuf,
        #[arg(long)]
        write: bool,
    },
}

pub fn capsule_file(path: &Path) -> Result<ContextCapsule> {
    let bytes = qiao_sys::fs_private::read_regular_bounded(path, MAX_CAPSULE_BYTES)?;
    serde_json::from_slice(&bytes).context("parse context capsule JSON")
}

pub fn submit(
    db: &Path,
    mut flow: Pipeline,
    request: &str,
    pinned: Option<&Project>,
) -> Result<BTreeMap<String, i64>> {
    if !flow.disable_playbook
        && let Some(project) = pinned
    {
        flow.project_playbook = read_at_root(&project.root)?;
    }
    Inbox::open(db)?.submit_pipeline(&flow, request, pinned)
}

fn open_child(dir: &File, name: &str, flags: OFlag) -> nix::Result<File> {
    let fd = openat(
        Some(dir.as_raw_fd()),
        name,
        flags | OFlag::O_CLOEXEC | OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK,
        Mode::S_IRUSR | Mode::S_IWUSR,
    )?;
    // openat just returned a new descriptor owned by this File.
    Ok(unsafe { File::from_raw_fd(fd) })
}

fn directory(root: &Path, create: bool) -> Result<Option<File>> {
    let root = OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_DIRECTORY)
        .open(root)?;
    if create {
        match mkdirat(Some(root.as_raw_fd()), ".qiao", Mode::S_IRWXU) {
            Ok(()) | Err(Errno::EEXIST) => (),
            Err(e) => return Err(e.into()),
        }
    }
    match open_child(&root, ".qiao", OFlag::O_RDONLY | OFlag::O_DIRECTORY) {
        Ok(dir) => Ok(Some(dir)),
        Err(Errno::ENOENT) => Ok(None),
        Err(e) => Err(e).context("open project .qiao directory"),
    }
}

fn read_file(dir: &File) -> Result<Option<String>> {
    let file = match open_child(dir, NAME, OFlag::O_RDONLY) {
        Ok(f) => f,
        Err(Errno::ENOENT) => return Ok(None),
        Err(e) => return Err(e).context("open project playbook"),
    };
    ensure!(
        file.metadata()?.is_file(),
        "project playbook must be a regular file"
    );
    let mut bytes = Vec::new();
    file.take(LIMIT as u64 + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= LIMIT, "project playbook exceeds 32 KiB");
    Ok(Some(String::from_utf8(bytes)?))
}

fn scrub_book(raw: &str) -> Result<String> {
    let clean = ExportPolicy::for_sharing(None)?.scrub(raw).sanitized_text;
    ensure!(clean.len() <= LIMIT, "scrubbed playbook exceeds 32 KiB");
    Ok(clean)
}

fn read_at_root(root: &Path) -> Result<Option<String>> {
    let Some(dir) = directory(root, false)? else {
        return Ok(None);
    };
    read_file(&dir)?.as_deref().map(scrub_book).transpose()
}

#[derive(Serialize)]
pub struct Document {
    path: PathBuf,
    pub markdown: Option<String>,
}

pub fn show(project: &Path) -> Result<Document> {
    let root = git::workspace_root(project)?;
    Ok(Document {
        path: root.join(".qiao").join(NAME),
        markdown: read_at_root(&root)?,
    })
}

fn key(line: &str) -> String {
    line.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn candidates(db: &Inbox) -> Result<BTreeMap<String, String>> {
    let history = History::read(db)?;
    let policy = db.sharing_policy()?;
    let mut rules = BTreeMap::new();
    let mut add = |text: &str| {
        // Scrub a complete field before splitting lines or shortening it.
        let clean = policy.scrub(text).sanitized_text;
        for line in clean.lines() {
            let line = line
                .trim()
                .trim_start_matches(['-', '*', '•'])
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            let normalized = key(&line);
            if line.chars().count() <= 320 && !normalized.is_empty() {
                rules.entry(normalized).or_insert(line);
            }
        }
    };
    if let Some(capsule) = db.context_capsule()? {
        for rule in capsule.constraints {
            add(&rule);
        }
    }
    for text in db.hard_constraints()? {
        add(&text);
    }
    if let Some(flow) = db.pipeline_template()? {
        for node in flow.nodes {
            let clean = policy.scrub(&node.instruction).sanitized_text;
            for line in clean.lines() {
                let lower = line.to_lowercase();
                if [
                    "must ", "never ", "always ", "do not ", "必须", "禁止", "不得", "务必",
                ]
                .iter()
                .any(|s| lower.contains(s))
                {
                    add(line);
                }
            }
        }
    }
    for task in &history.snapshot.tasks {
        let revisions = history
            .events
            .iter()
            .filter(|e| e.task_id == Some(task.id) && e.kind == "review_requested")
            .count();
        if revisions > 0 {
            let clean = policy.scrub(&task.instruction).sanitized_text;
            let (_, feedback) = clean
                .split_once("\n\nOperator feedback after attempt ")
                .unwrap_or(("", ""));
            for block in feedback
                .rsplit("\n\nOperator feedback after attempt ")
                .take(revisions)
            {
                if let Some((number, text)) = block.split_once('\n')
                    && number.parse::<u32>().is_ok()
                {
                    add(text);
                }
            }
        }
        if task.agent == "integrator" {
            for attempt in &history.attempts[&task.id] {
                if attempt.status != "failed" {
                    continue;
                }
                if let Some(result) = &attempt.result {
                    let clean = policy.scrub(result).sanitized_text;
                    let first = clean.lines().find(|s| !s.trim().is_empty()).unwrap_or("");
                    let detail = first.split("; log ").next().unwrap_or("").trim();
                    if !detail.is_empty() {
                        add(&format!("Verify the failing integration check ({detail})."));
                    }
                }
                if let Some(project) = &history.snapshot.project
                    && let Ok(Some(log)) =
                        crate::check_log::scrubbed(db, project, task.id, attempt.number, &policy)
                {
                    for line in log
                        .lines()
                        .filter(|line| {
                            let lower = line.trim().to_lowercase();
                            lower.starts_with("error:")
                                || lower.starts_with("failed ")
                                || lower.ends_with(" ... failed")
                        })
                        .take(16)
                    {
                        add(&format!("Resolve the check failure ({line})."));
                    }
                }
            }
        }
    }
    Ok(rules)
}

#[derive(Serialize)]
pub struct Proposal {
    path: PathBuf,
    pub markdown: String,
    candidates: Vec<String>,
    omitted_candidates: usize,
    scanned_runs: usize,
    skipped: usize,
    truncated: bool,
    written: bool,
}

fn proposal(existing: Option<&str>, candidates: &[String]) -> (String, usize) {
    let mut text = existing.unwrap_or("# Project Playbook\n").to_owned();
    let existing: BTreeSet<_> = text.lines().map(key).collect();
    let mut first = true;
    let mut omitted = 0;
    for line in candidates.iter().filter(|s| !existing.contains(&key(s))) {
        let separator = if first {
            1 + usize::from(!text.ends_with('\n'))
        } else {
            0
        };
        if text.len() + separator + line.len() + 3 > LIMIT {
            omitted += 1;
            continue;
        }
        if first {
            if !text.ends_with('\n') {
                text.push('\n');
            }
            text.push('\n');
            first = false;
        }
        text.push_str("- ");
        text.push_str(line);
        text.push('\n');
    }
    (text, omitted)
}

fn replace(dir: &File, text: &str) -> Result<()> {
    let temp = format!(".playbook-{}.tmp", qiao_core::crypto::new_uuid_v4()?);
    let mut file = open_child(dir, &temp, OFlag::O_WRONLY | OFlag::O_CREAT | OFlag::O_EXCL)?;
    let fd = Some(dir.as_raw_fd());
    let result = (|| -> Result<()> {
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        renameat(fd, temp.as_str(), fd, NAME)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = unlinkat(fd, temp.as_str(), UnlinkatFlags::NoRemoveDir);
    }
    result
}

pub fn distill(project: &Path, library: &Path, write: bool) -> Result<Proposal> {
    let project = git::workspace_root(project)?;
    let scan = project_runs::scan(Some(&project), library, |_, db, _| {
        db.consistent_read(|| candidates(db))
    })?;
    let scanned_runs = scan.runs.len();
    let mut counts = BTreeMap::new();
    for run in scan.runs {
        for (key, line) in run {
            counts.entry(key).or_insert((0usize, line)).0 += 1;
        }
    }
    let mut recurring: Vec<_> = counts.into_values().filter(|(n, _)| *n >= 2).collect();
    recurring.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let candidates: Vec<_> = recurring.into_iter().map(|(_, line)| line).collect();
    let locked = if write {
        let dir = directory(&project, true)?.context("missing playbook directory")?;
        Some(Flock::lock(dir, FlockArg::LockExclusive).map_err(|(_, e)| e)?)
    } else {
        None
    };
    let existing = match &locked {
        Some(dir) => read_file(dir)?,
        None => directory(&project, false)?
            .map(|d| read_file(&d))
            .transpose()?
            .flatten(),
    };
    let clean = existing.as_deref().map(scrub_book).transpose()?;
    let (markdown, omitted_candidates) = proposal(clean.as_deref(), &candidates);
    let mut written = false;
    if let Some(dir) = locked
        && (existing.as_deref() != Some(&markdown))
    {
        replace(&dir, &markdown)?;
        written = true;
    }
    Ok(Proposal {
        path: project.join(".qiao").join(NAME),
        markdown,
        candidates,
        omitted_candidates,
        scanned_runs,
        skipped: scan.skipped,
        truncated: scan.truncated,
        written,
    })
}
