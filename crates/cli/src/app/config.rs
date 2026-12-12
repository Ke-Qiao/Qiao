//! Opt-in, local host registration. A preview never reads the host's other
//! settings. A write parses and validates all files before changing any of them.
use super::{Bridge, Host};
use anyhow::{Context, Result, anyhow, ensure};
use clap::Args;
use serde_json::{Value, json};
use std::{
    env, fs,
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
};
use toml_edit::{DocumentMut, Item, Table};

const MCP: &str = "qiao_desktop";
const SIDE: &str = "qiao-desktop";
mod access;
pub(super) use access::{Access, access};

#[derive(Args, Default)]
pub struct Setup {
    /// Antigravity App project for agentapi new-conversation.
    #[arg(long)]
    pub project_id: Option<String>,
    /// Apply the configuration to this host.
    #[arg(long, conflicts_with = "remove")]
    pub write: bool,
    /// Remove only entries owned by this Qiao installation.
    #[arg(long)]
    pub remove: bool,
    /// Override the host configuration directory, e.g. for a test profile.
    #[arg(long)]
    pub config_dir: Option<PathBuf>,
    /// Show the stdio configuration for a Claude Code channel.
    #[arg(long,conflicts_with_all=["write","remove","config_dir"])]
    pub channel: bool,
}

fn default_dir(host: Host) -> Result<PathBuf> {
    let home = PathBuf::from(
        env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
            .context("home directory unavailable")?,
    );
    Ok(match host {
        Host::Agy => home.join(".gemini").join("config"),
        Host::Codex => env::var_os("CODEX_HOME")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or(home.join(".codex")),
        Host::Claude if cfg!(windows) => {
            PathBuf::from(env::var_os("APPDATA").context("APPDATA unavailable")?).join("Claude")
        }
        Host::Claude if cfg!(target_os = "macos") => {
            home.join("Library/Application Support/Claude")
        }
        Host::Claude => env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or(home.join(".config"))
            .join("Claude"),
    })
}

fn read(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::symlink_metadata(path) {
        Ok(m) => ensure!(m.is_file(), "expected a regular configuration file"),
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    Ok(Some(qiao_sys::fs_private::read_regular_bounded(
        path,
        8 * 1024 * 1024,
    )?))
}

struct Change {
    path: PathBuf,
    before: Option<Vec<u8>>,
    after: Option<Vec<u8>>,
}

fn replace(path: &Path, expected: &Option<Vec<u8>>, bytes: &Option<Vec<u8>>) -> Result<()> {
    let changed = "host settings changed concurrently, please try again";
    ensure!(&read(path)? == expected, "{changed}");
    let Some(bytes) = bytes else {
        fs::remove_file(path)?;
        return Ok(());
    };
    let dir = path.parent().context("expected config parent")?;
    fs::create_dir_all(dir)?;
    ensure!(
        fs::symlink_metadata(dir)?.is_dir(),
        "expected a regular host configuration directory"
    );
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        let handle = fs::OpenOptions::new()
            .access_mode(0x0006_0000)
            .open(tmp.path())?;
        crate::network::windows_private::secret(&handle)?;
    }
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    if expected.is_none() {
        tmp.persist_noclobber(path)?;
    } else {
        ensure!(&read(path)? == expected, "{changed}");
        tmp.persist(path)?;
    }
    Ok(())
}

fn apply(changes: &[Change]) -> Result<()> {
    for (i, c) in changes.iter().enumerate() {
        if let Err(err) = replace(&c.path, &c.before, &c.after) {
            let mut errors = Vec::new();
            for previous in changes[..i].iter().rev() {
                if replace(&previous.path, &previous.after, &previous.before).is_err() {
                    errors.push(previous.path.display().to_string());
                }
            }
            ensure!(
                errors.is_empty(),
                "configuration error. Check partially changed files: {}",
                errors.join(", ")
            );
            return Err(err).with_context(|| format!("update {}", c.path.display()));
        }
    }
    Ok(())
}

