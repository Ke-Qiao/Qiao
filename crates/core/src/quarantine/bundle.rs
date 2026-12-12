//! Outbound sanitized orphan snapshot export and inbound quarantine bundle materialization.
//!
//! Neither operation modifies the host's working tree or index, and synthetic orphan commits
//! never enter the real repository's object database.
use super::{FileModes, OverlayEntry, Tree, audit_overlay, check_eol_flips, manifest, pack, regular};
use crate::{
    crypto::sha256_hex,
    export::{ExportPolicy, normalize_path},
    frozen_git,
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Write,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::Path,
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SanitizedSnapshot {
    pub real_commit: String,
    pub exported_commit: String,
    pub exported_tree_oid: String,
    pub writable: BTreeSet<String>,
    pub bundle_sha256: String,
    pub policy_digest: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MaterializedCandidate {
    pub commit: String,
    pub tree_oid: String,
    pub changed_paths: Vec<String>,
}

fn hash_blob(repo: &Path, bytes: &[u8]) -> Result<String> {
    let raw = frozen_git::run(repo, &["hash-object", "-w", "--stdin"], bytes, 80)?;
    let oid = std::str::from_utf8(&raw)?.trim_end_matches('\n');
    ensure!(frozen_git::valid_oid(oid), "git hash-object returned invalid OID");
    Ok(oid.to_owned())
}

fn write_tree_from_map(repo: &Path, entries: &Tree) -> Result<String> {
    let mut direct: Vec<(&str, &OverlayEntry)> = Vec::new();
    let mut subdirs: BTreeMap<&str, Tree> = BTreeMap::new();
    for (path, entry) in entries {
        if let Some((dir, rest)) = path.split_once('/') {
            subdirs
                .entry(dir)
                .or_default()
                .insert(rest.to_owned(), entry.clone());
        } else {
            direct.push((path.as_str(), entry));
        }
    }
    let mut input = Vec::new();
    for (name, entry) in direct {
        let obj_type = if entry.mode == "160000" {
            "commit"
        } else {
            "blob"
        };
        write!(&mut input, "{} {} {}\t{}\0", entry.mode, obj_type, entry.oid, name)?;
    }
    for (dir, sub_tree) in subdirs {
        let sub_oid = write_tree_from_map(repo, &sub_tree)?;
        write!(&mut input, "040000 tree {sub_oid}\t{dir}\0")?;
    }
    let raw = frozen_git::run(repo, &["mktree", "-z"], &input, 80)?;
    let oid = std::str::from_utf8(&raw)?.trim_end_matches('\n');
    ensure!(frozen_git::valid_oid(oid), "git mktree returned invalid OID");
    Ok(oid.to_owned())
}

fn safe_relative_symlink(link_path: &str, target_bytes: &[u8]) -> bool {
    if target_bytes.is_empty() || target_bytes.len() > 4096 {
        return false;
    }
    let Ok(target) = std::str::from_utf8(target_bytes) else {
        return false;
    };
    if target.starts_with('/')
        || target.contains(['\\', ':'])
        || target.chars().any(char::is_control)
    {
        return false;
    }
    let mut depth = link_path.split('/').count().saturating_sub(1);
    for comp in target.split('/') {
        match comp {
            "" | "." => {}
            ".." => {
                if depth == 0 {
                    return false;
                }
                depth -= 1;
            }
            c if c.eq_ignore_ascii_case(".git") => return false,
            _ => depth += 1,
        }
    }
    true
}

/// Export a desensitized single-commit orphan Git bundle (`S_base`) from `real_commit`.
/// Denied paths, submodules (`160000`), oversized blobs and escaping symlinks are omitted;
/// redacted files are scrubbed and excluded from `writable` so the worker cannot mutate them.
pub fn export_sanitized_snapshot(
    repo: &Path,
    real_commit: &str,
    policy: &ExportPolicy,
    policy_digest: &str,
    bundle_path: &Path,
) -> Result<SanitizedSnapshot> {
    ensure!(frozen_git::valid_oid(real_commit), "invalid real baseline commit");
    let repo = repo.canonicalize()?;
    let real_tree = frozen_git::tree_of(&repo, real_commit)?;
    let entries = frozen_git::entries(&repo, &real_tree)?;

    let tmp = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir()?;
    let staging = tmp.path();
    let format = if real_commit.len() == 40 {
        "--object-format=sha1"
    } else {
        "--object-format=sha256"
    };
    frozen_git::run(staging, &["init", "--bare", "--template=", format], &[], 4096)?;

    let mut exported = Tree::new();
    let mut writable = BTreeSet::new();

    for entry in entries {
        if entry.mode == "160000" {
            continue;
        }
        let Ok(path) = normalize_path(&entry.path) else {
            continue;
        };
        if policy.denied(&path) {
            continue;
        }
        if entry.mode == "120000" {
            if entry.size > 4096 {
                continue;
            }
            let target = frozen_git::run(&repo, &["cat-file", "blob", &entry.oid], &[], 4096)?;
            if !safe_relative_symlink(&path, &target) {
                continue;
            }
            let oid = hash_blob(staging, &target)?;
            exported.insert(
                path,
                OverlayEntry {
                    mode: entry.mode,
                    oid,
                },
            );
            continue;
        }
        if !matches!(entry.mode.as_str(), "100644" | "100755") {
            continue;
        }
        if entry.size > policy.max_blob_bytes {
            continue;
        }
        let bytes = frozen_git::blob(&repo, &entry, policy.max_blob_bytes)?;
        let (out_bytes, is_writable) = match std::str::from_utf8(&bytes) {
            Ok(text) => {
                let scrubbed = policy.scrub(text);
                if scrubbed.redacted {
                    (scrubbed.sanitized_text.into_bytes(), false)
                } else {
                    (bytes, true)
                }
            }
            Err(_) => (bytes, true),
        };
        let oid = hash_blob(staging, &out_bytes)?;
        if is_writable {
            writable.insert(path.clone());
        }
        exported.insert(
            path,
            OverlayEntry {
                mode: entry.mode,
                oid,
            },
        );
    }

    let exported_tree_oid = write_tree_from_map(staging, &exported)?;
    let raw_commit = frozen_git::run(
        staging,
        &["commit-tree", &exported_tree_oid],
        b"Qiao sanitized snapshot\n",
        80,
    )?;
    let exported_commit = std::str::from_utf8(&raw_commit)?
        .trim_end_matches('\n')
        .to_owned();
    ensure!(
        frozen_git::valid_oid(&exported_commit),
        "failed to create sanitized orphan commit"
    );
    frozen_git::run(
        staging,
        &["update-ref", "refs/heads/qiao-base", &exported_commit],
        &[],
        64,
    )?;

    if let Some(parent) = bundle_path.parent() {
        qiao_sys::fs_private::create_private_dir_all(parent)?;
    }
    let staged_bundle = staging.join("snapshot.bundle");
    let staged_str = staged_bundle
        .to_str()
        .context("non-UTF8 staging bundle path")?;
    frozen_git::run(
        staging,
        &["bundle", "create", staged_str, "refs/heads/qiao-base"],
        &[],
        4096,
    )?;
    let bundle_bytes = fs::read(&staged_bundle)?;
    let bundle_sha256 = sha256_hex(&bundle_bytes);

    // Atomically persist with owner-only permissions.
    let parent = bundle_path
        .parent()
        .context("snapshot bundle requires a parent directory")?;
    let mut tmp_out = tempfile::Builder::new()
        .prefix(".snapshot-")
        .tempfile_in(parent)?;
    fs::set_permissions(tmp_out.path(), fs::Permissions::from_mode(0o600))?;
    tmp_out.write_all(&bundle_bytes)?;
    tmp_out.as_file().sync_all()?;
    tmp_out.persist(bundle_path)?;

    Ok(SanitizedSnapshot {
        real_commit: real_commit.to_owned(),
        exported_commit,
        exported_tree_oid,
        writable,
        bundle_sha256,
        policy_digest: policy_digest.to_owned(),
    })
}

/// Audit a worker's `delta.bundle` in an isolated bare quarantine repository seeded only with
/// `snapshot_bundle` (`S_base`), verify the three-tree overlay (`B_real x S_base x W_cand -> T_cand`)
/// and EOL policy, then materialize only audited blobs and commit `T_cand` in `repo`.
#[allow(clippy::too_many_arguments)]
pub fn verify_and_materialize_bundle(
    repo: &Path,
    snapshot: &SanitizedSnapshot,
    snapshot_bundle: &[u8],
    delta_bundle: &[u8],
    policy: &ExportPolicy,
    modes: FileModes<'_>,
    commit_message: &str,
    pin_ref: Option<&str>,
) -> Result<MaterializedCandidate> {
    ensure!(
        frozen_git::valid_oid(&snapshot.real_commit)
            && frozen_git::valid_oid(&snapshot.exported_commit)
            && snapshot.real_commit.len() == snapshot.exported_commit.len(),
        "invalid frozen snapshot commits"
    );
    ensure!(
        sha256_hex(snapshot_bundle) == snapshot.bundle_sha256,
        "snapshot bundle digest mismatch"
    );
    if let Some(r) = pin_ref {
        ensure!(
            r.starts_with("refs/qiao/") && !r.contains("..") && !r.chars().any(char::is_control),
            "invalid private pin ref"
        );
    }

    let candidate_oid = pack::validate_bundle(delta_bundle, &snapshot.exported_commit)?;
    let repo = repo.canonicalize()?;
    let real = manifest(&repo, &snapshot.real_commit)?;

    let tmp = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir()?;
    let root = tmp.path();
    let format = if snapshot.exported_commit.len() == 40 {
        "--object-format=sha1"
    } else {
        "--object-format=sha256"
    };
    frozen_git::run(root, &["init", "--bare", "--template=", format], &[], 4096)?;

    // Seed quarantine exclusively from the sanitized orphan snapshot bundle.
    let snap_file = root.join("snapshot.bundle");
    let mut f = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&snap_file)?;
    f.write_all(snapshot_bundle)?;
    drop(f);
    let snap_str = snap_file.to_str().context("non-UTF8 quarantine path")?;
    frozen_git::run(root, &["bundle", "unbundle", snap_str], &[], 2048)?;
    let parents = frozen_git::run(
        root,
        &["rev-list", "--parents", "-1", &snapshot.exported_commit],
        &[],
        256,
    )?;
    ensure!(
        std::str::from_utf8(&parents)?.trim_end() == snapshot.exported_commit,
        "exported snapshot is not an orphan commit"
    );
    ensure!(
        frozen_git::tree_of(root, &snapshot.exported_commit)? == snapshot.exported_tree_oid,
        "exported snapshot tree mismatch"
    );
    frozen_git::run(
        root,
        &["update-ref", "refs/qiao/export", &snapshot.exported_commit],
        &[],
        64,
    )?;

    let delta_file = root.join("delta.bundle");
    fs::write(&delta_file, delta_bundle)?;
    let delta_str = delta_file.to_str().context("non-UTF8 quarantine path")?;
    frozen_git::run(root, &["bundle", "unbundle", delta_str], &[], 2048)?;
    frozen_git::run(
        root,
        &[
            "fsck",
            "--strict",
            "--no-dangling",
            "--no-reflogs",
            &candidate_oid,
        ],
        &[],
        8192,
    )?;
    let roots = frozen_git::run(
        root,
        &["rev-list", "--max-parents=0", &candidate_oid],
        &[],
        256,
    )?;
    ensure!(
        std::str::from_utf8(&roots)?.trim_end() == snapshot.exported_commit
            && candidate_oid != snapshot.exported_commit,
        "candidate ancestry mismatch"
    );

    let exported = manifest(root, &snapshot.exported_commit)?;
    let delta = manifest(root, &candidate_oid)?;
    let merged = audit_overlay(policy, &real, &exported, &delta, &snapshot.writable, modes)?;
    check_eol_flips(root, &snapshot.exported_commit, &exported, &delta, policy)?;

    // Copy only new/modified regular blobs from quarantine into the real repository.
    let mut changed_paths = BTreeSet::new();
    for (path, entry) in &merged {
        if real.get(path) != Some(entry) {
            changed_paths.insert(path.clone());
            ensure!(regular(entry), "unsupported materialized entry");
            if real.get(path).map(|e| &e.oid) != Some(&entry.oid) {
                let bytes = frozen_git::run(
                    root,
                    &["cat-file", "blob", &entry.oid],
                    &[],
                    policy.max_blob_bytes,
                )?;
                let written_oid = hash_blob(&repo, &bytes)?;
                ensure!(
                    written_oid == entry.oid,
                    "materialized blob OID mismatch (zero silent mutation invariant violated)"
                );
            }
        }
    }
    for path in real.keys() {
        if !merged.contains_key(path) {
            changed_paths.insert(path.clone());
        }
    }

    let tree_oid = write_tree_from_map(&repo, &merged)?;
    let msg = if commit_message.ends_with('\n') {
        commit_message.to_owned()
    } else {
        format!("{commit_message}\n")
    };
    let raw_commit = frozen_git::run(
        &repo,
        &["commit-tree", &tree_oid, "-p", &snapshot.real_commit],
        msg.as_bytes(),
        80,
    )?;
    let commit = std::str::from_utf8(&raw_commit)?
        .trim_end_matches('\n')
        .to_owned();
    ensure!(frozen_git::valid_oid(&commit), "failed to commit overlay tree");

    if let Some(r) = pin_ref {
        frozen_git::run(&repo, &["update-ref", r, &commit], &[], 64)?;
    }

    Ok(MaterializedCandidate {
        commit,
        tree_oid,
        changed_paths: changed_paths.into_iter().collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state_machine::DEFAULT_EXPORT_POLICY_TOML;
    use std::process::Command;

    fn git(dir: &Path, args: &[&str]) -> Result<String> {
        let out = Command::new("git")
            .current_dir(dir)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@localhost")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@localhost")
            .args(args)
            .output()?;
        ensure!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(String::from_utf8(out.stdout)?.trim().to_owned())
    }

    #[test]
    fn export_and_materialize_roundtrip_preserves_hidden_redacted_and_exec_bits() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let repo = tmp.path().join("repo");
        fs::create_dir(&repo)?;
        git(&repo, &["init", "-b", "main"])?;
        fs::create_dir_all(repo.join("src/nested"))?;
        fs::write(repo.join(".env"), "SECRET=real-secret-value\n")?;
        fs::write(
            repo.join("config.txt"),
            "api_key = \"sk-proj-1234567890abcdefghijklmnop\"\n",
        )?;
        fs::write(repo.join("src/nested/app.rs"), "pub fn v() -> i32 { 1 }\n")?;
        let script = repo.join("run.sh");
        fs::write(&script, "#!/bin/sh\necho v1\n")?;
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755))?;
        git(&repo, &["add", "-A"])?;
        git(&repo, &["commit", "-m", "initial"])?;
        let base = git(&repo, &["rev-parse", "HEAD"])?;

        let policy = ExportPolicy::parse(1, DEFAULT_EXPORT_POLICY_TOML)?;
        let digest = sha256_hex(DEFAULT_EXPORT_POLICY_TOML.as_bytes());
        let snap_path = tmp.path().join("staging/snapshot.bundle");
        let snapshot = export_sanitized_snapshot(&repo, &base, &policy, &digest, &snap_path)?;

        // Hidden .env omitted; redacted config.txt included read-only; app.rs and run.sh writable.
        assert!(!snapshot.writable.contains(".env"));
        assert!(!snapshot.writable.contains("config.txt"));
        assert!(snapshot.writable.contains("src/nested/app.rs"));
        assert!(snapshot.writable.contains("run.sh"));

        // Simulate a Windows worker (core.filemode=false) unbundling snapshot, editing app.rs & run.sh, adding new file.
        let worker_dir = tmp.path().join("worker-wt");
        fs::create_dir(&worker_dir)?;
        git(&worker_dir, &["init"])?;
        git(&worker_dir, &["config", "core.autocrlf", "false"])?;
        git(&worker_dir, &["config", "core.filemode", "false"])?;
        git(
            &worker_dir,
            &["bundle", "unbundle", snap_path.to_str().unwrap()],
        )?;
        git(&worker_dir, &["checkout", &snapshot.exported_commit])?;

        // Verify worker never received .env and saw redacted config.txt.
        assert!(!worker_dir.join(".env").exists());
        assert!(fs::read_to_string(worker_dir.join("config.txt"))?.contains("[REDACTED:"));

        // Edit app.rs, edit run.sh (simulating Windows dropping 0o755 -> 0o644 in index), add new.txt.
        fs::write(
            worker_dir.join("src/nested/app.rs"),
            "pub fn v() -> i32 { 2 }\n",
        )?;
        fs::write(worker_dir.join("run.sh"), "#!/bin/sh\necho v2\n")?;
        fs::write(worker_dir.join("new.txt"), "hello\n")?;
        git(&worker_dir, &["add", "-A"])?;
        git(&worker_dir, &["update-index", "--chmod=-x", "run.sh"])?;
        git(&worker_dir, &["commit", "-m", "worker edit"])?;
        git(&worker_dir, &["branch", "-f", "qiao-candidate", "HEAD"])?;

        let delta_path = tmp.path().join("delta.bundle");
        git(
            &worker_dir,
            &[
                "bundle",
                "create",
                delta_path.to_str().unwrap(),
                &format!("^{}", snapshot.exported_commit),
                "refs/heads/qiao-candidate",
            ],
        )?;

        let snap_bytes = fs::read(&snap_path)?;
        let delta_bytes = fs::read(&delta_path)?;
        let explicit_modes = BTreeMap::new();
        let mat = verify_and_materialize_bundle(
            &repo,
            &snapshot,
            &snap_bytes,
            &delta_bytes,
            &policy,
            FileModes::Inherit {
                explicit_mode_changes: &explicit_modes,
            },
            "Remote worker delivery",
            Some("refs/qiao/test/candidate-1"),
        )?;

        // Parent is real base; .env and config.txt are byte-for-byte untouched from B_real;
        // run.sh inherited 100755 from B_real despite Windows filemode=false!
        assert_eq!(git(&repo, &["rev-parse", &format!("{}^", mat.commit)])?, base);
        assert_eq!(
            git(&repo, &["show", &format!("{}:.env", mat.commit)])?,
            "SECRET=real-secret-value"
        );
        assert_eq!(
            git(&repo, &["show", &format!("{}:config.txt", mat.commit)])?,
            "api_key = \"sk-proj-1234567890abcdefghijklmnop\""
        );
        assert_eq!(
            git(&repo, &["show", &format!("{}:src/nested/app.rs", mat.commit)])?,
            "pub fn v() -> i32 { 2 }"
        );
        assert_eq!(
            git(&repo, &["show", &format!("{}:new.txt", mat.commit)])?,
            "hello"
        );
        let ls_run = git(&repo, &["ls-tree", &mat.commit, "--", "run.sh"])?;
        assert!(ls_run.starts_with("100755 blob "), "expected preserved 100755: {ls_run}");
        assert_eq!(
            git(&repo, &["rev-parse", "refs/qiao/test/candidate-1"])?,
            mat.commit
        );

        // Fail-closed test: worker attempting to recreate hidden .env MUST be rejected!
        fs::write(worker_dir.join(".env"), "SECRET=evil\n")?;
        git(&worker_dir, &["add", "-A"])?;
        git(&worker_dir, &["commit", "-m", "try overwrite env"])?;
        git(&worker_dir, &["branch", "-f", "qiao-candidate", "HEAD"])?;
        let bad_delta = tmp.path().join("bad-delta.bundle");
        git(
            &worker_dir,
            &[
                "bundle",
                "create",
                bad_delta.to_str().unwrap(),
                &format!("^{}", snapshot.exported_commit),
                "refs/heads/qiao-candidate",
            ],
        )?;
        assert!(
            verify_and_materialize_bundle(
                &repo,
                &snapshot,
                &snap_bytes,
                &fs::read(&bad_delta)?,
                &policy,
                FileModes::Native,
                "bad",
                None,
            )
            .is_err()
        );
        Ok(())
    }
}
