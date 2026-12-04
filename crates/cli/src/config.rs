//! Operator settings. Paths in a settings file are relative to that file's directory.
use anyhow::{Context, Result, ensure};
use qiao_core::pipeline::{CheckCommand, CheckStep, Pipeline, RetryPolicy, validate_checks};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    env, fs,
    io::ErrorKind,
    path::{Component, Path, PathBuf},
};

#[derive(Clone, Default, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct WorktreeSetup {
    pub command: Option<CheckCommand>,
    pub cache_env: BTreeMap<String, PathBuf>,
}

impl WorktreeSetup {
    pub fn validate(&self) -> Result<()> {
        if let Some(cmd) = &self.command {
            cmd.validate()?;
        }
        for (key, path) in &self.cache_env {
            ensure!(
                key.starts_with(|c: char| c.is_ascii_uppercase())
                    && key
                        .bytes()
                        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_'),
                "invalid cache environment variable {key}"
            );
            ensure!(
                !path.as_os_str().is_empty()
                    && path.components().all(|c| matches!(c, Component::Normal(_))),
                "cache_env.{key} must name a relative directory under the private project cache"
            );
        }
        Ok(())
    }
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub default_template: Option<String>,
    pub default_work_dir: Option<PathBuf>,
    pub library: Option<PathBuf>,
    pub default_model: Option<String>,
    pub default_effort: Option<String>,
    pub concurrency: Option<u32>,
    pub retry_policy: Option<RetryPolicy>,
    pub checks: Option<Vec<CheckStep>>,
    pub check_mode: Option<crate::CheckMode>,
    pub worktree_setup: Option<WorktreeSetup>,
    pub worker_proxy: Option<String>,
    pub worker_no_proxy: Option<String>,
    pub cleanup_on_approve: Option<bool>,
    #[serde(flatten)]
    pub visual: crate::visual_gate::Options,
}

pub fn user_dir() -> Option<PathBuf> {
    env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| env::var_os("HOME").map(|p| PathBuf::from(p).join(".config")))
        .map(|p| p.join("qiao"))
}

// One invocation has one CLI policy, also used by foreground worker threads. Keep
// these flags separate from serializable RunOptions and the shared process environment.
#[derive(clap::Args)]
pub struct WorkerProxyFlags {
    /// Worker connection mode: inherit, direct, or a proxy URL.
    #[arg(long)]
    worker_proxy: Option<String>,
    /// Comma-separated bypass list for a custom worker proxy.
    #[arg(long, value_name = "LIST")]
    worker_no_proxy: Option<String>,
}

static PROXY_FLAGS: std::sync::OnceLock<WorkerProxyFlags> = std::sync::OnceLock::new();

impl WorkerProxyFlags {
    pub fn install(self) -> Result<()> {
        qiao_agents::WorkerProxy::parse(
            self.worker_proxy.as_deref(),
            self.worker_no_proxy.as_deref(),
        )?;
        PROXY_FLAGS
            .set(self)
            .map_err(|_| anyhow::anyhow!("worker proxy flags already set"))
    }
}

pub fn forward_proxy_flags(cmd: &mut std::process::Command) {
    if let Some(flags) = PROXY_FLAGS.get() {
        if let Some(value) = &flags.worker_proxy {
            cmd.env("QIAO_WORKER_PROXY", value);
        }
        if let Some(value) = &flags.worker_no_proxy {
            cmd.env("QIAO_WORKER_NO_PROXY", value);
        }
    }
}

// Resolve on launch so detached and resumed workers use the operator's current setting.
// Run options and driver state may be displayed, so never persist proxy credentials there.
pub fn worker_proxy() -> Result<qiao_agents::WorkerProxy> {
    let config = Config::load(None)?;
    let flags = PROXY_FLAGS.get();
    qiao_agents::WorkerProxy::resolve(
        config.worker_proxy.as_deref(),
        config.worker_no_proxy.as_deref(),
        flags.and_then(|f| f.worker_proxy.as_deref()),
        flags.and_then(|f| f.worker_no_proxy.as_deref()),
    )
}

