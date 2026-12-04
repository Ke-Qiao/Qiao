//! Contract evidence is scoped to a task, attempt and immutable Git object.
use crate::{
    Inbox,
    contracts::TaskRole,
    export::Glob,
    frozen_git,
    inbox::has_table,
    operator_steering::OperatorAttempt,
    pipeline::{CheckCommand, Node, Project},
};
use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::Serialize;
use std::collections::BTreeSet;
use std::path::Path;

fn configured(node: &Node) -> bool {
    node.lock_created_paths
        || !node.contract_lock_paths.is_empty()
        || node.verify_red_check.is_some()
}

fn pattern(rule: &str) -> Result<Glob> {
    Glob::parse(rule.strip_suffix('/').unwrap_or(rule).to_owned())
        .with_context(|| format!("invalid contract lock path {rule:?}"))
}

pub(crate) fn validate_node(node: &Node, role: TaskRole) -> Result<()> {
    if configured(node) {
        ensure!(
            role == TaskRole::Code,
            "only coding nodes accept contract gates"
        );
        for rule in &node.contract_lock_paths {
            pattern(rule)?;
        }
        if let Some(argv) = &node.verify_red_check {
            CheckCommand::Argv(argv.clone())
                .validate()
                .context("verify_red_check")?;
        }
    }
    Ok(())
}

#[derive(Serialize)]
pub struct ContractLock {
    pub contract_task_id: i64,
    pub attempt: u32,
    pub commit_oid: String,
    pub locked_paths: Vec<String>,
    pub red_verified: bool,
    pub red_exit_code: Option<i32>,
    pub active: bool,
}

#[derive(Serialize)]
pub struct Violation {
    task_id: i64,
    attempt: u32,
    commit_oid: String,
    contract_task_id: i64,
    contract_attempt: u32,
    paths: Vec<String>,
}

#[derive(Default, Serialize)]
pub struct ContractLocks {
    pub locks: Vec<ContractLock>,
    pub violations: Vec<Violation>,
}

struct Ancestor {
    commit: String,
    id: i64,
    attempt: u32,
    patterns: Vec<Glob>,
    literals: BTreeSet<String>,
}

pub struct ContractGate {
    patterns: Vec<String>,
    lock_created: bool,
    red: Option<Vec<String>>,
    ancestors: Vec<Ancestor>,
}

impl Inbox {
    /// Only the completed, current attempt of each transitive ancestor is binding.
    pub fn contract_gate(&self, id: i64) -> Result<Option<ContractGate>> {
        let Some(template) = self.pipeline_template()? else {
            return Ok(None);
        };
        if !template.nodes.iter().any(configured)
            || self.task_contract(id)?.required_role != TaskRole::Code
        {
            return Ok(None);
        }
        let node = self.task_template_node(&template, id)?;
        let own = node.filter(|n| configured(n));
        let ancestors = self.ancestor_contracts(id)?;
        if own.is_none() && ancestors.is_empty() {
            return Ok(None);
        }
        Ok(Some(ContractGate {
            patterns: own
                .map(|n| n.contract_lock_paths.clone())
                .unwrap_or_default(),
            lock_created: own.is_some_and(|n| n.lock_created_paths),
            red: own.and_then(|n| n.verify_red_check.clone()),
            ancestors,
        }))
    }

