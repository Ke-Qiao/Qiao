//! Proxy overrides apply only to the environment of native CLI processes.
use anyhow::{Context, Result, ensure};
use std::{env, fmt};
use tokio::process::Command;

const HTTP_VARS: [&str; 4] = ["HTTP_PROXY", "HTTPS_PROXY", "http_proxy", "https_proxy"];
const ALL_VARS: [&str; 2] = ["ALL_PROXY", "all_proxy"];

#[derive(Default)]
pub struct WorkerProxy(Mode);

#[derive(Default)]
enum Mode {
    #[default]
    Inherit,
    Direct,
    Custom {
        url: String,
        no_proxy: Option<String>,
    },
}

// Proxy URLs can contain credentials. Keep them out of diagnostics and Debug output.
impl fmt::Debug for WorkerProxy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self.0 {
            Mode::Inherit => "Inherit",
            Mode::Direct => "Direct",
            Mode::Custom { .. } => "Custom",
        })
    }
}

impl WorkerProxy {
    pub fn parse(setting: Option<&str>, no_proxy: Option<&str>) -> Result<Self> {
        ensure!(
            !no_proxy.is_some_and(|s| s.chars().any(char::is_control)),
            "worker_no_proxy contains a control character"
        );
        let mode = match setting.unwrap_or("inherit") {
            "inherit" => Mode::Inherit,
            "direct" => Mode::Direct,
            raw => {
                let valid = raw.split_once("://").is_some_and(|(scheme, rest)| {
                    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
                    matches!(
                        scheme.to_ascii_lowercase().as_str(),
                        "http" | "https" | "socks5" | "socks5h"
                    ) && !authority.is_empty()
                        && !authority.ends_with(':')
                }) && !raw.chars().any(|c| {
                    c.is_control() || c.is_whitespace() || matches!(c, '\\' | '"' | '<' | '>' | '`')
                }) && url::Url::parse(raw).is_ok_and(|url| {
                    url.host_str()
                        .is_some_and(|host| url::Host::parse(host).is_ok())
                });
                ensure!(
                    valid,
                    "invalid worker_proxy: use inherit, direct, or an http, https, socks5 or socks5h URL with a valid host"
                );
                Mode::Custom {
                    url: raw.to_owned(),
                    no_proxy: no_proxy.map(str::to_owned),
                }
            }
        };
        Ok(Self(mode))
    }

    pub fn from_env(setting: Option<&str>, no_proxy: Option<&str>) -> Result<Self> {
        let override_value = |key| {
            env::var_os(key)
                .map(|value| {
                    value
                        .into_string()
                        .ok()
                        .with_context(|| format!("{key} must be UTF-8"))
                })
                .transpose()
        };
        Self::parse(
            override_value("QIAO_WORKER_PROXY")?.as_deref().or(setting),
            override_value("QIAO_WORKER_NO_PROXY")?
                .as_deref()
                .or(no_proxy),
        )
    }

    pub(crate) fn apply(&self, command: &mut Command) {
        match &self.0 {
            Mode::Inherit => {}
            Mode::Direct => {
                for key in HTTP_VARS.into_iter().chain(ALL_VARS) {
                    command.env_remove(key);
                }
            }
            Mode::Custom { url, no_proxy } => {
                for key in HTTP_VARS {
                    command.env(key, url);
                }
                if let Some(bypass) = no_proxy {
                    command.env("NO_PROXY", bypass).env("no_proxy", bypass);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn modes_change_only_the_selected_child_environment() -> Result<()> {
        let keys = [
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "http_proxy",
            "https_proxy",
            "ALL_PROXY",
            "all_proxy",
            "NO_PROXY",
            "no_proxy",
        ];
        let child_env = |mode, bypass| -> Result<Vec<Option<String>>> {
            let mut cmd = Command::new("fixture");
            for key in keys {
                cmd.env(key, key);
            }
            WorkerProxy::parse(mode, bypass)?.apply(&mut cmd);
            let env: std::collections::BTreeMap<_, _> = cmd.as_std().get_envs().collect();
            Ok(keys
                .iter()
                .map(|k| env[std::ffi::OsStr::new(k)].map(|v| v.to_str().unwrap().to_owned()))
                .collect())
        };
        let inherited = keys.map(|key| Some(key.to_owned()));
        assert_eq!(child_env(None, None)?, inherited);
        assert_eq!(child_env(Some("inherit"), Some("ignored"))?, inherited);
        let mut direct = inherited.clone();
        direct[..6].fill(None);
        assert_eq!(child_env(Some("direct"), None)?, direct);
        let mut custom = inherited;
        let url = "socks5h://localhost:7777";
        custom[..4].fill(Some(url.into()));
        assert_eq!(child_env(Some(url), None)?, custom);
        for bypass in ["localhost,.example.org", ""] {
            custom[6..].fill(Some(bypass.into()));
            assert_eq!(child_env(Some(url), Some(bypass))?, custom);
        }
        Ok(())
    }

    #[test]
    fn strict_url_and_bypass_validation_never_echoes_credentials() {
        for scheme in ["http", "https", "socks5", "socks5h"] {
            let uri = format!("{scheme}://worker:secret@[::1]:8888");
            assert_eq!(
                format!("{:?}", WorkerProxy::parse(Some(&uri), None).unwrap()),
                "Custom"
            );
        }
        for uri in [
            "",
            "auto",
            "http://",
            "https:///missing",
            "http://host:",
            "http://host:abc",
            "file://user:secret@host",
            "http://user:secret@host:65536",
            "http://host\r\n",
            "socks5://[bad]",
            "http://host\\foo",
            "http://:8080",
            "http:host",
            "http:bad://host",
            "http://bad host",
        ] {
            let error = WorkerProxy::parse(Some(uri), None).unwrap_err().to_string();
            assert!(error.contains("worker_proxy") && !error.contains("secret"));
        }
        assert!(WorkerProxy::parse(Some("http://localhost"), Some("local\n")).is_err());
    }
}
