use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    os::unix::fs::{PermissionsExt, symlink},
    path::Path,
    process::{Command, Output, Stdio},
};

#[allow(dead_code)]
#[path = "support/mcp.rs"]
mod mcp;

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
        let tools: Vec<&str> = dry["smoke"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v.as_str())
            .collect();
        assert_eq!(tools.len(), 13);
        assert!(tools.contains(&"list_runs"));
        assert!(tools.contains(&"claim_code"));
        assert!(tools.contains(&"ask_user"));
        assert!(tools.contains(&"get_project_board"));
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

fn fixture_agents(home: &Path) -> Result<Command> {
    let binary = home.join("cursor");
    fs::write(
        &binary,
        "#!/bin/sh\ncase \"$*\" in\n  --version) echo 'fixture v1.5.17';;\n  'login status') echo private-auth-fixture; exit 0;;\n  'auth status') echo private-auth-fixture >&2; exit 1;;\n  *) exit 2;;\nesac\n",
    )?;
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o700))?;
    let mut cmd = cli(home);
    cmd.env("PATH", home)
        .env("QIAO_CODEX_BIN", &binary)
        .env("QIAO_CLAUDE_BIN", &binary)
        .env("QIAO_AGY_BIN", &binary)
        .env("QIAO_AIDER_BIN", home.join("missing"))
        .env_remove("XDG_DATA_HOME");
    Ok(cmd)
}

fn api_reply(home: &Path, db: &Path, op: Value) -> Result<Value> {
    let mut client = fixture_agents(home)?
        .arg("--db")
        .arg(db)
        .arg("api")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    writeln!(
        client.stdin.take().unwrap(),
        "{}",
        json!({"v":1, "id":7, "request":op})
    )?;
    let output = client.wait_with_output()?;
    assert!(!String::from_utf8_lossy(&output.stderr).contains("private-auth-fixture"));
    let reply = json_output(output)?;
    assert_eq!(reply["id"], 7);
    assert!(!reply.to_string().contains("private-auth-fixture"));
    Ok(reply)
}

fn row<'a>(report: &'a Value, id: &str) -> &'a Value {
    report["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["id"] == id)
        .unwrap()
}

#[test]
fn agent_environment_cli_and_ipc_share_catalog_fields_and_auth_semantics() -> Result<()> {
    let home = tempfile::tempdir()?;
    let home = home.path();
    let db = home.join("future/run.sqlite");
    let report = json_output(fixture_agents(home)?.arg("agents").output()?)?;
    assert_eq!(
        report,
        api_reply(home, &db, json!({"op":"agent_environment"}))?["result"]
    );
    assert_eq!(report["runs"]["status"], "missing");
    assert_eq!(report.as_object().unwrap().len(), 2);
    let agents = report["agents"].as_array().unwrap();
    let ids: Vec<_> = agents.iter().map(|a| a["id"].as_str().unwrap()).collect();
    assert_eq!(
        ids,
        [
            "codex",
            "claude",
            "agy-cli",
            "agy",
            "cursor",
            "claude-desktop",
            "codex-mcp",
            "aider",
            "gemini-cli",
            "opencode",
            "cursor-cli",
            "deepseek-harness",
            "hermes",
            "grok",
            "pi",
            "deveco-code"
        ]
    );
    for (index, a) in agents.iter().enumerate() {
        let keys = [
            "id",
            "kind",
            "executable",
            "executable_source",
            "cli_version",
            "desktop_app",
            "desktop_version",
            "auth",
            "min_version",
            "version_supported",
            "mcp_host",
            "mcp_setup",
            "sessions",
        ];
        assert_eq!(a.as_object().unwrap().len(), keys.len());
        assert!(keys.iter().all(|k| a.get(k).is_some()));
        assert_eq!(a["sessions"], json!([]));
        if (3..7).contains(&index) {
            assert_eq!(a["kind"], "mcp_host");
            assert_eq!(a["mcp_host"], a["mcp_setup"]["host"]);
            assert_eq!(a["mcp_setup"]["config_exists"], false);
        } else {
            assert_eq!(
                a["kind"],
                if index < 3 {
                    "native"
                } else {
                    "discovery_only"
                }
            );
            assert!(a["mcp_host"].is_null() && a["mcp_setup"].is_null());
        }
    }
    assert_eq!(row(&report, "codex")["auth"], "not_checked");
    assert_eq!(row(&report, "codex-mcp")["cli_version"], "1.5.17");
    assert_eq!(row(&report, "agy-cli")["min_version"], "1.5.18");
    assert_eq!(row(&report, "agy-cli")["version_supported"], false);
    assert_eq!(row(&report, "agy")["version_supported"], true);
    let out = fixture_agents(home)?
        .args(["agents", "--check-auth"])
        .output()?;
    assert!(!String::from_utf8_lossy(&out.stderr).contains("private-auth-fixture"));
    let checked = json_output(out)?;
    assert_eq!(
        checked,
        api_reply(
            home,
            &db,
            json!({"op":"agent_environment","check_auth":true})
        )?["result"]
    );
    assert_eq!(row(&checked, "codex")["auth"], "authenticated");
    assert_eq!(row(&checked, "claude")["auth"], "not_authenticated");
    assert!(!Path::new(report["runs"]["path"].as_str().unwrap()).exists());
    assert!(!db.parent().unwrap().exists());
    Ok(())
}

