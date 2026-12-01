//! Native execution of the same frozen review dossier supplied to MCP claimants.
use crate::git;
use anyhow::{Context, Result, ensure};
use qiao_core::{Inbox, Task, pipeline::Project, review_loop::ReviewVerdict};
use std::path::{Path, PathBuf};

pub(super) fn run(
    inbox: &Inbox,
    task: &Task,
    project: Option<&Project>,
    destination: impl FnOnce(i64, u32) -> Option<PathBuf>,
    read_only: impl FnOnce(&Path) -> Result<String>,
) -> Result<String> {
    let token = task.token.as_deref().context("missing review receipt")?;
    let output = if let Some(base) = inbox.review_base(task.id, token)? {
        let project = project.context("review requires its pinned Git project")?;
        let attempt = inbox.claimed_attempt_number(task.id, token)?;
        let path = match destination(task.id, attempt) {
            Some(path) => path,
            None => {
                let mut dir = inbox.database_path()?.with_extension("worktrees");
                if git::destination(&dir)?.starts_with(&project.root) {
                    let uuid = inbox.run_uuid()?.context("missing review run identifier")?;
                    dir = std::env::temp_dir().join(format!("qiao-reviews-{uuid}"));
                }
                let dir = crate::runner::work_directory(&dir, Some(project))?;
                dir.join(format!("{}-review-{attempt}", task.id))
            }
        };
        let tree = git::worktree_at(project, &path, &base)?;
        git::bind_owner(inbox, task.id, &tree)?;
        inbox.record_local_worktree(task.id, token, &tree)?;
        git::verify_review_tree(project, &tree, &base)?;
        let output = read_only(&tree);
        git::verify_review_tree(project, &tree, &base)?;
        output?
    } else {
        let empty = tempfile::tempdir()?;
        let output = read_only(empty.path());
        ensure!(
            empty.path().read_dir()?.next().is_none(),
            "read-only reviewer modified its directory"
        );
        output?
    };
    Ok(serde_json::to_string(&ReviewVerdict::parse(&output)?)?)
}

/// Only an actual command failure in a configured test step is eligible.
#[derive(Debug)]
pub(crate) struct FailedCheck(pub String);

