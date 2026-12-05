//! A bounded session handoff. Only the scrubbed copy enters a run.
use crate::{Inbox, export::ExportPolicy, inbox::has_table};
use anyhow::{Result, ensure};
use rusqlite::{OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};

pub const MAX_CAPSULE_BYTES: usize = 64 * 1024;
pub const MAX_PLAYBOOK_BYTES: usize = 32 * 1024;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ContextCapsule {
    pub source_agent: String,
    pub source_session_id: String,
    pub source_title: String,
    pub distilled_summary: String,
    #[serde(default)]
    pub decisions: Vec<String>,
    #[serde(default)]
    pub constraints: Vec<String>,
    #[serde(default)]
    pub referenced_files: Vec<String>,
    #[serde(default)]
    pub open_questions: Vec<String>,
}

impl ContextCapsule {
    pub(crate) fn check_size(&self) -> Result<()> {
        ensure!(
            serde_json::to_vec(self)?.len() <= MAX_CAPSULE_BYTES,
            "context capsule exceeds 64 KiB"
        );
        Ok(())
    }

    pub(crate) fn scrubbed(&self, policy: &ExportPolicy) -> Result<Self> {
        self.check_size()?;
        let clean = |s: &str| policy.scrub(s).sanitized_text;
        let list = |items: &[String]| items.iter().map(|s| clean(s)).collect();
        let capsule = Self {
            source_agent: clean(&self.source_agent),
            source_session_id: clean(&self.source_session_id),
            source_title: clean(&self.source_title),
            distilled_summary: clean(&self.distilled_summary),
            decisions: list(&self.decisions),
            constraints: list(&self.constraints),
            referenced_files: list(&self.referenced_files),
            open_questions: list(&self.open_questions),
        };
        capsule.check_size()?;
        Ok(capsule)
    }

    pub(crate) fn prompt(&self) -> String {
        let mut text = format!(
            "\n\nContext Capsule\n{}\nSource: {} / {}\n{}",
            self.source_title, self.source_agent, self.source_session_id, self.distilled_summary
        );
        for (label, items) in [
            ("Decisions", &self.decisions),
            ("Constraints", &self.constraints),
            ("Referenced files", &self.referenced_files),
            ("Open questions", &self.open_questions),
        ] {
            if !items.is_empty() {
                text.push_str(&format!("\n{label}\n- {}", items.join("\n- ")));
            }
        }
        text
    }

    pub(crate) fn store(&self, tx: &Transaction<'_>) -> Result<()> {
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS qiao_context_capsules(
            singleton INTEGER PRIMARY KEY CHECK(singleton=1), body TEXT NOT NULL)",
        )?;
        tx.execute(
            "INSERT INTO qiao_context_capsules VALUES(1,?1)",
            [serde_json::to_string(self)?],
        )?;
        Ok(())
    }
}

impl Inbox {
    pub fn hard_constraints(&self) -> Result<Vec<String>> {
        if !has_table(&self.conn, "qiao_guidance")? {
            return Ok(Vec::new());
        }
        let mut stmt = self.conn.prepare("SELECT content FROM qiao_guidance g WHERE effect_mode='hard_constraint'
            AND NOT EXISTS(SELECT 1 FROM qiao_guidance n WHERE n.supersedes_id=g.guidance_id) ORDER BY guidance_id")?;
        Ok(stmt
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn context_capsule(&self) -> Result<Option<ContextCapsule>> {
        if !has_table(&self.conn, "qiao_context_capsules")? {
            return Ok(None);
        }
        let raw: Option<String> = self
            .conn
            .query_row(
                "SELECT body FROM qiao_context_capsules WHERE singleton=1",
                [],
                |r| r.get(0),
            )
            .optional()?;
        raw.map(|s| serde_json::from_str::<ContextCapsule>(&s)?.scrubbed(&self.sharing_policy()?))
            .transpose()
    }
}

impl crate::pipeline::Pipeline {
    /// Save the reopenable template and the capsule in the submission transaction.
    /// The returned request also travels to dynamically dispatched workers.
    pub(crate) fn store_submission_context(
        &self,
        tx: &Transaction<'_>,
        request: &str,
        project_bound: bool,
    ) -> Result<(String, String)> {
        let policy = ExportPolicy::for_sharing(None)?;
        let mut handoff = String::new();
        let template = if let Some(capsule) = &self.context_capsule {
            let clean = capsule.scrubbed(&policy)?;
            clean.store(tx)?;
            handoff = clean.prompt();
            let mut template = serde_json::to_value(self)?;
            template["context_capsule"] = serde_json::to_value(clean)?;
            serde_json::to_string(&template)?
        } else {
            serde_json::to_string(self)?
        };
        tx.execute(
            "INSERT INTO qiao_pipeline_template(body) VALUES (?1)",
            [template],
        )?;
        let mut request = request.to_owned();
        if project_bound
            && !self.disable_playbook
            && let Some(book) = &self.project_playbook
        {
            ensure!(
                book.len() <= MAX_PLAYBOOK_BYTES,
                "project playbook exceeds 32 KiB"
            );
            let clean = policy.scrub(book).sanitized_text;
            ensure!(
                clean.len() <= MAX_PLAYBOOK_BYTES,
                "scrubbed playbook exceeds 32 KiB"
            );
            if !clean.trim().is_empty() {
                request.push_str("\n\nProject Playbook\n");
                request.push_str(clean.trim());
            }
        }
        if project_bound
            && let Some(coord_ctx) = &self.coordination_context
        {
            const MAX_COORD_CTX_BYTES: usize = 16 * 1024;
            let clean = policy.scrub(coord_ctx).sanitized_text;
            let trimmed = clean.trim();
            if !trimmed.is_empty() {
                let mut bounded = trimmed.to_owned();
                if bounded.len() > MAX_COORD_CTX_BYTES {
                    let cut = bounded.floor_char_boundary(MAX_COORD_CTX_BYTES);
                    bounded.truncate(cut);
                }
                handoff.push_str("\n\nProject Coordination Context\n");
                handoff.push_str(&bounded);
            }
        }
        Ok((request, handoff))
    }

    pub fn set_handoff(
        &mut self,
        capsule: Option<ContextCapsule>,
        disable_playbook: bool,
    ) -> Result<()> {
        if let Some(capsule) = capsule {
            ensure!(
                self.context_capsule.is_none(),
                "provide one context capsule per pipeline"
            );
            self.context_capsule = Some(capsule);
        }
        self.disable_playbook |= disable_playbook;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt};

    #[test]
    fn legacy_read_only_database_needs_no_capsule_policy_or_guidance_tables() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("legacy.db");
        let conn = rusqlite::Connection::open(&path)?;
        conn.execute_batch("CREATE TABLE inbox_tasks(id INTEGER PRIMARY KEY,agent TEXT,instruction TEXT,status TEXT,token TEXT,result TEXT);
            CREATE TABLE qiao_deps(child_id INTEGER,parent_id INTEGER);
            INSERT INTO inbox_tasks VALUES(1,'worker','legacy','completed',NULL,'done')")?;
        drop(conn);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
        let before = fs::read(&path)?;
        let db = Inbox::open_read_only(&path)?;
        assert!(db.context_capsule()?.is_none());
        assert!(db.hard_constraints()?.is_empty());
        assert!(db.attempt_observations()?.is_empty());
        assert!(
            db.sharing_policy()?
                .scrub("Bearer private-fixture")
                .redacted
        );
        assert_eq!(fs::read(path)?, before);
        Ok(())
    }
}
