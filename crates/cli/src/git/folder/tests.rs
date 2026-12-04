use super::*;
use crate::git::{git, project_for_run};
use std::os::unix::fs::symlink;

fn fixture() -> Result<(tempfile::TempDir, PathBuf, PathBuf)> {
    let temp = tempfile::tempdir()?;
    let base = temp.path().canonicalize()?;
    git(&base, &["init", "-q", "--template="])?;
    let root = base.join("project");
    fs::create_dir(&root)?;
    Ok((temp, root, base.join("run.sqlite")))
}

#[test]
fn invalid_folder_selection_and_oversize_leave_no_shadow_or_source_artifacts() -> Result<()> {
    let (temp, root, db) = fixture()?;
    assert!(project_for_run(&root, &root.join("hidden/run.sqlite")).is_err());
    assert!(!root.join("hidden").exists());
    symlink(&root, temp.path().join("alias"))?;
    assert!(project_for_run(&temp.path().join("alias"), &db).is_err());
    File::create(root.join("large"))?.set_len(FILE_LIMIT as u64 + 1)?;
    assert!(project_for_run(&root, &db).is_err());
    assert!(!root.join(".git").exists());
    assert!(
        !fs::read_dir(temp.path())?
            .flatten()
            .any(|e| e.file_name().to_string_lossy().contains(".shadow-"))
    );
    Ok(())
}

#[test]
fn folder_and_file_replacements_refuse_untracked_children_and_back_up_originals() -> Result<()> {
    let (_tmp, root, db) = fixture()?;
    fs::create_dir_all(root.join("one/sub"))?;
    fs::write(root.join("one/sub/leaf"), "first")?;
    fs::write(root.join("two"), "second")?;
    let pending = project_for_run(&root, &db)?;
    let p = &pending.project;
    let repo = p.git_root()?;
    fs::remove_dir_all(repo.join("one"))?;
    fs::write(repo.join("one"), "replacement")?;
    fs::remove_file(repo.join("two"))?;
    fs::create_dir(repo.join("two"))?;
    fs::write(repo.join("two/leaf"), "nested")?;
    git(repo, &["add", "--all"])?;
    git(repo, &["commit", "-m", "change layout"])?;
    let commit = git(repo, &["rev-parse", "HEAD"])?;
    let options = DeliveryOptions {
        mode: DeliveryMode::Apply,
        ..Default::default()
    };
    fs::write(root.join("one/sub/user"), "keep")?;
    assert!(prepare(p, &db, &commit, &options).is_err());
    assert_eq!(fs::read_to_string(root.join("one/sub/user"))?, "keep");
    fs::remove_file(root.join("one/sub/user"))?;
    let receipt = prepare(p, &db, &commit, &options)?;
    deliver(p, &db, &commit, &receipt, false)?;
    assert_eq!(fs::read_to_string(root.join("two/leaf"))?, "nested");
    assert_eq!(fs::read_to_string(root.join("one"))?, "replacement");
    let originals = receipt.rollback_dir.unwrap().join("originals");
    assert_eq!(fs::read_to_string(originals.join("one/sub/leaf"))?, "first");
    assert_eq!(fs::read_to_string(originals.join("two"))?, "second");
    Ok(())
}

#[test]
fn interrupted_folder_delivery_resumes_only_matching_original_or_published_bytes() -> Result<()> {
    let (_tmp, root, db) = fixture()?;
    fs::write(root.join("old"), "v1")?;
    let pending = project_for_run(&root, &db)?;
    let p = &pending.project;
    let repo = p.git_root()?;
    fs::write(repo.join("old"), "v2")?;
    fs::write(repo.join("new"), "added")?;
    git(repo, &["add", "--all"])?;
    git(repo, &["commit", "-m", "update"])?;
    let commit = git(repo, &["rev-parse", "HEAD"])?;
    let receipt = prepare(
        p,
        &db,
        &commit,
        &DeliveryOptions {
            mode: DeliveryMode::Apply,
            ..Default::default()
        },
    )?;
    let rollback = receipt.rollback_dir.as_deref().unwrap();
    let changes = Changes::read(p, &commit)?;
    backup(p, &directory(&root)?, &changes, &commit, rollback)?;
    let stage_path = apply_stage(p, rollback)?;
    qiao_sys::fs_private::create_private_dir_all(&stage_path)?;
    // Crash after moving the actual original aside, before publishing its replacement.
    fs::rename(root.join("old"), stage_path.join(capture_name("old")))?;
    fs::write(root.join("new"), "late external addition")?;
    assert!(deliver(p, &db, &commit, &receipt, true).is_err());
    assert_eq!(
        fs::read_to_string(root.join("new"))?,
        "late external addition"
    );
    fs::remove_file(root.join("new"))?;
    deliver(p, &db, &commit, &receipt, true)?;
    assert_eq!(fs::read_to_string(root.join("old"))?, "v2");
    assert_eq!(fs::read_to_string(root.join("new"))?, "added");
    assert_eq!(fs::read_to_string(rollback.join("originals/old"))?, "v1");
    assert!(!stage_path.exists());
    // A second crash after all writes and before the SQLite receipt finalized.
    deliver(p, &db, &commit, &receipt, true)?;

    let target = db.with_file_name("new export");
    let receipt = prepare(
        p,
        &db,
        &commit,
        &DeliveryOptions {
            mode: DeliveryMode::Export,
            target_dir: Some(target.clone()),
            ..Default::default()
        },
    )?;
    deliver(p, &db, &commit, &receipt, false)?;
    deliver(p, &db, &commit, &receipt, true)?;
    fs::write(target.join("my extra"), "keep")?;
    assert!(deliver(p, &db, &commit, &receipt, true).is_err());
    assert_eq!(fs::read_to_string(target.join("my extra"))?, "keep");
    Ok(())
}