impl std::fmt::Display for FailedCheck {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for FailedCheck {}

pub(super) fn require_approval(inbox: &Inbox) -> Result<()> {
    if !inbox.review_gate_passed()? {
        if let Some(reason) = inbox.heal_status()?.exhausted_reason {
            anyhow::bail!(
                "model review requires changes; auto_heal_budget_exhausted ({reason}); inspect review-verdicts and heal-status"
            );
        }
        anyhow::bail!(
            "model review requires an approving verdict; inspect review-verdicts and heal-status"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use qiao_core::retry::NativeLineage;
    use qiao_protocol::lineage::ProcessInstance;
    use serde_json::json;
    use std::{fs, process::Command};

    #[test]
    fn pinned_review_rechecks_both_candidates_and_delivers_only_the_approved_commit() -> Result<()>
    {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path().canonicalize()?;
        let repo = dir.join("repo");
        fs::create_dir(&repo)?;
        for args in [
            vec!["init", "-q", "-b", "main"],
            vec![
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@localhost",
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "commit.gpgSign=false",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "base",
            ],
        ] {
            ensure!(
                Command::new("git")
                    .current_dir(&repo)
                    .args(args)
                    .status()?
                    .success(),
                "fixture repository"
            );
        }
        let project = git::project(&repo)?;
        let db = dir.join("run.sqlite");
        let mut inbox = Inbox::open(&db)?;
        let flow = serde_json::from_value(
            json!({"auto_heal":{"max_revisions":1,"on_review_reject":true},"nodes":[
                {"id":"code","agent":"codex","instruction":"implement"},
                {"id":"test","agent":"integrator","instruction":"test","needs":["code"]},
                {"id":"audit","agent":"claude","role":"review","instruction":"inspect","needs":["test"]}
            ]}),
        )?;
        let ids = inbox.submit_pipeline(&flow, "original requirement", Some(&project))?;
        let mut previous = None;
        for (attempt, value) in [(1, "broken"), (2, "fixed")] {
            let task = inbox.claim("codex")?.unwrap();
            let tree = git::worktree_with_inputs(
                &project,
                &dir.join(format!("code-{attempt}")),
                previous.as_ref(),
                &[],
            )?;
            fs::write(tree.join("answer"), format!("{value}\n"))?;
            fs::write(tree.join(".env"), "should-stay-private")?;
            let code = git::capture(&project, &tree, "coding fixture")?;
            inbox.finish(
                task.id,
                task.token.as_ref().unwrap(),
                &serde_json::to_string(&code)?,
            )?;
            let check = inbox.claim("integrator")?.unwrap();
            let token = check.token.as_ref().unwrap();
            let tested = git::integrate_cancellable_with_options(
                &project,
                &dir.join(format!("test-{attempt}")),
                std::slice::from_ref(&code),
                &[
                    "sh".into(),
                    "-c".into(),
                    "test -s answer && echo suite-passed && echo API_KEY=fixture-private-log"
                        .into(),
                ],
                Default::default(),
                &|_| Ok(()),
                &|| Ok(false),
                &|cwd, pid, log| {
                    // Exercise real log binding and Git checks with a deterministic process identity.
                    inbox.record_tracked_launch_with_log(
                        check.id,
                        token,
                        cwd,
                        NativeLineage {
                            root: ProcessInstance { pid, generation: 1 },
                            boot: "fixture".into(),
                            host: "fixture".into(),
                            observer: "fixture".into(),
                            descendants: vec![],
                        },
                        Some(log),
                    )
                },
            )?;
            inbox.finish(check.id, token, &serde_json::to_string(&tested)?)?;
            let review = inbox.claim("claude")?.unwrap();
            assert_eq!(
                inbox
                    .review_base(review.id, review.token.as_ref().unwrap())?
                    .as_deref(),
                Some(tested.commit.as_str())
            );
            let reply = run(
                &inbox,
                &review,
                Some(&project),
                |_, _| Some(dir.join(format!("audit-{attempt}"))),
                |cwd| {
                    assert_ne!(cwd, repo);
                    assert_eq!(
                        fs::read_to_string(cwd.join("answer"))?,
                        format!("{value}\n")
                    );
                    for field in [
                        "original requirement",
                        "code",
                        "+++ b/answer",
                        "suite-passed",
                        &format!("+{value}"),
                    ] {
                        assert!(review.instruction.contains(field), "missing {field}");
                    }
                    assert!(
                        !review.instruction.contains("fixture-private-log")
                            && !review.instruction.contains("should-stay-private")
                    );
                    Ok(if attempt == 1 {
                        json!({"verdict":"changes_requested","summary":"Fix the answer","findings":[
                        {"severity":"critical","file":"answer","line":1,"comment":"Use fixed"}]})
                    } else {
                        json!({"verdict":"approve","summary":"Verified","findings":[]})
                    }
                    .to_string())
                },
            )?;
            inbox.finish(review.id, review.token.as_ref().unwrap(), &reply)?;
            assert_eq!(inbox.advance_auto_heal(git::validate_commit)?, attempt == 1);
            previous = Some(code);
        }
        let candidate = inbox.active_review_candidate()?.unwrap();
        assert!(inbox.review_gate_passed()? && !repo.join("answer").exists());
        crate::backend::approve(
            &db,
            &repo,
            ids["test"],
            &candidate.commit_oid,
            candidate.review_revision,
            Default::default(),
        )?;
        assert_eq!(fs::read_to_string(repo.join("answer"))?, "fixed\n");
        assert_eq!(inbox.review_verdicts()?.len(), 2);
        let tree = dir.join("audit-2");
        fs::write(tree.join("unexpected"), "untracked")?;
        assert!(git::verify_review_tree(&project, &tree, &candidate.commit_oid).is_err());
        Ok(())
    }
}
