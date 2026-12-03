//! Capture both sides from detached commits. Only bounded copies leave the scratch trees.
use crate::{background, git};
use anyhow::{Context, Result, ensure};
use qiao_core::{
    Inbox,
    crypto::sha256_hex,
    pipeline::{CheckCommand, Project},
    review_evidence::VisualPair,
};
use qiao_sys::fs_private::create_private_dir_all;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    ffi::CString,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{
            ffi::OsStrExt,
            fs::{MetadataExt, OpenOptionsExt},
        },
    },
    path::{Component, Path, PathBuf},
};

const IMAGE_LIMIT: usize = 16 * 1024 * 1024;
const MAX_IMAGES: usize = 32;

#[derive(Debug, Default, Clone, PartialEq, Eq, clap::Args, Deserialize, Serialize)]
pub struct Options {
    /// Snapshot executable and arguments as one JSON array.
    #[arg(long, value_name="JSON_ARGV", value_parser=parse_argv)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_command: Option<std::vec::Vec<String>>,
    /// Snapshot directory relative to the worktree, or rooted at {out_dir}.
    #[arg(long)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_dir: Option<String>,
    /// Finite candidate runtime probe as one JSON argument array.
    #[arg(long, value_name="JSON_ARGV", value_parser=parse_argv)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_command: Option<std::vec::Vec<String>>,
}

fn parse_argv(value: &str) -> Result<Vec<String>, String> {
    serde_json::from_str(value).map_err(|e| e.to_string())
}

impl Options {
    pub fn fill(&mut self, defaults: Self) {
        if self.snapshot_command.is_none() {
            self.snapshot_command = defaults.snapshot_command;
        }
        if self.snapshot_dir.is_none() {
            self.snapshot_dir = defaults.snapshot_dir;
        }
        if self.preview_command.is_none() {
            self.preview_command = defaults.preview_command;
        }
    }

