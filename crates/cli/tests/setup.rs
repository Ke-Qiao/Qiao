use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::Path,
    process::{Command, Output},
};

fn cli(test_home: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_qiao"));
    cmd.current_dir(test_home)
        .env("HOME", test_home)
        .env_remove("CODEX_HOME")
        .env_remove("XDG_CONFIG_HOME");
    cmd
}

fn json_output(out: Output) -> Result<Value> {
    ensure!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(serde_json::from_slice(&out.stdout)?)
}

#[test]
fn all_setup_hosts_emit_and_merge_runnable_configs_in_private_test_home() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let library = tmp.path().join("Library with spaces/Runs");
    for (host, role, config) in [
        ("agy", "agy", ".gemini/config/mcp_config.json"),
        (
            "claude-desktop",
            "claude-desktop",
            if cfg!(target_os = "macos") {
                "Library/Application Support/Claude/claude_desktop_config.json"
            } else {
                ".config/Claude/claude_desktop_config.json"
            },
        ),
        ("cursor", "cursor", ".cursor/mcp.json"),
        ("codex", "codex-mcp", ".codex/config.toml"),
    ] {
        let path = tmp.path().join(config);
        let setup = |flag: &str| {
            let mut cmd = cli(tmp.path());
            cmd.args(["setup", host, "--library"]).arg(&library);
            if !flag.is_empty() {
                cmd.arg(flag);
            }
            cmd.output()
        };
        let dry = json_output(setup("--dry-run")?)?;
        assert_eq!(dry["config_path"], json!(path));
        assert_eq!(dry["written"], false);
        assert_eq!(dry["smoke"]["temporary_library"], true);
        assert_eq!(dry["smoke"]["tools"].as_array().unwrap().len(), 9);
        assert!(!path.exists());
        if host == "agy" {
            assert!(!library.exists());
            let emit = json_output(setup("")?)?;
            assert_eq!(emit["smoke"]["temporary_library"], false);
            assert!(!path.exists());
            assert_eq!(fs::metadata(&library)?.permissions().mode() & 0o777, 0o700);
        }
        fs::create_dir_all(path.parent().unwrap())?;
        let existing = if host == "codex" {
            "# keep this comment\nmodel = 'existing'\n[mcp_servers.other]\ncommand = 'existing'\n"
        } else {
            r#"{"preferences":{"example":true},"mcpServers":{"other":{"command":"existing"}}}"#
        };
        fs::write(&path, existing)?;
        let saved = json_output(setup("--write")?)?;
        assert_eq!(saved["smoke"]["status"], "passed");
        assert_eq!(saved["agent"], role);
        assert_eq!(saved["library"]["mode"], "0700");
        let content = fs::read_to_string(&path)?;
        let expected = json!(["mcp", "--agent", role, "--library", library]);
        if host == "codex" {
            let doc: toml_edit::DocumentMut = content.parse()?;
            assert!(content.contains("# keep this comment"));
            assert_eq!(doc["model"].as_str(), Some("existing"));
            assert_eq!(
                doc["mcp_servers"]["other"]["command"].as_str(),
                Some("existing")
            );
            let server = &doc["mcp_servers"]["qiao"];
            assert_eq!(server["command"].as_str(), saved["binary"].as_str());
            assert_eq!(
                server["args"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|a| a.as_str().unwrap())
                    .collect::<Vec<_>>(),
                serde_json::from_value::<Vec<String>>(expected)?
            );
        } else {
            let doc: Value = serde_json::from_str(&content)?;
            assert_eq!(
                doc["mcpServers"]["qiao"],
                saved["config"]["mcpServers"]["qiao"]
            );
            assert_eq!(doc["mcpServers"]["qiao"]["args"], expected);
            assert_eq!(doc["preferences"]["example"], true);
            assert_eq!(doc["mcpServers"]["other"]["command"], "existing");
        }
        assert!(!saved.to_string().contains("preferences"));
        json_output(setup("--write")?)?;
        assert_eq!(fs::read_to_string(&path)?, content);
        assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o777, 0o600);
    }
    Ok(())
}

