//! Offline operator workflow. Deterministic coding tasks and a completed integration
//! provide the starting review. All review, replay, visual and delivery operations use qiao.
use anyhow::{Context, Result, ensure};
use qiao_core::{
    Inbox,
    activity::{ActivityKind, Observation, TokenUsage},
    crypto::sha256_hex,
    pipeline::Project,
    retry::CheckLogIdentity,
    review_evidence::Verification,
};
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};

fn output(out: Output) -> Result<String> {
    ensure!(
        out.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
    );
    Ok(String::from_utf8(out.stdout)?.trim_end().into())
}
fn git(dir: &Path, args: &[&str]) -> Result<String> {
    output(
        Command::new("git")
            .current_dir(dir)
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@localhost",
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "commit.gpgSign=false",
            ])
            .args(args)
            .output()?,
    )
}
fn private(path: &Path, data: &[u8]) -> Result<()> {
    fs::write(path, data)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    Ok(())
}
const CHECK: &str = r#"set -eu; test -f 'left [1].txt'; test -f right.txt; test ! -f "$FIXTURE/check-fails"; git rev-parse HEAD >> "$FIXTURE/checks"; echo checked"#;
const SNAPSHOT: &str = r#"set -eu
out=$1
test "$out" = "$QIAO_SNAPSHOT_DIR"
mkdir -p "$out/screens"
git rev-parse HEAD >> "$FIXTURE/captures"
cp one.png "$out/stable.png"
if test -f right.txt; then
  cp two.png "$out/screens/changed.png"
  cp two.png "$out/added.png"
else
  cp one.png "$out/screens/changed.png"
  cp one.png "$out/removed.png"
fi
if test -f "$FIXTURE/link"; then ln -s "$FIXTURE/outside.png" "$out/linked.png"; fi
if test -f "$FIXTURE/hardlink"; then ln "$out/stable.png" "$out/alias.png"; fi
if test -f "$FIXTURE/fifo"; then mkfifo "$out/pipe.png"; fi
if test -f "$FIXTURE/oversized"; then dd if=/dev/zero of="$out/big.png" bs=1048576 count=17 2>/dev/null; fi
n=0
if test -f "$FIXTURE/too-many"; then n=33; fi
if test -f "$FIXTURE/combined-limit" && test -f right.txt; then n=27; fi
i=0; while test "$i" -lt "$n"; do cp one.png "$out/$i.png"; i=$((i+1)); done"#;

