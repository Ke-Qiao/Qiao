//! A basis contains only SQLite facts. Read it in one short read transaction, build outside
//! SQLite, and compare it again in the IMMEDIATE transaction that publishes the claim.
use super::{TreeEntry, entries, run, synthesis, tree_of, valid_oid, visit_blobs};
use crate::{
    contracts::{AdapterBinding, TaskContract, TaskRole, TransportKind},
    export::{ExportPolicy, normalize_path},
    pipeline::{InputTooLarge, Project, WorkspaceKind},
    state_machine::{
        active_guidance_for_attempt, collect_upstream_summary_json, load_task_contract,
    },
};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    path::Path,
};

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Basis {
    pub task_id: i64,
    pub attempt: u32,
    pub contract: TaskContract,
    pub current_attempt: u32,
    pub status: String,
    assigned: String,
    instruction: String,
    run: String,
    project: Option<Project>,
    pub policy_id: i64,
    policy_digest: String,
    pub upstream: String,
    conversation_reply: bool,
    guidance: Vec<(i64, String)>,
    // Raw DB results are retained until after the read tx; parsing/Git never runs in a writer.
    sources: Vec<Source>,
    first_source_is_handoff: bool,
    review_inputs: Option<Vec<crate::review_loop::dossier::Ancestor>>,
    // Distinguish a Git-output handoff from arbitrary text even when its immutable
    // candidate oid lives in a service receipt instead of the human-facing result.
    git_parents: BTreeMap<i64, Option<String>>,
    adapter: String,
    snapshot_read: bool,
}

#[derive(Debug, PartialEq, Eq)]
struct Source {
    result: String,
    committed_oid: Option<String>,
}
fn source_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Source> {
    Ok(Source {
        result: r.get(0)?,
        committed_oid: r.get(1)?,
    })
}
impl Source {
    fn commit(&self, p: &Project) -> Result<String> {
        match (
            &self.committed_oid,
            serde_json::from_str::<Candidate>(&self.result),
        ) {
            (Some(oid), metadata) => {
                // Phase C records the OID independently of a service's human-facing result.
                if let Ok(candidate) = metadata {
                    ensure!(
                        candidate.project == *p && candidate.commit == *oid,
                        "candidate metadata does not match the committed receipt"
                    );
                }
                Ok(oid.clone())
            }
            (None, metadata) => {
                let candidate = metadata.context("coding input lacks a frozen Git candidate")?;
                ensure!(
                    candidate.project == *p,
                    "coding input belongs to a different pinned project"
                );
                Ok(candidate.commit)
            }
        }
    }
}

