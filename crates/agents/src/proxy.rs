//! Proxy overrides apply only to the environment of native CLI processes.
use anyhow::{Context, Result, ensure};
use qiao_sys::supervisor::child_env;
use serde::Serialize;
use std::{env, fmt, path::Path};
use tokio::process::Command;

const HTTP_VARS: [&str; 4] = ["HTTP_PROXY", "HTTPS_PROXY", "http_proxy", "https_proxy"];
const ALL_VARS: [&str; 2] = ["ALL_PROXY", "all_proxy"];
const CA_VARS: [&str; 9] = [
    "SSL_CERT_FILE",
    "CURL_CA_BUNDLE",
    "REQUESTS_CA_BUNDLE",
    "AWS_CA_BUNDLE",
    "NODE_EXTRA_CA_CERTS",
    "GIT_SSL_CAINFO",
    "GRPC_DEFAULT_SSL_ROOTS_FILE_PATH",
    "PIP_CERT",
    "npm_config_cafile",
];

fn ephemeral_ca(path: &Path, tmpdir: Option<&Path>) -> bool {
    [
        "/tmp",
        "/private/tmp",
        "/var/folders",
        "/private/var/folders",
    ]
    .iter()
    .any(|dir| path.starts_with(dir))
        || tmpdir
            .is_some_and(|dir| dir.is_absolute() && dir.parent().is_some() && path.starts_with(dir))
        || path.file_name().is_some_and(|name| {
            name.to_string_lossy()
                .to_ascii_lowercase()
                .contains("proxy")
        })
}

#[derive(Serialize)]
pub struct ProxyDiagnostic {
    mode: &'static str,
    source: &'static str,
    inherited_proxy_detected: bool,
    inherited_proxy_host: Option<String>,
    ephemeral_proxy_ca_detected: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    warning: Option<&'static str>,
}