struct Run {
    _tmp: tempfile::TempDir,
    dir: PathBuf,
    repo: PathBuf,
    db: PathBuf,
    base: String,
    original: String,
}
impl Run {
    fn cmd(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_qiao"));
        cmd.arg("--db")
            .arg(&self.db)
            .current_dir(&self.dir)
            .env("FIXTURE", &self.dir)
            .env("XDG_CONFIG_HOME", self.dir.join("config"))
            .env("QIAO_MODEL_CATALOG", self.dir.join("catalog"))
            .env_remove("QIAO_ON_EXTERNAL_READY");
        cmd
    }
    fn cli(&self, args: &[&str]) -> Result<Value> {
        Ok(serde_json::from_str(&output(
            self.cmd().args(args).output()?,
        )?)?)
    }
    fn reply(&self, v: Value) -> Result<Value> {
        let mut child = self
            .cmd()
            .arg("api")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        writeln!(
            child.stdin.take().unwrap(),
            "{}",
            json!({"v":1,"id":5,"request":v})
        )?;
        Ok(serde_json::from_str(&output(child.wait_with_output()?)?)?)
    }
    fn api(&self, v: Value) -> Result<Value> {
        let response = self.reply(v)?;
        ensure!(response.get("result").is_some(), "{response}");
        Ok(response["result"].clone())
    }
    fn rejected(&self, v: Value, contains: &str) -> Result<()> {
        let response = self.reply(v)?;
        ensure!(
            response["error"]["message"]
                .as_str()
                .is_some_and(|s| s.contains(contains)),
            "{response}"
        );
        Ok(())
    }
    fn candidate(&self) -> Result<Value> {
        self.api(json!({"op":"review","task":3}))
    }
    fn replay(&self, c: &Value) -> Value {
        json!({"op":"rebase_verify","project":self.repo,"task":3,"expect":c["commit"],"review_revision":c["review_revision"]})
    }
    fn tree(&self, name: &str, project: &Project) -> Result<(PathBuf, PathBuf)> {
        let tree = self.dir.join(name);
        git(
            &self.repo,
            &[
                "worktree",
                "add",
                "--detach",
                tree.to_str().unwrap(),
                &self.base,
            ],
        )?;
        let admin = PathBuf::from(git(&tree, &["rev-parse", "--absolute-git-dir"])?);
        private(
            &admin.join("qiao-origin.json"),
            &serde_json::to_vec(project)?,
        )?;
        Ok((tree, admin))
    }
    fn new(visual: bool) -> Result<Self> {
        Self::fixture(Some(visual))
    }
    fn fixture(visual: Option<bool>) -> Result<Self> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path().canonicalize()?;
        let repo = dir.join("repo");
        fs::create_dir(&repo)?;
        git(&repo, &["init", "-b", "main"])?;
        fs::write(
            repo.join("shared.txt"),
            "one\nleft-old\n3\n4\n5\n6\n7\n8\n9\n10\n11\nright-old\n",
        )?;
        fs::write(repo.join("obsolete.txt"), "obsolete\n")?;
        for (name, hex) in [
            (
                "one.png",
                "89504e470d0a1a0a0000000d4948445200000001000000010802000000907753de0000000c49444154789c6350499f000001ce011cf2b0e2a10000000049454e44ae426082",
            ),
            (
                "two.png",
                "89504e470d0a1a0a0000000d49484452000000020000000108020000007b40e8dd0000000d49444154789c6350499f00440006ec0237a4b7b2110000000049454e44ae426082",
            ),
        ] {
            let bytes = (0..hex.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&hex[i..i + 2], 16))
                .collect::<Result<Vec<_>, _>>()?;
            fs::write(repo.join(name), bytes)?;
        }
        git(&repo, &["add", "."])?;
        git(&repo, &["commit", "-m", "baseline"])?;
        let base = git(&repo, &["rev-parse", "HEAD"])?;
        let mut f = Self {
            db: dir.join("run.sqlite"),
            dir,
            repo,
            _tmp: tmp,
            base,
            original: String::new(),
        };
        fs::write(
            f.dir.join("catalog"),
            r#"{"codex":["local-model"],"claude":["other-model"]}"#,
        )?;
        let ids=f.api(json!({"op":"submit","request":"Implement the preview screen","project":f.repo,"pipeline":{"nodes":[
            {"id":"left","agent":"codex","model":"local-model","reasoning_effort":"high","instruction":"left changes"},
            {"id":"right","agent":"claude","model":"other-model","instruction":"right changes"},
            {"id":"verify","agent":"integrator","needs":["left","right"],"instruction":"check both changes"}
        ]}}))?;
        assert_eq!(ids, json!({"left":1,"right":2,"verify":3}));
        let mut inbox = Inbox::open_existing(&f.db)?;
        let project = inbox.project()?.unwrap();
        for (id, agent, name) in [(1, "codex", "left [1].txt"), (2, "claude", "right.txt")] {
            let task = inbox.claim(agent)?.context("fixture coding claim")?;
            let token = task.token.unwrap();
            let (tree, _) = f.tree(agent, &project)?;
            inbox.record_local_worktree(id, &token, &tree)?;
            let word = if id == 1 { "left" } else { "right" };
            fs::write(tree.join(name), format!("{word} change\n"))?;
            let shared = fs::read_to_string(tree.join("shared.txt"))?
                .replace(&format!("{word}-old"), &format!("{word}-new"));
            fs::write(tree.join("shared.txt"), shared)?;
            fs::write(tree.join("same.txt"), "both did this\n")?;
            if id == 1 {
                fs::remove_file(tree.join("obsolete.txt"))?;
            }
            git(&tree, &["add", "-A"])?;
            git(&tree, &["commit", "-m", agent])?;
            let oid = git(&tree, &["rev-parse", "HEAD"])?;
            inbox.record_activity(
                id,
                &token,
                &Observation {
                    kind: ActivityKind::TurnCompleted,
                    tool_name: None,
                    detail: None,
                    usage: Some(TokenUsage {
                        input_tokens: Some(17),
                        output_tokens: Some(4),
                        ..Default::default()
                    }),
                },
            )?;
            inbox.finish(id,&token,&json!({"project":project,"worktree":tree,"commit":oid,"summary":word,"diffstat":"","check_log":null}).to_string())?;
        }
        f.original = f.complete_integration(&mut inbox, visual)?;
        Ok(f)
    }

    fn complete_integration(&self, inbox: &mut Inbox, visual: Option<bool>) -> Result<String> {
        let task = inbox
            .claim("integrator")?
            .context("fixture integration claim")?;
        let token = task.token.unwrap();
        let project = inbox.project()?.context("fixture project")?;
        let attempt = inbox.claimed_attempt_number(3, &token)?;
        let (tree, admin) = self.tree(&format!("integration-{attempt}"), &project)?;
        inbox.record_local_worktree(3, &token, &tree)?;
        for worker in inbox.coding_ancestors(3)? {
            let result: Value = serde_json::from_str(worker.result.as_deref().unwrap())?;
            git(
                &tree,
                &["merge", "--no-edit", result["commit"].as_str().unwrap()],
            )?;
        }
        let commit = git(&tree, &["rev-parse", "HEAD"])?;
        let check = ["/bin/sh", "-c", CHECK];
        let text = output(
            Command::new(check[0])
                .args(&check[1..])
                .env("FIXTURE", &self.dir)
                .current_dir(&tree)
                .output()?,
        )?;
        let log = admin.join("qiao-check.log");
        let header = if visual.is_some() {
            format!("Qiao check {:032x}\n", 13)
        } else {
            String::new()
        };
        let raw = format!(
            "{header}Command {}\n=== check ===\n{text}\n",
            serde_json::to_string(&check)?
        );
        private(&log, raw.as_bytes())?;
        let change = json!({"project":project,"worktree":tree,"commit":commit,"summary":"verified","diffstat":"","check_log":log});
        private(
            &admin.join("qiao-integration.json"),
            &serde_json::to_vec(&change)?,
        )?;
        let meta = fs::metadata(&log)?;
        let gates = if visual == Some(true) {
            json!({"snapshot_command":["/bin/sh","-c",SNAPSHOT,"fixture","{out_dir}"],"snapshot_dir":"artifacts/screens",
            "preview_command":["/bin/sh","-c","test -f right.txt && echo runtime-ok"]})
        } else {
            json!({})
        };
        let recipe = json!({"command":check,"steps":[],"setup":null,"cache":self.dir.join("cache/project"),"idle":10,"wall":20,"visual":gates});
        if visual.is_some() {
            inbox.finish_verified(
                3,
                &token,
                &change.to_string(),
                &Verification {
                    recipe: recipe.to_string(),
                    sha256: sha256_hex(raw.as_bytes()),
                    log: CheckLogIdentity {
                        path: log,
                        device: meta.dev(),
                        inode: meta.ino(),
                        nonce: 13,
                    },
                    pairs: vec![],
                },
            )?;
        } else {
            inbox.finish(3, &token, &change.to_string())?;
        }
        Ok(commit)
    }
    fn advance(&self, name: &str, content: &str) -> Result<String> {
        fs::write(self.repo.join(name), content)?;
        git(&self.repo, &["add", "--", name])?;
        git(&self.repo, &["commit", "-m", "advance main"])?;
        git(&self.repo, &["rev-parse", "HEAD"])
    }
}

