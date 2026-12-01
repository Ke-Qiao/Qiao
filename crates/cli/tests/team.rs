//! Exercise the public CLI and real Git, with deterministic local worker executables.
use anyhow::{Context, Result, ensure};
use qiao_core::inbox::Inbox;
use serde_json::Value;
use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Command};

fn output(cmd: &mut Command) -> Result<String> {
    let result = cmd.output()?;
    ensure!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    Ok(String::from_utf8(result.stdout)?.trim().to_owned())
}

fn script(path: &Path, content: &str) -> Result<()> {
    fs::write(path, content)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

#[test]
fn team_pipeline_keeps_main_untouched_until_exact_tested_commit_is_approved() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let repo = dir.path().join("repo");
    fs::create_dir(&repo)?;
    let git = |args: &[&str]| output(Command::new("git").current_dir(&repo).args(args));
    git(&["init", "-b", "main"])?;
    git(&[
        "-c",
        "core.hooksPath=/dev/null",
        "-c",
        "commit.gpgSign=false",
        "-c",
        "user.name=Tests",
        "-c",
        "user.email=test@localhost",
        "commit",
        "--allow-empty",
        "-m",
        "start",
    ])?;
    let base = git(&["rev-parse", "HEAD"])?;
    let db = dir.path().join("run.sqlite");
    let artifacts = dir.path().join("workers");
    let claude = dir.path().join("claude");
    let codex = dir.path().join("codex");
    // Each native invocation must enter before the other can finish its first assignment.
    let rendezvous = dir.path().join("rendezvous");
    script(
        &rendezvous,
        r#"#!/bin/sh
set -eu
cd "$(dirname "$0")"
touch "$1.entered"
for _ in $(seq 1 200); do
    if test -f "$2.entered"; then exit 0; fi
    sleep 0.05
done
echo "Timed out waiting for $2 to enter" >&2
exit 1
"#,
    )?;
    script(
        &claude,
        r#"#!/bin/sh
set -eu
input=$(cat)
case "$input" in *contract-42*) ;; *) exit 3;; esac
"$QIAO_TEST_RENDEZVOUS" claude codex
case "$input" in *"add revision marker"*) test -f page; echo yes > reviewed;; esac
echo ok > page
echo '{"type":"result","is_error":false,"subtype":"success","result":"Created page"}'
"#,
    )?;
    script(
        &codex,
        r#"#!/bin/sh
set -eu
if [ "$1" = mcp ]; then echo '[]'; exit 0; fi
input=$(cat)
case "$input" in *contract-42*) ;; *) exit 3;; esac
"$QIAO_TEST_RENDEZVOUS" codex claude
echo ok > api
echo '{"type":"item.completed","item":{"type":"agent_message","text":"Created api"}}'
echo '{"type":"turn.completed"}'
"#,
    )?;
    let cli = || {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_qiao"));
        cmd.arg("--db")
            .arg(&db)
            .env("QIAO_TEST_RENDEZVOUS", &rendezvous)
            .env("QIAO_CLAUDE_BIN", &claude)
            .env("QIAO_CODEX_BIN", &codex);
        cmd
    };
    let template = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/mcp-team.json");
    let ids: Value = serde_json::from_str(&output(
        cli()
            .args(["pipeline", "--file"])
            .arg(template)
            .arg("--project")
            .arg(&repo)
            .arg("Build a status page"),
    )?)?;
    let drive = || {
        cli()
            .arg("drive")
            .arg("--project")
            .arg(&repo)
            .arg("--work-dir")
            .arg(&artifacts)
            .args([
                "--",
                "/bin/sh",
                "-c",
                "test -f page && test -f api && cmp page api",
            ])
            .output()
    };
    assert_eq!(drive()?.status.code(), Some(2));
    assert!(fs::read_dir(&artifacts)?.next().is_none());
    let mut inbox = Inbox::open(&db)?;
    let plan = inbox.claim("agy")?.unwrap();
    inbox.finish(plan.id, &plan.token.unwrap(), "contract-42")?;
    let wrong_mode = cli()
        .args(["work", "--agent", "codex", "--project"])
        .arg(&repo)
        .output()?;
    assert!(!wrong_mode.status.success());
    assert_eq!(
        inbox.get(ids["backend"].as_i64().unwrap())?.status,
        "queued"
    );
    let invalid_dir = repo.join("worktrees");
    let wrong_dir = cli()
        .args(["drive", "--project"])
        .arg(&repo)
        .arg("--work-dir")
        .arg(&invalid_dir)
        .args(["--", "true"])
        .output()?;
    assert!(!wrong_dir.status.success());
    assert!(!invalid_dir.exists());
    assert_eq!(drive()?.status.code(), Some(2));
    assert_eq!(git(&["rev-parse", "HEAD"])?, base);
    assert!(!repo.join("page").exists());
    let report = inbox.claim("agy")?.unwrap();
    assert!(report.instruction.contains("commit"));
    inbox.finish(report.id, &report.token.unwrap(), "Ready to review")?;
    assert!(drive()?.status.success());
    let id = ids["test"].as_i64().context("missing integrator id")?;
    let review = |id: i64| -> Result<Value> {
        Ok(serde_json::from_str(&output(
            cli().args(["review", &id.to_string()]),
        )?)?)
    };
    let old = review(id)?;
    assert!(
        old["diff"]
            .as_str()
            .unwrap()
            .contains("diff --git a/api b/api")
    );
    assert!(old["check_log"].as_str().unwrap().contains("Exit"));
    let frontend = ids["frontend"].as_i64().unwrap();
    let reviewed_node = review(frontend)?;
    assert_eq!(reviewed_node["attempt"], 1);
    let backend = review(ids["backend"].as_i64().unwrap())?;
    let candidate = old["commit"].as_str().unwrap();
    for (node, file) in [(&reviewed_node, "page"), (&backend, "api")] {
        let commit = node["commit"].as_str().unwrap();
        assert_eq!(git(&["show", "-s", "--format=%P", commit])?, base);
        assert_eq!(git(&["diff", "--name-only", &base, commit])?, file);
        git(&["merge-base", "--is-ancestor", commit, candidate])?;
    }
    output(cli().args([
        "revise",
        &frontend.to_string(),
        "--expected-attempt",
        "1",
        "add revision marker",
    ]))?;
    assert_eq!(drive()?.status.code(), Some(2));
    let report = inbox.claim("agy")?.unwrap();
    inbox.finish(report.id, &report.token.unwrap(), "Reviewed second version")?;
    assert_eq!(inbox.attempt_number(ids["backend"].as_i64().unwrap())?, 1);
    assert_eq!(inbox.attempt_number(frontend)?, 2);
    let change = review(id)?;
    assert_eq!(change["attempt"], 2);
    assert!(
        change["diff"]
            .as_str()
            .unwrap()
            .contains("diff --git a/reviewed b/reviewed")
    );
    let revision = change["review_revision"]
        .as_i64()
        .context("no review revision")?;
    let patch = cli()
        .args(["export-patch", "--task", &id.to_string()])
        .output()?;
    ensure!(
        patch.status.success(),
        "{}",
        String::from_utf8_lossy(&patch.stderr)
    );
    assert!(patch.stdout.starts_with(b"diff --git ") && patch.stdout.ends_with(b"\n"));
    let file = dir.path().join("candidate.patch");
    fs::write(&file, patch.stdout)?;
    git(&["apply", "--check", file.to_str().unwrap()])?;
    let old_revision = old["review_revision"]
        .as_i64()
        .context("no prior review revision")?;
    assert!(revision > old_revision);
    assert!(reviewed_node["review_revision"].is_null());
    let approve = |expected: &str, rev: i64| {
        cli()
            .arg("approve")
            .arg("--project")
            .arg(&repo)
            .arg("--task")
            .arg(id.to_string())
            .arg("--expect")
            .arg(expected)
            .arg("--review-revision")
            .arg(rev.to_string())
            .output()
    };
    assert!(!approve(&base, revision)?.status.success());
    assert!(
        !approve(old["commit"].as_str().unwrap(), old_revision)?
            .status
            .success()
    );
    assert!(
        !approve(change["commit"].as_str().unwrap(), old_revision)?
            .status
            .success()
    );
    let result = approve(change["commit"].as_str().unwrap(), revision)?;
    ensure!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let receipt: Value = serde_json::from_slice(&result.stdout)?;
    assert_eq!(receipt["approved"], change["commit"]);
    assert_eq!(receipt["review_revision"], revision);
    assert_eq!(fs::read_to_string(repo.join("page"))?, "ok\n");
    assert_eq!(fs::read_to_string(repo.join("api"))?, "ok\n");
    assert_eq!(git(&["status", "--porcelain"])?, "");
    Ok(())
}
