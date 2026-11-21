use serde::Serialize;
use std::env;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

#[derive(Debug, Serialize)]
pub struct Agent {
    pub id: &'static str,
    pub executable: Option<PathBuf>,
}

pub fn discover() -> Vec<Agent> {
    ["codex", "claude"]
        .into_iter()
        .map(|id| Agent {
            id,
            executable: executable(id),
        })
        .collect()
}

fn executable_file(path: &Path) -> bool {
    path.is_absolute()
        && path
            .metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

pub fn executable(id: &str) -> Option<PathBuf> {
    let override_key = match id {
        "codex" => "QIAO_CODEX_BIN",
        "claude" => "QIAO_CLAUDE_BIN",
        "agy" => "QIAO_AGY_BIN",
        "aider" => "QIAO_AIDER_BIN",
        _ => return None,
    };
    if let Some(value) = env::var_os(override_key) {
        return Some(PathBuf::from(value)).filter(|p| executable_file(p));
    }
    let path = env::var_os("PATH").unwrap_or_default();
    if let Some(binary) = env::split_paths(&path)
        .map(|dir| dir.join(id))
        .find(|p| executable_file(p))
    {
        return Some(binary);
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

/// A desktop bundle is separate evidence from a CLI available on PATH.
pub fn desktop_app(id: &str) -> Option<PathBuf> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let name = match id {
        "agy" => "Antigravity",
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

    #[test]
    fn desktop_discovery_compares_numeric_versions_and_skips_unusable_builds() {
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
}