#[test]
fn comments_follow_git_lines_and_reopen_each_owner_once() -> Result<()> {
    let f = Run::new(false)?;
    let a = f.cli(&["diff-attribution", "3"])?;
    assert_eq!(a, f.api(json!({"op":"diff_attribution","task":3}))?);
    let files = a["files"].as_array().unwrap();
    let file = |path: &str| files.iter().find(|v| v["path"] == path).unwrap();
    assert_eq!(
        file("left [1].txt")["owners"],
        json!([{"task_id":1,"node_slug":"left","agent":"codex","attempt":1}])
    );
    assert_eq!(file("right.txt")["hunks"][0]["attributed_task_id"], 2);
    let hunks = &file("shared.txt")["hunks"];
    assert_eq!(
        (&hunks[0]["new_start"], &hunks[0]["attributed_agent"]),
        (&json!(2), &json!("codex"))
    );
    assert_eq!(
        (&hunks[1]["new_start"], &hunks[1]["attributed_agent"]),
        (&json!(12), &json!("claude"))
    );
    assert_eq!(file("obsolete.txt")["hunks"][0]["new_count"], 0);
    assert_eq!(file("same.txt")["hunks"][0]["ambiguous"], true);
    let l = json!({"file":"shared.txt","line_start":2,"line_end":2,"body":"left feedback"});
    let r = json!({"file":"right.txt","line_start":1,"line_end":1,"body":"right feedback"});
    let mut both = json!({"file":"same.txt","line_start":1,"line_end":1,"body":"shared feedback"});
    let route = |v: Value| json!({"op":"revise_comments","integration_task":3,"comments":v});
    f.rejected(route(json!([l, both])), "ambiguous")?;
    both["override_task_id"] = json!(3);
    f.rejected(route(json!([l, both])), "upstream coding task")?;
    let mut oversized = l.clone();
    oversized["body"] = json!("x".repeat(1024 * 1024));
    f.rejected(route(json!([r, oversized])), "1 MiB")?;
    assert_eq!(f.candidate()?["review_revision"], 1);
    both["override_task_id"] = json!(1);
    let path = f.dir.join("comments.json");
    fs::write(&path, serde_json::to_vec(&json!([l, r, both]))?)?;
    let revised = f.cli(&[
        "revise-comments",
        "3",
        "--file",
        path.to_str().unwrap(),
        "--effort",
        "high",
    ])?;
    assert_eq!(
        revised["revised_tasks"],
        json!([{"task_id":1,"new_attempt":2,"comment_count":2},{"task_id":2,"new_attempt":2,"comment_count":1}])
    );
    let inbox = Inbox::open_read_only(&f.db)?;
    let left = inbox.get(1)?.instruction;
    assert!(
        left.contains("shared.txt:L2-L2")
            && left.contains("+left-new")
            && left.contains("shared feedback")
            && !left.contains("right feedback")
    );
    assert!(
        inbox
            .get(2)?
            .instruction
            .contains("right.txt:L1-L1\nright feedback")
    );
    assert_eq!(inbox.attempt_number(3)?, 2);
    assert!(inbox.active_review_candidate()?.is_none());
    Ok(())
}

