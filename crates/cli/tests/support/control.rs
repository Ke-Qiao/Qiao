use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

pub fn request(db: &Path, op: Value) -> Result<Value> {
    let mut client = Command::new(env!("CARGO_BIN_EXE_qiao"))
        .args(["--db"])
        .arg(db)
        .arg("api")
        .env("QIAO_CODEX_BIN", db.with_file_name("worker"))
        .env("QIAO_CLAUDE_BIN", db.with_file_name("worker"))
        .env("QIAO_AGY_BIN", db.with_file_name("agy"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    writeln!(
        client.stdin.take().unwrap(),
        "{}",
        json!({"v":1,"id":17,"request":op})
    )?;
    let output = client.wait_with_output()?;
    ensure!(
        output.status.success(),
        "control client exited unsuccessfully"
    );
    let reply: Value = serde_json::from_slice(&output.stdout)?;
    ensure!(
        reply["v"] == 1 && reply["id"] == 17 && reply.get("result").is_some(),
        "{reply}"
    );
    Ok(reply["result"].clone())
}

pub fn project(root: &Path) -> Result<PathBuf> {
    let repo = root.join("source");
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
            "Initial",
        ],
    ] {
        ensure!(
            Command::new("git")
                .current_dir(&repo)
                .args(args)
                .status()?
                .success(),
            "git init failed"
        );
    }
    Ok(repo)
}