    fn ancestor_contracts(&self, id: i64) -> Result<Vec<Ancestor>> {
        let mut ancestors = Vec::new();
        if has_table(&self.conn, "qiao_contract_locks")? {
            let mut stmt = self.conn.prepare(
                "WITH RECURSIVE upstream(id) AS (
                SELECT parent_id FROM qiao_deps WHERE child_id=?1 UNION
                SELECT d.parent_id FROM qiao_deps d JOIN upstream u ON d.child_id=u.id)
                SELECT l.contract_task_id,l.attempt,l.patterns_json,l.literal_paths_json,l.commit_oid
                FROM upstream u JOIN qiao_contract_locks l ON l.contract_task_id=u.id
                JOIN inbox_tasks t ON t.id=u.id WHERE t.status='completed' AND l.published=1
                AND l.attempt=(SELECT count(*)+1 FROM qiao_attempts WHERE task_id=u.id)
                ORDER BY u.id",
            )?;
            let rows = stmt.query_map([id], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get(4)?,
                ))
            })?;
            for row in rows {
                let (id, attempt, patterns, literals, commit) = row?;
                ancestors.push(Ancestor {
                    commit,
                    id,
                    attempt,
                    patterns: serde_json::from_str::<Vec<String>>(&patterns)?
                        .iter()
                        .map(|rule| pattern(rule))
                        .collect::<Result<_>>()?,
                    literals: serde_json::from_str(&literals)?,
                });
            }
        }
        Ok(ancestors)
    }

    /// Check the files the resolver changed against each contract already present
    /// in this two-parent merge. Other parallel inputs keep their own capture rules.
    pub fn guard_resolution(
        &self,
        id: i64,
        token: &str,
        root: &Path,
        commit: &str,
        edited: impl FnOnce() -> Result<BTreeSet<String>>,
    ) -> Result<()> {
        let ancestors = self.ancestor_contracts(id)?;
        if ancestors.is_empty() {
            return Ok(());
        }
        let edited = edited()?;
        let mut violations = Vec::new();
        for lock in &ancestors {
            if !frozen_git::ancestor(root, &lock.commit, commit)? {
                continue;
            }
            let changes = frozen_git::changed_paths(root, &lock.commit, commit)?;
            let paths = lock.matching(
                changes
                    .iter()
                    .map(|(_, name)| name)
                    .filter(|name| edited.contains(*name)),
            );
            if !paths.is_empty() {
                violations.push((lock, paths));
            }
        }
        reject_violations(
            self,
            id,
            || self.claimed_attempt_number(id, token),
            commit,
            violations,
        )
    }

    pub fn contract_locks(&self) -> Result<ContractLocks> {
        let tx = self.conn.unchecked_transaction()?;
        let mut report = ContractLocks::default();
        if has_table(&tx, "qiao_contract_locks")? {
            let mut stmt = tx.prepare(
                "SELECT l.contract_task_id,l.attempt,l.commit_oid,l.locked_paths_json,
                l.red_verified,l.red_exit_code,l.published AND t.status='completed' AND
                l.attempt=(SELECT count(*)+1 FROM qiao_attempts WHERE task_id=t.id)
                FROM qiao_contract_locks l JOIN inbox_tasks t ON t.id=l.contract_task_id
                ORDER BY l.contract_task_id,l.attempt",
            )?;
            let mut rows = stmt.query([])?;
            while let Some(r) = rows.next()? {
                report.locks.push(ContractLock {
                    contract_task_id: r.get(0)?,
                    attempt: r.get(1)?,
                    commit_oid: r.get(2)?,
                    locked_paths: serde_json::from_str(&r.get::<_, String>(3)?)?,
                    red_verified: r.get(4)?,
                    red_exit_code: r.get(5)?,
                    active: r.get(6)?,
                });
            }
        }
        if has_table(&tx, "qiao_contract_violations")? {
            let mut stmt = tx.prepare(
                "SELECT task_id,attempt,commit_oid,contract_task_id,contract_attempt,paths_json
                FROM qiao_contract_violations ORDER BY task_id,attempt,contract_task_id,commit_oid",
            )?;
            let mut rows = stmt.query([])?;
            while let Some(r) = rows.next()? {
                report.violations.push(Violation {
                    task_id: r.get(0)?,
                    attempt: r.get(1)?,
                    commit_oid: r.get(2)?,
                    contract_task_id: r.get(3)?,
                    contract_attempt: r.get(4)?,
                    paths: serde_json::from_str(&r.get::<_, String>(5)?)?,
                });
            }
        }
        tx.commit()?;
        Ok(report)
    }
}

pub(crate) fn verified_capture(
    conn: &Connection,
    id: i64,
    commit: &str,
    base: Option<&str>,
) -> Result<bool> {
    Ok(has_table(conn,"qiao_contract_captures")? && conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM qiao_contract_captures WHERE task_id=?1 AND commit_oid=?2
            AND (?3 IS NULL OR base_commit=?3) AND attempt=(SELECT count(*)+1 FROM qiao_attempts WHERE task_id=?1))",
            params![id,commit,base], |r| r.get::<_,bool>(0))?)
}

/// The service submission API also accepts Git objects with no CLI worker process.
/// Spawn argv directly so missing executables and signals cannot count as Red.
pub(crate) fn service_red_exit(
    tree: &Path,
    argv: &[String],
    cancel: impl Fn() -> Result<bool>,
) -> Result<i32> {
    use std::{
        os::unix::process::CommandExt,
        process::{Command, Stdio},
        time::{Duration, Instant},
    };
    ensure!(!cancel()?, "contract claim cancelled");
    let mut cmd = Command::new(&argv[0]);
    for (name, _) in std::env::vars_os() {
        if name.as_encoded_bytes().starts_with(b"GIT_") {
            cmd.env_remove(name);
        }
    }
    let mut child = cmd
        .args(&argv[1..])
        .current_dir(tree)
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("start Red check")?;
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        let live = cancel().and_then(|cancelled| {
            ensure!(!cancelled, "contract claim cancelled");
            ensure!(
                start.elapsed().as_secs()
                    < u64::from(crate::contracts::DEFAULT_INTEGRATOR_WALL_TIMEOUT_SECS),
                "Red check timed out"
            );
            Ok(())
        });
        if let Err(error) = live {
            // This unreaped direct child reserves its PID while we signal its group.
            let _ = Command::new("/bin/kill")
                .args(["-KILL", &format!("-{}", child.id())])
                .status();
            let _ = child.kill();
            child.wait()?;
            return Err(error);
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    status.code().context("Red check terminated by signal")
}

impl Ancestor {
    fn matching<'a>(&self, paths: impl Iterator<Item = &'a String>) -> Vec<String> {
        paths
            .filter(|name| {
                let parts: Vec<_> = name.split('/').collect();
                self.literals.contains(*name)
                    || self.patterns.iter().any(|p| p.matches_rooted(&parts))
            })
            .cloned()
            .collect()
    }
}