#[test]
fn visual_gate_compares_private_images_and_reuses_only_the_baseline() -> Result<()> {
    let f = Run::new(true)?;
    let c = f.api(f.replay(&f.candidate()?))?;
    let result = f.cli(&["preview-artifacts", "3"])?;
    let pairs = result["pairs"].as_array().unwrap();
    assert_eq!(pairs.len(), 4);
    let pair = |s: &str| pairs.iter().find(|p| p["name"] == s).unwrap();
    for (name, status) in [
        ("added.png", "added"),
        ("removed.png", "removed"),
        ("stable.png", "unchanged"),
        ("screens/changed.png", "changed"),
    ] {
        let p = pair(name);
        assert_eq!(p["status"], status);
        assert_eq!(p["changed"], status != "unchanged");
        for side in ["baseline", "candidate"] {
            if let Some(path) = p[format!("{side}_path")].as_str() {
                assert!(Path::new(path).starts_with(f.dir.join("run.sqlite.driver/visual")));
                let m = fs::symlink_metadata(path)?;
                assert!(m.is_file() && m.permissions().mode() & 0o077 == 0);
                assert_eq!(p[format!("{side}_sha256")], sha256_hex(&fs::read(path)?));
            } else {
                assert!(p[format!("{side}_sha256")].is_null());
            }
        }
    }
    assert_eq!(pair("screens/changed.png")["baseline_width"], 1);
    assert_eq!(pair("screens/changed.png")["candidate_width"], 2);
    assert_eq!(pair("stable.png")["candidate_height"], 1);
    assert!(
        f.candidate()?["check_log"]
            .as_str()
            .unwrap()
            .contains("runtime-ok")
    );
    let _ = f.api(f.replay(&c))?;
    assert_eq!(
        fs::read_to_string(f.dir.join("captures"))?.lines().count(),
        3
    );
    assert_eq!(
        f.api(json!({"op":"preview_artifacts","task":3,"attempt":2}))?,
        result
    );
    assert_eq!(
        f.api(json!({"op":"preview_artifacts","task":3,"attempt":1}))?,
        json!({"pairs":[]})
    );
    let pr = f.api(json!({"op":"pr_draft","project":f.repo,"task":3}))?;
    assert!(
        pr["body"]
            .as_str()
            .unwrap()
            .contains("screens/changed.png | changed")
    );
    fs::write(
        pair("stable.png")["candidate_path"].as_str().unwrap(),
        b"edited image",
    )?;
    f.rejected(
        json!({"op":"preview_artifacts","task":3,"attempt":2}),
        "SHA-256",
    )?;
    Ok(())
}

