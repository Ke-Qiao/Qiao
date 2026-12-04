use super::{ExportedView, SnapshotReadAuth};
use crate::{
    Inbox,
    contracts::RequiredOutput,
    export::{ExportPolicy, ExportedFile},
    frozen_git::{self, TreeEntry},
    pipeline::Project,
    retry::CheckLogIdentity,
    state_machine::load_task_contract,
};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs::{File, OpenOptions},
    io::{Read, Seek},
    os::unix::fs::MetadataExt,
};

const ARTIFACT_LIMIT: usize = 20 * 1024 * 1024; // whole source or reject; never feed a raw prefix to the scrubber
#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactKind {
    Diff,
    CheckLog,
}
#[derive(Debug, Serialize)]
pub struct ArtifactPage {
    pub kind: ArtifactKind,
    pub offset: usize,
    pub next_offset: usize,
    pub total_bytes: usize,
    pub has_more: bool,
    pub truncated: bool,
    pub redacted: bool,
    pub omitted_files: usize,
    pub data: Vec<u8>,
}

/// Open the actual bound logfile, not an arbitrary path in a task's result. The same fd is
/// checked and read, including the attempt nonce (the filesystem may reuse an inode).
pub fn open_bound_check_log(project: &Project, identity: &CheckLogIdentity) -> Result<File> {
    let log = &identity.path;
    super::check_log::log_directory(project, log)?;
    let mut f = crate::state_machine::open_private_regular(log, OpenOptions::new().read(true))?;
    let m = f.metadata()?;
    ensure!(
        m.dev() == identity.device && m.ino() == identity.inode,
        "integration log file was replaced"
    );
    let header = format!("Qiao check {:032x}\n", identity.nonce);
    let mut prefix = vec![0; header.len()];
    f.read_exact(&mut prefix)?;
    ensure!(
        prefix == header.as_bytes(),
        "integration log belongs to another check"
    );
    f.rewind()?;
    Ok(f)
}

pub(crate) fn read_bound_check_log(
    project: &Project,
    identity: &CheckLogIdentity,
) -> Result<String> {
    read_check_text(open_bound_check_log(project, identity)?)
}

pub(crate) fn read_check_text(file: File) -> Result<String> {
    ensure!(
        file.metadata()?.len() <= ARTIFACT_LIMIT as u64,
        "check log exceeds 20 MiB"
    );
    let mut bytes = Vec::new();
    file.take(ARTIFACT_LIMIT as u64 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= ARTIFACT_LIMIT && !bytes.contains(&0),
        "check log is binary or oversized"
    );
    String::from_utf8(bytes).context("check log is not UTF-8")
}

pub(super) fn export_blob(
    project: &Project,
    policy: &ExportPolicy,
    e: &TreeEntry,
) -> Result<Option<ExportedFile>> {
    if policy.denied(&e.path)
        || !matches!(e.mode.as_str(), "100644" | "100755")
        || e.size > policy.max_blob_bytes
    {
        return Ok(None);
    }
    let bytes = frozen_git::blob(project.git_root()?, e, policy.max_blob_bytes)?;
    Ok(std::str::from_utf8(&bytes)
        .ok()
        .filter(|_| !bytes.contains(&0))
        .map(|s| policy.scrub(s)))
}

#[derive(Deserialize)]
struct Parent {
    task_id: i64,
    attempt: u32,
}
// Follow the edges recorded when ancestors were claimed, not today's qiao_deps. A failed
// check superseded before an ancestor completed is also relevant, but no future attempt is.
fn related(
    conn: &Connection,
    v: &ExportedView,
    task: i64,
    attempt: u32,
    kind: ArtifactKind,
) -> Result<bool> {
    let bound_attempt = |captured: u32| -> Result<bool> {
        if attempt == captured {
            return Ok(true);
        }
        if attempt >= captured || !matches!(kind, ArtifactKind::CheckLog) {
            return Ok(false);
        }
        // A retry may need a previously failed check, not an unrelated successful log.
        // Both the archived failure and its original snapshot must precede this snapshot.
        Ok(conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM qiao_attempts a JOIN qiao_input_snapshots s
             ON s.task_id=a.task_id AND s.attempt=a.number WHERE a.task_id=?1 AND a.number=?2
             AND a.status='failed' AND s.snapshot_id<?3)",
            params![task, attempt, v.id],
            |r| r.get(0),
        )?)
    };
    if task == v.task {
        return bound_attempt(v.attempt);
    }
    let mut pending = VecDeque::from([v.id]);
    let mut seen = BTreeSet::new();
    while let Some(sid) = pending.pop_front() {
        if !seen.insert(sid) {
            continue;
        }
        ensure!(
            seen.len() <= 4096,
            "snapshot lineage exceeds inspection limit"
        );
        let raw: String = conn.query_row(
            "SELECT upstream_json FROM qiao_input_snapshots WHERE snapshot_id=?1",
            [sid],
            |r| r.get(0),
        )?;
        for p in serde_json::from_str::<Vec<Parent>>(&raw)? {
            if p.task_id == task && bound_attempt(p.attempt)? {
                return Ok(true);
            }
            let prior:Option<i64>=conn.query_row("SELECT MAX(snapshot_id) FROM qiao_input_snapshots WHERE task_id=?1 AND attempt=?2 AND snapshot_id<?3",params![p.task_id,p.attempt,sid],|r|r.get(0))?;
            if let Some(id) = prior {
                pending.push_back(id);
            }
        }
    }
    Ok(false)
}