fn reject_violations(
    inbox: &Inbox,
    id: i64,
    current_attempt: impl Fn() -> Result<u32>,
    commit: &str,
    violations: Vec<(&Ancestor, Vec<String>)>,
) -> Result<()> {
    if !violations.is_empty() {
        let tx = Transaction::new_unchecked(&inbox.conn, TransactionBehavior::Immediate)?;
        let attempt = current_attempt()?;
        tx.execute_batch("CREATE TABLE IF NOT EXISTS qiao_contract_violations(
                task_id INTEGER NOT NULL,attempt INTEGER NOT NULL,commit_oid TEXT NOT NULL,
                contract_task_id INTEGER NOT NULL,contract_attempt INTEGER NOT NULL,paths_json TEXT NOT NULL,
                PRIMARY KEY(task_id,attempt,commit_oid,contract_task_id,contract_attempt)) WITHOUT ROWID")?;
        for (ancestor, paths) in &violations {
            tx.execute(
                "INSERT OR IGNORE INTO qiao_contract_violations VALUES(?1,?2,?3,?4,?5,?6)",
                params![
                    id,
                    attempt,
                    commit,
                    ancestor.id,
                    ancestor.attempt,
                    serde_json::to_string(&paths)?
                ],
            )?;
        }
        tx.commit()?;
        let all: BTreeSet<_> = violations.iter().flat_map(|(_, paths)| paths).collect();
        bail!("contract_path_violation: {}", serde_json::to_string(&all)?);
    }
    Ok(())
}

impl ContractGate {
    /// The host supplies the actual starting HEAD. Run the operator's argv in a
    /// new checkout. No Git or child process runs inside a SQLite write transaction.
    pub fn verify(
        self,
        inbox: &Inbox,
        id: i64,
        token: &str,
        base: &str,
        commit: &str,
        run_red: impl FnOnce(&Path, &[String]) -> Result<i32>,
    ) -> Result<()> {
        let project = inbox
            .project()?
            .context("contract gate needs a pinned project")?;
        ensure!(
            frozen_git::ancestor(project.git_root()?, base, commit)?,
            "candidate does not descend from its starting commit"
        );
        self.verify_candidate(
            inbox,
            id,
            &project,
            base,
            commit,
            || inbox.claimed_attempt_number(id, token),
            run_red,
        )
    }

    pub(crate) fn verify_operator(
        self,
        inbox: &Inbox,
        state: &OperatorAttempt,
        project: &Project,
        base: &str,
        commit: &str,
    ) -> Result<()> {
        ensure!(
            frozen_git::ancestor(project.git_root()?, &project.base, commit)?,
            "human candidate does not descend from the pinned project"
        );
        self.verify_candidate(
            inbox,
            state.task_id,
            project,
            base,
            commit,
            || {
                state.ensure_current(&inbox.conn)?;
                Ok(state.attempt)
            },
            |tree, argv| {
                service_red_exit(tree, argv, || {
                    state.ensure_current(&inbox.conn)?;
                    Ok(false)
                })
            },
        )
    }

