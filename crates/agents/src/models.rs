//! Read-only model choices for one agent. Looking up a catalog never changes its provider.
use crate::{discovery, process};
use anyhow::{Context, Result, ensure};
pub use qiao_protocol::{VALID_REASONING_EFFORTS, validate_reasoning_effort};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet},
    env,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};
use tokio::process::Command;

#[derive(Debug, Serialize)]
pub struct ModelCatalog {
    pub agent: String,
    pub source: &'static str,
    pub models: Vec<String>,
}

pub fn validate_model_id(id: &str) -> Result<()> {
    ensure!(
        !id.is_empty()
            && id.len() <= 256
            && !id.starts_with('-')
            && !id.chars().any(|c| c.is_control() || c.is_whitespace()),
        "expected a model ID of 1–256 bytes without whitespace, control characters or a leading dash"
    );
    Ok(())
}

// Use the CLI's own view, including Magpie's per-agent visibility. An unscoped
// /v1/models request may expose choices this agent's operator deliberately hid.
fn cli_output(
    cmd: &mut Command,
    args: &[&str],
    input: &[u8],
    cancel: &dyn Fn() -> Result<bool>,
) -> Result<Vec<u8>> {
    cmd.args(args);
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(process::invoke(
            cmd,
            Path::new("."),
            input,
            process::ExecutionTimeouts::wall_only(Duration::from_secs(10)),
            cancel,
            None,
            None,
        ))
}

fn magpie_models(agent: &str, bytes: &[u8]) -> Result<Vec<String>> {
    let text = std::str::from_utf8(bytes)?;
    let marker = format!("  {agent} is shown ");
    // The footer explains excluded providers and models, and ends with the gateway URL.
    // Reject an unfamiliar output format rather than accidentally accepting an unscoped list.
    let end = text
        .lines()
        .position(|line| {
            line.strip_prefix("\x1b[")
                .and_then(|s| s.split_once('m'))
                .is_some_and(|(_, text)| text.starts_with(&marker))
        })
        .context("unrecognized agent-specific Magpie catalog; expected a visibility summary")?;
    let mut models = Vec::new();
    for line in text.lines().take(end) {
        // Magpie styles an entire provider heading, but always prints the padded ID
        // unstyled even when the optional display label and effort list are empty.
        let Some(row) = line.strip_prefix("  ") else {
            continue;
        };
        let id = row.split('\x1b').next().unwrap_or_default().trim_end();
        if let Some((provider, model)) = id.split_once('/')
            && !provider.is_empty()
            && !model.is_empty()
            && !id.contains("://")
            && validate_model_id(id).is_ok()
        {
            models.push(id.to_owned());
        }
    }
    Ok(models)
}

#[derive(Deserialize)]
#[serde(untagged)]
enum MagpieEntry {
    Id(String),
    Model {
        #[serde(alias = "model_id")]
        id: String,
        #[serde(default)]
        visible: Option<bool>,
    },
}

fn magpie_json(agent: &str, bytes: &[u8]) -> Result<Vec<String>> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Response {
        Scoped {
            #[serde(default)]
            agent: Option<String>,
            models: Vec<MagpieEntry>,
        },
        List(Vec<MagpieEntry>),
    }
    let entries = match serde_json::from_slice(bytes)? {
        Response::Scoped {
            agent: scope,
            models,
        } => {
            ensure!(
                scope.as_deref().is_none_or(|s| s == agent),
                "Magpie catalog belongs to another agent"
            );
            models
        }
        Response::List(models) => models,
    };
    entries
        .into_iter()
        .filter_map(|entry| match entry {
            MagpieEntry::Id(id)
            | MagpieEntry::Model {
                id,
                visible: None | Some(true),
            } => Some(validate_model_id(&id).map(|_| id)),
            MagpieEntry::Model {
                visible: Some(false),
                ..
            } => None,
        })
        .collect()
}

type CatalogCache = BTreeMap<(PathBuf, String), (Instant, Vec<String>)>;
static MAGPIE_CACHE: LazyLock<Mutex<CatalogCache>> = LazyLock::new(Mutex::default);
const CATALOG_TTL: Duration = Duration::from_secs(30);

