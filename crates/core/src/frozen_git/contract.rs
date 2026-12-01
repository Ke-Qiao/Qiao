use super::*;

/// Disabling rename detection gives both paths (D and A) for every rename.
pub(crate) fn changed_paths(root: &Path, base: &str, commit: &str) -> Result<Vec<(bool, String)>> {
    ensure!(
        ancestor(root, base, commit)?,
        "candidate does not descend from its starting commit"
    );
    changed_tree_paths(root, base, commit)
}

// The frozen snapshot and a native merge of the same inputs can have distinct parents.
pub(crate) fn changed_tree_paths(
    root: &Path,
    base: &str,
    commit: &str,
) -> Result<Vec<(bool, String)>> {
    ensure!(
        valid_oid(base) && valid_oid(commit),
        "invalid contract input or candidate"
    );
    let raw = run(
        root,
        &[
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            "--ignore-submodules=none",
            "--name-status",
            "-z",
            base,
            commit,
            "--",
        ],
        &[],
        MAX_MANIFEST,
    )?;
    let mut entries = raw.split(|&byte| byte == 0).filter(|part| !part.is_empty());
    let mut paths = Vec::new();
    while let Some(status) = entries.next() {
        let name = entries.next().context("missing Git diff path")?;
        paths.push((status != b"D", std::str::from_utf8(name)?.to_owned()));
    }
    Ok(paths)
}

/// Run Red on the pinned object in a private checkout, including receipt-only candidates.
pub(crate) fn check_worktree<T>(
    root: &Path,
    commit: &str,
    check: impl FnOnce(&Path) -> Result<T>,
) -> Result<T> {
    tree_of(root, commit)?;
    let scratch = Scratch::create(root)?;
    let tree = scratch.0.join("check");
    let path = tree.to_str().context("non-UTF8 check worktree path")?;
    run(
        root,
        &["worktree", "add", "--quiet", "--detach", "--", path, commit],
        &[],
        1024,
    )?;
    let outcome = check(&tree).and_then(|value| {
        ensure!(
            oid_cmd(&tree, &["rev-parse", "HEAD"], &[])? == commit
                && run(
                    &tree,
                    &[
                        "status",
                        "--porcelain",
                        "--untracked-files=no",
                        "--ignore-submodules=none"
                    ],
                    &[],
                    MAX_MANIFEST
                )?
                .is_empty(),
            "Red check modified its candidate"
        );
        Ok(value)
    });
    let cleanup = run(
        root,
        &["worktree", "remove", "--force", "--", path],
        &[],
        1024,
    );
    let value = outcome?;
    cleanup?;
    Ok(value)
}
