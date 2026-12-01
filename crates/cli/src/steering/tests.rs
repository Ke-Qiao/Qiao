use super::*;
use qiao_core::state_machine::GuidanceEffectMode;
use std::{
    io::{BufRead, BufReader, Read},
    os::unix::{
        fs::{MetadataExt, PermissionsExt},
        process::{CommandExt, ExitStatusExt},
    },
    process::{Child, Command, ExitStatus, Stdio},
};

/// Keep a real process alive on stdin and reap it even if an assertion fails.
struct WaitingChild(Child);

impl WaitingChild {
    fn in_group(pgid: i32) -> Result<Self> {
        Ok(Self(
            Command::new("/bin/cat")
                .process_group(pgid)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .spawn()?,
        ))
    }

    fn in_new_session(mut command: Command) -> Result<Self> {
        // SAFETY: the child only calls the async-signal-safe setsid before exec.
        unsafe {
            command.pre_exec(|| nix::unistd::setsid().map(|_| ()).map_err(Into::into));
        }
        Ok(Self(
            command
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()?,
        ))
    }

    fn identity(&self) -> Result<ProcessInstance> {
        process_tree::identify_descendant(self.0.id())?.context("fixture exited")
    }

    fn finish(&mut self) -> Result<ExitStatus> {
        drop(self.0.stdin.take());
        Ok(self.0.wait()?)
    }
}

impl Drop for WaitingChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn orphan_live_leader_requires_matching_birth_and_group_before_signalling() -> Result<()> {
    let mut replacement = WaitingChild::in_new_session(Command::new("/bin/cat"))?;
    let mut old = replacement.identity()?;
    old.generation ^= 1;
    kill_verified(old, true)?;
    assert!(replacement.finish()?.success());

    let group = WaitingChild::in_group(0)?;
    let mut member = WaitingChild::in_group(i32::try_from(group.0.id())?)?;
    kill_verified(member.identity()?, true)?;
    assert!(member.finish()?.success());

    // Both shell processes inherit the pipe. A surviving child replies upon release.
    let mut shell = Command::new("/bin/sh");
    shell.args([
        "-c",
        "exec 3<&0\n(echo ready; if read -r reply <&3; then echo survived; fi) &\nwait",
    ]);
    let mut leader = WaitingChild::in_new_session(shell)?;
    let mut output = BufReader::new(leader.0.stdout.take().unwrap());
    let mut line = String::new();
    output.read_line(&mut line)?;
    assert_eq!(line, "ready\n");
    kill_verified(leader.identity()?, true)?;
    let _ = leader.0.stdin.as_mut().unwrap().write_all(b"release\n");
    assert_eq!(leader.finish()?.signal(), Some(nix::libc::SIGKILL));
    line.clear();
    output.read_to_string(&mut line)?;
    assert!(line.is_empty());
    Ok(())
}

#[test]
fn orphan_reaped_leader_signals_only_matching_survivors_and_rechecks() -> Result<()> {
    let mut leader = WaitingChild::in_group(0)?;
    let root = leader.identity()?;
    let pgid = i32::try_from(root.pid)?;
    let mut survivor = WaitingChild::in_group(pgid)?;
    let member = survivor.identity()?;
    let mut bystander = WaitingChild::in_group(pgid)?;
    let mut reused = bystander.identity()?;
    reused.generation ^= 1;
    let lineage = NativeLineage {
        host: String::new(),
        boot: String::new(),
        observer: String::new(),
        root,
        descendants: vec![],
    };
    let mut polls = 0;
    let result = stop_orphan(&lineage, |known| {
        polls += 1;
        let observed = match polls {
            1 => {
                // The leader exits between a liveness snapshot and getpgid.
                assert!(leader.finish()?.success());
                vec![root, member]
            }
            2 => {
                assert_eq!(known.descendants, vec![member]);
                vec![member, reused]
            }
            3 => anyhow::bail!("process membership changed during inspection"),
            _ => {
                assert!(known.descendants.contains(&reused));
                if survivor.0.try_wait()?.is_some() {
                    vec![]
                } else {
                    vec![member]
                }
            }
        };
        Ok(ProcessCheck {
            refusal: (!observed.is_empty()).then(|| "live native process".into()),
            observed,
        })
    })?;
    assert!(result.refusal.is_none() && polls >= 4);
    assert_eq!(survivor.finish()?.signal(), Some(nix::libc::SIGKILL));
    // Both the old PGID and a stale observation name this bystander.
    assert!(bystander.finish()?.success());
    Ok(())
}