pub fn worker_proxy_diagnostic() -> Result<qiao_agents::ProxyDiagnostic> {
    let config = Config::load(None)?;
    let source = if env::var_os("QIAO_WORKER_PROXY").is_some() {
        "env"
    } else if config.worker_proxy.is_some() {
        "config"
    } else {
        "default"
    };
    let proxy = qiao_agents::WorkerProxy::from_env(
        config.worker_proxy.as_deref(),
        config.worker_no_proxy.as_deref(),
    )?;
    Ok(proxy.diagnostic(source))
}

fn overlay(base: &mut toml::Value, next: toml::Value) {
    if let (Some(table), toml::Value::Table(items)) = (base.as_table_mut(), &next) {
        for (k, v) in items {
            if let Some(old) = table.get_mut(k) {
                overlay(old, v.clone());
            } else {
                table.insert(k.clone(), v.clone());
            }
        }
    } else {
        *base = next;
    }
}

fn read_layer(path: &Path) -> Result<Option<toml::Value>> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        result => {
            result?;
        }
    }
    let bytes = qiao_sys::fs_private::read_regular_bounded(path, 1024 * 1024)?;
    // A TOML parser's formatted error includes the source line, which can hold proxy credentials.
    let mut layer: toml::Table =
        toml::from_str(std::str::from_utf8(&bytes)?).map_err(|e: toml::de::Error| {
            anyhow::anyhow!(
                "{}",
                qiao_protocol::redaction::scrub_diagnostic(e.message())
            )
        })?;
    for field in ["default_work_dir", "library", "default_template"] {
        if let Some(toml::Value::String(s)) = layer.get_mut(field)
            && (field != "default_template" || s.contains('/') || s.ends_with(".json"))
        {
            ensure!(!s.is_empty(), "{field} cannot be empty");
            *s = path
                .parent()
                .context("config parent")?
                .join(&*s)
                .to_str()
                .context("non-UTF8 config path")?
                .into();
        }
    }
    if let Some(setup) = layer.get_mut("worktree_setup")
        && !setup.is_table()
    {
        *setup = toml::Value::Table([("command".into(), setup.clone())].into_iter().collect());
    }
    Ok(Some(layer.into()))
}

impl Config {
    pub fn load(project: Option<&Path>) -> Result<Self> {
        Self::from_paths(
            user_dir().map(|d| d.join("config.toml")),
            project.map(|p| p.join(".qiao.toml")),
        )
    }

    fn from_paths(operator: Option<PathBuf>, project: Option<PathBuf>) -> Result<Self> {
        let mut merged = toml::Value::Table(toml::Table::new());
        for (path, is_project) in operator
            .into_iter()
            .map(|p| (p, false))
            .chain(project.into_iter().map(|p| (p, true)))
        {
            if let Some(mut layer) =
                read_layer(&path).with_context(|| format!("read {}", path.display()))?
            {
                // A checkout cannot redirect authenticated worker traffic or disable a proxy.
                if is_project && let Some(table) = layer.as_table_mut() {
                    table.remove("worker_proxy");
                    table.remove("worker_no_proxy");
                }
                for key in ["worker_proxy", "worker_no_proxy"] {
                    ensure!(
                        layer.get(key).is_none_or(toml::Value::is_str),
                        "invalid {}: {key} must be a string",
                        path.display()
                    );
                }
                overlay(&mut merged, layer);
                let cfg: Self = merged
                    .clone()
                    .try_into()
                    .with_context(|| format!("invalid {}", path.display()))?;
                cfg.validate()
                    .with_context(|| format!("invalid {}", path.display()))?;
            }
        }
        Ok(merged.try_into()?)
    }

    fn validate(&self) -> Result<()> {
        qiao_agents::WorkerProxy::parse(
            self.worker_proxy.as_deref(),
            self.worker_no_proxy.as_deref(),
        )?;
        self.visual.validate()?;
        ensure!(self.concurrency != Some(0), "concurrency must be positive");
        if let Some(id) = &self.default_model {
            qiao_agents::models::validate_model_id(id)?;
        }
        if let Some(effort) = &self.default_effort {
            qiao_protocol::validate_reasoning_effort(effort)?;
        }
        if let Some(policy) = &self.retry_policy {
            policy.validate()?;
        }
        if let Some(steps) = &self.checks {
            validate_checks(steps)?;
        }
        if let Some(setup) = &self.worktree_setup {
            setup.validate()?;
        }
        Ok(())
    }