// serde_json::Value normally keeps the last copy of a duplicate key.
// Refuse ambiguous input before reserializing someone else's settings.
struct UniqueKeys;

impl<'de> serde::Deserialize<'de> for UniqueKeys {
    fn deserialize<D: serde::Deserializer<'de>>(de: D) -> std::result::Result<Self, D::Error> {
        struct Validate;
        impl<'de> serde::de::Visitor<'de> for Validate {
            type Value = UniqueKeys;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("JSON with unique object keys")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut keys = std::collections::HashSet::new();
                while let Some(k) = map.next_key::<String>()? {
                    if !keys.insert(k) {
                        return Err(serde::de::Error::custom("duplicate setting"));
                    }
                    map.next_value::<UniqueKeys>()?;
                }
                Ok(UniqueKeys)
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Self::Value, A::Error> {
                while seq.next_element::<UniqueKeys>()?.is_some() {}
                Ok(UniqueKeys)
            }
            fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
                Ok(UniqueKeys)
            }
            fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
                Ok(UniqueKeys)
            }
            fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
                Ok(UniqueKeys)
            }
            fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
                Ok(UniqueKeys)
            }
            fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
                Ok(UniqueKeys)
            }
            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(UniqueKeys)
            }
        }
        de.deserialize_any(Validate)
    }
}

fn parse_settings(path: &Path, bytes: &[u8]) -> Result<Value> {
    let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes);
    serde_json::from_slice::<UniqueKeys>(bytes)
        .and_then(|_| serde_json::from_slice::<Value>(bytes))
        .map_err(|_| anyhow!("invalid JSON or duplicate keys in {}", path.display()))
}

fn project_id_valid(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 512
        && !s.chars().any(char::is_control)
        && !s.starts_with('<')
        && !s.ends_with('>')
}

fn project_uuid(s: &str) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => c == b'-',
            _ => c.is_ascii_hexdigit(),
        })
}

/// Project discovery is opt-in. Read only the bindings and matching project
/// metadata. Never return resource URIs, grants or other host configuration.
pub(super) fn projects(dir: Option<&Path>, with_names: bool) -> Result<Value> {
    let dir = match dir {
        Some(dir) => dir.to_owned(),
        None => default_dir(Host::Agy)?,
    };
    ensure!(
        dir.is_absolute(),
        "expected an absolute configuration directory"
    );
    let path = dir.join("config.json");
    let settings = match read(&path)? {
        Some(raw) => parse_settings(&path, &raw)?,
        None => json!({}),
    };
    let mut ids: std::collections::BTreeSet<String> = settings["sidecars"]
        .as_object()
        .into_iter()
        .flat_map(|m| m.iter())
        .filter(|(key, _)| key.as_str() != "swarm/swarm_board")
        .map(|(_, entry)| entry)
        .filter_map(|entry| entry["projectId"].as_str())
        .map(str::trim)
        .filter(|s| project_id_valid(s))
        .map(str::to_owned)
        .collect();
    let mut names = serde_json::Map::new();
    let folder = dir.join("projects");
    if fs::symlink_metadata(&folder).is_ok_and(|info| info.is_dir()) {
        for entry in fs::read_dir(folder)? {
            let entry = entry?;
            let file = entry.file_name();
            let Some(id) = file
                .to_str()
                .and_then(|s| s.strip_suffix(".json"))
                .filter(|s| project_uuid(s))
            else {
                continue;
            };
            if !entry.file_type().is_ok_and(|kind| kind.is_file()) {
                continue;
            }
            let path = entry.path();
            let Ok(project) = qiao_sys::fs_private::read_regular_bounded(&path, 1024 * 1024)
                .and_then(|bytes| parse_settings(&path, &bytes))
            else {
                continue;
            };
            if project["id"].as_str() != Some(id) {
                continue;
            }
            if !project["sidecar"].is_null() || project["name"] == "swarm/swarm_board" {
                ids.remove(id);
                continue;
            }
            let Some(name) = project["name"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty() && s.len() <= 512 && !s.chars().any(char::is_control))
            else {
                continue;
            };
            ids.insert(id.to_owned());
            if with_names {
                names.insert(id.to_owned(), json!(name));
            }
        }
    }
    let mut result = json!({"project_ids":ids});
    if with_names {
        result["project_names"] = Value::Object(names);
    }
    Ok(result)
}