// Some tools also accept a bare host:port. Only report the parsed endpoint.
fn endpoint(value: &str) -> Option<(String, bool)> {
    let url = if value.contains("://") {
        url::Url::parse(value)
    } else {
        url::Url::parse(&format!("http://{value}"))
    }
    .ok()?;
    if !matches!(
        url.scheme(),
        "http" | "https" | "socks" | "socks4" | "socks4a" | "socks5" | "socks5h"
    ) {
        return None;
    }
    let host = url::Host::parse(url.host_str()?).ok()?;
    let loopback = match &host {
        url::Host::Domain(name) => name.trim_end_matches('.').eq_ignore_ascii_case("localhost"),
        url::Host::Ipv4(ip) => ip.is_loopback(),
        url::Host::Ipv6(ip) => ip.is_loopback(),
    };
    let mut endpoint = format!("{}://{host}", url.scheme());
    if let Some(port) = url.port() {
        endpoint.push_str(&format!(":{port}"));
    }
    Some((endpoint, loopback))
}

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
        Self::resolve(setting, no_proxy, None, None)
    }

    pub fn resolve(
        setting: Option<&str>,
        no_proxy: Option<&str>,
        cli: Option<&str>,
        cli_no_proxy: Option<&str>,
    ) -> Result<Self> {
        let override_value = |cli: Option<&str>, key| {
            if let Some(value) = cli {
                return Ok(Some(value.to_owned()));
            }
            env::var_os(key)
                .map(|value| {
                    value
                        .into_string()
                        .ok()
                        .with_context(|| format!("{key} must be UTF-8"))
                })
                .transpose()
        };
        let mode = override_value(cli, "QIAO_WORKER_PROXY")?;
        let bypass = override_value(cli_no_proxy, "QIAO_WORKER_NO_PROXY")?;
        Self::parse(mode.as_deref().or(setting), bypass.as_deref().or(no_proxy))
    }

    pub fn mode_label(&self) -> &'static str {
        match self.0 {
            Mode::Inherit => "inherit",
            Mode::Direct => "direct",
            Mode::Custom { .. } => "custom",
        }
    }

    pub fn diagnostic(&self, source: &'static str) -> ProxyDiagnostic {
        let tmpdir = env::var_os("TMPDIR");
        let ephemeral = CA_VARS
            .iter()
            .filter_map(env::var_os)
            .any(|value| ephemeral_ca(Path::new(&value), tmpdir.as_deref().map(Path::new)));
        let mut detected = false;
        let mut host = None;
        let mut loopback = false;
        for value in HTTP_VARS
            .into_iter()
            .chain(ALL_VARS)
            .filter_map(env::var_os)
            .filter(|v| !v.is_empty())
        {
            detected = true;
            if let Some((address, local)) = value.to_str().and_then(endpoint) {
                if host.is_none() || local {
                    host = Some(address);
                }
                loopback |= local;
            }
        }
        ProxyDiagnostic {
            mode: self.mode_label(),
            source,
            inherited_proxy_detected: detected,
            inherited_proxy_host: host,
            ephemeral_proxy_ca_detected: ephemeral,
            warning: (matches!(self.0, Mode::Inherit) && (loopback || ephemeral))
                .then_some("Workers inherit a loopback proxy or temporary proxy CA. Check worker_proxy in ~/.config/qiao/config.toml or QIAO_WORKER_PROXY."),
        }
    }

    pub(crate) fn apply(&self, command: &mut Command) {
        let clean_ca = match &self.0 {
            Mode::Inherit => return,
            Mode::Direct => {
                for key in HTTP_VARS
                    .into_iter()
                    .chain(ALL_VARS)
                    .chain(["NO_PROXY", "no_proxy"])
                {
                    command.env_remove(key);
                }
                true
            }
            Mode::Custom { url, no_proxy } => {
                let replaces_proxy = HTTP_VARS
                    .into_iter()
                    .chain(ALL_VARS)
                    .filter_map(|key| child_env(command, key))
                    .any(|v| !v.is_empty() && v.to_str() != Some(url.as_str()));
                for key in ALL_VARS {
                    command.env_remove(key);
                }
                for key in HTTP_VARS {
                    command.env(key, url);
                }
                if let Some(bypass) = no_proxy {
                    command.env("NO_PROXY", bypass).env("no_proxy", bypass);
                }
                replaces_proxy
            }
        };
        if clean_ca {
            let tmpdir = child_env(command, "TMPDIR");
            for key in CA_VARS {
                if child_env(command, key).is_some_and(|value| {
                    ephemeral_ca(Path::new(&value), tmpdir.as_deref().map(Path::new))
                }) {
                    command.env_remove(key);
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
    fn ca_overrides_follow_the_effective_worker_route() -> Result<()> {
        let custom = "https://custom.test:443";
        for (mode, inherited, removes_ca) in [
            ("direct", None, true),
            ("inherit", Some("http://ide.test"), false),
            (custom, Some("http://ide.test"), true),
            (custom, Some(custom), false),
            (custom, None, false),
        ] {
            for (ca, ephemeral) in [
                ("/tmp/ca.pem", true),
                ("/var/folders/abc/T/cert.pem", true),
                ("/ide-temp/trust.pem", true),
                ("/opt/IDE-PrOxY.pem", true),
                ("/etc/ssl/corp.pem", false),
                ("/opt/certs/ca.pem", false),
                ("/ide-temp-other/trust.pem", false),
            ] {
                let mut command = Command::new("fixture");
                for key in HTTP_VARS.into_iter().chain(ALL_VARS) {
                    command.env_remove(key);
                }
                if let Some(url) = inherited {
                    command.env("all_proxy", url);
                }
                command.env("TMPDIR", "/ide-temp");
                for key in CA_VARS {
                    command.env(key, ca);
                }
                WorkerProxy::parse(Some(mode), None)?.apply(&mut command);
                for key in CA_VARS {
                    let value = child_env(&command, key);
                    assert_eq!(
                        value.as_deref(),
                        (!(ephemeral && removes_ca)).then_some(std::ffi::OsStr::new(ca)),
                        "{mode} {key} {ca}"
                    );
                }
            }
        }
        Ok(())
    }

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
        let direct: [Option<String>; 8] = Default::default();
        assert_eq!(child_env(Some("direct"), None)?, direct);
        let mut custom = inherited;
        let url = "socks5h://localhost:7777";
        custom[..4].fill(Some(url.into()));
        custom[4..6].fill(None);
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