    pub fn apply_to(&self, flow: &mut Pipeline) {
        if flow.default_model.is_none() {
            flow.default_model.clone_from(&self.default_model);
        }
        if flow.default_effort.is_none() {
            flow.default_effort.clone_from(&self.default_effort);
        }
        if flow.retry_policy.is_none() {
            flow.retry_policy.clone_from(&self.retry_policy);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_operator_config_can_change_the_worker_proxy() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let operator = temp.path().join("config.toml");
        let project = temp.path().join(".qiao.toml");
        fs::write(&project, "worker_proxy='direct'\nworker_no_proxy='*'")?;
        let load = || Config::from_paths(Some(operator.clone()), Some(project.clone()));
        assert!(load()?.worker_proxy.is_none());
        fs::write(
            &operator,
            "worker_proxy='socks5h://proxy.example:1080'\nworker_no_proxy='localhost'",
        )?;
        let config = load()?;
        assert_eq!(
            config.worker_proxy.as_deref(),
            Some("socks5h://proxy.example:1080")
        );
        assert_eq!(config.worker_no_proxy.as_deref(), Some("localhost"));
        for raw in [
            "'ftp://secret:secret@host'",
            "['http://secret:secret@host']",
            "'http://secret:secret@host",
        ] {
            fs::write(&operator, format!("worker_proxy={raw}"))?;
            let error = format!("{:#}", load().err().context("invalid proxy accepted")?);
            assert!(
                error.contains("config.toml") && !error.contains("secret"),
                "{error}"
            );
        }
        Ok(())
    }

    #[test]
    fn paths_keep_their_layer_and_arrays_replace_while_tables_merge() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let user = temp.path().join("user/config.toml");
        let repo = temp.path().join("repo/.qiao.toml");
        fs::create_dir(user.parent().unwrap())?;
        fs::create_dir(repo.parent().unwrap())?;
        fs::write(
            &user,
            r#"
library = "runs"
default_work_dir = "work"
default_model = "user-model"
default_effort = "medium"
checks = [{name="old",command="false"}]
[retry_policy]
max_retries = 2
backoff_secs = 20
[worktree_setup.cache_env]
BUILD_CACHE = "compiler"
"#,
        )?;
        fs::write(
            &repo,
            r#"
default_model = "project-model"
default_template = "templates/custom.json"
checks = [{name="new",command=["echo", "two words"]}]
[retry_policy]
backoff_secs = 3
[worktree_setup]
command = "true"
"#,
        )?;
        let config = Config::from_paths(Some(user.clone()), Some(repo.clone()))?;
        assert_eq!(config.library, Some(user.with_file_name("runs")));
        assert_eq!(
            config.default_template.as_deref(),
            repo.with_file_name("templates/custom.json").to_str()
        );
        assert_eq!(
            config.checks.as_ref().unwrap()[0].command.argv(),
            ["echo", "two words"]
        );
        let retry = config.retry_policy.as_ref().unwrap();
        assert_eq!((retry.max_retries, retry.backoff_secs), (2, 3));
        assert_eq!(
            config.worktree_setup.as_ref().unwrap().cache_env["BUILD_CACHE"],
            Path::new("compiler")
        );
        let mut flow: Pipeline =
            serde_json::from_value(serde_json::json!({"default_model":"explicit","nodes":[]}))?;
        config.apply_to(&mut flow);
        assert_eq!(flow.default_model.as_deref(), Some("explicit"));
        assert_eq!(flow.default_effort.as_deref(), Some("medium"));
        Ok(())
    }

    #[test]
    fn invalid_config_names_the_file_and_rejects_cache_traversal() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let file = tmp.path().join(".qiao.toml");
        for body in [
            "unknown = true",
            "concurrency = 0",
            "checks=[]",
            "checks=[{name='test',command='',idle_timeout_secs=1}]",
            "checks=[{name='test',command='true',wall_timeout_secs=86401}]",
            "[worktree_setup.cache_env]\nCACHE='../outside'",
            "[worktree_setup.cache_env]\nCACHE='/absolute'",
            "[worktree_setup.cache_env]\n'BAD-KEY'='subdir'",
        ] {
            fs::write(&file, body)?;
            let error = Config::from_paths(None, Some(file.clone()))
                .err()
                .context("accepted invalid settings")?;
            assert!(format!("{error:#}").contains(".qiao.toml"));
        }
        Ok(())
    }
}