// App 2.40 migrates a binding to a dedicated project with a different ID.
// A repeated installation must not keep replacing the same managed project.
fn same_service_project(config: &Path, current: &str, requested: &str) -> bool {
    if current == requested {
        return true;
    }
    let Some(dir) = config.parent().map(|parent| parent.join("projects")) else {
        return false;
    };
    if !fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir()) {
        return false;
    }
    let load = |id: &str| -> Option<Value> {
        if !project_uuid(id) {
            return None;
        }
        let path = dir.join(format!("{id}.json"));
        let raw = qiao_sys::fs_private::read_regular_bounded(&path, 1024 * 1024).ok()?;
        let p = parse_settings(&path, &raw).ok()?;
        if p["id"].as_str() != Some(id) {
            return None;
        }
        Some(p)
    };
    let (Some(bound), Some(source)) = (load(current), load(requested)) else {
        return false;
    };
    service_matches(&bound, &source)
}

fn service_matches(bound: &Value, source: &Value) -> bool {
    bound["sidecar"]["sidecarId"] == SIDE
        && source["sidecar"].is_null()
        && source["projectResources"]["resources"]
            .as_array()
            .is_some_and(|r| !r.is_empty())
        && access::grants_match(&bound["permissionGrants"], &source["permissionGrants"])
        && ["projectResources", "settings", "isWorkspaceOnly"]
            .iter()
            .all(|key| bound[*key] == source[*key])
}

fn json_config(
    path: PathBuf,
    group: Option<(&str, &str)>,
    mut entry: Value,
    remove: bool,
    changes: &mut Vec<Change>,
) -> Result<()> {
    let before = read(&path)?;
    let mut root = match &before {
        None if remove => return Ok(()),
        None => json!({}),
        // Antigravity App 2.40 creates an empty MCP file on first launch.
        // Keep the original bytes for rollback. Never repair corrupt JSON
        // or treat an empty sidecar manifest as ours.
        Some(bytes)
            if bytes.is_empty()
                && path.file_name().is_some_and(|n| n == "mcp_config.json")
                && group == Some(("mcpServers", MCP)) =>
        {
            json!({})
        }
        Some(bytes) => parse_settings(&path, bytes)?,
    };
    let original = root.clone();
    if let Some((section, key)) = group {
        let obj = root
            .as_object_mut()
            .context("expected a host configuration object")?;
        if remove && !obj.contains_key(section) {
            return Ok(());
        }
        let map = obj
            .entry(section)
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .context("expected host settings object")?;
        if let Some(old) = map.get(key) {
            // The host may add schemaVersion and remap the project after launch.
            // Leave entries with unknown fields protected against replacement.
            let migrated =
                old["schemaVersion"] == 1 && old.as_object().is_some_and(|m| m.len() == 3);
            let managed = section == "sidecars"
                && (migrated || old.as_object().is_some_and(|m| m.len() == 2))
                && old["enabled"].is_boolean()
                && old["projectId"].is_string();
            // Only upgrade the exact stdio entry previously written by this
            // installation. Never replace custom tools, env, or permissions.
            let legacy_mcp = section == "mcpServers"
                && key == MCP
                && entry["tools"].is_object()
                && old.as_object().is_some_and(|m| m.len() == 2)
                && old["command"] == entry["command"]
                && old["args"] == entry["args"];
            ensure!(
                managed || legacy_mcp || old == &entry,
                "{} already contains a different {key} entry. No changes made.",
                path.display()
            );
            if managed
                && migrated
                && !remove
                && let (Some(current), Some(requested)) =
                    (old["projectId"].as_str(), entry["projectId"].as_str())
                && same_service_project(&path, current, requested)
            {
                entry = old.clone();
                entry["enabled"] = json!(true);
            }
        }
        if remove {
            map.remove(key);
        } else {
            map.insert(key.to_owned(), entry);
        }
    } else {
        ensure!(
            before.is_none() || entry == root,
            "{} belongs to a different sidecar. No changes made.",
            path.display()
        );
        root = entry;
    }
    let after = if remove && group.is_none() {
        None
    } else if root == original {
        return Ok(());
    } else {
        Some(format!("{}\n", serde_json::to_string_pretty(&root)?).into_bytes())
    };
    changes.push(Change {
        path,
        before,
        after,
    });
    Ok(())
}

