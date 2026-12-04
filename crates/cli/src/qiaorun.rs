//! Versioned, self-contained replay. Serialize an allowlist of public fields,
//! scrub whole objects before taking excerpts, and hash the portable payload.
use crate::{
    analytics::{History, Timeline},
    check_log,
};
use anyhow::{Context, Result, ensure};
use qiao_core::{
    Approval, Inbox, RunEvent, activity::RunUsage, contracts::TaskRole, crypto::sha256_hex,
    export::ExportPolicy, review::checked_commit_result, snapshot_read::scrubbed_commit_diff,
    view::Edge,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    io::Write,
    path::{Path, PathBuf},
};

const FORMAT: &str = "qiaorun.v1";
const ARCHIVE_LIMIT: usize = 64 * 1024 * 1024;
const LOG_EXCERPT: usize = 64 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Metadata {
    run_uuid: Option<String>,
    created_at: Option<String>,
    request_summary: Option<String>,
    project: Option<String>,
    base: Option<String>,
    branch: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReplayTask {
    id: i64,
    node_slug: Option<String>,
    agent: String,
    role: Option<TaskRole>,
    status: String,
    instruction: String,
    result: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Dag {
    tasks: Vec<ReplayTask>,
    edges: Vec<Edge>,
    status: String,
    cursor: i64,
    active_review_revision: Option<i64>,
    active_review_task_id: Option<i64>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Review {
    task_id: i64,
    attempt: u32,
    commit: Option<String>,
    diff: Option<String>,
    omitted_files: usize,
    check_log: Option<String>,
    log_truncated: bool,
    unavailable: Vec<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Replay {
    metadata: Metadata,
    snapshot: Dag,
    timeline: Timeline,
    usage: RunUsage,
    events: Vec<RunEvent>,
    reviews: Vec<Review>,
    approval: Option<Approval>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bundle {
    format: String,
    sha256: String,
    payload: Replay,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireBundle {
    format: String,
    sha256: String,
    payload: Value,
}

#[derive(Serialize)]
pub struct Exported {
    format: &'static str,
    sha256: String,
    path: PathBuf,
    bytes: u64,
}

// Results and diagnostics can themselves be serialized JSON. Keep credential
// fields out even when their opaque value has no recognizable token prefix.
fn clean_value(policy: &ExportPolicy, value: &mut Value, depth: usize) -> Result<()> {
    ensure!(depth <= 128, "archive value exceeds nesting limit");
    match value {
        Value::String(s) => {
            let text = s.trim_start();
            if (text.starts_with('{') || text.starts_with('['))
                && let Ok(mut nested @ (Value::Object(_) | Value::Array(_))) =
                    serde_json::from_str(text)
            {
                clean_value(policy, &mut nested, depth + 1)?;
                *s = serde_json::to_string(&nested)?;
            } else {
                *s = policy.scrub(s).sanitized_text;
            }
        }
        Value::Array(array) => {
            for item in array {
                clean_value(policy, item, depth + 1)?;
            }
        }
        Value::Object(object) => {
            for (key, mut item) in std::mem::take(object) {
                if ExportPolicy::credential_field(&key) || matches!(key.as_str(), "shadow_repo" | "rollback_dir") {
                    continue;
                }
                clean_value(policy, &mut item, depth + 1)?;
                object.insert(policy.scrub(&key).sanitized_text, item);
            }
        }
        _ => (),
    }
    Ok(())
}

fn log_excerpt(mut text: String) -> (String, bool) {
    let truncated = text.len() > LOG_EXCERPT;
    text.truncate(text.floor_char_boundary(text.len().min(LOG_EXCERPT)));
    (text, truncated)
}

fn reviews(db: &Inbox, history: &History, policy: &ExportPolicy) -> Result<Vec<Review>> {
    let mut reviews = Vec::new();
    let Some(project) = &history.snapshot.project else {
        return Ok(reviews);
    };
    for task in &history.snapshot.tasks {
        let integration = task.agent == "integrator";
        if !integration && task.role != Some(TaskRole::Code) {
            continue;
        }
        for a in &history.attempts[&task.id] {
            if a.status != "completed" && !(integration && a.status == "failed") {
                continue;
            }
            let mut review = Review {
                task_id: task.id,
                attempt: a.number,
                commit: None,
                diff: None,
                omitted_files: 0,
                check_log: None,
                log_truncated: false,
                unavailable: Vec::new(),
            };
            if a.status == "completed" {
                let pinned = db.attempt_project(project, task.id, a.number)?;
                let diff = checked_commit_result(a.result.as_deref(), &pinned).and_then(|oid| {
                    review.commit = Some(oid.clone());
                    scrubbed_commit_diff(&pinned, policy, &oid)
                });
                match diff {
                    Ok((text, _, omitted)) => {
                        review.diff = Some(policy.scrub(&text).sanitized_text);
                        review.omitted_files = omitted;
                    }
                    Err(_) => review.unavailable.push("diff".into()),
                }
            }
            if integration {
                match check_log::scrubbed(db, project, task.id, a.number, policy) {
                    Ok(Some(text)) => {
                        let (text, truncated) = log_excerpt(text);
                        review.check_log = Some(text);
                        review.log_truncated = truncated;
                    }
                    Ok(None) | Err(_) => review.unavailable.push("check_log".into()),
                }
            }
            reviews.push(review);
        }
    }
    Ok(reviews)
}

fn payload(db: &Inbox) -> Result<Value> {
    let policy = db.sharing_policy()?;
    let history = History::read(db)?;
    let timeline = history.timeline()?;
    let reviews = reviews(db, &history, &policy)?;
    let snap = history.snapshot;
    let meta = db.project_run_metadata()?;
    let project = snap.project.as_ref();
    let meta = Metadata {
        run_uuid: db.run_uuid()?,
        created_at: meta.created_at,
        request_summary: meta.request_summary,
        project: project
            .and_then(|p| p.root.file_name())
            .map(|name| name.to_string_lossy().into_owned()),
        base: project.map(|p| p.base.clone()),
        branch: project.and_then(|p| p.branch.clone()),
    };
    let tasks = snap
        .tasks
        .into_iter()
        .map(|t| ReplayTask {
            id: t.id,
            node_slug: t.node_key,
            agent: t.agent,
            role: t.role,
            status: t.status,
            instruction: t.instruction,
            result: t.result,
        })
        .collect();
    let snapshot = Dag {
        tasks,
        edges: snap.edges,
        status: snap.status.into(),
        cursor: snap.cursor,
        active_review_revision: snap.active_review_revision,
        active_review_task_id: snap.active_review_task_id,
    };
    let replay = Replay {
        metadata: meta,
        snapshot,
        timeline,
        usage: db.usage()?,
        events: history.events,
        reviews,
        approval: snap.approval,
    };
    let mut value = serde_json::to_value(replay)?;
    clean_value(&policy, &mut value, 0)?;
    Ok(value)
}

fn digest(value: &Value) -> Result<String> {
    // serde_json::Value uses sorted object keys. Whitespace on disk is irrelevant.
    Ok(sha256_hex(&serde_json::to_vec(value)?))
}

pub fn export(db: &Path, out: &Path) -> Result<Exported> {
    let db = Inbox::open_read_only(db)?;
    let payload = db.consistent_read(|| payload(&db))?;
    let sha256 = digest(&payload)?;
    let bytes = serde_json::to_vec(
        &serde_json::json!({"format": FORMAT, "sha256": sha256, "payload": payload}),
    )?;
    ensure!(bytes.len() <= ARCHIVE_LIMIT, "bundle exceeds 64 MiB");
    let parent = out
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    temp.write_all(&bytes)?;
    temp.as_file().sync_all()?;
    temp.persist_noclobber(out)
        .context("publish new .qiaorun file")?;
    Ok(Exported {
        format: FORMAT,
        sha256,
        path: out.to_owned(),
        bytes: bytes.len() as u64,
    })
}

pub fn inspect(path: &Path) -> Result<Bundle> {
    let bytes = qiao_sys::fs_private::read_regular_bounded(path, ARCHIVE_LIMIT)?;
    let wire: WireBundle =
        serde_json::from_slice(&bytes).map_err(|_| anyhow::anyhow!("invalid .qiaorun envelope"))?;
    ensure!(wire.format == FORMAT, "unsupported .qiaorun format");
    ensure!(
        digest(&wire.payload)? == wire.sha256,
        "bundle SHA-256 integrity mismatch"
    );
    let replay: Replay = serde_json::from_value(wire.payload.clone())
        .map_err(|_| anyhow::anyhow!("invalid qiaorun.v1 payload"))?;
    ensure!(
        serde_json::to_value(&replay)? == wire.payload,
        "unexpected replay fields"
    );
    let mut clean = wire.payload.clone();
    clean_value(&ExportPolicy::for_sharing(None)?, &mut clean, 0)?;
    ensure!(clean == wire.payload, "bundle contains unsanitized fields");
    Ok(Bundle {
        format: wire.format,
        sha256: wire.sha256,
        payload: replay,
    })
}