    pub fn validate(&self) -> Result<()> {
        for argv in [&self.snapshot_command, &self.preview_command]
            .into_iter()
            .flatten()
        {
            CheckCommand::Argv(argv.clone()).validate()?;
        }
        if let Some(dir) = &self.snapshot_dir {
            ensure!(
                !dir.is_empty() && !dir.contains('\0'),
                "invalid snapshot_dir"
            );
            let rest = dir.strip_prefix("{out_dir}/").unwrap_or(dir);
            ensure!(
                Path::new(rest)
                    .components()
                    .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
                    && !Path::new(rest)
                        .components()
                        .any(|c| c.as_os_str() == ".git")
                    && (!rest.contains("{out_dir}") || dir == "{out_dir}"),
                "snapshot_dir must stay inside the snapshot worktree or {out}",
                out = "{out_dir}"
            );
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Gate<'a> {
    pub db: &'a Path,
    pub task: i64,
    pub attempt: u32,
    pub settings: &'a Options,
}

pub fn preview(db: &Path, task: i64, attempt: Option<u32>) -> Result<serde_json::Value> {
    Ok(serde_json::json!({"pairs":pairs(&Inbox::open_read_only(db)?,task,attempt)?}))
}

/// Recheck retained evidence before returning paths a viewer will open.
pub fn pairs(inbox: &Inbox, task: i64, attempt: Option<u32>) -> Result<Vec<VisualPair>> {
    let pairs = inbox.visual_pairs(task, attempt)?;
    if pairs.is_empty() {
        return Ok(pairs);
    }
    let root = background::existing_directory(inbox.database_path()?)?.join("visual");
    for p in &pairs {
        for (side, path, digest) in [
            ("baseline", &p.baseline_path, &p.baseline_sha256),
            ("candidate", &p.candidate_path, &p.candidate_sha256),
        ] {
            if let Some(path) = path {
                let relative = path
                    .strip_prefix(&root)
                    .context("visual artifact is outside this run")?;
                let tail = relative.components().skip(1).collect::<PathBuf>();
                ensure!(
                    tail == Path::new(side).join(&p.name),
                    "visual artifact path differs from its receipt"
                );
                let bytes = image_bytes(&root, relative)?;
                ensure!(
                    digest.as_deref() == Some(sha256_hex(&bytes).as_str()),
                    "visual artifact SHA-256 changed: {}",
                    p.name
                );
            }
        }
    }
    Ok(pairs)
}

fn supported(path: &Path) -> bool {
    path.extension().and_then(|s| s.to_str()).is_some_and(|s| {
        ["png", "svg", "jpg", "jpeg"]
            .iter()
            .any(|ext| s.eq_ignore_ascii_case(ext))
    })
}

// Walk descriptors relative to a known root. Replacing an intermediate directory
// with a symlink between enumeration and open cannot redirect the file read.
fn open_beneath(root: &Path, relative: &Path, directory: bool) -> Result<File> {
    use nix::libc::{O_CLOEXEC, O_DIRECTORY, O_NOFOLLOW, O_NONBLOCK, O_RDONLY, openat};
    let mut fd = OpenOptions::new()
        .read(true)
        .custom_flags(O_DIRECTORY | O_NOFOLLOW)
        .open(root)?;
    let mut components = relative.components().peekable();
    while let Some(component) = components.next() {
        if component == Component::CurDir {
            continue;
        }
        let Component::Normal(name) = component else {
            anyhow::bail!("invalid snapshot path");
        };
        let name = CString::new(name.as_bytes())?;
        let mut flags = O_RDONLY | O_CLOEXEC | O_NOFOLLOW | O_NONBLOCK;
        if directory || components.peek().is_some() {
            flags |= O_DIRECTORY;
        }
        // SAFETY: fd and the nul-terminated component live through the call.
        let next = unsafe { openat(fd.as_raw_fd(), name.as_ptr(), flags) };
        if next < 0 {
            return Err(std::io::Error::last_os_error())
                .context("open snapshot without following links");
        }
        // SAFETY: openat returned a new owned descriptor.
        fd = unsafe { File::from_raw_fd(next) };
    }
    Ok(fd)
}

fn image_bytes(root: &Path, relative: &Path) -> Result<Vec<u8>> {
    let file = open_beneath(root, relative, false)?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.nlink() == 1 && meta.len() <= IMAGE_LIMIT as u64,
        "snapshot must be a regular, unaliased image of at most 16 MiB: {}",
        relative.display()
    );
    let mut bytes = Vec::new();
    file.take(IMAGE_LIMIT as u64 + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= IMAGE_LIMIT, "snapshot exceeds 16 MiB");
    Ok(bytes)
}

fn image_names(root: &Path, relative: &Path, remaining: usize) -> Result<BTreeSet<PathBuf>> {
    let mut names = BTreeSet::new();
    let mut pending = vec![relative.to_owned()];
    while let Some(dir) = pending.pop() {
        let _directory = open_beneath(root, &dir, true)?;
        for item in fs::read_dir(root.join(&dir))? {
            let item = item?;
            if item.file_name() == ".git" {
                continue;
            }
            let name = dir.join(item.file_name());
            let ty = item.file_type()?;
            ensure!(
                !ty.is_symlink(),
                "symlink in snapshot output: {}",
                name.display()
            );
            if ty.is_dir() {
                pending.push(name);
            } else if supported(&name) {
                ensure!(
                    ty.is_file(),
                    "snapshot is not a regular file: {}",
                    name.display()
                );
                names.insert(name.strip_prefix(relative)?.to_owned());
                ensure!(
                    names.len() <= remaining,
                    "visual comparison exceeds {MAX_IMAGES} images"
                );
            }
        }
    }
    Ok(names)
}

fn copy_images(
    root: &Path,
    relative: &Path,
    dest: &Path,
    remaining: usize,
) -> Result<BTreeSet<PathBuf>> {
    let names = image_names(root, relative, remaining)?;
    create_private_dir_all(dest)?;
    for name in &names {
        let bytes = image_bytes(root, &relative.join(name))?;
        let path = dest.join(name);
        create_private_dir_all(path.parent().context("missing artifact directory")?)?;
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)?;
        file.write_all(&bytes)?;
    }
    Ok(names)
}