#[test]
fn ipc_setup_and_removal_reflect_live_sessions_in_selected_library_and_database() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let home = temp.path();
    let library = home.join("Runs");
    let db = home.join("other/run.sqlite");
    let config = home.join(".cursor/mcp.json");
    let setup = |write, dry_run| {
        api_reply(
            home,
            &db,
            json!({
                "op": "setup_host", "host": "cursor", "library": library,
                "agent": "designer", "write": write, "dry_run": dry_run
            }),
        )
    };
    let dry = setup(false, true)?;
    assert_eq!(dry["result"]["smoke"]["status"], "passed");
    assert_eq!(dry["result"]["written"], false);
    assert_eq!(dry["result"]["mcp_setup"]["configured"], false);
    assert!(setup(true, true)?["error"].is_object());
    assert!(!library.exists() && !config.exists());
    let saved = setup(true, false)?;
    assert_eq!(saved["result"]["written"], true);
    assert_eq!(saved["result"]["mcp_setup"]["configured_role"], "designer");
    assert_eq!(saved["result"]["mcp_setup"]["library_matches"], true);
    assert!(config.exists() && !db.exists());

    let inner = library.join("inside/run.sqlite");
    qiao_core::Inbox::open(&inner)?;
    qiao_core::Inbox::open(&db)?;
    let mut scoped = mcp::Host::spawn(
        cli(home)
            .args(["mcp", "--agent", "designer", "--library"])
            .arg(&library),
    );
    let mut fixed = mcp::Host::start_as(&db, "cursor");
    for host in [&mut scoped, &mut fixed] {
        host.initialize("fixture host");
        host.request("tools/list", json!({}));
    }
    let op = json!({"op":"agent_environment","library":library});
    let same = api_reply(home, &inner, op.clone())?;
    let sessions = row(&same["result"], "cursor")["sessions"]
        .as_array()
        .unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0]["agent"], "designer");
    let combined = api_reply(home, &db, op)?;
    let sessions = row(&combined["result"], "cursor")["sessions"]
        .as_array()
        .unwrap();
    assert_eq!(sessions.len(), 2);
    assert!(
        sessions
            .iter()
            .any(|s| s["agent"] == "designer" && s["scope"] == "library")
    );
    assert!(
        sessions
            .iter()
            .any(|s| s["agent"] == "cursor" && s["scope"] == "run")
    );
    assert_eq!(row(&combined["result"], "codex")["sessions"], json!([]));
    scoped.close();
    fixed.close();

    let remove = json!({"op":"remove_host_setup","host":"cursor","library":library});
    let removed = api_reply(home, &db, remove.clone())?;
    assert_eq!(removed["result"]["removed"], true);
    assert_eq!(removed["result"]["mcp_setup"]["configured"], false);
    assert_eq!(api_reply(home, &db, remove)?["result"]["removed"], false);
    Ok(())
}

#[test]
fn new_operations_reject_unknown_fields_and_conflicting_flags() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let home = temp.path();
    let db = home.join("missing");
    for op in [
        json!({"op":"agent_environment","unknown":true}),
        json!({"op":"setup_host","host":"codex","unknown":true}),
        json!({"op":"remove_host_setup","host":"codex","unknown":true}),
        json!({"op":"remove_host_setup","host":"codex-mcp"}),
    ] {
        assert_eq!(
            api_reply(home, &db, op)?["error"]["code"],
            "invalid_request"
        );
    }
    assert!(
        api_reply(
            home,
            &db,
            json!({"op":"agent_environment","library":"relative"})
        )?["error"]
            .is_object()
    );
    for flags in [&["--write"][..], &["--dry-run"], &["--agent", "custom"]] {
        assert!(
            !cli(home)
                .args(["setup", "cursor", "--remove"])
                .args(flags)
                .output()?
                .status
                .success()
        );
    }
    assert!(!db.exists());
    Ok(())
}
