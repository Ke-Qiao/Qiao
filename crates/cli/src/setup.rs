use anyhow::{Context, Result, anyhow, ensure};
use clap::ValueEnum;
use serde_json::{Value, json};
use std::{
    env, fs,
    io::{ErrorKind, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};
use toml_edit::{DocumentMut, Item, Table};

#[derive(Clone, Copy, ValueEnum)]
pub(crate) enum Host {
    Agy,
    ClaudeDesktop,
    Cursor,
    Codex,
}

fn home() -> Result<PathBuf> {
    env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .context("expected an absolute home directory")
}

pub(crate) fn default_library() -> Result<PathBuf> {
    let data = if cfg!(target_os = "macos") {
        home()?.join("Library/Application Support")
    } else {
        env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or(home()?.join(".local/share"))
    };
    Ok(data.join("Qiao/Runs"))
}

impl Host {
    fn role(self) -> &'static str {
        match self {
            Self::Agy => "agy",
            Self::ClaudeDesktop => "claude-desktop",
            Self::Cursor => "cursor",
            Self::Codex => "codex-mcp",
        }
    }

    fn config_path(self) -> Result<PathBuf> {
        let home = home()?;
        Ok(match self {
            Self::Agy => home.join(".gemini/config/mcp_config.json"),
            Self::Cursor => home.join(".cursor/mcp.json"),
            Self::ClaudeDesktop if cfg!(target_os = "macos") => {
                home.join("Library/Application Support/Claude/claude_desktop_config.json")
            }
            Self::ClaudeDesktop => env::var_os("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .unwrap_or(home.join(".config"))
                .join("Claude/claude_desktop_config.json"),
            Self::Codex => env::var_os("CODEX_HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .unwrap_or(home.join(".codex"))
                .join("config.toml"),
        })
    }

    fn merge(self, input: Option<&str>, binary: &str, args: &[String]) -> Result<String> {
        if matches!(self, Self::Codex) {
            let mut doc = input
                .unwrap_or("")
                .parse::<DocumentMut>()
                .map_err(|_| anyhow!("existing Codex configuration is invalid TOML"))?;
            let servers = doc
                .entry("mcp_servers")
                .or_insert(Item::Table(Table::new()))
                .as_table_like_mut()
                .context("expected a table at mcp_servers")?;
            let mut server = Table::new();
            server["command"] = toml_edit::value(binary);
            server["args"] = toml_edit::value(
                args.iter()
                    .map(String::as_str)
                    .collect::<toml_edit::Array>(),
            );
            servers.insert("qiao", Item::Table(server));
            Ok(doc.to_string())
        } else {
            let mut config: Value = serde_json::from_str(input.unwrap_or("{}"))
                .map_err(|_| anyhow!("existing host configuration is invalid JSON"))?;
            let servers = config
                .as_object_mut()
                .context("expected a JSON object")?
                .entry("mcpServers")
                .or_insert_with(|| json!({}))
                .as_object_mut()
                .context("expected an object at mcpServers")?;
            servers.insert("qiao".to_owned(), json!({"command":binary,"args":args}));
            Ok(format!("{}\n", serde_json::to_string_pretty(&config)?))
        }
    }
}

pub(crate) fn library_diagnostic(path: &Path) -> Value {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            let mode = meta.permissions().mode() & 0o7777;
            let status = if !meta.is_dir() {
                "not_directory"
            } else if mode == 0o700 {
                "ok"
            } else {
                "wrong_mode"
            };
            json!({"path":path,"status":status,"mode":format!("{mode:04o}"),"expected_mode":"0700"})
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {
            json!({"path":path,"status":"missing","expected_mode":"0700"})
        }
        Err(e) => {
            json!({"path":path,"status":"unreadable","error":e.to_string(),"expected_mode":"0700"})
        }
    }
}

/// Merge under a directory lock and publish a complete private file in one rename.
fn write_config(host: Host, path: &Path, binary: &str, args: &[String]) -> Result<()> {
    let parent = path.parent().context("missing configuration directory")?;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(parent)?;
    let dir = fs::OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_DIRECTORY)
        .open(parent)?;
    dir.lock()?;
    let previous = match fs::symlink_metadata(path) {
        Ok(_) => Some(String::from_utf8(
            qiao_sys::fs_private::read_regular_bounded(path, 4 * 1024 * 1024)?,
        )?),
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };
    let body = host.merge(previous.as_deref(), binary, args)?;
    if previous.as_deref() != Some(&body) {
        let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
        tmp.write_all(body.as_bytes())?;
        tmp.as_file().sync_all()?;
        tmp.persist(path)?;
        dir.sync_all()?;
    }
    Ok(())
}

pub(crate) fn run(
    host: Host,
    library: PathBuf,
    agent: Option<String>,
    write: bool,
    dry_run: bool,
) -> Result<Value> {
    ensure!(
        library.is_absolute(),
        "expected an absolute --library directory"
    );
    let agent = agent.as_deref().unwrap_or(host.role());
    crate::validate_mcp_role(agent)?;
    let binary = env::current_exe()?
        .canonicalize()
        .context("locate running qiao executable")?;
    let command = binary.to_str().context("expected a UTF-8 qiao path")?;
    let config_path = host.config_path()?;
    let args_for = |root: &Path| -> Result<Vec<String>> {
        Ok([
            "mcp",
            "--agent",
            agent,
            "--library",
            root.to_str().context("expected a UTF-8 run library path")?,
        ]
        .map(str::to_owned)
        .into())
    };
    let args = args_for(&library)?;
    let snippet = host.merge(None, command, &args)?;
    let config = if matches!(host, Host::Codex) {
        Value::String(snippet)
    } else {
        serde_json::from_str(&snippet)?
    };
    // A handshake creates a live session record. Keep all dry-run writes in a temporary library.
    let temporary = dry_run.then(tempfile::tempdir).transpose()?;
    let smoke_args = if let Some(temp) = &temporary {
        args_for(temp.path())?
    } else {
        qiao_sys::fs_private::create_private_dir_all(&library)?;
        ensure!(
            library_diagnostic(&library)["status"] == "ok",
            "expected mode 0700 on {}",
            library.display()
        );
        args.clone()
    };
    let tools = qiao_mcp::smoke(&binary, &smoke_args)?;
    if write {
        write_config(host, &config_path, command, &args)
            .with_context(|| format!("configure {}", config_path.display()))?;
    }
    Ok(
        json!({"agent":agent,"binary":binary,"library":library_diagnostic(&library),"config_path":config_path,
        "config":config,"written":write,"smoke":{"status":"passed","temporary_library":dry_run,"tools":tools}}),
    )
}
