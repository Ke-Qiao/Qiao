use serde::Serialize;
use std::env;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

#[derive(Debug, Serialize)]
pub struct Agent {
    pub id: &'static str,
    pub executable: Option<PathBuf>,
}

pub fn discover() -> Vec<Agent> {
    qiao_protocol::NATIVE_AGENT_IDS
        .into_iter()
        .map(|id| Agent {
            id,
            executable: executable(id),
        })
        .collect()
}

/// Noninteractive status commands only. Their output can contain account details.
pub fn doctor(check_auth: bool) -> anyhow::Result<Vec<serde_json::Value>> {
    use std::{process::Stdio, time::Duration};
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let mut tools = Vec::new();
    for id in ["codex", "claude", "agy-cli", "git", "agy"] {
        let path = executable(id);
        let auth = match (id, check_auth, path.as_ref()) {
            ("git", _, _) => "not_applicable",
            (_, false, _) => "not_checked",
            (_, _, None) => "unavailable",
            ("agy" | "agy-cli", _, _) => "host_managed",
            (_, true, Some(path)) => {
                let args = if id == "codex" {
                    ["login", "status"]
                } else {
                    ["auth", "status"]
                };
                let mut cmd = tokio::process::Command::new(path);
                cmd.args(args)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .kill_on_drop(true);
                rt.block_on(async {
                    match tokio::time::timeout(Duration::from_secs(5), cmd.status()).await {
                        Ok(Ok(s)) if s.success() => "authenticated",
                        Ok(Ok(s)) if s.code() == Some(1) => "not_authenticated",
                        Ok(_) => "probe_failed",
                        Err(_) => "timed_out",
                    }
                })
            }
        };
        tools.push(serde_json::json!({"id":id, "executable":path, "desktop_app":desktop_app(id), "auth":auth}));
    }
    Ok(tools)
}

#[cfg(unix)]
fn executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.is_absolute()
        && path
            .metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(windows)]
fn executable_file(path: &Path) -> bool {
    path.is_absolute()
        && path.metadata().is_ok_and(|m| m.is_file())
        && has_windows_exec_extension(path)
}

#[cfg_attr(unix, allow(dead_code))]
fn has_windows_exec_extension(path: &Path) -> bool {
    path.extension()
        .and_then(OsStr::to_str)
        .is_some_and(|ext| {
            ["exe", "cmd", "bat", "com"]
                .iter()
                .any(|allowed| ext.eq_ignore_ascii_case(allowed))
        })
}

#[cfg_attr(unix, allow(dead_code))]
fn parse_pathext(raw: Option<&OsStr>) -> Vec<String> {
    let default_exts = || {
        vec![
            ".exe".to_owned(),
            ".cmd".to_owned(),
            ".bat".to_owned(),
            ".com".to_owned(),
        ]
    };
    let Some(raw) = raw.and_then(OsStr::to_str) else {
        return default_exts();
    };
    let mut parsed = Vec::new();
    for item in raw.split(';').map(str::trim).filter(|s| !s.is_empty()) {
        let normalized = if item.starts_with('.') {
            item.to_ascii_lowercase()
        } else {
            format!(".{}", item.to_ascii_lowercase())
        };
        if matches!(normalized.as_str(), ".exe" | ".cmd" | ".bat" | ".com")
            && !parsed.contains(&normalized)
        {
            parsed.push(normalized);
        }
    }
    if parsed.is_empty() {
        default_exts()
    } else {
        parsed
    }
}

#[cfg_attr(unix, allow(dead_code))]
fn find_windows_in_dir(dir: &Path, id: &str, exts: &[String], check: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    if !dir.is_absolute() {
        return None;
    }
    let direct = dir.join(id);
    if has_windows_exec_extension(&direct) && check(&direct) {
        return Some(direct);
    }
    for ext in exts {
        let candidate = dir.join(format!("{id}{ext}"));
        if check(&candidate) {
            return Some(candidate);
        }
    }
    None
}