fn dimensions(data: &[u8]) -> Option<(u32, u32)> {
    if data.starts_with(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR") {
        let width = u32::from_be_bytes(data.get(16..20)?.try_into().ok()?);
        let height = u32::from_be_bytes(data.get(20..24)?.try_into().ok()?);
        return (width > 0 && height > 0).then_some((width, height));
    }
    if !data.starts_with(&[0xff, 0xd8]) {
        return None;
    }
    let mut i = 2;
    while data.get(i) == Some(&0xff) {
        while data.get(i) == Some(&0xff) {
            i += 1;
        }
        let marker = *data.get(i)?;
        i += 1;
        if matches!(marker, 0xda | 0xd9) {
            break;
        }
        let len = u16::from_be_bytes(data.get(i..i + 2)?.try_into().ok()?) as usize;
        if len < 2 || i + len > data.len() {
            break;
        }
        if matches!(marker,0xc0..=0xc3|0xc5..=0xc7|0xc9..=0xcb|0xcd..=0xcf) && len >= 7 {
            let height = u16::from_be_bytes(data[i + 3..i + 5].try_into().ok()?) as u32;
            let width = u16::from_be_bytes(data[i + 5..i + 7].try_into().ok()?) as u32;
            return (width > 0 && height > 0).then_some((width, height));
        }
        i += len;
    }
    None
}

type RunStep<'a> = dyn FnMut(&Path, &str, &[String], Option<&Path>) -> Result<()> + 'a;

struct SnapshotCommand<'a> {
    project: &'a Project,
    work_area: &'a Path,
    output_dir: &'a str,
    argv: &'a [String],
    setup: Option<&'a CheckCommand>,
}

impl SnapshotCommand<'_> {
    fn capture(
        &self,
        commit: &str,
        dest: &Path,
        remaining: usize,
        run: &mut RunStep<'_>,
    ) -> Result<BTreeSet<PathBuf>> {
        let scratch = tempfile::Builder::new()
            .prefix("qiao-snapshot-")
            .tempdir_in(self.work_area)?;
        let tree = git::worktree_at(self.project, &scratch.path().join("tree"), commit)?;
        let result = (|| {
            if let Some(command) = self.setup {
                run(&tree, "snapshot worktree setup", &command.argv(), None)?;
            }
            let spec = self.output_dir;
            let (root, relative) = if spec == "{out_dir}" {
                (scratch.path(), PathBuf::from("output"))
            } else if let Some(rest) = spec.strip_prefix("{out_dir}/") {
                (scratch.path(), Path::new("output").join(rest))
            } else {
                (tree.as_path(), PathBuf::from(spec))
            };
            let out = root.join(&relative);
            // Check each existing ancestor before making directories for the operator command.
            let mut parent = root.to_owned();
            for component in relative.components() {
                if component == Component::CurDir {
                    continue;
                }
                parent.push(component);
                match fs::symlink_metadata(&parent) {
                    Ok(meta) => ensure!(
                        meta.is_dir(),
                        "snapshot directory contains a symlink or non-directory"
                    ),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => fs::create_dir(&parent)?,
                    Err(e) => return Err(e.into()),
                }
            }
            let out_text = out.to_str().context("snapshot output path is not UTF-8")?;
            let command = self
                .argv
                .iter()
                .map(|v| v.replace("{out_dir}", out_text))
                .collect::<Vec<_>>();
            run(&tree, "visual snapshot", &command, Some(&out))?;
            ensure!(
                git::git(&tree, &["rev-parse", "HEAD"])? == commit,
                "snapshot command changed HEAD"
            );
            copy_images(root, &relative, dest, remaining)
        })();
        let cleanup = git::remove_worktree(self.project, &tree);
        result.and_then(|names| cleanup.map(|()| names))
    }
}

#[derive(Default)]
pub(crate) struct Capture {
    pub pairs: Vec<VisualPair>,
    pub directory: Option<tempfile::TempDir>,
}