#[test]
fn unsafe_snapshot_outputs_fail_without_publishing() -> Result<()> {
    let f = Run::new(true)?;
    let original = f.candidate()?;
    for (file, why) in [
        ("link", "symlink"),
        ("hardlink", "unaliased"),
        ("fifo", "regular file"),
        ("oversized", "16 MiB"),
        ("too-many", "32 images"),
        ("combined-limit", "32 images"),
    ] {
        fs::write(f.dir.join(file), "")?;
        f.rejected(f.replay(&original), why)?;
        fs::remove_file(f.dir.join(file))?;
        assert_eq!(
            f.candidate()?["review_revision"],
            original["review_revision"]
        );
        assert_eq!(f.cli(&["preview-artifacts", "3"])?["pairs"], json!([]));
        assert!(
            fs::read_dir(f.dir.join("run.sqlite.driver/visual"))?
                .next()
                .is_none()
        );
    }
    Ok(())
}

#[test]
fn replay_reruns_saved_check_and_only_the_new_review_can_fast_forward() -> Result<()> {
    let f = Run::new(false)?;
    let c = f.candidate()?;
    let new_base = f.advance("upstream", "independent change\n")?;
    let probe = || f.api(json!({"op":"delivery_status","project":f.repo,"task":3}));
    let s = probe()?;
    assert_eq!(
        s,
        json!({"head_diverged":true,"current_head":new_base,"behind_commits":1,"can_fast_forward":false,"worktree_clean":true})
    );
    fs::write(f.repo.join("operator scratch"), "preserve")?;
    assert_eq!(probe()?["worktree_clean"], false);
    fs::write(f.dir.join("check-fails"), "")?;
    f.rejected(f.replay(&c), "check failed")?;
    assert_eq!(f.candidate()?["commit"], f.original);
    fs::remove_file(f.dir.join("check-fails"))?;
    let next = f.cli(&[
        "rebase-verify",
        "--project",
        f.repo.to_str().unwrap(),
        "--task",
        "3",
        "--expect",
        &f.original,
        "--review-revision",
        "1",
        "--onto",
        "refs/heads/main",
    ])?;
    let oid = next["commit"].as_str().unwrap();
    assert_eq!(git(&f.repo, &["show", "-s", "--format=%P", oid])?, new_base);
    assert_eq!(git(&f.repo, &["rev-parse", "HEAD"])?, new_base);
    assert_eq!(
        fs::read_to_string(f.repo.join("operator scratch"))?,
        "preserve"
    );
    assert_eq!(
        fs::read_to_string(f.dir.join("checks"))?
            .lines()
            .collect::<Vec<_>>(),
        [f.original.as_str(), oid]
    );
    assert_eq!(next["review_revision"], 2);
    assert_eq!(next["attempt"], 2);
    assert_eq!(probe()?["can_fast_forward"], true);
    let log = f.api(json!({"op":"check_log","task":3,"attempt":2,"limit":65536}))?;
    assert_eq!(log["available"], true);
    assert_eq!(
        f.cli(&["diff-attribution", "3"])?["files"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["path"] == "right.txt")
            .unwrap()["hunks"][0]["attributed_task_id"],
        2
    );
    f.rejected(f.replay(&c), "stale")?;
    let attempts = f.api(json!({"op":"attempts","task":3}))?;
    assert_eq!(attempts.as_array().unwrap().len(), 2);
    assert!(attempts[1]["worktree"].is_string() && attempts[1]["ended_at_ms"].is_number());
    fs::remove_file(f.repo.join("operator scratch"))?;
    let receipt = f.cli(&[
        "approve",
        "--project",
        f.repo.to_str().unwrap(),
        "--task",
        "3",
        "--expect",
        oid,
        "--review-revision",
        "2",
        "--mode",
        "ff-only",
    ])?;
    assert_eq!(receipt["approved"], oid);
    assert_eq!(git(&f.repo, &["status", "--porcelain"])?, "");
    assert_eq!(
        fs::read_to_string(f.repo.join("upstream"))?,
        "independent change\n"
    );
    Ok(())
}