    fn verify_candidate(
        self,
        inbox: &Inbox,
        id: i64,
        project: &Project,
        base: &str,
        commit: &str,
        current_attempt: impl Fn() -> Result<u32>,
        run_red: impl FnOnce(&Path, &[String]) -> Result<i32>,
    ) -> Result<()> {
        let original =
            crate::operator_steering::handoff_input(&inbox.conn, id, current_attempt()?)?;
        let comparison = original.as_deref().unwrap_or(base);
        let changes = frozen_git::changed_tree_paths(project.git_root()?, comparison, commit)?;
        let violations = self
            .ancestors
            .iter()
            .filter_map(|lock| {
                let paths = lock.matching(changes.iter().map(|(_, name)| name));
                (!paths.is_empty()).then_some((lock, paths))
            })
            .collect();
        reject_violations(inbox, id, &current_attempt, commit, violations)?;
        let exit = self
            .red
            .as_deref()
            .map(|argv| {
                frozen_git::check_worktree(project.git_root()?, commit, |tree| run_red(tree, argv))
            })
            .transpose()?;
        // A revision starts from the last completed contract. Its unchanged files
        // still belong to that node, including names with literal '*' or '?'.
        let mut literals = BTreeSet::<String>::new();
        if self.lock_created {
            if has_table(&inbox.conn, "qiao_contract_locks")? {
                let prior: Option<(String,String)> = inbox.conn.query_row("SELECT commit_oid,literal_paths_json
                    FROM qiao_contract_locks WHERE contract_task_id=?1 AND published=1 ORDER BY attempt DESC LIMIT 1",
                    [id], |r| Ok((r.get(0)?,r.get(1)?))).optional()?;
                if let Some((oid, paths)) = prior
                    && frozen_git::ancestor(project.git_root()?, &oid, base)?
                {
                    literals = serde_json::from_str(&paths)?;
                }
            }
            for (present, name) in changes {
                if present {
                    literals.insert(name);
                } else {
                    literals.remove(&name);
                }
            }
        }
        let tx = Transaction::new_unchecked(&inbox.conn, TransactionBehavior::Immediate)?;
        let attempt = current_attempt()?;
        if self.lock_created || !self.patterns.is_empty() || self.red.is_some() {
            let locked: BTreeSet<_> = self.patterns.iter().chain(literals.iter()).collect();
            tx.execute_batch("CREATE TABLE IF NOT EXISTS qiao_contract_locks(
                contract_task_id INTEGER NOT NULL REFERENCES inbox_tasks(id),attempt INTEGER NOT NULL,
                commit_oid TEXT NOT NULL,locked_paths_json TEXT NOT NULL,red_verified INTEGER NOT NULL,
                red_exit_code INTEGER,patterns_json TEXT NOT NULL,literal_paths_json TEXT NOT NULL,
                published INTEGER NOT NULL DEFAULT 0,PRIMARY KEY(contract_task_id,attempt)) WITHOUT ROWID")?;
            tx.execute(
                "INSERT INTO qiao_contract_locks VALUES(?1,?2,?3,?4,?5,?6,?7,?8,0)
                ON CONFLICT(contract_task_id,attempt) DO UPDATE SET commit_oid=excluded.commit_oid,
                locked_paths_json=excluded.locked_paths_json,red_verified=excluded.red_verified,
                red_exit_code=excluded.red_exit_code,patterns_json=excluded.patterns_json,
                literal_paths_json=excluded.literal_paths_json WHERE published=0",
                params![
                    id,
                    attempt,
                    commit,
                    serde_json::to_string(&locked)?,
                    exit.is_some_and(|n| n != 0),
                    exit,
                    serde_json::to_string(&self.patterns)?,
                    serde_json::to_string(&literals)?
                ],
            )?;
        }
        if exit != Some(0) {
            tx.execute_batch(
                "CREATE TABLE IF NOT EXISTS qiao_contract_captures(
                task_id INTEGER NOT NULL,attempt INTEGER NOT NULL,base_commit TEXT NOT NULL,
                commit_oid TEXT NOT NULL,PRIMARY KEY(task_id,attempt)) WITHOUT ROWID",
            )?;
            tx.execute("INSERT INTO qiao_contract_captures VALUES(?1,?2,?3,?4)
                ON CONFLICT(task_id,attempt) DO UPDATE SET base_commit=excluded.base_commit,commit_oid=excluded.commit_oid",
                params![id,attempt,base,commit])?;
        } else if has_table(&tx, "qiao_contract_captures")? {
            tx.execute(
                "DELETE FROM qiao_contract_captures WHERE task_id=?1 AND attempt=?2",
                params![id, attempt],
            )?;
        }
        tx.commit()?;
        ensure!(
            exit != Some(0),
            "contract_red_check_unexpectedly_passed: command exited 0 on {commit}"
        );
        Ok(())
    }
}

/// Activate locks and publish their event atomically with task completion. A repeated
/// delivery of the same receipt cannot produce a second event.
pub(crate) fn publish(
    tx: &Transaction<'_>,
    id: i64,
    commit: &str,
    base: Option<&str>,
) -> Result<()> {
    ensure!(
        verified_capture(tx, id, commit, base)?,
        "candidate requires verified contract capture"
    );
    if has_table(tx,"qiao_contract_locks")? && tx.execute("UPDATE qiao_contract_locks SET published=1
        WHERE contract_task_id=?1 AND attempt=(SELECT count(*)+1 FROM qiao_attempts WHERE task_id=?1)
        AND published=0 AND (red_exit_code IS NULL OR red_verified=1) AND commit_oid=?2",params![id,commit])? == 1 {
        tx.execute("INSERT INTO qiao_events(task_id,kind,status) VALUES(?1,'contract_locked','completed')",[id])?;
    }
    Ok(())
}
