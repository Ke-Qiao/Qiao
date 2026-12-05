//! Task-level Write Scope (`expected_write_paths` / `allowed_write_paths`)
//! validation, violation retention, and operator `expand-scope` approval (RFC v1.2, C12).
//!
//! Stored lazily in `qiao_write_scopes` so legacy `run.sqlite` (user_version = 5)
//! databases stay untouched until write scopes are declared.
use crate::{
    Inbox,
    contracts::TaskRole,
    export::Glob,
    frozen_git,
    inbox::has_table,
    pipeline::Project,
};
use anyhow::{Context, Result, bail, ensure};
use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskWriteScope {
    pub task_id: i64,
    pub expected_paths: Vec<String>,
    pub allowed_paths: Vec<String>,
    pub expanded_paths: Vec<String>,
    pub violation_paths: Vec<String>,
    pub pending_attempt: Option<u32>,
    pub pending_base: Option<String>,
    pub pending_commit: Option<String>,
    pub pending_worktree: Option<PathBuf>,
    pub pending_summary: Option<String>,
}

fn ensure_table(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS qiao_write_scopes(
            task_id INTEGER PRIMARY KEY REFERENCES inbox_tasks(id) ON DELETE CASCADE,
            expected_paths_json TEXT NOT NULL DEFAULT '[]',
            allowed_paths_json TEXT NOT NULL DEFAULT '[]',
            expanded_paths_json TEXT NOT NULL DEFAULT '[]',
            violation_paths_json TEXT,
            pending_attempt INTEGER,
            pending_base TEXT,
            pending_commit TEXT,
            pending_worktree TEXT,
            pending_summary TEXT
        ) WITHOUT ROWID;",
    )?;
    Ok(())
}

pub fn validate_scope_globs(paths: &[String], field: &str) -> Result<()> {
    for raw in paths {
        let trimmed = raw.trim();
        ensure!(!trimmed.is_empty(), "{field} cannot contain an empty path");
        ensure!(
            !trimmed.starts_with('/') && !trimmed.contains('\0'),
            "{field} must be repo-relative without NUL bytes: {raw:?}"
        );
        ensure!(
            !trimmed.split('/').any(|seg| seg == ".."),
            "{field} cannot traverse parent directories: {raw:?}"
        );
        let normalized = trimmed.strip_suffix('/').unwrap_or(trimmed);
        Glob::parse(normalized.to_owned())
            .with_context(|| format!("invalid {field} pattern {raw:?}"))?;
    }
    Ok(())
}

pub(crate) fn validate_node_scopes(
    expected: &[String],
    allowed: &[String],
    role: TaskRole,
) -> Result<()> {
    if !expected.is_empty() || !allowed.is_empty() {
        ensure!(
            role == TaskRole::Code,
            "only coding nodes accept expected_write_paths or allowed_write_paths"
        );
        validate_scope_globs(expected, "expected_write_paths")?;
        validate_scope_globs(allowed, "allowed_write_paths")?;
    }
    Ok(())
}

pub fn path_matches_scope_pattern(path: &str, rule: &str) -> Result<bool> {
    let rule = rule.trim();
    if rule.is_empty() {
        return Ok(false);
    }
    if rule == path {
        return Ok(true);
    }
    if let Some(dir) = rule.strip_suffix('/')
        && (path == dir || path.starts_with(&format!("{dir}/")))
    {
        return Ok(true);
    }
    if let Some(dir) = rule.strip_suffix("/**")
        && (path == dir || path.starts_with(&format!("{dir}/")))
    {
        return Ok(true);
    }
    let parts: Vec<&str> = path.split('/').collect();
    let glob = Glob::parse(rule.strip_suffix('/').unwrap_or(rule).to_owned())?;
    Ok(glob.matches_rooted(&parts))
}

