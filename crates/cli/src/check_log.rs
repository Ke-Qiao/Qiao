use crate::git;
use anyhow::{Result, ensure};
use qiao_core::Inbox;
use serde::Serialize;
use std::io::{ErrorKind, Read, Seek, SeekFrom};
use std::path::Path;

/// Scrub the complete verified log before selecting diagnostic lines or excerpts.
pub(super) fn scrubbed(
    inbox: &Inbox,
    project: &qiao_core::pipeline::Project,
    task: i64,
    attempt: u32,
    policy: &qiao_core::export::ExportPolicy,
) -> Result<Option<String>> {
    let record = inbox.check_log_attempt(task, attempt)?;
    let Some(file) = record.open(&inbox.attempt_project(project, task, attempt)?)? else {
        return Ok(None);
    };
    const LIMIT: u64 = 20 * 1024 * 1024;
    ensure!(
        file.metadata()?.len() <= LIMIT,
        "check log exceeds replay limit"
    );
    let mut bytes = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= LIMIT && !bytes.contains(&0),
        "binary or oversized check log"
    );
    let text = std::str::from_utf8(&bytes)?;
    let text = text
        .strip_prefix("Qiao check ")
        .and_then(|s| s.split_once('\n'))
        .map_or(text, |(_, body)| body);
    Ok(Some(policy.scrub(text).sanitized_text))
}

#[derive(Serialize)]
pub(super) struct Page {
    task: i64,
    attempt: u32,
    pub(super) status: String,
    available: bool,
    offset: u64,
    pub(super) next_offset: u64,
    size: u64,
    pub(super) has_more: bool,
    pub(super) data: Vec<u8>,
}

pub(super) fn read(db: &Path, task: i64, attempt: u32, offset: u64, limit: usize) -> Result<Page> {
    ensure!(
        (1..=64 * 1024).contains(&limit),
        "check log page must be 1..65536 bytes"
    );
    let inbox = Inbox::open_read_only(db)?;
    let record = inbox.check_log_attempt(task, attempt)?;
    let open = || -> Result<_> {
        let Some(project) = inbox.project()? else {
            return Ok(None);
        };
        record.open(&inbox.attempt_project(&project, task, attempt)?)
    };
    let file = match open() {
        Err(err)
            if err
                .downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == ErrorKind::NotFound) =>
        {
            None
        }
        other => other?,
    };
    let mut page = Page {
        task,
        attempt,
        status: record.status,
        available: file.is_some(),
        offset,
        next_offset: offset,
        size: 0,
        has_more: false,
        data: Vec::new(),
    };
    let Some(mut file) = file else {
        return Ok(page);
    };
    let size = file.metadata()?.len();
    // The worker may trim a too-large log to 16 MiB before appending its
    // final diagnostic. Only publish those stable bytes while it can still write.
    page.size = if matches!(page.status.as_str(), "completed" | "failed") {
        size
    } else {
        size.min(git::MAX_CHECK_LOG)
    };
    ensure!(
        offset <= page.size,
        "check log offset exceeds its current size"
    );
    file.seek(SeekFrom::Start(offset))?;
    file.take((page.size - offset).min(limit as u64))
        .read_to_end(&mut page.data)?;
    page.next_offset += page.data.len() as u64;
    page.has_more = page.next_offset < page.size;
    Ok(page)
}
