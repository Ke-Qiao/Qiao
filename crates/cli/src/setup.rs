use anyhow::{Context, Result, anyhow, ensure};
use clap::ValueEnum;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    env, fs,
    io::{ErrorKind, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};
use toml_edit::{
    Decor, DocumentMut, ImDocument, Item, RawString, Table, TableLike,
    visit::{self, Visit},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Host {
    Agy,
    ClaudeDesktop,
    Cursor,
    Codex,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct HostSetupStatus {
    pub(crate) host: &'static str,
    pub(crate) default_role: &'static str,
    pub(crate) config_path: PathBuf,
    pub(crate) config_exists: bool,
    pub(crate) configured: bool,
    pub(crate) configured_role: Option<String>,
    pub(crate) configured_library: Option<PathBuf>,
    pub(crate) configured_binary: Option<PathBuf>,
    pub(crate) library_matches: bool,
    pub(crate) config_error: Option<String>,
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
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Agy => "agy",
            Self::ClaudeDesktop => "claude-desktop",
            Self::Cursor => "cursor",
            Self::Codex => "codex",
        }
    }

    pub(crate) fn default_role(self) -> &'static str {
        match self {
            Self::Codex => "codex-mcp",
            _ => self.as_str(),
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
            let mut doc = parse_toml(input.unwrap_or(""))?;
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
            let mut config = parse_json(input.unwrap_or("{}"))?;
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

    fn remove_entry(self, input: &str) -> Result<Option<String>> {
        if self == Self::Codex {
            // toml_edit attaches a file header to the first entry. Keep it even when Qiao is first.
            let text = input.strip_prefix('\u{feff}').unwrap_or(input);
            let header_len: usize = text
                .split_inclusive('\n')
                .take_while(|line| {
                    let line = line.trim_start();
                    line.is_empty() || line.starts_with('#')
                })
                .map(str::len)
                .sum();
            let (header, settings) = input.split_at(input.len() - text.len() + header_len);
            if !header.is_empty() {
                parse_toml(header)?;
            }
            let doc = ImDocument::parse(settings)
                .map_err(|_| anyhow!("existing Codex configuration is invalid TOML"))?;
            let Some(item) = doc.get("mcp_servers") else {
                return Ok(None);
            };
            let servers = item
                .as_table_like()
                .context("expected a table at mcp_servers")?;
            let Some((key, entry)) = servers.get_key_value("qiao") else {
                return Ok(None);
            };
            let mut comments = TomlComments {
                source: settings,
                spans: Vec::new(),
            };
            comments.key(key);
            comments.visit_item(entry);

            let mut doc = doc.into_mut();
            doc["mcp_servers"]
                .as_table_like_mut()
                .unwrap()
                .remove("qiao");
            // A removed setting's comments become standalone lines before the document footer.
            doc.set_trailing(format!(
                "{}{}",
                comments.render(),
                doc.trailing().as_str().unwrap_or("")
            ));
            Ok(Some(format!("{header}{doc}")))
        } else {
            let mut doc = parse_json(input)?;
            let Some(item) = doc
                .as_object_mut()
                .context("expected a JSON object")?
                .get_mut("mcpServers")
            else {
                return Ok(None);
            };
            let servers = item
                .as_object_mut()
                .context("expected an object at mcpServers")?;
            if servers.remove("qiao").is_none() {
                return Ok(None);
            }
            Ok(Some(format!("{}\n", serde_json::to_string_pretty(&doc)?)))
        }
    }
}

// Only inspect formatting that the TOML parser identified as whitespace and comments.
// A '#' in a quoted key, a string, or a multiline argument never appears in these spans.
struct TomlComments<'a> {
    source: &'a str,
    spans: Vec<std::ops::Range<usize>>,
}

