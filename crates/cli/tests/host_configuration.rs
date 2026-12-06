use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::symlink,
    path::Path,
    process::{Command, Output},
};

const HOSTS: [(&str, &str, &str); 4] = [
    ("agy", "agy", ".gemini/config/mcp_config.json"),
    ("cursor", "cursor", ".cursor/mcp.json"),
    (
        "claude-desktop",
        "claude-desktop",
        if cfg!(target_os = "macos") {
            "Library/Application Support/Claude/claude_desktop_config.json"
        } else {
            "xdg settings/Claude/claude_desktop_config.json"
        },
    ),
    ("codex", "codex-mcp", "codex settings/config.toml"),
];

fn setup(home: &Path, host: &str, library: &Path, action: &str) -> Result<Output> {
    Ok(Command::new(env!("CARGO_BIN_EXE_qiao"))
        .current_dir(home)
        .env("HOME", home)
        .env("CODEX_HOME", home.join("codex settings"))
        .env("XDG_CONFIG_HOME", home.join("xdg settings"))
        .args(["setup", host, action, "--library"])
        .arg(library)
        .output()?)
}

fn output_json(output: Output) -> Result<Value> {
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}

#[test]
fn inspect_and_remove_only_the_qiao_entry_across_all_hosts() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let home = tmp.path();
    let library = home.join("library with spaces");
    let alias = home.join("library alias");
    fs::create_dir(&library)?;
    symlink(&library, &alias)?;
    for (host, role, relative) in HOSTS {
        let path = home.join(relative);
        let remove = || -> Result<Value> { output_json(setup(home, host, &library, "--remove")?) };
        let missing = remove()?;
        assert_eq!(missing["host"], host);
        assert_eq!(missing["config_path"], json!(path));
        assert_eq!(missing["removed"], false);
        assert_eq!(missing["mcp_setup"]["config_exists"], false);
        assert_eq!(missing["mcp_setup"]["config_error"], Value::Null);
        assert!(!path.parent().unwrap().exists());

        fs::create_dir_all(path.parent().unwrap())?;
        let other = "secret-for-another-server";
        let binary = "/fixture/qiao";
        let args = if host == "codex" {
            json!([
                "mcp",
                "--agent",
                "custom",
                format!("--library={}", alias.display()),
                "--token=secret-in-args"
            ])
        } else {
            json!([
                "mcp",
                "--agent=custom",
                "--library",
                alias,
                "--token=secret-in-args"
            ])
        };
        let original = if host == "codex" {
            format!(
                "# keep this header\n[mcp_servers.qiao]\ncommand = '{binary}'\nargs = {args}\n\n# keep this server comment\n[mcp_servers.other]\ncommand = '{other}'\n[preferences]\nmodel = 'local'\n"
            )
        } else {
            json!({"pref": 3, "mcpServers": {
                "qiao": {"command":binary, "args":args, "env":{"PERSONAL":"secret-in-env"}},
                "other": {"command": other}
            }})
            .to_string()
        };
        fs::write(&path, &original)?;
        let preview = output_json(setup(home, host, &library, "--dry-run")?)?;
        let status = &preview["mcp_setup"];
        assert_eq!(
            status,
            &json!({
                "host":host, "default_role":role, "config_path":path, "config_exists":true,
                "configured":true, "configured_role":"custom", "configured_library":alias,
                "configured_binary":binary, "library_matches":true, "config_error":null
            })
        );
        assert!(!preview.to_string().contains("secret-"));
        assert_eq!(fs::read_to_string(&path)?, original);

        let removed = remove()?;
        assert_eq!(removed["removed"], true);
        assert_eq!(removed["mcp_setup"]["config_exists"], true);
        assert_eq!(removed["mcp_setup"]["configured"], false);
        assert_eq!(removed["mcp_setup"]["configured_role"], Value::Null);
        assert_eq!(removed["mcp_setup"]["library_matches"], false);
        assert!(!removed.to_string().contains("secret-"));
        let preserved = fs::read_to_string(&path)?;
        if host == "codex" {
            let doc: toml_edit::DocumentMut = preserved.parse()?;
            assert!(preserved.starts_with("# keep this header\n"));
            assert!(preserved.contains("# keep this server comment"));
            assert_eq!(doc["preferences"]["model"].as_str(), Some("local"));
            assert_eq!(doc["mcp_servers"]["other"]["command"].as_str(), Some(other));
            assert!(doc["mcp_servers"].get("qiao").is_none());
        } else {
            assert_eq!(
                serde_json::from_str::<Value>(&preserved)?,
                json!({"pref":3, "mcpServers":{"other":{"command":other}}})
            );
        }
        assert_eq!(remove()?["removed"], false);
        assert_eq!(fs::read_to_string(&path)?, preserved);
    }
    Ok(())
}