fn cached_magpie(
    binary: &Path,
    agent: &str,
    cancel: &dyn Fn() -> Result<bool>,
) -> Result<Vec<String>> {
    let key = (binary.to_owned(), agent.to_owned());
    {
        let mut cache = MAGPIE_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        cache.retain(|_, (saved, _)| saved.elapsed() < CATALOG_TTL);
        if let Some((_, models)) = cache.get(&key) {
            return Ok(models.clone());
        }
    }
    let query = |args: &[&str]| {
        let mut cmd = Command::new(binary);
        cmd.env_remove("NO_COLOR")
            .env("CLICOLOR_FORCE", "1")
            .env("TERM", "xterm-256color");
        cli_output(&mut cmd, args, b"", cancel)
    };
    let models = query(&["models", agent, "--json"])
        .and_then(|bytes| magpie_json(agent, &bytes).or_else(|_| magpie_models(agent, &bytes)))
        .or_else(|_| {
            process::check_cancel(cancel)?;
            magpie_models(agent, &query(&["models", agent])?)
        })
        .context("reading the agent's Magpie catalog")?;
    process::check_cancel(cancel)?;
    MAGPIE_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(key, (Instant::now(), models.clone()));
    Ok(models)
}

fn codex_models(bytes: &[u8]) -> Result<Vec<String>> {
    #[derive(Deserialize)]
    struct Catalog {
        models: Vec<Entry>,
    }
    #[derive(Deserialize)]
    struct Entry {
        slug: String,
        visibility: String,
    }
    let catalog: Catalog = serde_json::from_slice(bytes)
        .map_err(|_| anyhow::anyhow!("unrecognized native Codex model catalog"))?;
    Ok(catalog
        .models
        .into_iter()
        .filter(|m| m.visibility == "list")
        .map(|m| m.slug)
        .collect())
}

fn agy_models(bytes: &[u8]) -> Result<Vec<String>> {
    std::str::from_utf8(bytes)?
        .lines()
        .filter(|line| !line.trim().is_empty() && *line != "Fetching available models...")
        .map(|line| {
            let (slug, label) = line
                .split_once('\t')
                .context("unrecognized Antigravity model catalog")?;
            ensure!(!label.trim().is_empty(), "missing Antigravity model label");
            validate_model_id(slug)?;
            Ok(slug.to_owned())
        })
        .collect()
}

// A single SDK control request returns the native picker without starting a model turn.
const CLAUDE_INIT: &[u8] = b"{\"type\":\"control_request\",\"request_id\":\"qiao-model-catalog\",\"request\":{\"subtype\":\"initialize\"}}\n";

fn claude_models(bytes: &[u8]) -> Result<Vec<String>> {
    #[derive(Deserialize)]
    struct Entry {
        value: String,
    }
    for line in bytes
        .split(|&byte| byte == b'\n')
        .filter(|line| !line.is_empty())
    {
        let frame: serde_json::Value = serde_json::from_slice(line)
            .map_err(|_| anyhow::anyhow!("unrecognized native Claude model catalog"))?;
        let reply = &frame["response"];
        if frame["type"] == "control_response" && reply["request_id"] == "qiao-model-catalog" {
            ensure!(
                reply["subtype"] == "success",
                "Claude declined the model catalog request"
            );
            let entries: Vec<Entry> =
                serde_json::from_value(reply["response"]["models"].clone())
                    .map_err(|_| anyhow::anyhow!("unrecognized native Claude model picker"))?;
            // Qiao already represents the host's 'default' entry by a null choice.
            return Ok(entries
                .into_iter()
                .map(|m| m.value)
                .filter(|id| id != "default")
                .collect());
        }
    }
    anyhow::bail!("Claude returned no model catalog")
}

fn operator_models(path: &Path, agent: &str) -> Result<Vec<String>> {
    ensure!(
        path.is_absolute(),
        "QIAO_MODEL_CATALOG must be an absolute path"
    );
    let bytes = qiao_sys::fs_private::read_regular_bounded(path, 1024 * 1024)
        .context("QIAO_MODEL_CATALOG must be a regular JSON file within 1 MiB")?;
    let mut catalog: BTreeMap<String, Vec<String>> =
        serde_json::from_slice(&bytes).map_err(|_| {
            anyhow::anyhow!("expected model catalog JSON mapping agent IDs to arrays of model IDs")
        })?;
    Ok(catalog.remove(agent).unwrap_or_default())
}