impl TomlComments<'_> {
    fn formatting(&mut self, raw: Option<&RawString>) {
        if let Some(span) = raw.and_then(RawString::span)
            && self.source[span.clone()].contains('#')
        {
            self.spans.push(span);
        }
    }

    fn decor(&mut self, decor: &Decor) {
        self.formatting(decor.prefix());
        self.formatting(decor.suffix());
    }

    fn key(&mut self, key: &toml_edit::Key) {
        self.decor(key.leaf_decor());
        self.decor(key.dotted_decor());
    }

    fn render(mut self) -> String {
        self.spans.sort_unstable_by_key(|span| span.start);
        self.spans.dedup();
        let mut comments = String::new();
        for span in self.spans {
            for line in self.source[span].lines() {
                if let Some(start) = line.find('#') {
                    comments.push_str(&line[start..]);
                    comments.push('\n');
                }
            }
        }
        comments
    }
}

impl<'doc> Visit<'doc> for TomlComments<'_> {
    fn visit_table(&mut self, table: &'doc Table) {
        self.decor(table.decor());
        self.visit_table_like(table);
    }

    fn visit_table_like(&mut self, table: &'doc dyn TableLike) {
        for (name, item) in table.iter() {
            self.key(table.key(name).unwrap());
            self.visit_item(item);
        }
    }

    fn visit_value(&mut self, value: &'doc toml_edit::Value) {
        self.decor(value.decor());
        if let Some(array) = value.as_array() {
            self.formatting(Some(array.trailing()));
        }
        if let Some(table) = value.as_inline_table() {
            self.formatting(Some(table.preamble()));
        }
        visit::visit_value(self, value);
    }
}

// Parser diagnostics may contain private values or complete lines of the host configuration.
fn parse_toml(input: &str) -> Result<DocumentMut> {
    input
        .parse()
        .map_err(|_| anyhow!("existing Codex configuration is invalid TOML"))
}

fn parse_json(input: &str) -> Result<Value> {
    serde_json::from_str(input).map_err(|_| anyhow!("existing host configuration is invalid JSON"))
}

fn config_metadata(path: &Path) -> Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(Some(meta)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(_) => Err(anyhow!("cannot inspect host configuration path")),
    }
}

fn read_config(path: &Path, meta: &fs::Metadata) -> Result<String> {
    ensure!(
        meta.is_file(),
        "host configuration path is not a regular file"
    );
    let bytes = qiao_sys::fs_private::read_regular_bounded(path, 4 * 1024 * 1024)
        .map_err(|_| anyhow!("cannot read host configuration within 4 MiB limit"))?;
    String::from_utf8(bytes).map_err(|_| anyhow!("host configuration is not valid UTF-8"))
}

fn same_library(configured: &Path, expected: &Path) -> bool {
    match (configured.canonicalize(), expected.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => configured == expected,
    }
}

impl HostSetupStatus {
    fn record_server<'a>(
        &mut self,
        binary: Option<&str>,
        args: impl Iterator<Item = Option<&'a str>>,
        expected_library: &Path,
    ) {
        self.configured = true;
        self.configured_binary = binary.map(PathBuf::from);
        let mut args = args.peekable();
        while let Some(item) = args.next() {
            let Some(arg) = item else { continue };
            if arg == "--" {
                break;
            }
            let (name, inline) = arg
                .split_once('=')
                .map_or((arg, None), |(k, v)| (k, Some(v)));
            if matches!(name, "--agent" | "--library") {
                let value = inline.or_else(|| {
                    args.next_if(|arg| arg.is_some_and(|s| !s.starts_with("--")))
                        .flatten()
                });
                if let Some(value) = value.filter(|s| !s.is_empty()) {
                    if name == "--agent" {
                        self.configured_role = Some(value.to_owned());
                    } else {
                        self.configured_library = Some(PathBuf::from(value));
                    }
                }
            }
        }
        self.library_matches = self
            .configured_library
            .as_deref()
            .is_some_and(|p| same_library(p, expected_library));
    }

    fn inspect_entry(&mut self, host: Host, input: &str, expected_library: &Path) -> Result<()> {
        if host == Host::Codex {
            let doc = parse_toml(input)?;
            if let Some(item) = doc.get("mcp_servers") {
                let servers = item
                    .as_table_like()
                    .context("expected a table at mcp_servers")?;
                if let Some(item) = servers.get("qiao") {
                    let server = item
                        .as_table_like()
                        .context("expected a table at mcp_servers.qiao")?;
                    self.record_server(
                        server.get("command").and_then(Item::as_str),
                        server
                            .get("args")
                            .and_then(Item::as_array)
                            .into_iter()
                            .flatten()
                            .map(toml_edit::Value::as_str),
                        expected_library,
                    );
                }
            }
        } else {
            let doc = parse_json(input)?;
            if let Some(item) = doc
                .as_object()
                .context("expected a JSON object")?
                .get("mcpServers")
            {
                let servers = item
                    .as_object()
                    .context("expected an object at mcpServers")?;
                if let Some(item) = servers.get("qiao") {
                    let server = item
                        .as_object()
                        .context("expected an object at mcpServers.qiao")?;
                    self.record_server(
                        server.get("command").and_then(Value::as_str),
                        server
                            .get("args")
                            .and_then(Value::as_array)
                            .into_iter()
                            .flatten()
                            .map(Value::as_str),
                        expected_library,
                    );
                }
            }
        }
        Ok(())
    }
}

