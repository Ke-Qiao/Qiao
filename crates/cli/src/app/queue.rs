//! Only the dispatch process holds the owner lock. If Qiao exits (even by
//! SIGKILL / TerminateProcess), a delayed wake can no longer claim or finish.
//! All mutations are serialized; the lock is never held while invoking a host.
use super::{Assignment, Bridge, Host};
use crate::network::{now_ms, read_json, save_json};
use anyhow::{Context, Result, ensure};
use qiao_protocol::crypto::{constant_time_eq, random_hex, sha256_hex};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs::{self, File, OpenOptions, TryLockError},
    io::ErrorKind,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

fn valid(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn file_lock(path: &Path, create: bool) -> std::io::Result<File> {
    let mut open = OpenOptions::new();
    open.create(create).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open.mode(0o600).custom_flags(nix::libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        open.custom_flags(0x0020_0000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    let file = open.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::other("invalid desktop lock file"));
    }
    Ok(file)
}

pub(super) fn held(path: &Path) -> Result<bool> {
    let file = match file_lock(path, false) {
        Ok(f) => f,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
    };
    match file.try_lock_shared() {
        Ok(()) => Ok(false),
        Err(TryLockError::WouldBlock) => Ok(true),
        Err(TryLockError::Error(e)) => Err(e.into()),
    }
}

pub(super) struct Presence {
    file: Option<File>,
    path: PathBuf,
    unique: bool,
}

impl Presence {
    fn new(path: PathBuf, unique: bool) -> Result<Self> {
        let file = file_lock(&path, true)?;
        file.try_lock()
            .context("another desktop worker owns this lock")?;
        Ok(Self {
            file: Some(file),
            path,
            unique,
        })
    }
}

impl Drop for Presence {
    fn drop(&mut self) {
        self.file.take();
        if self.unique {
            let _ = fs::remove_file(&self.path);
        }
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct Job {
    pub key: String,
    // Windows may retain a dead process's file locks after TerminateProcess.
    // Persist the kernel birth identity too. An old, unverifiable job fails closed.
    #[cfg(windows)]
    dispatcher: qiao_sys::process_tree::ProcessInstance,
    pub created_ms: i64,
    claim_by: i64,
    expires: i64,
    pub sent: bool,
    pub continued: bool,
    pub wake_error: Option<String>,
    pub claim: Option<String>,
    pub completed: bool,
    browser: bool,
    #[serde(default)]
    computer: bool,
}

impl Job {
    fn live(&self, now: i64) -> bool {
        self.wake_error.is_none()
            && now < self.expires
            && (self.claim.is_some() || now < self.claim_by)
    }

    fn offered(&self) -> bool {
        self.live(now_ms()) && self.claim.is_none() && !self.completed
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct Reply {
    pub result: String,
    pub failed: bool,
    pub browser_evidence: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub computer_evidence: Option<String>,
}

impl Reply {
    pub fn render(self) -> String {
        let mut text = self.result;
        for (label, evidence) in [
            ("浏览器", self.browser_evidence),
            ("桌面操作", self.computer_evidence),
        ] {
            if let Some(s) = evidence.filter(|s| !s.trim().is_empty()) {
                text.push_str(&format!("\n\n{label}记录（助手自报）\n{s}"));
            }
        }
        text
    }

    fn digest(&self) -> Result<String> {
        Ok(sha256_hex(&serde_json::to_vec(self)?))
    }
}

#[derive(Serialize, Deserialize)]
struct Receipt {
    claim: String,
    digest: String,
    failed: bool,
}

pub(super) struct Live<'a> {
    bridge: &'a Bridge,
    pub id: String,
    _owner: Presence,
}

impl Drop for Live<'_> {
    fn drop(&mut self) {
        if let Ok(_guard) = self.bridge.guard() {
            self.bridge.clear(&self.id);
        }
    }
}

impl Live<'_> {
    pub fn accept(&self) -> Result<Reply> {
        let b = self.bridge;
        let _guard = b.guard()?;
        let job = b.read_job(&self.id)?;
        ensure!(job.completed, "missing desktop result");
        let reply: Reply = b.read_large(&self.id, "reply")?;
        let receipt = Receipt {
            claim: job.claim.context("unclaimed reply")?,
            digest: reply.digest()?,
            failed: reply.failed,
        };
        // A lost MCP reply may be retried for a day. Retain hashes only.
        save_json(&b.path(&self.id, "receipt"), &receipt, false)?;
        Ok(reply)
    }
}

impl Bridge {
    pub(super) fn presence(&self, kind: &str) -> Result<Presence> {
        self.open()?;
        let unique = !matches!(kind, "sidecar" | "events");
        let stem = if unique {
            format!("{kind}-{}", random_hex(16)?)
        } else {
            kind.to_owned()
        };
        Presence::new(self.root.join(format!("{stem}.lock")), unique)
    }

    fn guard(&self) -> Result<File> {
        let file = file_lock(&self.root.join("queue.lock"), true)?;
        let start = Instant::now();
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(file),
                Err(TryLockError::WouldBlock) if start.elapsed() < Duration::from_secs(5) => {
                    thread::sleep(Duration::from_millis(10))
                }
                Err(e) => return Err(e).context("desktop queue busy"),
            }
        }
    }

    fn path(&self, id: &str, kind: &str) -> PathBuf {
        self.root.join(format!("{id}.{kind}"))
    }

    fn clear(&self, id: &str) {
        for suffix in ["job", "request", "reply"] {
            let _ = fs::remove_file(self.path(id, suffix));
        }
    }

    fn read_large<T: serde::de::DeserializeOwned>(&self, id: &str, kind: &str) -> Result<T> {
        let data =
            qiao_sys::fs_private::read_regular_bounded(&self.path(id, kind), 7 * 1024 * 1024)?;
        Ok(serde_json::from_slice(&data)?)
    }

    pub(super) fn read_job(&self, id: &str) -> Result<Job> {
        ensure!(valid(id), "invalid desktop ticket");
        read_json(&self.path(id, "job"))
    }

    fn current(&self, id: &str) -> Result<Job> {
        ensure!(valid(id), "invalid desktop ticket");
        ensure!(
            held(&self.path(id, "owner"))?,
            "desktop task is no longer active"
        );
        let job = self.read_job(id)?;
        #[cfg(windows)]
        ensure!(
            qiao_sys::process_tree::is_running(job.dispatcher)?,
            "desktop task is no longer active"
        );
        ensure!(
            job.live(now_ms()) || job.completed,
            "desktop task expired or cancelled"
        );
        Ok(job)
    }

    pub(super) fn offer(
        &self,
        key: &str,
        assignment: &Assignment,
        claim_timeout: Duration,
        timeout: Duration,
    ) -> Result<Live<'_>> {
        let now = now_ms();
        let id = random_hex(16)?;
        let owner = Presence::new(self.path(&id, "owner"), true)?;
        let live = Live {
            bridge: self,
            id,
            _owner: owner,
        };
        let _guard = self.guard()?;
        self.clean()?;
        let job = Job {
            key: key.to_owned(),
            #[cfg(windows)]
            dispatcher: qiao_sys::process_tree::identify_native(std::process::id())?
                .context("could not identify the desktop dispatcher")?,
            created_ms: now,
            claim_by: now.saturating_add(i64::try_from(claim_timeout.as_millis())?),
            expires: now.saturating_add(i64::try_from(timeout.as_millis())?),
            sent: false,
            continued: false,
            wake_error: None,
            claim: None,
            completed: false,
            browser: assignment.require_browser,
            computer: assignment.require_computer_use,
        };
        save_json(&self.path(&live.id, "request"), assignment, false)?;
        save_json(&self.path(&live.id, "job"), &job, false)?;
        Ok(live)
    }

    /// Only touch files generated by this queue, never follow a supplied path.
    pub(super) fn reap(&self) -> Result<()> {
        let _guard = self.guard()?;
        self.clean()
    }

    fn clean(&self) -> Result<()> {
        for entry in fs::read_dir(&self.root)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some((stem, ext)) = name.to_str().and_then(|s| s.rsplit_once('.')) else {
                continue;
            };
            match entry.file_type() {
                Ok(kind) if !kind.is_file() => continue,
                Err(e) if e.kind() == ErrorKind::NotFound => continue,
                Err(e) => return Err(e.into()),
                _ => {}
            }
            let stale = || entry.metadata().ok()?.modified().ok()?.elapsed().ok();
            match ext {
                "job" | "owner" | "request" | "reply" if valid(stem) => {
                    if ext == "owner" && stale().is_none_or(|s| s.as_secs() < 30) {
                        continue;
                    }
                    let owner = self.path(stem, "owner");
                    if !held(&owner)? {
                        self.clear(stem);
                        let _ = fs::remove_file(owner);
                    }
                }
                "receipt" if valid(stem) && stale().is_some_and(|s| s.as_secs() > 86400) => {
                    let _ = fs::remove_file(entry.path());
                }
                "json"
                    if stem.strip_prefix("thread-").is_some_and(|s| {
                        s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
                    }) && stale().is_some_and(|s| s.as_secs() > 30 * 86400) =>
                {
                    let _ = fs::remove_file(entry.path());
                }
                "lock"
                    if stem
                        .strip_prefix("mcp-")
                        .or_else(|| stem.strip_prefix("waiting-"))
                        .is_some_and(valid)
                        && stale().is_some_and(|s| s.as_secs() > 60)
                        && !held(&entry.path())? =>
                {
                    let _ = fs::remove_file(entry.path());
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Selection is advisory only. Recheck ownership and deadlines under the
    /// same mutex as the claim before actually delivering an event.
    pub(super) fn pending(&self) -> Result<Vec<String>> {
        let mut entries = Vec::new();
        for entry in fs::read_dir(&self.root)? {
            let name = entry?.file_name();
            if let Some(id) = name
                .to_str()
                .and_then(|s| s.strip_suffix(".job"))
                .filter(|s| valid(s))
                && let Ok(job) = self.current(id)
                && job.offered()
                && (!job.sent || self.host != Host::Agy)
            {
                entries.push((job.created_ms, id.to_owned()));
            }
        }
        entries.sort();
        Ok(entries.into_iter().map(|(_, id)| id).collect())
    }

    pub(super) fn mark_wake(&self, id: &str, continued: bool) -> Result<Option<String>> {
        let _guard = self.guard()?;
        let Ok(mut job) = self.current(id) else {
            return Ok(None);
        };
        if job.sent || !job.offered() {
            return Ok(None);
        }
        job.sent = true;
        job.continued = continued;
        save_json(&self.path(id, "job"), &job, true)?;
        Ok(Some(job.key))
    }

    pub(super) fn wake_failed(&self, id: &str, message: &str) -> Result<()> {
        let _guard = self.guard()?;
        if let Ok(mut job) = self.current(id)
            && job.offered()
        {
            job.wake_error = Some(message.to_owned());
            save_json(&self.path(id, "job"), &job, true)?;
        }
        Ok(())
    }

    pub(super) fn claim(&self, id: &str) -> Result<Value> {
        let _guard = self.guard()?;
        let mut job = self.current(id)?;
        ensure!(
            job.offered() && (job.sent || self.host != Host::Agy),
            "ticket is not available for pickup"
        );
        let task: Assignment = self.read_large(id, "request")?;
        let token = random_hex(32)?;
        job.claim = Some(sha256_hex(token.as_bytes()));
        save_json(&self.path(id, "job"), &job, true)?;
        Ok(
            json!({"ticket":id, "token":token, "task":task, "deadline_ms":job.expires,
            "scope":if task.edit { "Work only in task.cwd. Do not edit the original project or commit. Qiao collects changes." }
                else { "Read-only task. Do not change files or the original project." },
            "delivery":"Call finish_job with the same ticket and token. Keep the token out of logs, messages and results. If task.require_browser, use the host browser and include the URL and observation in browser_evidence. If task.require_computer_use, use native computer use and describe the app, control and outcome in computer_evidence. If unavailable or blocked, set failed=true."}),
        )
    }

    pub(super) fn receipt(&self, id: &str, token: &str, reply: Option<Reply>) -> Result<Value> {
        ensure!(valid(id) && token.len() == 64, "invalid desktop receipt");
        let _guard = self.guard()?;
        let digest = sha256_hex(token.as_bytes());
        let matches = |expected: &str| constant_time_eq(digest.as_bytes(), expected.as_bytes());
        let done =
            |failed: bool| json!({"ticket":id,"status": if failed {"failed"} else {"received"}});
        let terminal = self.path(id, "receipt");
        if terminal.try_exists()? {
            let saved: Receipt = read_json(&terminal)?;
            ensure!(matches(&saved.claim), "wrong receipt");
            if let Some(result) = reply {
                ensure!(
                    saved.digest == result.digest()?,
                    "different result already received"
                );
            }
            return Ok(done(saved.failed));
        }
        let mut job = self.current(id)?;
        ensure!(job.claim.as_deref().is_some_and(matches), "wrong receipt");
        if job.completed {
            let saved: Reply = self.read_large(id, "reply")?;
            if let Some(result) = reply {
                ensure!(
                    saved.digest()? == result.digest()?,
                    "different result already received"
                );
            }
            return Ok(done(saved.failed));
        }
        let Some(result) = reply else {
            return Ok(json!({"ticket":id, "status":"claimed"}));
        };
        let mut size = result.result.len();
        for (kind, required, evidence) in [
            ("browser", job.browser, result.browser_evidence.as_deref()),
            (
                "computer",
                job.computer,
                result.computer_evidence.as_deref(),
            ),
        ] {
            let text = evidence.unwrap_or_default();
            ensure!(
                result.failed || !required || !text.trim().is_empty(),
                "{kind}_evidence required. Set failed=true if not tested"
            );
            ensure!(
                text.len() <= 16384 && !text.contains(token),
                "invalid {kind}_evidence"
            );
            size += text.len();
        }
        ensure!(
            !result.result.trim().is_empty() && size <= 1024 * 1024 - 128,
            "non-empty result and bounded evidence required"
        );
        ensure!(
            !result.result.contains(token),
            "remove the receipt from the result"
        );
        save_json(&self.path(id, "reply"), &result, true)?;
        job.completed = true;
        save_json(&self.path(id, "job"), &job, true)?;
        Ok(done(result.failed))
    }
}