pub fn catalog(agent: &str) -> Result<ModelCatalog> {
    catalog_with_proxy(agent, &crate::WorkerProxy::from_env(None, None)?, &|| {
        Ok(false)
    })
}

pub fn catalog_with_proxy(
    agent: &str,
    proxy: &crate::WorkerProxy,
    cancel: &dyn Fn() -> Result<bool>,
) -> Result<ModelCatalog> {
    process::check_cancel(cancel)?;
    let (source, mut models) = if !qiao_protocol::NATIVE_AGENT_IDS.contains(&agent) {
        ("host", Vec::new())
    } else {
        let file = env::var_os("QIAO_MODEL_CATALOG");
        let magpie = if agent == "agy-cli" {
            None
        } else {
            env::var_os("QIAO_MAGPIE_BIN")
        };
        ensure!(
            file.is_none() || magpie.is_none(),
            "choose one catalog source: QIAO_MODEL_CATALOG or QIAO_MAGPIE_BIN"
        );
        if let Some(path) = file {
            ("operator", operator_models(Path::new(&path), agent)?)
        } else if let Some(binary) = magpie {
            ensure!(
                Path::new(&binary).is_absolute(),
                "QIAO_MAGPIE_BIN must be an absolute path"
            );
            ("magpie", cached_magpie(Path::new(&binary), agent, cancel)?)
        } else if let Some(binary) = discovery::executable(agent) {
            let mut cmd = Command::new(binary);
            proxy.apply(&mut cmd);
            if agent == "agy-cli" {
                let bytes = cli_output(&mut cmd, &["models"], b"", cancel)
                    .context("reading the native Antigravity model catalog")?;
                ("agy_cli", agy_models(&bytes)?)
            } else if agent == "codex" {
                let bytes = cli_output(&mut cmd, &["debug", "models"], b"", cancel)
                    .context("reading the native Codex model catalog")?;
                ("codex_cli", codex_models(&bytes)?)
            } else {
                let bytes = cli_output(
                    &mut cmd,
                    &[
                        "-p",
                        "--restricted",
                        "--strict-mcp-config",
                        "--tools",
                        "",
                        "--no-session-persistence",
                        "--verbose",
                        "--input-format",
                        "stream-json",
                        "--output-format",
                        "stream-json",
                    ],
                    CLAUDE_INIT,
                    cancel,
                )
                .context("reading the native Claude model catalog")?;
                ("claude_cli", claude_models(&bytes)?)
            }
        } else {
            ("cli_default", Vec::new())
        }
    };
    for id in &models {
        validate_model_id(id)?;
    }
    let mut seen = HashSet::new();
    models.retain(|id| seen.insert(id.clone()));
    Ok(ModelCatalog {
        agent: agent.to_owned(),
        source,
        models,
    })
}

pub fn ensure_available(agent: &str, model: &str) -> Result<()> {
    ensure_available_cancellable(agent, model, &|| Ok(false))
}

pub fn ensure_available_cancellable(
    agent: &str,
    model: &str,
    cancel: &dyn Fn() -> Result<bool>,
) -> Result<()> {
    ensure_available_with_proxy(
        agent,
        model,
        &crate::WorkerProxy::from_env(None, None)?,
        cancel,
    )
}