pub(crate) fn capture(
    gate: Gate<'_>,
    candidate: &git::Change,
    cache: Option<&Path>,
    setup: Option<&crate::config::WorktreeSetup>,
    cancel: &dyn Fn() -> Result<bool>,
    mut run: impl FnMut(&Path, &str, &[String], Option<&Path>) -> Result<()>,
) -> Result<Capture> {
    let settings = gate.settings;
    settings.validate()?;
    if let Some(argv) = &settings.preview_command {
        run(&candidate.worktree, "runtime preview", argv, None)?;
    }
    let Some(argv) = &settings.snapshot_command else {
        return Ok(Capture::default());
    };
    let project = &candidate.project;
    let control = background::existing_directory(gate.db)?;
    let visual = control.join("visual");
    create_private_dir_all(&visual)?;
    let key = sha256_hex(&serde_json::to_vec(&(
        &project.root,
        &project.base,
        argv,
        &settings.snapshot_dir,
        setup,
    ))?);
    let cache = match cache {
        Some(dir) => git::prepare_cache_subdir(
            dir,
            &project.root,
            &candidate.worktree,
            Path::new("visual-baselines"),
        )?,
        None => {
            let dir = control.join("visual-baselines");
            create_private_dir_all(&dir)?;
            dir
        }
    };
    let saved = cache.join(&key);
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(cache.join(format!("{key}.lock")))?;
    ensure!(
        lock.metadata()?.is_file() && lock.metadata()?.nlink() == 1,
        "invalid snapshot cache lock"
    );
    loop {
        match lock.try_lock() {
            Ok(()) => break,
            Err(std::fs::TryLockError::WouldBlock) => {
                ensure!(
                    !cancel()?,
                    "run cancelled while waiting for baseline snapshots"
                );
                std::thread::sleep(std::time::Duration::from_millis(40));
            }
            Err(std::fs::TryLockError::Error(err)) => return Err(err.into()),
        }
    }
    let snapshot = SnapshotCommand {
        project,
        work_area: candidate.worktree.parent().context("missing work area")?,
        output_dir: settings.snapshot_dir.as_deref().unwrap_or("{out_dir}"),
        argv,
        setup: setup.and_then(|s| s.command.as_ref()),
    };
    if !saved.try_exists()? {
        let tmp = tempfile::tempdir_in(&cache)?;
        let next = tmp.path().join("images");
        snapshot.capture(&project.base, &next, MAX_IMAGES, &mut run)?;
        fs::rename(next, &saved)?;
    }
    let artifact = tempfile::Builder::new()
        .prefix(&format!("{}-{}-", gate.task, gate.attempt))
        .tempdir_in(visual)?;
    let left = artifact.path().join("baseline");
    let right = artifact.path().join("candidate");
    let baseline = copy_images(&saved, Path::new(""), &left, MAX_IMAGES)?;
    drop(lock);
    let candidates = snapshot.capture(
        &candidate.commit,
        &right,
        MAX_IMAGES - baseline.len(),
        &mut run,
    )?;
    let mut pairs = Vec::new();
    for name in baseline.union(&candidates) {
        let a = baseline
            .contains(name)
            .then(|| image_bytes(&left, name))
            .transpose()?;
        let b = candidates
            .contains(name)
            .then(|| image_bytes(&right, name))
            .transpose()?;
        let status = match (&a, &b) {
            (None, Some(_)) => "added",
            (Some(_), None) => "removed",
            (Some(a), Some(b)) if a == b => "unchanged",
            _ => "changed",
        };
        let ad = a.as_deref().and_then(dimensions);
        let bd = b.as_deref().and_then(dimensions);
        pairs.push(VisualPair {
            name: name.to_str().context("snapshot name is not UTF-8")?.into(),
            baseline_path: a.as_ref().map(|_| left.join(name)),
            candidate_path: b.as_ref().map(|_| right.join(name)),
            baseline_sha256: a.as_deref().map(sha256_hex),
            candidate_sha256: b.as_deref().map(sha256_hex),
            baseline_width: ad.map(|v| v.0),
            baseline_height: ad.map(|v| v.1),
            candidate_width: bd.map(|v| v.0),
            candidate_height: bd.map(|v| v.1),
            changed: status != "unchanged",
            status: status.into(),
        });
    }
    Ok(Capture {
        pairs,
        directory: Some(artifact),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::IntegrateOptions;
    use clap::Parser;

    #[test]
    fn optional_start_argv_round_trips_and_invalid_paths_are_rejected() -> Result<()> {
        let cli = crate::Cli::try_parse_from([
            "qiao",
            "start",
            "--snapshot-command",
            r#"["tool","-c","two words",""]"#,
            "--snapshot-dir",
            "{out_dir}/screens",
            "--preview-command",
            r#"["run","--probe"]"#,
        ])?;
        let crate::Action::Start { opts, .. } = cli.command else {
            unreachable!()
        };
        let wire = serde_json::to_value(&opts)?;
        assert_eq!(
            wire["snapshot_command"],
            serde_json::json!(["tool", "-c", "two words", ""])
        );
        let restored: crate::RunOptions = serde_json::from_value(wire)?;
        assert_eq!(restored, opts);
        restored.validate()?;
        let old: crate::RunOptions = serde_json::from_str(r#"{"check":["true"]}"#)?;
        assert!(
            !serde_json::to_value(&old)?
                .as_object()
                .unwrap()
                .contains_key("preview_command")
        );
        for dir in ["/outside", "../escape", "{out_dir}/../escape", ".git/shots"] {
            let settings = Options {
                snapshot_dir: Some(dir.into()),
                ..Default::default()
            };
            assert!(settings.validate().is_err(), "{dir}");
        }
        Ok(())
    }

    #[test]
    fn integrator_runs_both_commits_and_a_failed_runtime_probe_blocks_evidence() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let repo = tmp.path().join("source");
        fs::create_dir(&repo)?;
        git::git(&repo, &["init", "-b", "main"])?;
        fs::write(repo.join("scene"), "baseline")?;
        git::git(&repo, &["add", "."])?;
        git::git(&repo, &["commit", "-m", "initial"])?;
        let project = git::project(&repo)?;
        let tree = git::worktree(&project, &tmp.path().join("worker"))?;
        fs::write(tree.join("scene"), "candidate")?;
        let worker = git::capture(&project, &tree, "scene")?;
        let db = tmp.path().join("run.sqlite");
        let mut inbox = Inbox::open(&db)?;
        let flow = serde_json::from_value(serde_json::json!({"nodes":[
            {"id":"scene","agent":"codex","instruction":"update the scene"},
            {"id":"verify","agent":"integrator","needs":["scene"],"instruction":"check the scene"}
        ]}))?;
        inbox.submit_pipeline(&flow, "Review the scene", Some(&project))?;
        let coding = inbox.claim("codex")?.context("coding claim")?;
        inbox.finish(
            coding.id,
            coding.token.as_deref().unwrap(),
            &serde_json::to_string(&worker)?,
        )?;
        let integration = inbox.claim("integrator")?.context("integration claim")?;
        qiao_core::state_machine::control_dir(&db)?;
        let mut settings = Options {
            snapshot_command: Some(vec![
                "sh".into(),
                "-c".into(),
                r#"printf '<svg><title>%s</title></svg>' "$(cat scene)" > "$1/scene.svg""#.into(),
                "fixture".into(),
                "{out_dir}".into(),
            ]),
            snapshot_dir: Some("{out_dir}/screens".into()),
            preview_command: Some(vec!["true".into()]),
        };
        let run = |name: &str, settings: &Options| {
            git::integrate_cancellable_with_options(
                &project,
                &tmp.path().join(name),
                std::slice::from_ref(&worker),
                &["true".into()],
                IntegrateOptions {
                    visual: Some(Gate {
                        db: &db,
                        task: 2,
                        attempt: 1,
                        settings,
                    }),
                    ..Default::default()
                },
                &|_| Ok(()),
                &|| Ok(false),
                &|_, _, _| Ok(()),
            )
        };
        let ready = run("integration", &settings)?;
        let pair = &ready.verification.as_ref().unwrap().pairs[0];
        assert_eq!(pair.status, "changed");
        assert!(fs::read_to_string(pair.baseline_path.as_ref().unwrap())?.contains("baseline"));
        assert!(fs::read_to_string(pair.candidate_path.as_ref().unwrap())?.contains("candidate"));
        let retained = pair.candidate_path.clone().unwrap();
        drop(ready);
        assert!(
            !retained.exists(),
            "unpublished staged artifacts were retained"
        );
        let checked = run("published", &settings)?;
        let expected = serde_json::to_value(&checked.verification.as_ref().unwrap().pairs)?;
        let result = crate::delivery_ext::AttemptResult::verified(checked)?;
        result.finish(
            &mut inbox,
            &integration,
            integration.token.as_deref().unwrap(),
        )?;
        assert_eq!(preview(&db, integration.id, Some(1))?["pairs"], expected);
        settings.preview_command = Some(vec!["false".into()]);
        assert!(run("fails", &settings).is_err());
        let admin = git::git(
            &tmp.path().join("fails"),
            &["rev-parse", "--absolute-git-dir"],
        )?;
        assert!(!Path::new(&admin).join("qiao-integration.json").exists());
        assert_eq!(git::git(&repo, &["rev-parse", "HEAD"])?, project.base);
        Ok(())
    }
}