#[test]
fn setup_preserves_invalid_configs_and_diagnoses_existing_directory_modes() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let library = tmp.path().join("Runs");
    let config = tmp.path().join(".cursor/mcp.json");
    fs::create_dir(config.parent().unwrap())?;
    let existing = b"{invalid json with secret-existing-value";
    fs::write(&config, existing)?;
    let write = || {
        cli(tmp.path())
            .args(["setup", "cursor", "--write", "--library"])
            .arg(&library)
            .output()
    };
    let failed = write()?;
    assert!(!failed.status.success());
    assert!(!String::from_utf8_lossy(&failed.stderr).contains("secret-existing-value"));
    assert_eq!(fs::read(&config)?, existing);
    let file = tmp.path().join("original");
    fs::rename(&config, &file)?;
    symlink(&file, &config)?;
    assert!(!write()?.status.success());
    assert_eq!(fs::read(&file)?, existing);
    assert!(fs::symlink_metadata(&config)?.is_symlink());
    fs::set_permissions(&library, fs::Permissions::from_mode(0o755))?;
    let report = json_output(
        cli(tmp.path())
            .args(["doctor", "--library"])
            .arg(&library)
            .output()?,
    )?;
    assert_eq!(report["runs"]["status"], "wrong_mode");
    assert_eq!(report["runs"]["mode"], "0755");
    assert!(!write()?.status.success());
    assert_eq!(fs::metadata(&library)?.permissions().mode() & 0o777, 0o755);
    for flags in [
        vec!["setup", "cursor", "--write", "--dry-run"],
        vec!["setup", "codex", "--agent", "codex", "--dry-run"],
        vec!["setup", "agy", "--agent", "agy-cli", "--dry-run"],
        vec![
            "mcp",
            "--agent",
            "cursor",
            "--library",
            "/unset",
            "--db",
            "/unset/run.sqlite",
        ],
        vec![
            "mcp",
            "--agent",
            "cursor",
            "--library",
            "/unset",
            "--coding-library",
            "/other",
        ],
    ] {
        assert!(!cli(tmp.path()).args(flags).output()?.status.success());
    }
    Ok(())
}

#[test]
fn doctor_runs_only_requested_noninteractive_auth_checks_and_omits_output() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let mock = tmp.path().join("agent");
    fs::write(
        &mock,
        "#!/bin/sh\necho \"$*\" >> \"$QIAO_TEST_PROBES\"\necho secret-auth-output >&2\n[ \"$*\" = 'login status' ]\n",
    )?;
    fs::set_permissions(&mock, fs::Permissions::from_mode(0o700))?;
    let log = tmp.path().join("calls");
    let library = tmp.path().join("Runs");
    let doctor = |auth| -> Result<Value> {
        let mut cmd = cli(tmp.path());
        cmd.arg("doctor")
            .arg("--library")
            .arg(&library)
            .env("QIAO_TEST_PROBES", &log);
        for key in ["QIAO_CODEX_BIN", "QIAO_CLAUDE_BIN", "QIAO_AGY_BIN"] {
            cmd.env(key, &mock);
        }
        if auth {
            cmd.arg("--check-auth");
        }
        json_output(cmd.output()?)
    };
    let report = doctor(false)?;
    assert!(!log.exists());
    assert_eq!(report["runs"]["status"], "missing");
    assert!(!library.exists());
    let report = doctor(true)?;
    let tools = report["tools"].as_array().unwrap();
    let auth = |id| &tools.iter().find(|t| t["id"] == id).unwrap()["auth"];
    assert_eq!(auth("codex"), "authenticated");
    assert_eq!(auth("claude"), "not_authenticated");
    assert_eq!(auth("agy-cli"), "host_managed");
    assert_eq!(auth("agy"), "host_managed");
    assert_eq!(
        tools
            .iter()
            .find(|t| t["id"] == "agy-cli")
            .unwrap()["executable"],
        json!(mock)
    );
    assert!(
        tools
            .iter()
            .any(|t| t["id"] == "git" && t["executable"].is_string())
    );
    assert_eq!(fs::read_to_string(log)?, "login status\nauth status\n");
    assert!(!report.to_string().contains("secret-auth-output"));
    Ok(())
}