pub fn executable(id: &str) -> Option<PathBuf> {
    let id = if id == "agy-cli" { "agy" } else { id };
    let override_path = match id {
        "codex" => env::var_os("QIAO_CODEX_BIN"),
        "claude" => env::var_os("QIAO_CLAUDE_BIN"),
        "agy" => env::var_os("QIAO_AGY_BIN"),
        "aider" => env::var_os("QIAO_AIDER_BIN"),
        "git" => None,
        _ => return None,
    };
    if let Some(value) = override_path {
        return Some(PathBuf::from(value)).filter(|p| executable_file(p));
    }

    #[cfg(windows)]
    {
        let exts = parse_pathext(env::var_os("PATHEXT").as_deref());
        let path = env::var_os("PATH").unwrap_or_default();
        for dir in env::split_paths(&path) {
            if let Some(found) = find_windows_in_dir(&dir, id, &exts, executable_file) {
                return Some(found);
            }
        }
        if id == "agy" && let Some(root) = env::var_os("LOCALAPPDATA") {
            let path = PathBuf::from(root).join("agy/bin/agy.exe");
            if executable_file(&path) {
                return Some(path);
            }
        }
        if let Some(appdata) = env::var_os("APPDATA") {
            let npm_dir = PathBuf::from(appdata).join("npm");
            if let Some(found) = find_windows_in_dir(&npm_dir, id, &exts, executable_file) {
                return Some(found);
            }
        }
        if let Some(profile) = env::var_os("USERPROFILE").or_else(|| env::var_os("HOME")) {
            let local_bin = PathBuf::from(profile).join(".local").join("bin");
            if let Some(found) = find_windows_in_dir(&local_bin, id, &exts, executable_file) {
                return Some(found);
            }
        }
        None
    }

    #[cfg(unix)]
    {
        let path = env::var_os("PATH").unwrap_or_default();
        if let Some(binary) = env::split_paths(&path)
            .map(|dir| dir.join(id))
            .find(|p| executable_file(p))
        {
            return Some(binary);
        }
        if id == "git" {
            return None; // Git subprocesses use PATH.
        }
        let home = PathBuf::from(env::var_os("HOME")?);
        let local = home.join(".local/bin").join(id);
        if executable_file(&local) {
            return Some(local);
        }
        if cfg!(target_os = "macos") && id == "claude" {
            return desktop_claude(&home.join("Library/Application Support/Claude/claude-code"));
        }
        None
    }
}

/// A desktop bundle is separate evidence from a CLI available on PATH.
pub fn desktop_app(id: &str) -> Option<PathBuf> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let name = match id {
        "agy" | "agy-cli" => "Antigravity",
        "claude" => "Claude",
        "codex" => "Codex",
        _ => return None,
    };
    let user_apps = env::var_os("HOME").map(|home| PathBuf::from(home).join("Applications"));
    user_apps
        .into_iter()
        .chain([PathBuf::from("/Applications")])
        .map(|dir| dir.join(format!("{name}.app")))
        .find(|bundle| bundle.join("Contents/Info.plist").is_file())
}

#[cfg(unix)]
fn desktop_claude(root: &Path) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    for version in root.read_dir().ok()?.flatten() {
        let name = version.file_name();
        let Some(version_parts) = name.to_str().and_then(|s| {
            s.split('.')
                .map(str::parse::<u32>)
                .collect::<Result<Vec<_>, _>>()
                .ok()
        }) else {
            continue;
        };
        let Ok(builds) = version.path().read_dir() else {
            continue;
        };
        for build in builds.flatten() {
            let path = build.path().join("claude.app/Contents/MacOS/claude");
            if executable_file(&path) {
                candidates.push((version_parts.clone(), path));
            }
        }
    }
    candidates.into_iter().max().map(|(_, path)| path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[cfg(unix)]
    #[test]
    fn desktop_discovery_compares_numeric_versions_and_skips_unusable_builds() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        for (version, mode) in [("2.1.9", 0o755), ("2.1.10", 0o755), ("2.1.12", 0o644)] {
            let path = tmp
                .path()
                .join(version)
                .join("build/claude.app/Contents/MacOS/claude");
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, b"").unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        }
        assert!(
            desktop_claude(tmp.path())
                .unwrap()
                .starts_with(tmp.path().join("2.1.10"))
        );
    }

    #[test]
    fn windows_pathext_resolves_exe_and_npm_cmd_wrappers_in_order() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().canonicalize().unwrap();
        let cmd_wrapper = dir.join("codex.cmd");
        fs::write(&cmd_wrapper, b"@echo off\r\n").unwrap();
        let exts = parse_pathext(Some(OsStr::new(".EXE;.CMD;.VBS")));
        assert_eq!(exts, [".exe", ".cmd"]);
        assert_eq!(
            find_windows_in_dir(&dir, "codex", &exts, |p| p.is_file()),
            Some(cmd_wrapper)
        );
        let native_exe = dir.join("codex.exe");
        fs::write(&native_exe, b"MZ").unwrap();
        assert_eq!(
            find_windows_in_dir(&dir, "codex", &exts, |p| p.is_file()),
            Some(native_exe)
        );
    }
}