pub(crate) fn inspect(host: Host, expected_library: &Path) -> Result<HostSetupStatus> {
    Ok(inspect_at(host, host.config_path()?, expected_library))
}

fn inspect_at(host: Host, path: PathBuf, expected_library: &Path) -> HostSetupStatus {
    let mut status = HostSetupStatus {
        host: host.as_str(),
        default_role: host.default_role(),
        config_path: path,
        config_exists: false,
        configured: false,
        configured_role: None,
        configured_library: None,
        configured_binary: None,
        library_matches: false,
        config_error: None,
    };
    let result = config_metadata(&status.config_path).and_then(|meta| {
        if let Some(meta) = meta {
            status.config_exists = true;
            let body = read_config(&status.config_path, &meta)?;
            status.inspect_entry(host, &body, expected_library)?;
        }
        Ok(())
    });
    status.config_error = result.err().map(|e| e.to_string());
    status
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

/// Serialize edits with the same parent lock and publish a complete private file in one rename.
fn update_config(
    path: &Path,
    create: bool,
    edit: impl FnOnce(Option<&str>) -> Result<Option<String>>,
) -> Result<bool> {
    let parent = path.parent().context("missing configuration directory")?;
    if create {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)?;
    }
    let dir = match fs::OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_DIRECTORY)
        .open(parent)
    {
        Ok(dir) => dir,
        Err(e) if !create && e.kind() == ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
    };
    dir.lock()?;
    let previous = config_metadata(path)?
        .map(|meta| read_config(path, &meta))
        .transpose()?;
    let Some(body) = edit(previous.as_deref())? else {
        return Ok(false);
    };
    if previous.as_deref() == Some(&body) {
        return Ok(false);
    }
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    tmp.write_all(body.as_bytes())?;
    tmp.as_file().sync_all()?;
    tmp.persist(path)?;
    dir.sync_all()?;
    Ok(true)
}

fn write_config(host: Host, path: &Path, binary: &str, args: &[String]) -> Result<()> {
    update_config(path, true, |prev| host.merge(prev, binary, args).map(Some))?;
    Ok(())
}

pub(crate) fn remove(host: Host, expected_library: &Path) -> Result<Value> {
    ensure!(
        expected_library.is_absolute(),
        "expected an absolute --library directory"
    );
    let path = host.config_path()?;
    let removed = update_config(&path, false, |previous| match previous {
        Some(input) => host.remove_entry(input),
        None => Ok(None),
    })?;
    Ok(json!({
        "host": host.as_str(),
        "config_path": path,
        "removed": removed,
        "mcp_setup": inspect_at(host, path.clone(), expected_library),
    }))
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
    let agent = agent.as_deref().unwrap_or(host.default_role());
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
        "mcp_setup":inspect(host, &library)?,
        "config":config,"written":write,"smoke":{"status":"passed","temporary_library":dry_run,"tools":tools}}),
    )
}