fn codex_config(path: PathBuf, mcp: &Value, remove: bool, changes: &mut Vec<Change>) -> Result<()> {
    let before = read(&path)?;
    let raw = std::str::from_utf8(before.as_deref().unwrap_or_default())?;
    let mut doc = raw
        .parse::<DocumentMut>()
        .map_err(|_| anyhow!("invalid Codex config.toml"))?;
    if !doc.contains_key("mcp_servers") {
        if remove {
            return Ok(());
        }
        let mut table = Table::new();
        table.set_implicit(true);
        doc["mcp_servers"] = Item::Table(table);
    }
    let servers = doc["mcp_servers"]
        .as_table_mut()
        .context("expected [mcp_servers] in config.toml")?;
    let command = mcp["command"].as_str().context("invalid helper path")?;
    let args: Vec<String> = serde_json::from_value(mcp["args"].clone())?;
    if let Some(old) = servers.get(MCP) {
        let old = old
            .as_table_like()
            .context("conflicting Codex server name")?;
        ensure!(
            old.len() == 2
                && old.get("command").and_then(Item::as_str) == Some(command)
                && old.get("args").and_then(Item::as_array).is_some_and(|a| a
                    .iter()
                    .map(|v| v.as_str())
                    .eq(args.iter().map(|s| Some(s.as_str())))),
            "a different qiao_desktop server already exists. No changes made."
        );
        if !remove {
            return Ok(());
        }
        servers.remove(MCP);
    } else if remove {
        return Ok(());
    } else {
        let mut entry = Table::new();
        entry["command"] = toml_edit::value(command);
        entry["args"] = toml_edit::value(args.iter().collect::<toml_edit::Array>());
        servers.insert(MCP, Item::Table(entry));
    }
    let after = Some(doc.to_string().into_bytes());
    changes.push(Change {
        path,
        before,
        after,
    });
    Ok(())
}

