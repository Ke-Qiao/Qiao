use super::*;
use qiao_core::retry::MergeConflict;
use std::collections::BTreeSet;

fn unmerged(path: &Path) -> Result<Vec<String>> {
    git_bytes(
        path,
        &["diff", "--name-only", "--diff-filter=U", "-z", "--"],
    )?
    .split(|b| *b == 0)
    .filter(|entry| !entry.is_empty())
    .map(|entry| Ok(std::str::from_utf8(entry)?.to_owned()))
    .collect()
}

/// Keep Git's combined hunk ranges. Function names and file contents can themselves
/// contain credentials, including pieces of multiline secrets outside this excerpt.
fn hunk_summary(path: &Path, files: usize) -> String {
    let mut summary = format!("{files} unmerged path(s)");
    let Ok(mut child) = git_command(
        path,
        &[
            "diff",
            "--cc",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "-U0",
            "--",
        ],
    )
    .stdout(Stdio::piped())
    .stderr(Stdio::null())
    .spawn() else {
        return summary;
    };
    let mut bytes = Vec::new();
    let read = child
        .stdout
        .take()
        .unwrap()
        .take(16384)
        .read_to_end(&mut bytes);
    if read.is_err() || bytes.len() == 16384 {
        let _ = child.kill();
    }
    let _ = child.wait();
    let text = String::from_utf8_lossy(&bytes);
    for ranges in text
        .lines()
        .filter_map(|l| l.strip_prefix("@@@ ")?.split_once(" @@@").map(|p| p.0))
        .filter(|s| {
            s.len() <= 80
                && s.bytes()
                    .all(|b| b.is_ascii_digit() || b" +,-".contains(&b))
        })
        .take(8)
    {
        summary.push_str(&format!("\n@@@ {ranges} @@@"));
    }
    qiao_protocol::redaction::scrub_diagnostic(&summary)
}

pub(super) fn diagnose(path: &Path, incoming: &str) -> Result<Option<MergeConflict>> {
    let files = unmerged(path)?;
    if files.is_empty() {
        return Ok(None);
    }
    let ours = git(path, &["rev-parse", "--verify", "HEAD^{commit}"])?;
    let theirs = git(path, &["rev-parse", "--verify", "MERGE_HEAD^{commit}"])?;
    ensure!(
        theirs == incoming,
        "merge head differs from the requested parent"
    );
    let merge_bases = git(path, &["merge-base", "--all", &ours, &theirs])?
        .lines()
        .map(str::to_owned)
        .collect();
    Ok(Some(MergeConflict {
        worktree: path.to_owned(),
        parent_commits: [ours, theirs],
        merge_bases,
        summary: hunk_summary(path, files.len()),
        conflicted_files: files,
    }))
}

fn owned_tree(source: &Project, db: &Path, task: i64, path: &Path) -> Result<()> {
    cleanup_tree(source, db, task, path, true)?.context("retained worktree no longer exists")?;
    ensure!(path.is_dir(), "retained worktree no longer exists");
    Ok(())
}

pub(crate) fn resolved_commit(
    source: &Project,
    db: &Path,
    task: i64,
    conflict: &MergeConflict,
) -> Result<String> {
    let path = &conflict.worktree;
    owned_tree(source, db, task, path)?;
    ensure!(
        unmerged(path)?.is_empty(),
        "the integration worktree still has unmerged paths"
    );
    ensure!(
        !admin(path)?.join("MERGE_HEAD").try_exists()?,
        "commit the resolved merge before continuing"
    );
    ensure!(
        inspect_worktree_status(path)?.tracked_or_staged.is_empty(),
        "integration worktree has tracked or staged changes"
    );
    let head = git(path, &["rev-parse", "--verify", "HEAD^{commit}"])?;
    let parents = git(path, &["show", "-s", "--format=%P", &head])?;
    ensure!(
        parents.split_whitespace().count() >= 2,
        "expected a resolved merge commit"
    );
    for parent in &conflict.parent_commits {
        check_ancestor(path, parent, &head)?;
    }
    ensure_no_markers(conflict, Some(&head))?;
    Ok(head)
}

// Use Git's own marker size and diff rules. Existing marker examples in either
// parent and ordinary whitespace diagnostics do not make a resolution invalid.
fn new_markers(conflict: &MergeConflict, head: Option<&str>, name: &str) -> Result<bool> {
    for parent in &conflict.parent_commits {
        let mut cmd = git_command(
            &conflict.worktree,
            &[
                "--literal-pathspecs",
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--no-color",
                "--check",
                parent,
            ],
        );
        let out = cmd
            .args(head)
            .args(["--", name])
            .env("LC_ALL", "C")
            .output()?;
        ensure!(
            matches!(out.status.code(), Some(0 | 2)),
            "cannot inspect conflict markers for {name}"
        );
        if !out
            .stdout
            .split(|&b| b == b'\n')
            .any(|line| line.ends_with(b": leftover conflict marker"))
        {
            return Ok(false);
        }
    }
    Ok(true)
}

fn ensure_no_markers(conflict: &MergeConflict, head: Option<&str>) -> Result<()> {
    for name in &conflict.conflicted_files {
        ensure!(
            !new_markers(conflict, head, name)?,
            "merge left conflict markers in {name}"
        );
    }
    Ok(())
}

/// Recreate the exact two parents. A failed resolution keeps this new worktree for
/// the operator, including any edits already made by the agent.
pub(crate) fn agent_merge(
    source: &Project,
    db: &Path,
    task: i64,
    path: &Path,
    original: &MergeConflict,
    run: impl FnOnce(&MergeConflict) -> Result<()>,
) -> Result<()> {
    let error = merge_commit(path, &original.parent_commits[1])
        .err()
        .context("the recorded merge no longer reproduces a conflict")?;
    let conflict = error.downcast::<MergeConflict>()?;
    ensure!(
        conflict.parent_commits == original.parent_commits
            && conflict.merge_bases == original.merge_bases
            && conflict.conflicted_files == original.conflicted_files,
        "recreated merge differs from the recorded conflict"
    );
    let mut marked = BTreeSet::new();
    for file in &conflict.conflicted_files {
        if new_markers(&conflict, None, file)? {
            marked.insert(file);
        }
    }
    run(&conflict)?;
    owned_tree(source, db, task, path)?;
    if admin(path)?.join("MERGE_HEAD").try_exists()? {
        ensure!(
            git(path, &["rev-parse", "HEAD"])? == conflict.parent_commits[0]
                && git(path, &["rev-parse", "MERGE_HEAD"])? == conflict.parent_commits[1],
            "resolver changed the merge parents"
        );
        for name in unmerged(path)? {
            ensure!(
                marked.contains(&name) && !new_markers(&conflict, None, &name)?,
                "resolver left an unmerged path; stage the resolution for {name}"
            );
            git(path, &["--literal-pathspecs", "add", "--", &name])?;
        }
        ensure!(unmerged(path)?.is_empty(), "resolver left unmerged paths");
        ensure_no_markers(&conflict, None)?;
        git(path, &["commit", "--no-edit", "--no-gpg-sign"])?;
    }
    resolved_commit(source, db, task, &conflict)?;
    Ok(())
}