#[test]
fn orphan_unresolved_membership_still_refuses_at_the_deadline() -> Result<()> {
    let mut child = WaitingChild::in_group(0)?;
    let lineage = NativeLineage {
        host: String::new(),
        boot: String::new(),
        observer: String::new(),
        root: child.identity()?,
        descendants: vec![],
    };
    let mut polls = 0;
    let outcome = stop_orphan(&lineage, |_| {
        polls += 1;
        Ok(ProcessCheck {
            observed: vec![],
            refusal: Some("cannot exclude a live descendant".into()),
        })
    })?;
    assert!(polls > 1);
    assert_eq!(
        outcome.refusal.as_deref(),
        Some("cannot exclude a live descendant")
    );
    assert!(child.finish()?.success());
    Ok(())
}

fn project(root: &Path) -> Result<Project> {
    let repo = root.join("repo");
    fs::create_dir(&repo)?;
    git::git(&repo, &["init", "-b", "main"])?;
    git::git(&repo, &["commit", "--allow-empty", "-m", "baseline"])?;
    git::project(&repo)
}

#[test]
fn sidecar_replaces_a_private_file_and_tracks_delivery_separately_from_ack() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let project = project(tmp.path())?;
    let db = tmp.path().join("run.db");
    let mut inbox = Inbox::open(&db)?;
    let id = inbox.enqueue("codex", "work")?.id;
    let token = inbox.claim("codex")?.unwrap().token.unwrap();
    let tree = git::worktree(&project, &tmp.path().join("attempt"))?;
    let file = NativeGuidance::new(&tree)?;
    file.refresh(&inbox, id, &token)?;
    let empty = File::open(&file.path)?;
    let receipt = inbox.operator_inject_guidance(
        id,
        Some(1),
        "protect the existing API",
        GuidanceEffectMode::SupplementInFlight,
        false,
    )?;
    file.refresh(&inbox, id, &token)?;
    let meta = fs::metadata(&file.path)?;
    assert_ne!(empty.metadata()?.ino(), meta.ino());
    assert_eq!(meta.permissions().mode() & 0o777, 0o600);
    assert!(fs::read_to_string(&file.path)?.contains("protect the existing API"));
    assert_eq!(fs::read_to_string(tree.join(".git"))?.lines().count(), 1);
    assert!(git::git(&tree, &["status", "--porcelain", "-uall"])?.is_empty());
    assert_eq!(inbox.list_guidance(id)?[0].status, "delivered");
    inbox.record_operator_delivery(id, &token, &[receipt.guidance_id], true)?;
    file.refresh(&inbox, id, &token)?;
    assert_eq!(meta.ino(), fs::metadata(&file.path)?.ino());
    assert_eq!(inbox.list_guidance(id)?[0].status, "acked");
    Ok(())
}

#[test]
fn human_candidate_runs_real_git_integration_review_and_approval() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let project = project(tmp.path())?;
    let db = tmp.path().join("run.db");
    let mut inbox = Inbox::open(&db)?;
    let flow = serde_json::from_value(json!({"nodes":[
        {"id":"worker","agent":"agy","role":"code","instruction":"implement"},
        {"id":"test","agent":"integrator","needs":["worker"],"instruction":"check"}
    ]}))?;
    let ids = inbox.submit_pipeline(&flow, "test", Some(&project))?;
    let id = ids["worker"];
    let claim = inbox.claim_external_code(id, 1)?.unwrap();
    let token = claim.token.unwrap();
    let tree = git::worktree(&project, &tmp.path().join("worker"))?;
    git::bind_owner(&inbox, id, &tree)?;
    inbox.record_external_worktree(id, 1, &token, &tree)?;
    inbox.fail(id, &token, "retained worktree")?;
    assert_eq!(inbox.get(ids["test"])?.status, "blocked");
    fs::write(tree.join("human"), "verified\n")?;
    let patch = human_patch(
        &db,
        HumanPatch {
            task: id,
            expected_attempt: 1,
            summary: Some("human candidate".into()),
        },
    )?;
    assert_eq!(inbox.get(ids["test"])?.status, "queued");
    let change: git::Change = serde_json::from_str(inbox.get(id)?.result.as_deref().unwrap())?;
    let claim = inbox.claim("integrator")?.unwrap();
    let integrated = git::integrate(
        &project,
        &tmp.path().join("integration"),
        &[change],
        &[
            "/bin/sh".into(),
            "-c".into(),
            "test \"$(cat human)\" = verified".into(),
        ],
    )?;
    git::check_ancestor(
        &project.root,
        patch["commit"].as_str().unwrap(),
        &integrated.commit,
    )?;
    inbox.finish(
        claim.id,
        claim.token.as_deref().unwrap(),
        &serde_json::to_string(&integrated)?,
    )?;
    let review = backend::review_json(&db, claim.id)?;
    assert_eq!(review["commit"], integrated.commit);
    assert!(!project.root.join("human").exists());
    backend::approve(
        &db,
        &project.root,
        claim.id,
        &integrated.commit,
        review["review_revision"].as_i64().unwrap(),
        Default::default(),
    )?;
    assert_eq!(
        fs::read_to_string(project.root.join("human"))?,
        "verified\n"
    );
    assert!(
        inbox
            .operator_inject_guidance(id, None, "late", GuidanceEffectMode::NextAttempt, false)
            .is_err()
    );
    assert!(inbox.operator_attempt(id, 1).is_err());
    assert!(
        inbox
            .events(0, 100)?
            .iter()
            .any(|e| e.kind == "human_patched")
    );
    Ok(())
}