pub(super) fn setup(bridge: &Bridge, opts: &Setup) -> Result<Value> {
    let host = bridge.host;
    ensure!(!opts.write || !opts.remove, "choose write or remove");
    ensure!(
        !opts.channel || (host == Host::Claude && !opts.write && !opts.remove),
        "channel preview requires Claude Code"
    );
    ensure!(
        host == Host::Agy || opts.project_id.is_none(),
        "project ID only applies to AGY"
    );
    let project = opts
        .project_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    ensure!(
        !opts.write || project.is_none_or(project_id_valid),
        "请使用实际的 Antigravity App 项目 ID。"
    );
    ensure!(
        host != Host::Agy || !opts.write || project.is_some(),
        "请输入 Antigravity App 中用于接单的项目 ID。"
    );
    let exe = env::current_exe()?;
    let state = bridge.root.parent().context("missing state parent")?;
    let mut mcp =
        json!({"command":exe,"args":["app","--host",host.name(),"--state-dir",state,"mcp"]});
    if host == Host::Agy {
        // A fresh Sidecar turn can miss lazy MCP declarations. Load only
        // the two core schemas up front, without altering approval policy.
        mcp["tools"] = json!({"claim_job":{"eager":true},"finish_job":{"eager":true}});
    }
    if opts.channel {
        mcp["args"].as_array_mut().unwrap().push(json!("--channel"));
        return Ok(json!({"host":"claude-code","mcpServers":{(MCP):mcp},"preview":true}));
    }
    let dir = match &opts.config_dir {
        Some(p) => p.clone(),
        None => default_dir(host)?,
    };
    ensure!(
        dir.is_absolute(),
        "expected an absolute configuration directory"
    );
    let preview = !opts.write && !opts.remove;
    let mut changes = vec![];
    let mut plan = json!({"host":host.name(),"config_dir":dir,"preview":preview,"remove":opts.remove,
        "server_name":MCP,"server":mcp});
    let mcp_path = dir.join(match host {
        Host::Agy => "mcp_config.json",
        Host::Claude => "claude_desktop_config.json",
        Host::Codex => "config.toml",
    });
    plan["mcp_path"] = json!(mcp_path);
    if !preview {
        if host == Host::Codex {
            codex_config(mcp_path, &mcp, opts.remove, &mut changes)?
        } else {
            json_config(
                mcp_path,
                Some(("mcpServers", MCP)),
                mcp,
                opts.remove,
                &mut changes,
            )?
        }
    }
    if host == Host::Agy {
        let side = dir.join("sidecars").join(SIDE).join("sidecar.json");
        let manifest = json!({"command":exe,"args":["app","--host","agy","--state-dir",state,"sidecar"],
            "restart_policy":"on-failure","display_name":"Qiao","description":"Receive local Qiao desktop tasks"});
        let enable = json!({"enabled":true,"projectId":project.unwrap_or("<projectId>")});
        plan["sidecar_path"] = json!(side);
        plan["sidecar"] = manifest.clone();
        plan["config_path"] = json!(dir.join("config.json"));
        plan["sidecars"] = json!({(SIDE):enable});
        if !preview {
            if let Ok(info) = fs::symlink_metadata(dir.join("sidecars")) {
                ensure!(info.is_dir(), "unexpected sidecars directory link");
            }
            let managed = side.try_exists()?;
            json_config(side, None, manifest, opts.remove, &mut changes)?;
            let mut activation = vec![];
            let config = dir.join("config.json");
            json_config(
                config.clone(),
                Some(("sidecars", SIDE)),
                enable,
                opts.remove,
                &mut activation,
            )?;
            if !managed && config.try_exists()? {
                let bytes = read(&config)?.context("host settings changed")?;
                let settings = parse_settings(&config, &bytes)?;
                ensure!(
                    settings["sidecars"].get(SIDE).is_none(),
                    "an unmanaged qiao-desktop activation exists. No changes made."
                );
            }
            changes.extend(activation);
            if opts.remove {
                changes.reverse();
            }
        }
    }
    if !preview {
        apply(&changes)?;
        plan["changed"] = json!(changes.iter().map(|c| &c.path).collect::<Vec<_>>());
    }
    Ok(plan)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rollback_preserves_concurrent_changes_and_removes_new_files() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let existing = dir.path().join("a.json");
        let added = dir.path().join("b.json");
        let changed = dir.path().join("c.json");
        fs::write(&existing, b"before")?;
        fs::write(&changed, b"concurrent")?;
        let change = |file: &Path, before: Option<&[u8]>| Change {
            path: file.to_owned(),
            before: before.map(<[u8]>::to_vec),
            after: Some(b"after".to_vec()),
        };
        let result = apply(&[
            change(&existing, Some(b"before")),
            change(&added, None),
            change(&changed, Some(b"before")),
        ]);
        assert!(result.is_err());
        assert_eq!(fs::read(existing)?, b"before");
        assert!(!added.exists());
        assert_eq!(fs::read(changed)?, b"concurrent");
        Ok(())
    }
}
