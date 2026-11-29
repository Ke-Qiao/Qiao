//! CLI for the same typed operations as `qiao api`. Secrets are read from stdin, never argv.
use crate::{
    api::{Operation, dispatch},
    print_json,
};
use anyhow::{Result, ensure};
use qiao_core::snapshot_read::ArtifactKind;
use serde::{Deserialize, de::DeserializeOwned};
use std::{
    io::{self, Read},
    path::Path,
};

#[derive(clap::Subcommand)]
pub(super) enum Query {
    /// List a frozen tree and its omission manifest. Read snapshot auth JSON from stdin.
    SnapshotTree { snapshot_id: i64 },
    /// Read a one-based, inclusive line range of a scrubbed file. Read snapshot auth JSON from stdin.
    SnapshotReadFile {
        snapshot_id: i64,
        path: String,
        #[arg(long)]
        start_line: usize,
        #[arg(long)]
        end_line: usize,
    },
    /// Search literal text in the exported view. Read snapshot auth JSON from stdin.
    SnapshotSearch {
        snapshot_id: i64,
        query: String,
        #[arg(long)]
        path_prefix: Option<String>,
        #[arg(long, default_value_t = 100)]
        max_matches: usize,
    },
    /// Read an exported artifact by byte offsets. Read snapshot auth JSON from stdin.
    SnapshotReadArtifact {
        snapshot_id: i64,
        #[arg(long)]
        target_task_id: i64,
        #[arg(long)]
        target_attempt: u32,
        #[arg(long,value_parser=["diff","check_log"])]
        kind: String,
        #[arg(long, default_value_t = 0)]
        offset: usize,
        #[arg(long, default_value_t = 4096)]
        limit: usize,
    },
    /// Poll the filtered journal. Read {"service_token":"…"} from stdin.
    PollServiceEvents {
        #[arg(long)]
        after_seq: Option<i64>,
        #[arg(long, default_value_t = 100)]
        limit: usize,
    },
    /// Advance this service's acknowledged event cursor. Read service credential JSON from stdin.
    AckServiceEvents { acked_seq: i64 },
    /// Post an idempotent card; read the credential and card fields as one JSON object on stdin.
    PostFollowUp,
    /// List follow-up cards (trusted operator only).
    FollowUps {
        #[arg(long, default_value_t = 0)]
        after_id: i64,
        #[arg(long, default_value_t = 100)]
        limit: usize,
    },
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Token {
    service_token: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Card {
    service_token: String,
    request_id: String,
    task_id: Option<i64>,
    severity: String,
    summary: String,
    external_ref: Option<String>,
}
fn input<T: DeserializeOwned>() -> Result<T> {
    let mut bytes = Vec::new();
    io::stdin()
        .lock()
        .take(128 * 1024 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= 128 * 1024,
        "credential/request input exceeds 128 KiB"
    );
    serde_json::from_slice(&bytes)
        .map_err(|_| anyhow::anyhow!("invalid credential/request JSON on stdin"))
}
impl Query {
    pub(super) fn run(self, db: &Path) -> Result<()> {
        let op = match self {
            Self::SnapshotTree { snapshot_id } => Operation::SnapshotTree {
                auth: input()?,
                snapshot_id,
            },
            Self::SnapshotReadFile {
                snapshot_id,
                path,
                start_line,
                end_line,
            } => Operation::SnapshotReadFile {
                auth: input()?,
                snapshot_id,
                path,
                start_line,
                end_line,
            },
            Self::SnapshotSearch {
                snapshot_id,
                query,
                path_prefix,
                max_matches,
            } => Operation::SnapshotSearch {
                auth: input()?,
                snapshot_id,
                query,
                path_prefix,
                max_matches,
            },
            Self::SnapshotReadArtifact {
                snapshot_id,
                target_task_id,
                target_attempt,
                kind,
                offset,
                limit,
            } => Operation::SnapshotReadArtifact {
                auth: input()?,
                snapshot_id,
                target_task_id,
                target_attempt,
                kind: if kind == "diff" {
                    ArtifactKind::Diff
                } else {
                    ArtifactKind::CheckLog
                },
                offset,
                limit,
            },
            Self::PollServiceEvents { after_seq, limit } => Operation::PollServiceEvents {
                service_token: input::<Token>()?.service_token,
                after_seq,
                limit,
            },
            Self::AckServiceEvents { acked_seq } => Operation::AckServiceEvents {
                service_token: input::<Token>()?.service_token,
                acked_seq,
            },
            Self::PostFollowUp => {
                let Card {
                    service_token,
                    request_id,
                    task_id,
                    severity,
                    summary,
                    external_ref,
                } = input()?;
                Operation::PostFollowUp {
                    service_token,
                    request_id,
                    task_id,
                    severity,
                    summary,
                    external_ref,
                }
            }
            Self::FollowUps { after_id, limit } => Operation::FollowUps { after_id, limit },
        };
        print_json(&dispatch(db, op)?)
    }
}