impl Basis {
    pub(crate) fn read(
        conn: &Connection,
        task_id: i64,
        attempt: u32,
        executor: &str,
    ) -> Result<Self> {
        let contract = load_task_contract(conn, task_id)?;
        let (status,assigned,instruction,current_attempt)=conn.query_row(
            "SELECT status,agent,instruction,(SELECT COUNT(*)+1 FROM qiao_attempts WHERE task_id=?1)
             FROM inbox_tasks WHERE id=?1",[task_id],|r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)))?;
        let run = conn.query_row(
            "SELECT run_uuid FROM qiao_run_meta WHERE singleton=1",
            [],
            |r| r.get(0),
        )?;
        let (policy_id, policy_digest)=conn.query_row("SELECT policy_id, policy_digest FROM qiao_export_policies ORDER BY policy_id DESC LIMIT 1", [], |r|Ok((r.get(0)?,r.get(1)?)))?;
        let (adapter, snapshot_read) = conn.query_row(
            "SELECT adapter_json, COALESCE(json_extract(capability_json,'$.supports_snapshot_read'),0)
             FROM qiao_run_services WHERE service_id=?1",
            [executor],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let project = Project::read(conn)?;
        let mut sources = Vec::new();
        let mut first_source_is_handoff = false;
        let review_inputs = (contract.required_role == TaskRole::Review)
            .then(|| crate::review_loop::dossier::ancestors(conn, task_id))
            .transpose()?;
        if project.is_some() {
            if contract.required_role == TaskRole::Code {
                // Native and hosted workers start with the same saved handoff or completed revision.
                if let Some(result) = crate::operator_steering::handoff_for(conn, task_id, attempt)?
                {
                    first_source_is_handoff = true;
                    sources.push(Source {
                        result,
                        committed_oid: None,
                    });
                } else if let Some(s) = conn
                    .query_row(
                        "SELECT a.result, (SELECT s.candidate_commit_oid FROM qiao_submissions s
                        WHERE s.task_id=a.task_id AND s.attempt=a.number AND s.state='committed')
                     FROM qiao_attempts a WHERE a.task_id=?1 AND a.status='completed'
                     ORDER BY a.number DESC LIMIT 1",
                        [task_id],
                        source_row,
                    )
                    .optional()?
                {
                    sources.push(s);
                }
            }
            for integrated in crate::retry::resolved_ancestors(conn, task_id)? {
                sources.push(Source {
                    result: integrated
                        .result
                        .context("missing resolved integration result")?,
                    committed_oid: None,
                });
            }
            let mut sql=conn.prepare("WITH RECURSIVE upstream(id,depth) AS (
                    SELECT parent_id,1 FROM qiao_deps WHERE child_id=?1
                    UNION SELECT d.parent_id,u.depth+1 FROM qiao_deps d JOIN upstream u ON d.child_id=u.id WHERE u.depth<64
                ), ranked AS (SELECT id,MAX(depth) AS depth FROM upstream GROUP BY id)
                SELECT t.result,(SELECT s.candidate_commit_oid FROM qiao_submissions s
                    WHERE s.task_id=t.id AND s.state='committed' AND
                      s.attempt=(SELECT COUNT(*)+1 FROM qiao_attempts a WHERE a.task_id=t.id))
                FROM ranked r JOIN inbox_tasks t ON t.id=r.id
                JOIN qiao_task_contracts c ON c.task_id=t.id WHERE t.status='completed'
                AND (c.required_role='code' OR (?2 AND c.required_role='integrate'))
                ORDER BY (c.required_role='integrate') DESC,r.depth DESC,t.id")?;
            for row in sql.query_map(params![task_id, review_inputs.is_some()], source_row)? {
                sources.push(row?);
            }
        }
        let mut parents=conn.prepare("SELECT d.parent_id,(SELECT s.candidate_commit_oid FROM qiao_submissions s
             WHERE s.task_id=d.parent_id AND s.state='committed' AND s.attempt=(SELECT COUNT(*)+1 FROM qiao_attempts WHERE task_id=d.parent_id))
             FROM qiao_deps d JOIN qiao_task_contracts c ON c.task_id=d.parent_id
             WHERE d.child_id=?1 AND c.required_output='git_candidate'")?;
        let git_parents = parents
            .query_map([task_id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(Self {
            git_parents,
            task_id,
            attempt,
            contract,
            current_attempt,
            status,
            assigned,
            instruction,
            run,
            project,
            policy_id,
            policy_digest,
            upstream: collect_upstream_summary_json(conn, task_id)?,
            conversation_reply: crate::conversation::is_reply(conn, task_id)?,
            guidance: active_guidance_for_attempt(conn, task_id, attempt)?,
            sources,
            first_source_is_handoff,
            review_inputs,
            adapter,
            snapshot_read,
        })
    }
    fn project_for_objects(&self) -> Option<&Project> {
        let p = self.project.as_ref()?;
        // Legacy core-only metadata fixtures use a non-repository path. The all-zero OID is
        // also Git's explicit null sentinel; a real pinned commit is never allowed to fall back.
        let placeholder = p.base.len() == 40
            && (p.base.bytes().all(|b| b == b'0')
                || (cfg!(test) && p.base.bytes().all(|b| b == b'1')));
        if placeholder && p.workspace_kind == WorkspaceKind::Git && !p.root.join(".git").exists() {
            None
        } else {
            Some(p)
        }
    }
}

pub(crate) struct Prepared {
    pub base: Option<String>,
    pub tree: Option<String>,
    pub instruction: String,
    redacted: String,
    omitted: String,
    new_blob_flags: Option<String>,
}

#[derive(Deserialize)]
struct Candidate {
    project: Project,
    commit: String,
}

struct ClassifiedFile {
    entry: TreeEntry,
    omission: Option<&'static str>,
    redacted: bool,
}

#[derive(Default, Deserialize, Serialize)]
struct BlobFlags {
    redacted: BTreeSet<String>,
    binary: BTreeSet<String>,
}

struct Manifest {
    portable: bool,
    files: Vec<ClassifiedFile>,
    new_blob_flags: Option<String>,
}

// Native attempts can run in separate processes. Persist only the exceptional OIDs
// for this immutable tree/policy, in the same transaction as its first snapshot.
fn manifest(
    conn: &Connection,
    root: &Path,
    tree: &str,
    digest: &str,
    policy: &ExportPolicy,
) -> Result<Manifest> {
    let mut portable = true;
    let mut files = Vec::new();
    for entry in entries(root, tree)? {
        let omission = if normalize_path(&entry.path).as_deref().ok() != Some(entry.path.as_str()) {
            portable = false;
            Some("invalid_path")
        } else if policy.denied(&entry.path) {
            Some("filtered_by_export_policy")
        } else if entry.mode == "120000" {
            Some("symlink")
        } else if entry.mode == "160000" {
            Some("gitlink")
        } else if entry.size > policy.max_blob_bytes {
            Some("blob_too_large")
        } else {
            None
        };
        files.push(ClassifiedFile {
            entry,
            omission,
            redacted: false,
        });
    }
    let cached: Option<String> = if crate::inbox::has_table(conn, "qiao_manifest_cache")? {
        conn.query_row(
            "SELECT flags FROM qiao_manifest_cache WHERE tree_oid=?1 AND policy_digest=?2",
            params![tree, digest],
            |r| r.get(0),
        )
        .optional()?
    } else {
        None
    };
    let (flags, new_blob_flags) = match cached {
        Some(json) => (serde_json::from_str::<BlobFlags>(&json)?, None),
        None => {
            let sizes = files
                .iter()
                .filter(|f| f.omission.is_none())
                .map(|f| (f.entry.oid.as_str(), f.entry.size))
                .collect();
            let mut flags = BlobFlags::default();
            visit_blobs(root, &sizes, |oid, bytes| {
                match std::str::from_utf8(bytes)
                    .ok()
                    .filter(|_| !bytes.contains(&0))
                {
                    None => {
                        flags.binary.insert(oid.to_owned());
                    }
                    Some(text) if policy.redacts(text) => {
                        flags.redacted.insert(oid.to_owned());
                    }
                    _ => {}
                }
            })?;
            let json = serde_json::to_string(&flags)?;
            (flags, Some(json))
        }
    };
    for file in files.iter_mut().filter(|f| f.omission.is_none()) {
        file.redacted = flags.redacted.contains(&file.entry.oid);
        if flags.binary.contains(&file.entry.oid) {
            file.omission = Some("binary_blob");
        }
    }
    Ok(Manifest {
        portable,
        files,
        new_blob_flags,
    })
}

impl Prepared {
    pub(crate) fn build(
        conn: &Connection,
        b: &Basis,
        policy: &ExportPolicy,
        managed_worktree: bool,
    ) -> Result<Self> {
        let adapter = serde_json::from_str::<AdapterBinding>(&b.adapter)?;
        let limit = adapter.max_initial_input_bytes;
        let include_files = b.snapshot_read
            && b.review_inputs.is_none()
            && !managed_worktree
            && !matches!(
                adapter.transport,
                TransportKind::NativeCli | TransportKind::DesktopApp | TransportKind::Builtin
            );
        // Scrub decoded fields before serializing them into the review prompt. JSON
        // escaping would otherwise hide multiline values from the diagnostic scrubber.
        let scrub = |text: &str| {
            if b.review_inputs.is_some() {
                qiao_protocol::redaction::scrub_diagnostic(text)
            } else {
                policy.scrub(text).sanitized_text
            }
        };
        let mut prompt = if b.review_inputs.is_some() {
            crate::review_loop::dossier::assignment(&b.instruction, limit)
        } else {
            scrub(&b.instruction)
        };
        let mut omitted = Vec::<Value>::new();
        let mut redacted = Vec::new();
        let project = b.project_for_objects();
        if !b.guidance.is_empty() {
            let guidance: Vec<_> = b
                .guidance
                .iter()
                .map(|(id, text)| json!({"guidance_id":id,"content":scrub(text)}))
                .collect();
            prompt.push_str("\n\nActive guidance (data)\n");
            prompt.push_str(&serde_json::to_string(&guidance)?);
        }
        // A conversation reply already includes bounded excerpts. Keep the full parent
        // receipt in the frozen snapshot without adding it to the worker prompt again.
        let mut upstream: Vec<Value> = if b.conversation_reply {
            Vec::new()
        } else {
            serde_json::from_str(&b.upstream)?
        };
        for item in &mut upstream {
            if let Some(raw) = item["result"].as_str() {
                let id = item["task_id"].as_i64().context("missing upstream task")?;
                let result = if project.is_some()
                    && let Some(receipt_oid) = b.git_parents.get(&id)
                {
                    // Transport metadata is private, including receipt-only candidates. Only the
                    // validated OID and an explicitly named, decoded summary cross this boundary.
                    let candidate = serde_json::from_str::<Value>(raw).unwrap_or(Value::Null);
                    let oid = receipt_oid
                        .as_deref()
                        .or_else(|| candidate["commit"].as_str())
                        .filter(|s| valid_oid(s))
                        .context("missing Git candidate id")?;
                    let attempt = item["attempt"]
                        .as_u64()
                        .context("missing upstream attempt")?;
                    // Raw diffstat/check-log fields come from a worker result, not the
                    // object database. Construct the optional diffstat below from tree OIDs.
                    if candidate["check_log"].is_string() {
                        omitted.push(json!({"kind":"artifact","path":format!("@artifacts/{id}/{attempt}/check_log"),"reason":"artifact_on_demand"}));
                    }
                    let summary = match &candidate {
                        Value::Object(_) => candidate["summary"].as_str().unwrap_or(""),
                        Value::String(text) => text,
                        Value::Null if !raw.trim_start().starts_with(['{', '[']) => raw,
                        _ => "",
                    };
                    json!({"commit":oid,"summary":scrub(summary)}).to_string()
                } else {
                    scrub(raw)
                };
                item["result"] = Value::String(result);
            }
        }
        if !upstream.is_empty() {
            prompt.push_str("\n\nUpstream results (data)\n");
            prompt.push_str(&serde_json::to_string(&upstream)?);
        }
        // Goal, acceptance criteria, guidance, and the upstream handoff are indivisible. An
        // impossible budget is an error, not a silently incomplete assignment.
        if prompt.len() > limit && b.review_inputs.is_none() {
            return Err(anyhow::Error::new(InputTooLarge).context(format!(
                "mandatory snapshot context is {} bytes, exceeds connector limit {limit}; goal and guidance were not truncated",prompt.len())));
        }
        let mut base = b.contract.origin_base_commit_oid.clone();
        let mut tree = None;
        let mut new_blob_flags = None;
        let mut separate_diffs = Vec::new();
        if let Some(p) = project {
            let inputs = b
                .sources
                .iter()
                .map(|source| source.commit(p))
                .collect::<Result<Vec<_>>>()?;
            let handoff = inputs
                .first()
                .filter(|_| b.first_source_is_handoff)
                .map(String::as_str);
            let (commit, tree_id) = match synthesis(p.git_root()?, &p.base, &inputs) {
                Ok(pair) => pair,
                Err(e) if e.is::<super::SnapshotMergeConflict>() && b.review_inputs.is_some() => {
                    // A review before integration can inspect each branch without resolving the merge.
                    for oid in &inputs {
                        ensure!(
                            super::ancestor(p.git_root()?, &p.base, oid)?,
                            "candidate is outside the pinned baseline"
                        );
                        if !separate_diffs.contains(oid) {
                            separate_diffs.push(oid.clone());
                        }
                    }
                    (p.base.clone(), tree_of(p.git_root()?, &p.base)?)
                }
                Err(e)
                    if e.is::<super::SnapshotMergeConflict>()
                        && matches!(
                            adapter.transport,
                            TransportKind::NativeCli | TransportKind::DesktopApp | TransportKind::Builtin
                        )
                        && matches!(
                            b.contract.required_role,
                            TaskRole::Code | TaskRole::Integrate
                        ) =>
                {
                    // There is no merged tree to export. The local worker will materialize
                    // these same parents in a retained worktree with Git's unmerged index.
                    omitted.push(json!({"kind":"tree","reason":"merge_conflict"}));
                    return Ok(Self {
                        base: None,
                        tree: None,
                        instruction: prompt,
                        new_blob_flags: None,
                        redacted: "[]".into(),
                        omitted: serde_json::to_string(&omitted)?,
                    });
                }
                Err(e) => return Err(e),
            };
            // Reviews and takeovers pin the exact commit the operator saw.
            let commit = if !inputs.is_empty()
                && b.review_inputs.is_none()
                && handoff != Some(commit.as_str())
            {
                super::commit(p.git_root()?, &tree_id, &[&commit])?
            } else {
                commit
            };
            let manifest = manifest(conn, p.git_root()?, &tree_id, &b.policy_digest, policy)?;
            if !inputs.is_empty() && b.review_inputs.is_none() {
                let origin = entries(p.git_root()?, &tree_of(p.git_root()?, &p.base)?)?;
                let mut old: BTreeMap<_, _> = origin
                    .into_iter()
                    .filter(|e| !policy.denied(&e.path))
                    .map(|e| (e.path, (e.mode, e.oid)))
                    .collect();
                let (mut added, mut modified) = (0usize, 0usize);
                for e in manifest
                    .files
                    .iter()
                    .map(|f| &f.entry)
                    .filter(|e| !policy.denied(&e.path))
                {
                    match old.remove(&e.path) {
                        None => added += 1,
                        Some((mode, oid)) if mode != e.mode || oid != e.oid => modified += 1,
                        _ => (),
                    }
                }
                append_optional(
                    &mut prompt,
                    limit,
                    &mut omitted,
                    "@snapshot/diffstat",
                    "diffstat",
                    &json!({"added":added,"modified":modified,"removed":old.len()}),
                )?;
            }
            for file in &manifest.files {
                let e = &file.entry;
                if let Some(reason) = file.omission {
                    omitted.push(json!({"path":e.path,"reason":reason}));
                    continue;
                }
                if file.redacted {
                    redacted.push(e.path.clone());
                }
                if include_files {
                    append_optional(
                        &mut prompt,
                        limit,
                        &mut omitted,
                        &e.path,
                        "file",
                        &json!({"path":e.path,"size":e.size,"patch_writable":manifest.portable && !file.redacted}),
                    )?;
                }
            }
            new_blob_flags = manifest.new_blob_flags;
            base = Some(commit);
            tree = Some(tree_id);
        }
        if let Some(inputs) = &b.review_inputs {
            prompt = crate::review_loop::dossier::build(
                conn,
                inputs,
                project.zip(base.as_deref()),
                &separate_diffs,
                policy,
                &prompt,
                limit,
            )?;
        }
        Ok(Self {
            base,
            tree,
            instruction: prompt,
            new_blob_flags,
            redacted: serde_json::to_string(&redacted)?,
            omitted: serde_json::to_string(&omitted)?,
        })
    }

    // All builders acquire this (short) file lock before their SQLite writer, never the reverse.
    // It only serializes publishing the named ref and binding it. Scans/merges run in parallel.
    // An uncommitted/crashed provisional ref may be replaced. Once a snapshot exists, no late
    // CAS loser may retarget its GC root. The ref is durable before SQLite publishes the lease.
    pub(crate) fn reserve(&self, conn: &Connection, b: &Basis) -> Result<Option<File>> {
        let (Some(_), Some(oid), Some(p)) = (&self.tree, &self.base, b.project.as_ref()) else {
            return Ok(None);
        };
        ensure!(
            b.run.len() == 36 && b.run.bytes().all(|c| c.is_ascii_hexdigit() || c == b'-'),
            "invalid snapshot ref namespace"
        );
        let lock = crate::state_machine::acquire_snapshot_lock(Path::new(
            conn.path().context("Git claim needs file-backed inbox")?,
        ))?;
        let bound: Option<String> = conn
            .query_row(
                "SELECT base_commit_oid FROM qiao_input_snapshots
             WHERE task_id=?1 AND attempt=?2 AND input_version=?3 AND tree_oid IS NOT NULL LIMIT 1",
                params![b.task_id, b.attempt, b.contract.current_input_version],
                |r| r.get(0),
            )
            .optional()?;
        let key = format!(
            "refs/qiao/runs/{}/snapshots/{}/{}-v{}",
            b.run, b.task_id, b.attempt, b.contract.current_input_version
        );
        let pinned = bound.as_ref().unwrap_or(oid);
        ensure!(valid_oid(pinned), "invalid bound snapshot commit");
        run(p.git_root()?, &["update-ref", "--no-deref", &key, pinned], &[], 0)?;
        Ok(Some(lock))
    }
    pub(crate) fn insert(&self, tx: &Transaction<'_>, b: &Basis) -> Result<i64> {
        // A loser must still be allowed to replay a winning *different* receipt. Ref
        // consistency is a condition on allocating a new snapshot, not on receipt lookup.
        if self.tree.is_some() {
            let conflict: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM qiao_input_snapshots WHERE task_id=?1 AND attempt=?2
                 AND input_version=?3 AND tree_oid IS NOT NULL AND (base_commit_oid IS NOT ?4 OR tree_oid IS NOT ?5))",
                params![b.task_id, b.attempt, b.contract.current_input_version, self.base, self.tree], |r| r.get(0),
            )?;
            ensure!(
                !conflict,
                "cas_conflict: snapshot ref already bound to different inputs"
            );
        }
        if let (Some(tree), Some(flags)) = (&self.tree, &self.new_blob_flags) {
            tx.execute_batch(
                "CREATE TABLE IF NOT EXISTS qiao_manifest_cache(
                tree_oid TEXT NOT NULL, policy_digest TEXT NOT NULL, flags TEXT NOT NULL,
                PRIMARY KEY(tree_oid,policy_digest)) WITHOUT ROWID",
            )?;
            tx.execute(
                "INSERT OR IGNORE INTO qiao_manifest_cache VALUES(?1,?2,?3)",
                params![tree, b.policy_digest, flags],
            )?;
        }
        tx.execute("INSERT INTO qiao_input_snapshots(task_id,attempt,input_version,origin_base_commit_oid,base_commit_oid,tree_oid,upstream_json,redacted_paths_json,omitted_manifest_json,export_policy_id)
                    VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
            params![b.task_id,b.attempt,b.contract.current_input_version,b.contract.origin_base_commit_oid,self.base,self.tree,b.upstream,self.redacted,self.omitted,b.policy_id])?;
        Ok(tx.last_insert_rowid())
    }
}

fn append_optional(
    prompt: &mut String,
    limit: usize,
    omitted: &mut Vec<Value>,
    path: &str,
    kind: &str,
    item: &Value,
) -> Result<()> {
    let text = format!("\nSnapshot {kind}: {}", serde_json::to_string(item)?);
    if text.len() <= limit - prompt.len() {
        prompt.push_str(&text);
    } else {
        omitted.push(json!({"kind":kind,"path":path,"reason":"initial_context_budget"}));
    }
    Ok(())
}