pub fn path_matches_any_scope(path: &str, patterns: &[String]) -> Result<bool> {
    for rule in patterns {
        if path_matches_scope_pattern(path, rule)? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) fn store_in_tx(
    tx: &Transaction<'_>,
    task_id: i64,
    expected: &[String],
    allowed: &[String],
) -> Result<()> {
    if expected.is_empty() && allowed.is_empty() {
        return Ok(());
    }
    ensure_table(tx)?;
    tx.execute(
        "INSERT INTO qiao_write_scopes(task_id, expected_paths_json, allowed_paths_json)
         VALUES(?1, ?2, ?3)
         ON CONFLICT(task_id) DO UPDATE SET
            expected_paths_json=excluded.expected_paths_json,
            allowed_paths_json=excluded.allowed_paths_json",
        params![
            task_id,
            serde_json::to_string(expected)?,
            serde_json::to_string(allowed)?
        ],
    )?;
    Ok(())
}

fn parse_scope_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Result<TaskWriteScope>> {
    let task_id: i64 = r.get(0)?;
    let expected_raw: String = r.get(1)?;
    let allowed_raw: String = r.get(2)?;
    let expanded_raw: String = r.get(3)?;
    let violation_raw: Option<String> = r.get(4)?;
    let pending_attempt: Option<u32> = r.get(5)?;
    let pending_base: Option<String> = r.get(6)?;
    let pending_commit: Option<String> = r.get(7)?;
    let pending_worktree: Option<String> = r.get(8)?;
    let pending_summary: Option<String> = r.get(9)?;
    Ok((|| {
        Ok(TaskWriteScope {
            task_id,
            expected_paths: serde_json::from_str(&expected_raw)?,
            allowed_paths: serde_json::from_str(&allowed_raw)?,
            expanded_paths: serde_json::from_str(&expanded_raw)?,
            violation_paths: match violation_raw {
                Some(raw) => serde_json::from_str(&raw)?,
                None => Vec::new(),
            },
            pending_attempt,
            pending_base,
            pending_commit,
            pending_worktree: pending_worktree.map(PathBuf::from),
            pending_summary,
        })
    })())
}

impl Inbox {
    pub fn task_write_scope(&self, task_id: i64) -> Result<Option<TaskWriteScope>> {
        if !has_table(&self.conn, "qiao_write_scopes")? {
            return Ok(None);
        }
        self.conn
            .query_row(
                "SELECT task_id, expected_paths_json, allowed_paths_json, expanded_paths_json,
                        violation_paths_json, pending_attempt, pending_base, pending_commit,
                        pending_worktree, pending_summary
                 FROM qiao_write_scopes WHERE task_id=?1",
                [task_id],
                parse_scope_row,
            )
            .optional()?
            .transpose()
    }

    pub fn all_write_scopes(&self) -> Result<Vec<TaskWriteScope>> {
        if !has_table(&self.conn, "qiao_write_scopes")? {
            return Ok(Vec::new());
        }
        let mut stmt = self.conn.prepare(
            "SELECT task_id, expected_paths_json, allowed_paths_json, expanded_paths_json,
                    violation_paths_json, pending_attempt, pending_base, pending_commit,
                    pending_worktree, pending_summary
             FROM qiao_write_scopes ORDER BY task_id ASC",
        )?;
        let mut out = Vec::new();
        for row in stmt.query_map([], parse_scope_row)? {
            out.push(row??);
        }
        Ok(out)
    }

    /// Enforce `allowed_write_paths` after a coding worker captures a Git commit (C12).
    /// On violation, records the exact captured commit & retained worktree so operator
    /// `qiao coord expand-scope` can directly approve and complete the task without re-running coding.
    pub fn verify_write_scope(
        &self,
        task_id: i64,
        token: &str,
        project: &Project,
        base: &str,
        commit: &str,
        worktree: &Path,
        summary: &str,
    ) -> Result<()> {
        let Some(scope) = self.task_write_scope(task_id)? else {
            return Ok(());
        };
        if scope.allowed_paths.is_empty() {
            return Ok(());
        }
        let attempt = self.claimed_attempt_number(task_id, token)?;
        let original = crate::operator_steering::handoff_input(&self.conn, task_id, attempt)?;
        let comparison = original.as_deref().unwrap_or(base);
        let changes = frozen_git::changed_tree_paths(&project.root, comparison, commit)?;

        let mut permitted = scope.allowed_paths.clone();
        permitted.extend(scope.expanded_paths.iter().cloned());

        let mut violations = BTreeSet::new();
        for (_, path) in changes {
            if !path_matches_any_scope(&path, &permitted)? {
                violations.insert(path);
            }
        }
        if violations.is_empty() {
            return Ok(());
        }
        let violation_vec: Vec<String> = violations.into_iter().collect();
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        ensure_table(&tx)?;
        tx.execute(
            "UPDATE qiao_write_scopes
             SET violation_paths_json=?2, pending_attempt=?3, pending_base=?4,
                 pending_commit=?5, pending_worktree=?6, pending_summary=?7
             WHERE task_id=?1",
            params![
                task_id,
                serde_json::to_string(&violation_vec)?,
                attempt,
                comparison,
                commit,
                worktree.to_string_lossy().as_ref(),
                summary
            ],
        )?;
        tx.commit()?;
        bail!(
            "write_scope_violation: {} (worktree retained at {}; run `qiao coord expand-scope` to approve without re-running)",
            serde_json::to_string(&violation_vec)?,
            worktree.display()
        );
    }

    /// Operator approves expanding `allowed_write_paths` for a coding task blocked by
    /// `write_scope_violation`, promoting its retained captured commit directly to `completed` (C12).
    pub fn approve_expanded_scope(
        &self,
        task_id: i64,
        additional_paths: &[String],
        allow_all_violations: bool,
    ) -> Result<(TaskWriteScope, String)> {
        validate_scope_globs(additional_paths, "expand_scope paths")?;
        let project = self
            .project()?
            .context("expand-scope requires a Git-bound run")?;
        let task = self.get(task_id)?;
        ensure!(
            task.status == "failed",
            "task #{task_id} is not failed on a write scope violation (status={})",
            task.status
        );
        let scope = self
            .task_write_scope(task_id)?
            .with_context(|| format!("task #{task_id} has no write scope record"))?;
        ensure!(
            !scope.violation_paths.is_empty(),
            "task #{task_id} has no pending write scope violation"
        );
        let pending_attempt = scope
            .pending_attempt
            .context("missing pending attempt for write scope expansion")?;
        let current_attempt = self.attempt_number(task_id)?;
        ensure!(
            pending_attempt == current_attempt,
            "write scope violation belongs to stale attempt {pending_attempt} (current is {current_attempt})"
        );
        let pending_base = scope
            .pending_base
            .clone()
            .context("missing pending base commit")?;
        let pending_commit = scope
            .pending_commit
            .clone()
            .context("missing pending captured commit")?;
        let _pending_worktree = scope
            .pending_worktree
            .clone()
            .context("missing retained worktree path")?;
        let pending_summary = scope
            .pending_summary
            .clone()
            .context("missing pending captured change JSON")?;

        // Verify the captured commit still exists and descends from the base.
        ensure!(
            frozen_git::ancestor(&project.root, &pending_base, &pending_commit)?,
            "captured commit {pending_commit} no longer descends from {pending_base}"
        );

        let mut expanded_set: BTreeSet<String> = scope.expanded_paths.iter().cloned().collect();
        for p in additional_paths {
            expanded_set.insert(p.trim().to_owned());
        }
        if allow_all_violations {
            for v in &scope.violation_paths {
                expanded_set.insert(v.clone());
            }
        }
        let new_expanded: Vec<String> = expanded_set.into_iter().collect();
        let mut effective = scope.allowed_paths.clone();
        effective.extend(new_expanded.iter().cloned());

        let mut remaining = Vec::new();
        for v in &scope.violation_paths {
            if !path_matches_any_scope(v, &effective)? {
                remaining.push(v.clone());
            }
        }
        ensure!(
            remaining.is_empty(),
            "expanded scope still does not cover violated path(s): {}",
            serde_json::to_string(&remaining)?
        );

        let gated = self.contract_gate(task_id)?.is_some();
        let result_json = pending_summary;

        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        if gated {
            crate::contract_gate::publish(&tx, task_id, &pending_commit, Some(&pending_base))?;
        }
        let changed = tx.execute(
            "UPDATE inbox_tasks SET status='completed', result=?2, token=NULL
             WHERE id=?1 AND status='failed'",
            params![task_id, result_json],
        )?;
        ensure!(changed == 1, "task #{task_id} status changed concurrently");
        crate::retry::refresh_blocked(&tx, task_id)?;
        tx.execute(
            "UPDATE qiao_write_scopes
             SET expanded_paths_json=?2, violation_paths_json=NULL,
                 pending_attempt=NULL, pending_base=NULL, pending_commit=NULL,
                 pending_worktree=NULL, pending_summary=NULL
             WHERE task_id=?1",
            params![task_id, serde_json::to_string(&new_expanded)?],
        )?;
        tx.execute(
            "INSERT INTO qiao_events(task_id, kind, status) VALUES(?1, 'scope_expanded', 'completed')",
            [task_id],
        )?;
        tx.commit()?;

        let updated = self
            .task_write_scope(task_id)?
            .context("updated write scope disappeared")?;
        Ok((updated, pending_commit))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_glob_matching_covers_exact_dir_and_recursive_globs() -> Result<()> {
        let patterns = vec![
            "crates/core/src/**".to_owned(),
            "docs/".to_owned(),
            "Cargo.toml".to_owned(),
        ];
        assert!(path_matches_any_scope("crates/core/src/lib.rs", &patterns)?);
        assert!(path_matches_any_scope(
            "crates/core/src/export/policy.rs",
            &patterns
        )?);
        assert!(path_matches_any_scope("docs/rfc.md", &patterns)?);
        assert!(path_matches_any_scope("Cargo.toml", &patterns)?);
        assert!(!path_matches_any_scope("crates/cli/src/main.rs", &patterns)?);
        assert!(validate_scope_globs(&["../escape".into()], "allowed").is_err());
        assert!(validate_scope_globs(&["/abs/path".into()], "allowed").is_err());
        Ok(())
    }
}
