//! Service-facing snapshot queries. Only an owned, fully scrubbed view crosses the boundary.
//! The caller never supplies a Git object id, a worktree, or a filesystem log path.
mod artifact;
mod check_log;
pub use artifact::{ArtifactKind, ArtifactPage, open_bound_check_log, scrubbed_commit_diff};
pub(crate) use artifact::{export_diff, read_bound_check_log, read_check_text};
pub use check_log::open_verified_integration_log;

use crate::{
    Inbox,
    export::{ExportPolicy, ExportedFile, normalize_path},
    frozen_git::{self, TreeEntry},
    observation::service_can_view_task,
    pipeline::Project,
    state_machine::{authenticate_caller_in_conn, now_epoch_ms, verify_live_claim},
};
use anyhow::{Context, Result, ensure};
use rusqlite::{OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Unknown or partial lease fields are invalid, not an implicit observer request. Do not log this value.
#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum SnapshotReadAuth {
    Lease {
        service_token: String,
        task_id: i64,
        claim_seq: i64,
        claim_token: String,
    },
    Observer {
        service_token: String,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Omission {
    pub path: String,
    pub reason: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
}
#[derive(Debug, Serialize)]
pub struct FileInfo {
    pub path: String,
    pub size: usize,
    pub redacted: bool,
    pub readable: bool,
    pub patch_writable: bool,
}
#[derive(Debug, Serialize)]
pub struct SnapshotTree {
    pub snapshot_id: i64,
    pub base_commit_oid: String,
    pub tree_oid: String,
    pub entries: Vec<FileInfo>,
    pub omitted_manifest: Vec<Omission>,
}
#[derive(Debug, Serialize)]
pub struct FileLines {
    pub path: String,
    pub start_line: usize,
    pub total_lines: usize,
    pub lines: Vec<String>,
    pub redacted: bool,
    pub patch_writable: bool,
    pub truncated: bool,
}
#[derive(Debug, Serialize)]
pub struct SearchHit {
    pub path: String,
    pub line: usize,
    pub text: String,
}
#[derive(Debug, Serialize)]
pub struct SearchPage {
    pub matches: Vec<SearchHit>,
    pub truncated: bool,
}

/// This handle is private to one authorized query. It has no method that returns raw blob bytes.
struct ExportedView {
    id: i64,
    task: i64,
    attempt: u32,
    project: Project,
    base: String,
    tree: String,
    policy: ExportPolicy,
    omissions: Vec<Omission>,
    excluded: BTreeSet<String>,
    portable: bool,
    redacted: BTreeSet<String>,
}

fn authorize(
    tx: &Transaction<'_>,
    auth: &SnapshotReadAuth,
    sid: i64,
    artifact_task: Option<i64>,
) -> Result<()> {
    let caller = match auth {
        SnapshotReadAuth::Lease {
            service_token,
            task_id,
            claim_seq,
            claim_token,
        } => {
            let (caller, live) = verify_live_claim(
                tx,
                now_epoch_ms(),
                service_token,
                *task_id,
                *claim_seq,
                claim_token,
            )?;
            ensure!(live.snapshot_id == sid, "snapshot is outside this lease");
            caller
        }
        SnapshotReadAuth::Observer { service_token } => {
            let caller = authenticate_caller_in_conn(tx, service_token)?;
            ensure!(
                caller.service.capability.supports_snapshot_read,
                "service does not support snapshot reads"
            );
            let owner: Option<i64> = tx
                .query_row(
                    "SELECT task_id FROM qiao_input_snapshots WHERE snapshot_id=?1",
                    [sid],
                    |r| r.get(0),
                )
                .optional()?;
            let owner = owner.context("snapshot is unavailable to this observer")?;
            ensure!(
                service_can_view_task(tx, &caller, owner)?,
                "snapshot is unavailable to this observer"
            );
            if let Some(target) = artifact_task {
                ensure!(
                    service_can_view_task(tx, &caller, target)?,
                    "artifact is unavailable to this observer"
                );
            }
            caller
        }
    };
    ensure!(
        caller.service.capability.supports_snapshot_read,
        "service does not support snapshot reads"
    );
    Ok(())
}

impl ExportedView {
    fn readable(&self, e: &TreeEntry) -> bool {
        matches!(e.mode.as_str(), "100644" | "100755")
            && e.size <= self.policy.max_blob_bytes
            && !self.excluded.contains(&e.path)
            && !self.policy.denied(&e.path)
    }
    fn file(&self, e: &TreeEntry) -> Result<ExportedFile> {
        ensure!(self.readable(e), "file is not exportable in this snapshot");
        let file = artifact::export_blob(&self.project, &self.policy, e)?
            .context("file is not exportable in this snapshot")?;
        ensure!(
            file.redacted == self.redacted.contains(&e.path),
            "snapshot classification does not match frozen policy"
        );
        Ok(file)
    }
}

impl Inbox {
    fn with_export<T>(
        &self,
        auth: &SnapshotReadAuth,
        sid: i64,
        artifact: Option<(i64, u32)>,
        op: impl FnOnce(&ExportedView) -> Result<T>,
    ) -> Result<T> {
        let tx = self.conn.unchecked_transaction()?;
        let target = artifact.map(|(id, _)| id);
        authorize(&tx, auth, sid, target)?;
        let (task, attempt, base, tree, policy_id, redacted, omitted): (i64,u32,Option<String>,Option<String>,i64,String,String) = tx.query_row(
            "SELECT task_id,attempt,base_commit_oid,tree_oid,export_policy_id,redacted_paths_json,omitted_manifest_json
             FROM qiao_input_snapshots WHERE snapshot_id=?1", [sid], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?)))?;
        let omissions: Vec<Omission> = serde_json::from_str(&omitted)?;
        let project = self.project()?.context("snapshot has no Git project")?;
        let (project_task, project_attempt) = artifact.unwrap_or((task, attempt));
        let view = ExportedView {
            id: sid,
            task,
            attempt,
            project: self.attempt_project(&project, project_task, project_attempt)?,
            base: base.context("snapshot has no frozen Git commit")?,
            tree: tree.context("snapshot has no frozen Git tree")?,
            policy: ExportPolicy::load(&tx, policy_id)?,
            redacted: serde_json::from_str(&redacted)?,
            portable: !omissions.iter().any(|m| m.reason == "invalid_path"),
            excluded: omissions
                .iter()
                .filter(|m| {
                    m.reason != "initial_context_budget"
                        && !(m.kind.as_deref() == Some("artifact")
                            && m.reason == "artifact_on_demand")
                })
                .map(|m| m.path.clone())
                .collect(),
            omissions,
        };
        tx.commit()?;
        // No database transaction is held across object or log I/O. A credential can be revoked
        // (or a lease can expire) during a long search. Reauthorize before releasing the result.
        let result = op(&view);
        let tx = self.conn.unchecked_transaction()?;
        authorize(&tx, auth, sid, target)?;
        tx.commit()?;
        result
    }

    pub fn snapshot_tree(&self, auth: &SnapshotReadAuth, snapshot_id: i64) -> Result<SnapshotTree> {
        self.with_export(auth, snapshot_id, None, |v| {
            let entries = frozen_git::entries(v.project.git_root()?, &v.tree)?
                .into_iter()
                .map(|e| {
                    let readable = v.readable(&e);
                    let redacted = v.redacted.contains(&e.path);
                    FileInfo {
                        path: e.path,
                        size: e.size,
                        redacted,
                        readable,
                        patch_writable: v.portable && readable && !redacted,
                    }
                })
                .collect();
            Ok(SnapshotTree {
                snapshot_id,
                base_commit_oid: v.base.clone(),
                tree_oid: v.tree.clone(),
                entries,
                omitted_manifest: v.omissions.clone(),
            })
        })
    }

    /// Coordinates are one-based and inclusive, in the exported text (including masked PEM lines).
    pub fn snapshot_read_file(
        &self,
        auth: &SnapshotReadAuth,
        snapshot_id: i64,
        path: &str,
        start_line: usize,
        end_line: usize,
    ) -> Result<FileLines> {
        self.with_export(auth, snapshot_id, None, |v| {
            ensure!(
                start_line > 0 && end_line >= start_line,
                "expected a one-based inclusive line range"
            );
            let path = normalize_path(path)?;
            ensure!(
                !v.policy.denied(&path),
                "file is not exportable in this snapshot"
            );
            let entry = frozen_git::entries(v.project.git_root()?, &v.tree)?
                .into_iter()
                .find(|e| e.path == path)
                .context("file is not exportable in this snapshot")?;
            let view = v.file(&entry)?;
            let total_lines = view.sanitized_text.lines().count();
            let mut lines = Vec::new();
            let mut bytes = 0;
            for line in view
                .sanitized_text
                .lines()
                .skip(start_line - 1)
                .take(end_line - start_line + 1)
            {
                ensure!(
                    line.len() < 2 * 1024 * 1024,
                    "exported line exceeds 2 MiB response budget"
                );
                bytes += line.len() + 1;
                if bytes > 2 * 1024 * 1024 || lines.len() == 4096 {
                    break;
                }
                lines.push(line.to_owned());
            }
            let truncated = lines.len() < end_line.min(total_lines).saturating_sub(start_line - 1);
            Ok(FileLines {
                path,
                start_line,
                total_lines,
                lines,
                redacted: view.redacted,
                patch_writable: v.portable && view.patch_writable,
                truncated,
            })
        })
    }

    pub fn snapshot_search(
        &self,
        auth: &SnapshotReadAuth,
        snapshot_id: i64,
        query: &str,
        path_prefix: Option<&str>,
        max_matches: usize,
    ) -> Result<SearchPage> {
        self.with_export(auth, snapshot_id, None, |v| {
            ensure!(
                !query.is_empty()
                    && query.len() <= 4096
                    && !query.contains(['\r', '\n'])
                    && (1..=1000).contains(&max_matches),
                "invalid literal search or match limit"
            );
            let prefix = path_prefix.map(normalize_path).transpose()?;
            let mut page = SearchPage {
                matches: vec![],
                truncated: false,
            };
            let mut bytes = 0;
            for e in frozen_git::entries(v.project.git_root()?, &v.tree)? {
                if !v.readable(&e)
                    || prefix.as_ref().is_some_and(|p| {
                        e.path != *p
                            && !e
                                .path
                                .strip_prefix(p.as_str())
                                .is_some_and(|rest| rest.starts_with('/'))
                    })
                {
                    continue;
                }
                let file = v.file(&e)?;
                for (i, line) in file
                    .sanitized_text
                    .lines()
                    .enumerate()
                    .filter(|(_, line)| line.contains(query))
                {
                    ensure!(
                        line.len() < 2 * 1024 * 1024,
                        "exported match exceeds 2 MiB response budget"
                    );
                    bytes += line.len() + e.path.len() + 1;
                    if page.matches.len() == max_matches || bytes > 2 * 1024 * 1024 {
                        page.truncated = true;
                        return Ok(page);
                    }
                    page.matches.push(SearchHit {
                        path: e.path.clone(),
                        line: i + 1,
                        text: line.into(),
                    });
                }
            }
            Ok(page)
        })
    }
}
