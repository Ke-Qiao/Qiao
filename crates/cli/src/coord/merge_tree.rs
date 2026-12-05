//! L2 common-ancestor hunk mapping and L4-A zero-worktree `git merge-tree` pre-merge.
use crate::git;
use anyhow::{Context, Result, ensure};
use qiao_core::{crypto::sha256_hex, pipeline::Project};
use qiao_protocol::coordination::{
    BaseHunk, CoordPreviewResponse, PreviewInputItem, PreviewKind, PreviewMergeStatus,
};
use std::{
    collections::BTreeSet,
    fs,
    path::Path,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MergeTreeOutcome {
    Clean { tree_oid: String },
    Conflicted { paths: Vec<String> },
    Error(String),
}

/// Parse `git diff -U0` hunk headers (`@@ -old_start[,old_len] +new_start[,new_len] @@`)
/// into base-coordinate intervals.
pub fn parse_base_hunks(diff_bytes: &[u8]) -> Vec<BaseHunk> {
    let mut hunks = Vec::new();
    for line in String::from_utf8_lossy(diff_bytes).lines() {
        let Some(rest) = line.strip_prefix("@@ -") else {
            continue;
        };
        let Some((old_spec, _)) = rest.split_once(" +") else {
            continue;
        };
        let (start_str, len_str) = old_spec.split_once(',').unwrap_or((old_spec, "1"));
        if let (Ok(start), Ok(len)) = (start_str.parse::<u32>(), len_str.parse::<u32>()) {
            hunks.push(BaseHunk { start, len });
        }
    }
    hunks
}

pub fn min_hunk_distance(a: &[BaseHunk], b: &[BaseHunk]) -> Option<u32> {
    let mut best: Option<u32> = None;
    for ha in a {
        for hb in b {
            let d = ha.distance_to(*hb);
            best = Some(best.map_or(d, |cur| cur.min(d)));
        }
    }
    best
}

pub fn base_hunks_for_path(
    root: &Path,
    base_oid: &str,
    snapshot_oid: &str,
    path: &str,
) -> Result<Vec<BaseHunk>> {
    let bytes = git::git_bytes(
        root,
        &[
            "--literal-pathspecs",
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            "--no-color",
            "--unified=0",
            "--inter-hunk-context=0",
            base_oid,
            snapshot_oid,
            "--",
            path,
        ],
    )?;
    Ok(parse_base_hunks(&bytes))
}

pub fn merge_base(root: &Path, a: &str, b: &str) -> Result<Option<String>> {
    let out = git::git_command(root, &["merge-base", a, b]).output()?;
    if out.status.success() {
        let oid = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        if !oid.is_empty() {
            return Ok(Some(oid));
        }
    }
    Ok(None)
}

/// Capture an ephemeral commit representing `tree_path`'s current working files
/// without modifying the worktree's index, HEAD, or refs.
pub fn capture_ephemeral_commit(project: &Project, tree_path: &Path) -> Result<String> {
    ensure!(
        tree_path.canonicalize()? == git::project_root(tree_path)?
            && git::common_dir(tree_path)? == git::common_dir(&project.root)?,
        "unexpected worktree"
    );
    let admin = git::admin(tree_path)?;
    let head = git::git(tree_path, &["rev-parse", "--verify", "HEAD^{commit}"])?;
    let head_tree = git::git(tree_path, &["rev-parse", "--verify", "HEAD^{tree}"])?;

    let tmp = tempfile::tempdir_in(&admin)?;
    let idx = tmp.path().join("index");
    if admin.join("index").is_file() {
        fs::copy(admin.join("index"), &idx)?;
    }
    let private_git = |args: &[&str]| -> Result<String> {
        let out = git::git_command(tree_path, args)
            .env("GIT_INDEX_FILE", &idx)
            .output()?;
        ensure!(
            out.status.success(),
            "ephemeral snapshot git {} failed: {}",
            args[0],
            String::from_utf8_lossy(&out.stderr).trim()
        );
        Ok(String::from_utf8(out.stdout)?.trim_end().to_owned())
    };
    private_git(&["add", "-A", "--", "."])?;
    let tree_oid = private_git(&["write-tree"])?;
    if tree_oid == head_tree {
        return Ok(head);
    }
    git::git(
        tree_path,
        &[
            "commit-tree",
            &tree_oid,
            "-p",
            &head,
            "-m",
            "Qiao ephemeral coordination snapshot",
        ],
    )
}

/// Zero-worktree 3-way merge check via `git merge-tree --write-tree --name-only -z --no-messages`.
/// Accepts commit or tree OIDs for `base_oid`, `ours`, and `theirs`.
pub fn merge_tree_check(
    root: &Path,
    base_oid: &str,
    ours: &str,
    theirs: &str,
) -> Result<MergeTreeOutcome> {
    let out = git::git_command(
        root,
        &[
            "merge-tree",
            "--write-tree",
            "--no-messages",
            "--name-only",
            "-z",
            &format!("--merge-base={base_oid}"),
            ours,
            theirs,
        ],
    )
    .output()
    .context("invoke git merge-tree")?;

    match out.status.code() {
        Some(0) => {
            let first = out
                .stdout
                .split(|&b| b == 0)
                .next()
                .unwrap_or_default();
            let tree_oid = String::from_utf8_lossy(first).trim().to_owned();
            ensure!(!tree_oid.is_empty(), "merge-tree returned empty tree oid");
            Ok(MergeTreeOutcome::Clean { tree_oid })
        }
        Some(1) => {
            let mut tokens = out.stdout.split(|&b| b == 0);
            let _merged_with_markers = tokens.next();
            let mut paths = BTreeSet::new();
            for tok in tokens {
                if tok.is_empty() {
                    break;
                }
                let path = String::from_utf8_lossy(tok).into_owned();
                if !path.is_empty() {
                    paths.insert(path);
                }
            }
            Ok(MergeTreeOutcome::Conflicted {
                paths: paths.into_iter().collect(),
            })
        }
        _ => {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_owned();
            Ok(MergeTreeOutcome::Error(err))
        }
    }
}

/// Compute a deterministic cache key for a preview run.
pub fn preview_cache_key(
    kind: PreviewKind,
    target_tip: &str,
    inputs: &[PreviewInputItem],
) -> String {
    let mut raw = format!("{}:{target_tip}", kind.as_str());
    for item in inputs {
        raw.push('|');
        raw.push_str(&item.run_uuid);
        raw.push(':');
        raw.push_str(&item.tree_oid);
    }
    sha256_hex(raw.as_bytes())
}

/// Sequentially pre-merge `items` (each `(run_uuid, base_oid, snapshot_oid, is_final)`)
/// on top of `target_tip_oid` using zero-worktree `git merge-tree`.
pub fn preview_sequence(
    root: &Path,
    project_id: &str,
    target_ref: Option<&str>,
    target_tip_oid: &str,
    items: &[(String, String, String, bool)],
) -> Result<CoordPreviewResponse> {
    let mut current = target_tip_oid.to_owned();
    let mut all_conflicts = BTreeSet::new();
    let mut status = PreviewMergeStatus::Clean;
    let mut inputs = Vec::with_capacity(items.len());

    for (run_uuid, base_oid, snap_oid, is_final) in items {
        let tree_oid = git::git(root, &["rev-parse", "--verify", &format!("{snap_oid}^{{tree}}")])
            .unwrap_or_else(|_| snap_oid.clone());
        inputs.push(PreviewInputItem {
            run_uuid: run_uuid.clone(),
            tree_oid,
            is_final: *is_final,
        });
        if status != PreviewMergeStatus::Clean {
            continue;
        }
        match merge_tree_check(root, base_oid, &current, snap_oid)? {
            MergeTreeOutcome::Clean { tree_oid } => {
                current = tree_oid;
            }
            MergeTreeOutcome::Conflicted { paths } => {
                status = PreviewMergeStatus::Conflicted;
                all_conflicts.extend(paths);
            }
            MergeTreeOutcome::Error(_) => {
                status = PreviewMergeStatus::Error;
            }
        }
    }

    Ok(CoordPreviewResponse {
        project_id: project_id.to_owned(),
        target_ref: target_ref.map(str::to_owned),
        target_tip_oid: target_tip_oid.to_owned(),
        merge_status: status,
        merged_tree_oid: (status == PreviewMergeStatus::Clean).then_some(current),
        conflicted_paths: all_conflicts.into_iter().collect(),
        inputs,
        verify_status: None,
        verify_log_path: None,
        verify_error: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn init_repo() -> Result<(tempfile::TempDir, Project)> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().join("repo");
        fs::create_dir(&root)?;
        git::git(&root, &["init", "-b", "main"])?;
        fs::write(
            root.join("lib.rs"),
            "fn a() {\n    let x = 1;\n}\n\n\n\n\n\n\nfn b() {\n    let y = 2;\n}\n",
        )?;
        git::git(&root, &["add", "."])?;
        git::git(&root, &["commit", "-m", "base"])?;
        Ok((tmp, git::project(&root)?))
    }

    #[test]
    fn merge_tree_distinguishes_disjoint_functions_from_same_line_conflicts() -> Result<()> {
        let (tmp, project) = init_repo()?;
        let w1 = git::worktree(&project, &tmp.path().join("w1"))?;
        let w2 = git::worktree(&project, &tmp.path().join("w2"))?;
        let w3 = git::worktree(&project, &tmp.path().join("w3"))?;

        // w1 edits fn a() (line 2)
        fs::write(
            w1.join("lib.rs"),
            "fn a() {\n    let x = 10;\n}\n\n\n\n\n\n\nfn b() {\n    let y = 2;\n}\n",
        )?;
        let c1 = capture_ephemeral_commit(&project, &w1)?;

        // w2 edits fn b() (line 11) -> disjoint from w1
        fs::write(
            w2.join("lib.rs"),
            "fn a() {\n    let x = 1;\n}\n\n\n\n\n\n\nfn b() {\n    let y = 20;\n}\n",
        )?;
        let c2 = capture_ephemeral_commit(&project, &w2)?;

        // w3 also edits fn a() (line 2) -> conflict with w1
        fs::write(
            w3.join("lib.rs"),
            "fn a() {\n    let x = 99;\n}\n\n\n\n\n\n\nfn b() {\n    let y = 2;\n}\n",
        )?;
        let c3 = capture_ephemeral_commit(&project, &w3)?;

        let h1 = base_hunks_for_path(&project.root, &project.base, &c1, "lib.rs")?;
        let h2 = base_hunks_for_path(&project.root, &project.base, &c2, "lib.rs")?;
        let h3 = base_hunks_for_path(&project.root, &project.base, &c3, "lib.rs")?;
        assert!(min_hunk_distance(&h1, &h2).unwrap() > 3);
        assert_eq!(min_hunk_distance(&h1, &h3), Some(0));

        assert!(matches!(
            merge_tree_check(&project.root, &project.base, &c1, &c2)?,
            MergeTreeOutcome::Clean { .. }
        ));
        match merge_tree_check(&project.root, &project.base, &c1, &c3)? {
            MergeTreeOutcome::Conflicted { paths } => assert_eq!(paths, vec!["lib.rs"]),
            other => panic!("expected conflict, got {other:?}"),
        }
        Ok(())
    }
}