pub fn ensure_available_with_proxy(
    agent: &str,
    model: &str,
    proxy: &crate::WorkerProxy,
    cancel: &dyn Fn() -> Result<bool>,
) -> Result<()> {
    validate_model_id(model)?;
    let catalog = catalog_with_proxy(agent, proxy, cancel)?;
    ensure!(
        catalog.models.iter().any(|id| id == model),
        "model is not listed for {agent} in its {} catalog",
        catalog.source
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn antigravity_reads_slugs_and_rejects_diagnostics() -> Result<()> {
        assert_eq!(
            agy_models(b"gemini-4-neon-high\tGemini 4 Neon (High)\n")?,
            ["gemini-4-neon-high"]
        );
        assert!(agy_models(b"Authentication required\n").is_err());
        Ok(())
    }

    #[test]
    fn magpie_only_reads_scoped_model_rows_before_the_exclusions() {
        let scoped = b"\x1b[90m  Routing groups\x1b[0m\n  group/chosen  \x1b[90mTeam Group\x1b[0m\n\x1b[90m  Vendor/Heading\x1b[0m\n  vendor/nested/model  \x1b[90mModel Name\x1b[0m\n  vendor/without-label     \n  vendor/longest-unpadded-id\n\x1b[90m  codex is shown only the models picked for it\x1b[0m\n  vendor/hidden\n    magpie provider models vendor +hidden\n  http://127.0.0.1:3425/v1\n";
        assert_eq!(
            magpie_models("codex", scoped).unwrap(),
            [
                "group/chosen",
                "vendor/nested/model",
                "vendor/without-label",
                "vendor/longest-unpadded-id"
            ]
        );
        assert!(magpie_models("claude", scoped).is_err());
        assert!(magpie_models("codex", b"  vendor/model  Global list\n").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn magpie_prefers_scoped_json_caches_per_agent_and_expires() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir()?;
        let bin = tmp.path().join("fake magpie");
        std::fs::write(
            &bin,
            r#"#!/bin/sh
printf '%s\n' "$*" >> "$0.calls"
if [ "$2" = claude ]; then
    [ "$#" = 2 ] || exit 2
    printf '\033[90m  Provider\033[0m\n  vendor/legacy\n\033[90m  claude is shown only selected models\033[0m\n'
else
    [ "$3" = --json ] || exit 2
    printf '{"agent":"codex","models":[{"id":"vendor/model"},{"id":"hidden","visible":false},"other/model"]}'
fi
"#,
        )?;
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700))?;
        let calls = tmp.path().join("fake magpie.calls");
        let query = |agent| cached_magpie(&bin, agent, &|| Ok(false));
        assert_eq!(query("codex")?, ["vendor/model", "other/model"]);
        assert_eq!(query("codex")?, ["vendor/model", "other/model"]);
        assert_eq!(query("claude")?, ["vendor/legacy"]);
        assert_eq!(
            std::fs::read_to_string(&calls)?,
            "models codex --json\nmodels claude --json\nmodels claude\n"
        );
        MAGPIE_CACHE
            .lock()
            .unwrap()
            .get_mut(&(bin.clone(), "codex".into()))
            .unwrap()
            .0 -= CATALOG_TTL;
        assert_eq!(query("codex")?, ["vendor/model", "other/model"]);
        assert_eq!(std::fs::read_to_string(calls)?.lines().count(), 4);
        assert!(magpie_json("claude", br#"{"agent":"codex","models":["unrelated"]}"#).is_err());
        assert!(magpie_json("codex", br#"["--flag"]"#).is_err());
        Ok(())
    }

    #[test]
    fn native_catalog_obeys_visibility_and_operator_catalog_keeps_roles_apart() -> Result<()> {
        let raw =
            br#"{"models":[{"slug":"yes","visibility":"list"},{"slug":"no","visibility":"hide"}]}"#;
        assert_eq!(codex_models(raw)?, ["yes"]);
        let raw = br#"{"type":"control_response","response":{"request_id":"qiao-model-catalog","subtype":"success","response":{"account":{"email":"private"},"models":[{"value":"default"},{"value":"sonnet","resolvedModel":"hidden-default"}]}}}"#;
        assert_eq!(claude_models(raw)?, ["sonnet"]);
        let temp = tempfile::tempdir()?;
        let file = temp.path().join("models.json");
        std::fs::write(&file, br#"{"claude":["one"],"codex":["two"]}"#)?;
        assert_eq!(operator_models(&file, "claude")?, ["one"]);
        assert!(operator_models(&file, "other")?.is_empty());
        for id in ["-flag", "two words", "", "line\nbreak"] {
            assert!(validate_model_id(id).is_err());
        }
        Ok(())
    }
}