#[test]
fn human_patches_and_retained_takeovers_obey_the_original_contract() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let project = project(tmp.path())?;
    let db = tmp.path().join("run.db");
    let mut inbox = Inbox::open(&db)?;
    let flow = serde_json::from_value(json!({"nodes":[
        {"id":"spec","agent":"agy","role":"code","instruction":"write the test",
         "lock_created_paths":true,"verify_red_check":["sh","-c","test -f implementation"]},
        {"id":"code","agent":"agy","role":"code","needs":["spec"],"instruction":"implement"}
    ]}))?;
    let ids = inbox.submit_pipeline(&flow, "preserve the test", Some(&project))?;
    let mut claim_tree = |id, name| -> Result<_> {
        let token = inbox.claim_external_code(id, 1)?.unwrap().token.unwrap();
        let base = inbox.claimed_external_code_base(id, 1, &token)?;
        let tree = git::worktree_at(&project, &tmp.path().join(name), &base)?;
        git::bind_owner(&inbox, id, &tree)?;
        inbox.record_external_worktree(id, 1, &token, &tree)?;
        Ok(tree)
    };
    let patch = |task| {
        human_patch(
            &db,
            HumanPatch {
                task,
                expected_attempt: 1,
                summary: None,
            },
        )
    };
    let spec = claim_tree(ids["spec"], "spec")?;
    fs::write(spec.join("contract"), "original")?;
    fs::write(spec.join("implementation"), "premature")?;
    assert!(
        format!("{:#}", patch(ids["spec"]).unwrap_err())
            .contains("contract_red_check_unexpectedly_passed")
    );
    fs::remove_file(spec.join("implementation"))?;
    patch(ids["spec"])?;

    let id = ids["code"];
    let tree = claim_tree(id, "code")?;
    let locks = inbox.contract_locks()?;
    assert!(locks.locks[0].red_verified && locks.locks[0].active);
    assert_eq!(locks.locks[0].locked_paths, ["contract"]);
    fs::write(tree.join("contract"), "weakened")?;
    assert!(format!("{:#}", patch(id).unwrap_err()).contains("contract_path_violation"));
    assert_eq!(inbox.get(id)?.status, "claimed");

    let op = serde_json::from_value(
        json!({"task":id,"expected_attempt":1,"to":"claude","preserve_worktree":true}),
    )?;
    let saved = takeover(&db, op)?;
    let token = inbox.claim("claude")?.unwrap().token.unwrap();
    let base = saved["handoff_commit"].as_str().unwrap();
    let restored = git::worktree_at(&project, &tmp.path().join("restored"), base)?;
    let verify = || -> Result<_> {
        let change = git::capture(&project, &restored, "continue the handoff")?;
        git::verify_contract_capture(
            inbox.contract_gate(id)?.unwrap(),
            &inbox,
            id,
            &token,
            base,
            &change,
        )?;
        Ok(serde_json::to_string(&change)?)
    };
    assert!(format!("{:#}", verify().unwrap_err()).contains("contract_path_violation"));
    fs::write(restored.join("contract"), "original")?;
    fs::write(restored.join("implementation"), "done")?;
    let change = verify()?;
    assert_eq!(
        inbox.finish_local_worker(id, &token, &change)?.status,
        "completed"
    );
    assert_eq!(inbox.contract_locks()?.violations.len(), 2);
    Ok(())
}