#[test]
fn comments_after_rebase_keep_the_reviewed_line_and_historical_evidence() -> Result<()> {
    let f = Run::new(true)?;
    let main_file = fs::read_to_string(f.repo.join("shared.txt"))?.replace("7\n", "upstream\n7\n");
    let head = f.advance("shared.txt", &main_file)?;
    let replay = f.api(f.replay(&f.candidate()?))?;
    let log = || f.api(json!({"op":"check_log","task":3,"attempt":2,"limit":65536}));
    let images = || f.api(json!({"op":"preview_artifacts","task":3,"attempt":2}));
    let old_log = log()?;
    let old_images = images()?;
    assert_eq!(old_log["available"], true);
    assert_eq!(old_images["pairs"].as_array().unwrap().len(), 4);
    let revised = f.api(
        json!({"op":"revise_comments","integration_task":3,"comments":[
            {"file":"shared.txt","line_start":13,"line_end":13,"body":"Clarify the right side."}
        ]}),
    )?;
    assert_eq!(
        revised["revised_tasks"],
        json!([{"task_id":2,"new_attempt":2,"comment_count":1}])
    );

    let mut inbox = Inbox::open_existing(&f.db)?;
    assert!(inbox.active_review_candidate()?.is_none());
    let project = inbox.project()?.unwrap();
    assert_eq!(project.base, f.base);
    let worker = inbox.claim("claude")?.context("reopened right worker")?;
    assert!(
        worker
            .instruction
            .contains("shared.txt:L13-L13\nClarify the right side.\n+right-new")
    );
    let token = worker.token.unwrap();
    let old = f.dir.join("claude");
    let (tree, _) = f.tree("right-2", &project)?;
    git(
        &tree,
        &["merge", "--ff-only", &git(&old, &["rev-parse", "HEAD"])?],
    )?;
    inbox.record_local_worktree(2, &token, &tree)?;
    let updated =
        fs::read_to_string(tree.join("shared.txt"))?.replace("right-new", "right-revised");
    fs::write(tree.join("shared.txt"), updated)?;
    git(&tree, &["commit", "-am", "clarify right side"])?;
    let commit = git(&tree, &["rev-parse", "HEAD"])?;
    inbox.finish(
        2,
        &token,
        &json!({"project":project,"worktree":tree,"commit":commit,
        "summary":"right revised","diffstat":"","check_log":null})
        .to_string(),
    )?;
    let combined = f.complete_integration(&mut inbox, Some(false))?;
    let fresh = f.candidate()?;
    assert_eq!(fresh["attempt"], 3);
    assert_eq!(fresh["review_revision"], 3);
    assert_eq!(fresh["commit"], combined);
    assert!(fresh["diff"].as_str().unwrap().contains("+right-revised"));
    assert_ne!(fresh["commit"], replay["commit"]);
    assert_eq!(log()?, old_log);
    assert_eq!(images()?, old_images);
    assert_eq!(git(&f.repo, &["rev-parse", "HEAD"])?, head);
    Ok(())
}