#[derive(Deserialize)]
struct Candidate {
    project: Project,
    commit: String,
}
fn candidate(conn: &Connection, v: &ExportedView, task: i64, attempt: u32) -> Result<String> {
    ensure!(
        load_task_contract(conn, task)?.required_output == RequiredOutput::GitCandidate,
        "artifact is not a Git candidate"
    );
    let raw:String=conn.query_row("SELECT result FROM qiao_attempts WHERE task_id=?1 AND number=?2 AND status='completed'
       UNION ALL SELECT result FROM inbox_tasks WHERE id=?1 AND status='completed' AND ?2=(SELECT COUNT(*)+1 FROM qiao_attempts WHERE task_id=?1)",params![task,attempt],|r|r.get(0)).optional()?.context("no completed candidate for that attempt")?;
    let committed:Option<String>=conn.query_row("SELECT candidate_commit_oid FROM qiao_submissions WHERE task_id=?1 AND attempt=?2 AND state='committed' AND candidate_commit_oid IS NOT NULL",params![task,attempt],|r|r.get(0)).optional()?;
    let oid = match serde_json::from_str::<Candidate>(&raw) {
        Ok(c) => {
            ensure!(
                c.project == v.project && committed.as_ref().is_none_or(|oid| *oid == c.commit),
                "candidate does not match pinned project or receipt"
            );
            c.commit
        }
        Err(_) => committed.context("missing attempt-bound Git candidate")?,
    };
    Ok(oid)
}

fn line(out: &mut String, sign: char, text: &str, limit: usize) -> bool {
    if out.len() + text.len() + 32 > limit {
        return false;
    }
    out.push(sign);
    out.push_str(text);
    if !text.ends_with('\n') {
        out.push_str("\n\\ No newline at end of file\n");
    }
    true
}
// A single, valid unified hunk per changed file. Compute context on exported lines.
// No raw Git hunk (which might contain only the middle of a PEM block) ever exists here.
fn hunk(out: &mut String, old: &str, new: &str, limit: usize) -> bool {
    let a: Vec<_> = old.split_inclusive('\n').collect();
    let b: Vec<_> = new.split_inclusive('\n').collect();
    let same = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let tail = a[same..]
        .iter()
        .rev()
        .zip(b[same..].iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let start = same.saturating_sub(3);
    let ae = a.len() - tail;
    let be = b.len() - tail;
    let ac = ae + tail.min(3) - start;
    let bc = be + tail.min(3) - start;
    out.push_str(&format!(
        "@@ -{},{} +{},{} @@\n",
        start + usize::from(ac != 0),
        ac,
        start + usize::from(bc != 0),
        bc
    ));
    [
        (' ', &a[start..same]),
        ('-', &a[same..ae]),
        ('+', &b[same..be]),
        (' ', &b[be..be + tail.min(3)]),
    ]
    .into_iter()
    .all(|(sign, lines)| lines.iter().all(|text| line(out, sign, text, limit)))
}
pub fn scrubbed_commit_diff(
    project: &Project,
    policy: &ExportPolicy,
    oid: &str,
) -> Result<(String, bool, usize)> {
    export_diff(project, policy, oid, None)
}

pub(crate) fn export_diff(
    project: &Project,
    policy: &ExportPolicy,
    oid: &str,
    preview_limit: Option<usize>,
) -> Result<(String, bool, usize)> {
    let limit = preview_limit.unwrap_or(ARTIFACT_LIMIT).min(ARTIFACT_LIMIT);
    ensure!(
        frozen_git::ancestor(project.git_root()?, &project.base, oid)?,
        "candidate does not descend from pinned baseline"
    );
    let mut paths = BTreeMap::new();
    for (before, commit) in [(true, project.base.as_str()), (false, oid)] {
        let tree = frozen_git::tree_of(project.git_root()?, commit)?;
        for e in frozen_git::entries(project.git_root()?, &tree)? {
            let pair = paths.entry(e.path.clone()).or_insert((None, None));
            if before {
                pair.0 = Some(e);
            } else {
                pair.1 = Some(e);
            }
        }
    }
    let mut out = String::new();
    let mut redacted = false;
    let mut omitted = 0;
    for (path, (old, new)) in paths {
        if old == new {
            continue;
        }
        let read = |entry: &Option<TreeEntry>| -> Result<Option<ExportedFile>> {
            match entry {
                Some(e) => export_blob(project, policy, e),
                None => Ok(Some(policy.scrub(""))),
            }
        };
        let (Some(mut a), Some(mut b)) = (read(&old)?, read(&new)?) else {
            omitted += 1;
            continue;
        };
        redacted |= a.redacted || b.redacted;
        if preview_limit.is_some() {
            // Review prompts always scrub full files, including when an export policy
            // allows more. A hunk may start halfway through a multiline secret.
            a.sanitized_text = qiao_protocol::redaction::scrub_diagnostic(&a.sanitized_text);
            b.sanitized_text = qiao_protocol::redaction::scrub_diagnostic(&b.sanitized_text);
        }
        let mode = |e: &Option<TreeEntry>| e.as_ref().map_or(String::new(), |x| x.mode.clone());
        let (old_mode, new_mode) = (mode(&old), mode(&new));
        if a.sanitized_text == b.sanitized_text && old_mode == new_mode {
            continue;
        }
        let a_path = format!("a/{path}");
        let b_path = format!("b/{path}");
        out.push_str(&format!("diff --git {a_path} {b_path}\n"));
        match (&old, &new) {
            (None, Some(_)) => out.push_str(&format!("new file mode {new_mode}\n")),
            (Some(_), None) => out.push_str(&format!("deleted file mode {old_mode}\n")),
            _ if old_mode != new_mode => {
                out.push_str(&format!("old mode {old_mode}\nnew mode {new_mode}\n"))
            }
            _ => (),
        }
        if a.sanitized_text != b.sanitized_text {
            out.push_str(&format!(
                "--- {}\n+++ {}\n",
                if old.is_some() { &a_path } else { "/dev/null" },
                if new.is_some() { &b_path } else { "/dev/null" }
            ));
            if !hunk(&mut out, &a.sanitized_text, &b.sanitized_text, limit) {
                ensure!(preview_limit.is_some(), "exported diff exceeds 20 MiB");
                out.push_str("\n[diff truncated]\n");
                break;
            }
        }
        if out.len() > limit {
            ensure!(preview_limit.is_some(), "exported diff exceeds 20 MiB");
            out.push_str("\n[diff truncated]\n");
            break;
        }
    }
    Ok((out, redacted, omitted))
}

impl Inbox {
    #[allow(clippy::too_many_arguments)]
    pub fn snapshot_read_artifact(
        &self,
        auth: &SnapshotReadAuth,
        snapshot_id: i64,
        target_task_id: i64,
        target_attempt: u32,
        kind: ArtifactKind,
        offset: usize,
        limit: usize,
    ) -> Result<ArtifactPage> {
        let target = Some((target_task_id, target_attempt));
        self.with_export(auth, snapshot_id, target, |v| {
            ensure!(
                target_attempt > 0 && (1..=65536).contains(&limit),
                "invalid artifact attempt or byte page limit"
            );
            ensure!(
                related(&self.conn, v, target_task_id, target_attempt, kind)?,
                "artifact attempt is not in frozen snapshot lineage"
            );
            let (text, redacted, omitted_files) = match kind {
                ArtifactKind::Diff => export_diff(
                    &v.project,
                    &v.policy,
                    &candidate(&self.conn, v, target_task_id, target_attempt)?,
                    None,
                )?,
                ArtifactKind::CheckLog => {
                    let rec = self.check_log_attempt(target_task_id, target_attempt)?;
                    ensure!(
                        matches!(rec.status.as_str(), "failed" | "completed"),
                        "only terminal check logs are exportable"
                    );
                    let text = read_bound_check_log(
                        &v.project,
                        &rec.log.context("no attempt-bound check log")?,
                    )?;
                    let clean = v.policy.scrub(&text);
                    (clean.sanitized_text, clean.redacted, 0)
                }
            };
            let total_bytes = text.len();
            ensure!(
                offset <= total_bytes,
                "offset exceeds exported artifact size"
            );
            let next_offset = offset.saturating_add(limit).min(total_bytes);
            let has_more = next_offset < total_bytes;
            Ok(ArtifactPage {
                kind,
                offset,
                next_offset,
                total_bytes,
                has_more,
                truncated: has_more || omitted_files > 0,
                redacted,
                omitted_files,
                data: text.as_bytes()[offset..next_offset].to_vec(),
            })
        })
    }
}
