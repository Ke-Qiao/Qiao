use anyhow::{Context, Result, ensure};
use qiao_core::pipeline::{Project, WorkspaceKind};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::Command,
};

#[path = "support/control.rs"]
mod control;
#[allow(dead_code)]
#[path = "support/mcp.rs"]
mod mcp;

struct Fixture {
    _tmp: tempfile::TempDir,
    parent: PathBuf,
    root: PathBuf,
    db: PathBuf,
}

impl Fixture {
    fn new() -> Result<Self> {
        let tmp = tempfile::tempdir()?;
        let parent = tmp.path().canonicalize()?;
        // An unborn enclosing repository prevents a workspace-local TMPDIR from
        // making the real source checkout the test project's selected Git root.
        if Command::new("git")
            .current_dir(&parent)
            .args(["rev-parse", "--show-toplevel"])
            .output()?
            .status
            .success()
        {
            ensure!(
                Command::new("git")
                    .current_dir(&parent)
                    .args(["init", "-q"])
                    .status()?
                    .success()
            );
        }
        let root = parent.join("my site");
        fs::create_dir(&root)?;
        for (name, body) in [
            ("change.txt", "old\n"),
            ("delete.txt", "remove me\n"),
            ("keep.txt", "leave alone\n"),
            (".gitignore", "kept.bin\n"),
        ] {
            fs::write(root.join(name), body)?;
        }
        fs::write(root.join("kept.bin"), [0, 255, 1])?;
        symlink(&parent, root.join("outside"))?;
        Ok(Self {
            _tmp: tmp,
            db: parent.join("run.sqlite"),
            parent,
            root,
        })
    }
    fn submit(&self) -> Result<Value> {
        control::request(
            &self.db,
            json!({"op":"submit","request":"Update my site","project":self.root,"pipeline":{"nodes":[
                {"id":"code","agent":"agy","role":"code","instruction":"edit"},
                {"id":"merge","agent":"integrator","instruction":"check","needs":["code"]}
            ]}}),
        )
    }
    fn run(&self) -> Result<Value> {
        self.submit()?;
        let wire = control::request(&self.db, json!({"op":"snapshot"}))?;
        let p = &wire["project"];
        assert_eq!(p["workspace_kind"], "folder");
        assert_eq!(p["root"], self.root.to_str().unwrap());
        let shadow = Path::new(p["shadow_repo"].as_str().context("missing shadow")?);
        assert!(!shadow.starts_with(&self.root));
        assert_eq!(fs::metadata(shadow)?.permissions().mode() & 0o777, 0o700);
        assert!(shadow.join(".git").is_dir());
        let mut host = mcp::Host::spawn(
            Command::new(env!("CARGO_BIN_EXE_qiao"))
                .arg("--db")
                .arg(&self.db)
                .args(["mcp", "--agent", "agy", "--coding-work-dir"])
                .arg(self.parent.join("work")),
        );
        host.initialize("folder-fixture");
        let claimed = host.call("claim_code", json!({"id":1,"attempt":1}))?;
        let checkout = Path::new(claimed["worktree"].as_str().context("missing worktree")?);
        assert!(!checkout.starts_with(&self.root));
        assert!(checkout.join(".git").is_file());
        assert!(!checkout.join("outside").exists());
        assert_eq!(fs::read(checkout.join("kept.bin"))?, [0, 255, 1]);
        fs::write(checkout.join("change.txt"), "new\n")?;
        fs::remove_file(checkout.join("delete.txt"))?;
        fs::create_dir(checkout.join("nested"))?;
        fs::write(checkout.join("nested/result.txt"), "created\n")?;
        host.call(
            "finish_code",
            json!({"id":1,"attempt":1,"token":claimed["task"]["token"],"summary":"Updated site"}),
        )?;
        host.close();
        let output = Command::new(env!("CARGO_BIN_EXE_qiao"))
            .arg("--db")
            .arg(&self.db)
            .arg("integrate")
            .arg("--project")
            .arg(&self.root)
            .arg("--worktree")
            .arg(self.parent.join("merged"))
            .output()?;
        ensure!(
            output.status.success(),
            "integrate failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(fs::read_to_string(self.root.join("change.txt"))?, "old\n");
        assert!(self.root.join("delete.txt").is_file());
        assert!(!self.root.join(".git").exists());
        let review = control::request(&self.db, json!({"op":"review","task":2}))?;
        Ok(json!({"op":"approve","project":self.root,"task":2,
            "expect":review["commit"],"review_revision":review["review_revision"]}))
    }
}

#[test]
fn plain_folder_approval_isolated_until_apply_and_private_backup() -> Result<()> {
    let f = Fixture::new()?;
    let request = f.run()?;
    fs::write(f.root.join("keep.txt"), "user edit\n")?;
    let receipt = control::request(&f.db, request.clone())?;
    assert_eq!(receipt["mode"], "apply");
    assert_eq!(receipt["target_dir"], f.root.to_str().unwrap());
    let rollback = f.db.with_file_name("run.sqlite.rollback");
    assert_eq!(receipt["rollback_dir"], rollback.to_str().unwrap());
    assert_eq!(fs::metadata(&rollback)?.permissions().mode() & 0o777, 0o700);
    assert_eq!(
        fs::read_to_string(rollback.join("originals/change.txt"))?,
        "old\n"
    );
    assert_eq!(
        fs::read_to_string(rollback.join("originals/delete.txt"))?,
        "remove me\n"
    );
    let manifest: Value = serde_json::from_slice(&fs::read(rollback.join("manifest.json"))?)?;
    assert_eq!(manifest["added"], json!(["nested/result.txt"]));
    assert_eq!(fs::read_to_string(f.root.join("change.txt"))?, "new\n");
    assert_eq!(fs::read_to_string(f.root.join("keep.txt"))?, "user edit\n");
    assert_eq!(fs::read(f.root.join("kept.bin"))?, [0, 255, 1]);
    assert!(!f.root.join("delete.txt").exists());
    assert!(f.root.join("nested/result.txt").is_file());
    assert!(!f.root.join(".git").exists());
    assert_eq!(receipt, control::request(&f.db, request)?);
    Ok(())
}

#[test]
fn conflicting_edit_and_symlink_refuse_whole_apply_then_cli_exports_reviewed_tree() -> Result<()> {
    let f = Fixture::new()?;
    let mut request = f.run()?;
    fs::write(f.root.join("delete.txt"), "human edit")?;
    assert!(
        control::request(&f.db, request.clone())
            .unwrap_err()
            .to_string()
            .contains("delete.txt")
    );
    assert_eq!(fs::read_to_string(f.root.join("change.txt"))?, "old\n");
    assert!(!f.db.with_file_name("run.sqlite.rollback").exists());
    fs::write(f.root.join("delete.txt"), "remove me\n")?;
    fs::create_dir(f.root.join("nested"))?;
    fs::write(f.root.join("nested/result.txt"), "my new file")?;
    assert!(
        control::request(&f.db, request.clone())
            .unwrap_err()
            .to_string()
            .contains("nested/result.txt")
    );
    assert_eq!(
        fs::read_to_string(f.root.join("nested/result.txt"))?,
        "my new file"
    );
    fs::remove_file(f.root.join("nested/result.txt"))?;
    fs::remove_dir(f.root.join("nested"))?;
    symlink(&f.parent, f.root.join("nested"))?;
    assert!(control::request(&f.db, request.clone()).is_err());
    assert!(!f.parent.join("result.txt").exists());
    request["mode"] = json!("export");
    for invalid in [
        f.root.join("drop"),
        PathBuf::from("relative"),
        f.parent.clone(),
    ] {
        request["target_dir"] = json!(invalid);
        assert!(control::request(&f.db, request.clone()).is_err());
    }
    let alias = f.parent.join("MY SITE");
    if alias.is_dir() {
        request["target_dir"] = json!(alias.join("new"));
        assert!(control::request(&f.db, request.clone()).is_err());
    }
    let target = f.parent.join("exported site");
    fs::create_dir(&target)?;
    let out = Command::new(env!("CARGO_BIN_EXE_qiao"))
        .arg("--db")
        .arg(&f.db)
        .arg("approve")
        .arg("--project")
        .arg(&f.root)
        .args([
            "--task",
            "2",
            "--expect",
            request["expect"].as_str().unwrap(),
            "--review-revision",
            &request["review_revision"].to_string(),
            "--mode",
            "export",
            "--target-dir",
        ])
        .arg(&target)
        .output()?;
    ensure!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let receipt: Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(receipt["target_dir"], target.to_str().unwrap());
    assert_eq!(receipt["mode"], "export");
    assert_eq!(fs::read_to_string(target.join("change.txt"))?, "new\n");
    assert_eq!(
        fs::read_to_string(target.join("nested/result.txt"))?,
        "created\n"
    );
    assert_eq!(fs::read(target.join("kept.bin"))?, [0, 255, 1]);
    for absent in ["outside", "delete.txt", ".git"] {
        assert!(!target.join(absent).exists());
    }
    assert_eq!(fs::read_to_string(f.root.join("change.txt"))?, "old\n");
    assert!(f.root.join("delete.txt").is_file());
    assert!(!f.root.join(".git").exists());
    Ok(())
}

#[test]
fn unborn_and_legacy_bindings_preserve_user_git_state() -> Result<()> {
    let f = Fixture::new()?;
    ensure!(
        Command::new("git")
            .current_dir(&f.root)
            .args(["init", "-q"])
            .status()?
            .success()
    );
    let head = fs::read(f.root.join(".git/HEAD"))?;
    control::request(
        &f.db,
        json!({"op":"submit_auto","project":f.root,"request":"Update site"}),
    )?;
    let project = qiao_core::Inbox::open_read_only(&f.db)?.project()?.unwrap();
    assert_eq!(project.workspace_kind, WorkspaceKind::Folder);
    assert_eq!(fs::read(f.root.join(".git/HEAD"))?, head);
    assert!(!f.root.join(".git/index").exists());
    assert!(!project.git_root()?.join(".git/.git").exists());
    let repo = control::project(&f.parent)?;
    let db = f.parent.join("git.sqlite");
    control::request(
        &db,
        json!({"op":"submit_auto","project":repo,"request":"Update repo"}),
    )?;
    let p = qiao_core::Inbox::open_read_only(&db)?.project()?.unwrap();
    assert_eq!(p.git_root()?, repo);
    let json = serde_json::to_value(&p)?;
    assert!(json.get("workspace_kind").is_none() && json.get("shadow_repo").is_none());
    assert_eq!(serde_json::from_value::<Project>(json)?, p);
    Ok(())
}