#[test]
fn conflict_preserves_branch_index_and_review() -> Result<()> {
    let f = Run::new(false)?;
    let c = f.candidate()?;
    let head = f.advance("right.txt", "operator content\n")?;
    fs::write(f.repo.join("staged"), "mine")?;
    git(&f.repo, &["add", "staged"])?;
    let index = git(&f.repo, &["write-tree"])?;
    f.rejected(f.replay(&c), "right.txt")?;
    assert_eq!(git(&f.repo, &["write-tree"])?, index);
    assert_eq!(git(&f.repo, &["rev-parse", "HEAD"])?, head);
    assert_eq!(
        fs::read_to_string(f.repo.join("right.txt"))?,
        "operator content\n"
    );
    assert_eq!(f.candidate()?["review_revision"], 1);
    assert_eq!(
        Inbox::open_read_only(&f.db)?.project()?.unwrap().base,
        f.base
    );
    Ok(())
}

#[test]
fn pr_dry_run_returns_exact_commands_and_log_digest_without_delivering() -> Result<()> {
    let f = Run::new(false)?;
    let pr = f.cli(&[
        "pr-draft",
        "--project",
        f.repo.to_str().unwrap(),
        "--task",
        "3",
        "--title",
        "Review the screen",
    ])?;
    assert_eq!(pr["title"], "Review the screen");
    let body = pr["body"].as_str().unwrap();
    let log: Vec<u8> = serde_json::from_value(
        f.api(json!({"op":"check_log","task":3,"attempt":1,"limit":65536}))?["data"].clone(),
    )?;
    for marker in [
        "Implement the preview screen",
        "DAG nodes",
        "local-model",
        "other-model",
        "high",
        "review_revision: 1",
        "Token usage",
        "17 | 4",
        &sha256_hex(&log),
        &f.original,
        "test -f",
    ] {
        assert!(body.contains(marker), "{marker}: {body}");
    }
    let request = json!({"op":"create_pr","project":f.repo,"task":3,"expect":f.original,"review_revision":1,"target_branch":"review/screen"});
    let result = f.api(request.clone())?;
    assert_eq!(result["dry_run"], true);
    let cli = f.cli(&[
        "create-pr",
        "--project",
        f.repo.to_str().unwrap(),
        "--task",
        "3",
        "--expect",
        &f.original,
        "--review-revision",
        "1",
        "--target-branch",
        "review/screen",
        "--push",
        "--dry-run",
    ])?;
    assert_eq!(result, cli);
    assert_eq!(result["body"], pr["body"]);
    let push = result["commands"][0].as_array().unwrap();
    assert_eq!(push[0], "git");
    assert!(push.ends_with(&[
        json!("push"),
        json!("origin"),
        json!(format!("{}:refs/heads/review/screen", f.original))
    ]));
    assert_eq!(
        result["commands"][1],
        json!([
            "gh",
            "pr",
            "create",
            "--draft",
            "--base",
            "main",
            "--head",
            "review/screen",
            "--title",
            "Implement the preview screen",
            "--body-file",
            "-"
        ])
    );
    let mut stale = request;
    stale["review_revision"] = json!(9);
    f.rejected(stale, "stale")?;
    assert_eq!(git(&f.repo, &["branch", "--list", "review/screen"])?, "");
    assert!(Inbox::open_read_only(&f.db)?.approval()?.is_none());
    let admin = git(
        &f.dir.join("integration-1"),
        &["rev-parse", "--absolute-git-dir"],
    )?;
    fs::OpenOptions::new()
        .append(true)
        .open(Path::new(&admin).join("qiao-check.log"))?
        .write_all(b"edited after verification\n")?;
    f.rejected(
        json!({"op":"pr_draft","project":f.repo,"task":3}),
        "SHA-256",
    )?;
    Ok(())
}