#[test]
fn missing_libraries_use_exact_paths_and_invalid_configs_never_leak_contents() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let home = tmp.path();
    let library = home.join("missing library");
    for (host, _, relative) in HOSTS {
        let config = home.join(relative);
        fs::create_dir_all(config.parent().unwrap())?;
        let original = if host == "codex" {
            format!(
                "mcp_servers.qiao.args = ['--library', '{}']\n",
                library.display()
            )
        } else {
            json!({"mcpServers":{"qiao":{"args":[format!("--library={}", library.display())]}}})
                .to_string()
        };
        fs::write(&config, original)?;
        for (expected, matches) in [(&library, true), (&home.join("another library"), false)] {
            let result = output_json(setup(home, host, expected, "--dry-run")?)?;
            assert_eq!(result["mcp_setup"]["library_matches"], matches);
            assert_eq!(result["mcp_setup"]["configured_role"], Value::Null);
        }
        let invalid = "private-parse-error-content = [";
        fs::write(&config, invalid)?;
        let preview = output_json(setup(home, host, &library, "--dry-run")?)?;
        assert!(preview["mcp_setup"]["config_error"].is_string());
        assert!(!preview.to_string().contains("private-parse-error-content"));
        let err = setup(home, host, &library, "--remove")?;
        assert!(!err.status.success());
        assert!(!String::from_utf8_lossy(&err.stderr).contains("private-parse-error-content"));
        assert_eq!(fs::read_to_string(&config)?, invalid);

        let oversized = fs::File::create(&config)?;
        oversized.set_len(4 * 1024 * 1024 + 1)?;
        drop(oversized);
        let preview = output_json(setup(home, host, &library, "--dry-run")?)?;
        assert!(
            preview["mcp_setup"]["config_error"]
                .as_str()
                .unwrap()
                .contains("4 MiB")
        );
        assert!(!setup(home, host, &library, "--remove")?.status.success());
        assert_eq!(fs::metadata(&config)?.len(), 4 * 1024 * 1024 + 1);

        let target = config.with_extension("original");
        fs::remove_file(&config)?;
        fs::write(&target, invalid)?;
        for is_symlink in [true, false] {
            if is_symlink {
                symlink(&target, &config)?;
            } else {
                fs::remove_file(&config)?;
                fs::create_dir(&config)?;
            }
            let preview = output_json(setup(home, host, &library, "--dry-run")?)?;
            assert_eq!(preview["mcp_setup"]["config_exists"], true);
            assert_eq!(
                preview["mcp_setup"]["config_error"],
                "host configuration path is not a regular file"
            );
            assert!(!setup(home, host, &library, "--remove")?.status.success());
            assert_eq!(fs::read_to_string(&target)?, invalid);
            assert_eq!(fs::symlink_metadata(&config)?.is_symlink(), is_symlink);
        }
        assert!(!library.exists());
    }
    Ok(())
}

#[test]
fn codex_removal_preserves_comment_occurrences_and_discards_hashes_in_quoted_data() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let home = tmp.path();
    let config = home.join("codex settings/config.toml");
    fs::create_dir_all(config.parent().unwrap())?;
    for original in [
        r##"# file header
[mcp_servers.other]
command = "other" # other inline

# between tables
[mcp_servers.qiao] # header inline
command = "/private/#removed-command" # repeated
"#removed-key" = """
  #removed-multiline
""" # true multiline comment
args = [ # array start
    "first #removed-arg", # array element
    '''another
    #removed-literal
    ''', # array end
] # repeated
[mcp_servers.qiao.env] # nested table
secret = "#removed-value" # env comment
# footer
"##,
        r##"# file header
[mcp_servers]
other = { command = "other" } # other inline
# between tables
qiao = { command = "/private/#removed-command", args = [
  "#removed-arg", # array end
] } # repeated
# footer
"##,
        r##"# file header
mcp_servers.other.command = "other" # other inline
# between tables
mcp_servers.qiao.args = [
  "#removed-arg", # array end
] # repeated
# footer
"##,
    ] {
        fs::write(&config, original)?;
        let removed = output_json(setup(home, "codex", &home.join("Runs"), "--remove")?)?;
        assert_eq!(removed["removed"], true);
        let saved = fs::read_to_string(&config)?;
        assert!(!saved.contains("#removed-"));
        assert!(saved.starts_with("# file header\n"));
        for comment in [
            "# file header",
            "# other inline",
            "# between tables",
            "# header inline",
            "# repeated",
            "# true multiline comment",
            "# array start",
            "# array element",
            "# array end",
            "# nested table",
            "# env comment",
            "# footer",
        ] {
            assert_eq!(
                saved.matches(comment).count(),
                original.matches(comment).count(),
                "{comment} in {saved}"
            );
        }
        let doc: toml_edit::DocumentMut = saved.parse()?;
        assert!(doc["mcp_servers"].get("qiao").is_none());
        assert_eq!(
            doc["mcp_servers"]["other"]["command"].as_str(),
            Some("other")
        );
    }
    Ok(())
}