#[test]
fn older_completed_attempts_can_be_inspected_and_replayed_without_visual_tables() -> Result<()> {
    use qiao_core::{
        contracts::{VisibleScope, builtin_services},
        snapshot_read::{ArtifactKind, SnapshotReadAuth},
        state_machine::now_epoch_ms,
    };
    let f = Run::fixture(None)?;
    let prior = fs::read(&f.db)?;
    assert_eq!(f.cli(&["preview-artifacts", "3"])?["pairs"], json!([]));
    let draft = f.api(json!({"op":"pr_draft","task":3,"project":f.repo}))?;
    assert!(draft["body"].as_str().unwrap().contains("17 | 4"));
    assert_eq!(fs::read(&f.db)?, prior);
    let mut inbox = Inbox::open_existing(&f.db)?;
    let snapshot = inbox.active_review_candidate()?.unwrap().snapshot_id;
    let observer = builtin_services().remove("dot").unwrap();
    let mut grant = observer.default_grant.clone();
    grant.visible_scope = VisibleScope::All;
    inbox.register_run_service(&observer, &grant)?;
    let (_, service_token) = inbox.issue_service_credential("dot", now_epoch_ms())?;
    let auth = SnapshotReadAuth::Observer { service_token };
    let worker_diff =
        || inbox.snapshot_read_artifact(&auth, snapshot, 2, 1, ArtifactKind::Diff, 0, 65536);
    let patch = worker_diff()?.data;
    assert!(std::str::from_utf8(&patch)?.contains("+right-new"));
    let log = || f.api(json!({"op":"check_log","task":3,"attempt":1,"limit":65536}));
    let original_log = log()?;
    assert_eq!(original_log["available"], true);
    f.advance("new-base-file", "independent change\n")?;
    let verified = f.api(f.replay(&f.candidate()?))?;
    assert_eq!(verified["review_revision"], 2);
    assert_eq!(worker_diff()?.data, patch);
    assert_eq!(log()?, original_log);
    Ok(())
}

#[test]
fn push_is_explicit_and_uses_the_reviewed_oid_and_exact_markdown() -> Result<()> {
    let f = Run::new(false)?;
    let remote = f.dir.join("offline-remote.git");
    git(&f.dir, &["init", "--bare", remote.to_str().unwrap()])?;
    git(
        &f.repo,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    )?;
    let bin = f.dir.join("tools");
    fs::create_dir(&bin)?;
    let gh = bin.join("gh");
    fs::write(
        &gh,
        r#"#!/bin/sh
set -eu
test "$1" = pr && test "$2" = create
printf '%s\n' "$@" > "$FIXTURE/gh-argv"
cat > "$FIXTURE/gh-body"
printf '%s\n' 'https://example.invalid/fixture/pull/7'
"#,
    )?;
    fs::set_permissions(&gh, fs::Permissions::from_mode(0o700))?;
    let draft = f.api(json!({"op":"pr_draft","project":f.repo,"task":3}))?;
    let path = std::env::join_paths(
        std::iter::once(bin).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )?;
    let data = output(
        f.cmd()
            .env("PATH", path)
            .args([
                "create-pr",
                "--project",
                f.repo.to_str().unwrap(),
                "--task",
                "3",
                "--expect",
                &f.original,
                "--review-revision",
                "1",
                "--target-branch",
                "review/explicit",
                "--push",
            ])
            .output()?,
    )?;
    let pr: Value = serde_json::from_str(&data)?;
    assert_eq!(pr["url"], "https://example.invalid/fixture/pull/7");
    assert_eq!(pr["dry_run"], false);
    assert_eq!(
        fs::read_to_string(f.dir.join("gh-body"))?,
        draft["body"].as_str().unwrap()
    );
    let args = fs::read_to_string(f.dir.join("gh-argv"))?;
    assert_eq!(
        &pr["commands"][1].as_array().unwrap()[1..],
        json!(args.lines().collect::<Vec<_>>()).as_array().unwrap()
    );
    assert_eq!(
        git(&remote, &["rev-parse", "refs/heads/review/explicit"])?,
        f.original
    );
    assert_eq!(git(&f.repo, &["rev-parse", "HEAD"])?, f.base);
    assert_eq!(
        f.api(json!({"op":"snapshot"}))?["approval"]["mode"],
        "branch"
    );
    Ok(())
}
