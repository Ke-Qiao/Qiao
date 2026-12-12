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
    use std::time::Duration;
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
                rt.block_on(crate::probes::auth_status(
                    path,
                    args,
                    Duration::from_secs(5),
                ))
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
    path.extension().and_then(OsStr::to_str).is_some_and(|ext| {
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
fn find_windows_in_dir(
    dir: &Path,
    id: &str,
    exts: &[String],
    check: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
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
    executable_with_source(id).map(|(path, _)| path)
}

/// Resolve the executable and report the location that supplied it.
pub fn executable_with_source(id: &str) -> Option<(PathBuf, &'static str)> {
    let id = match id {
        "codex-mcp" => "codex",
        "agy-cli" => "agy",
        "gemini-cli" => "gemini",
        "cursor-cli" => "cursor-agent",
        "codex" | "claude" | "agy" | "aider" | "git" | "cursor" | "opencode"
        | "deepseek-harness" | "hermes" | "grok" | "pi" | "deveco-code" => id,
        _ => return None,
    };
    let override_path = match id {
        "codex" => env::var_os("QIAO_CODEX_BIN"),
        "claude" => env::var_os("QIAO_CLAUDE_BIN"),
        "agy" => env::var_os("QIAO_AGY_BIN"),
        "aider" => env::var_os("QIAO_AIDER_BIN"),
        _ => None,
    };
    if let Some(value) = override_path {
        let path = PathBuf::from(value);
        return executable_file(&path).then_some((path, "override"));
    }

    #[cfg(windows)]
    {
        let exts = parse_pathext(env::var_os("PATHEXT").as_deref());
        let path = env::var_os("PATH").unwrap_or_default();
        for dir in env::split_paths(&path) {
            if let Some(found) = find_windows_in_dir(&dir, id, &exts, executable_file) {
                return Some((found, "path"));
            }
        }
        if id == "agy"
            && let Some(root) = env::var_os("LOCALAPPDATA")
        {
            let path = PathBuf::from(root).join("agy/bin/agy.exe");
            if executable_file(&path) {
                return Some((path, "local_bin"));
            }
        }
        if let Some(appdata) = env::var_os("APPDATA") {
            let npm_dir = PathBuf::from(appdata).join("npm");
            if let Some(found) = find_windows_in_dir(&npm_dir, id, &exts, executable_file) {
                return Some((found, "local_bin"));
            }
        }
        if let Some(profile) = env::var_os("USERPROFILE").or_else(|| env::var_os("HOME")) {
            let local_bin = PathBuf::from(profile).join(".local").join("bin");
            if let Some(found) = find_windows_in_dir(&local_bin, id, &exts, executable_file) {
                return Some((found, "local_bin"));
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
            return Some((binary, "path"));
        }
        if id == "git" {
            return None; // Git subprocesses use PATH.
        }
        if let Some(home) = env::var_os("HOME").map(PathBuf::from) {
            let local = home.join(".local/bin").join(id);
            if executable_file(&local) {
                return Some((local, "local_bin"));
            }
            #[cfg(target_os = "macos")]
            if id == "claude" {
                return desktop_claude(
                    &home.join("Library/Application Support/Claude/claude-code"),
                )
                .map(|path| (path, "claude_desktop"));
            }
        }
        #[cfg(target_os = "macos")]
        if id == "cursor" {
            return app_bundles("Cursor")
                .map(|bundle| bundle.join("Contents/Resources/app/bin/cursor"))
                .find(|path| executable_file(path))
                .map(|path| (path, "app_bundle"));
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
        "agy" | "agy-cli" | "agy-app" => "Antigravity",
        "claude" | "claude-desktop" | "claude-app" => "Claude",
        "codex" | "codex-mcp" | "codex-app" => "Codex",
        "cursor" | "cursor-cli" => "Cursor",
        "deepseek-harness" => "DeepSeek Harness",
        _ => return None,
    };
    app_bundles(name).find(|bundle| bundle.join("Contents/Info.plist").is_file())
}

fn app_bundles(name: &str) -> impl Iterator<Item = PathBuf> {
    env::var_os("HOME")
        .map(|home| PathBuf::from(home).join("Applications"))
        .into_iter()
        .chain([PathBuf::from("/Applications")])
        .map(move |dir| dir.join(format!("{name}.app")))
}

/// Read the version declared by a macOS application bundle.
#[cfg(target_os = "macos")]
pub fn desktop_app_version(bundle: &Path) -> Option<String> {
    crate::probes::run_probe_runtime(desktop_app_version_async(bundle))
        .ok()
        .flatten()
}

#[cfg(target_os = "macos")]
pub(crate) async fn desktop_app_version_async(bundle: &Path) -> Option<String> {
    use std::{fs, process::Stdio, time::Duration};
    use tokio::io::AsyncReadExt;

    const MAX_BYTES: u64 = 4 * 1024 * 1024;
    let contents = bundle.join("Contents");
    let plist = contents.join("Info.plist");
    if !fs::symlink_metadata(bundle).ok()?.is_dir()
        || !fs::symlink_metadata(&contents).ok()?.is_dir()
    {
        return None;
    }
    let json = tokio::time::timeout(Duration::from_secs(2), async {
        let mut command = tokio::process::Command::new("/usr/bin/plutil");
        command
            .args(["-convert", "json", "-o", "-", "--"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        qiao_sys::fs_private::add_regular_file_argument(command.as_std_mut(), &plist, MAX_BYTES)
            .ok()?;
        let mut child = command.spawn().ok()?;
        let mut output = child.stdout.take()?.take(MAX_BYTES + 1);
        let mut json = Vec::new();
        let size = output.read_to_end(&mut json).await.ok()?;
        if size as u64 > MAX_BYTES || !child.wait().await.ok()?.success() {
            return None;
        }
        Some(json)
    })
    .await
    .ok()??;
    let info: serde_json::Value = serde_json::from_slice(&json).ok()?;
    ["CFBundleShortVersionString", "CFBundleVersion"]
        .into_iter()
        .filter_map(|key| info[key].as_str().map(str::trim))
        .find(|version| !version.is_empty())
        .map(|version| version.chars().take(64).collect())
}

#[cfg(not(target_os = "macos"))]
pub fn desktop_app_version(_bundle: &Path) -> Option<String> {
    None
}

#[cfg(not(target_os = "macos"))]
pub(crate) async fn desktop_app_version_async(bundle: &Path) -> Option<String> {
    desktop_app_version(bundle)
}

#[cfg(any(target_os = "macos", all(test, unix)))]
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
    fn resolves_catalog_commands_and_reports_the_winning_source() -> anyhow::Result<()> {
        use std::{os::unix::fs::PermissionsExt, process::Command};
        let Some(root) = env::var_os("QIAO_DISCOVERY_TEST_ROOT").map(PathBuf::from) else {
            let temp = tempfile::tempdir()?;
            let root = temp.path();
            let result = Command::new(env::current_exe()?)
                .args([
                    "--exact",
                    "discovery::tests::resolves_catalog_commands_and_reports_the_winning_source",
                ])
                .env("QIAO_DISCOVERY_TEST_ROOT", root)
                .env("HOME", root)
                .env("PATH", root.join("bin"))
                .env("QIAO_CODEX_BIN", root.join("overridden"))
                .env_remove("QIAO_CLAUDE_BIN")
                .env_remove("QIAO_AGY_BIN")
                .env_remove("QIAO_AIDER_BIN")
                .output()?;
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stdout)
            );
            return Ok(());
        };
        let make_executable = |path: &Path| -> std::io::Result<()> {
            fs::create_dir_all(path.parent().unwrap())?;
            fs::write(path, b"")?;
            fs::set_permissions(path, fs::Permissions::from_mode(0o700))
        };
        make_executable(&root.join("bin/codex"))?;
        assert_eq!(executable_with_source("codex"), None);
        let overridden = root.join("overridden");
        make_executable(&overridden)?;
        for id in ["codex", "codex-mcp"] {
            assert_eq!(
                executable_with_source(id),
                Some((overridden.clone(), "override"))
            );
            assert_eq!(executable(id), Some(overridden.clone()));
        }
        for (id, command) in [
            ("agy-cli", "agy"),
            ("agy", "agy"),
            ("claude", "claude"),
            ("aider", "aider"),
            ("git", "git"),
            ("gemini-cli", "gemini"),
            ("opencode", "opencode"),
            ("cursor", "cursor"),
            ("cursor-cli", "cursor-agent"),
            ("deepseek-harness", "deepseek-harness"),
            ("hermes", "hermes"),
            ("grok", "grok"),
            ("pi", "pi"),
            ("deveco-code", "deveco-code"),
        ] {
            let path = root.join("bin").join(command);
            make_executable(&path)?;
            assert_eq!(executable_with_source(id), Some((path, "path")));
        }
        assert_eq!(executable_with_source("claude-desktop"), None);
        assert_eq!(executable_with_source("../bin/codex"), None);
        let local = root.join(".local/bin/cursor");
        make_executable(&local)?;
        fs::remove_file(root.join("bin/cursor"))?;
        assert_eq!(
            executable_with_source("cursor"),
            Some((local.clone(), "local_bin"))
        );

        #[cfg(target_os = "macos")]
        {
            for (id, app) in [
                ("cursor", "Cursor"),
                ("cursor-cli", "Cursor"),
                ("codex-mcp", "Codex"),
                ("claude-desktop", "Claude"),
                ("agy-cli", "Antigravity"),
                ("deepseek-harness", "DeepSeek Harness"),
            ] {
                let bundle = root.join("Applications").join(format!("{app}.app"));
                fs::create_dir_all(bundle.join("Contents"))?;
                fs::write(bundle.join("Contents/Info.plist"), b"")?;
                assert_eq!(desktop_app(id), Some(bundle));
            }
            fs::remove_file(local)?;
            let cursor = root.join("Applications/Cursor.app/Contents/Resources/app/bin/cursor");
            make_executable(&cursor)?;
            assert_eq!(
                executable_with_source("cursor"),
                Some((cursor, "app_bundle"))
            );
            fs::remove_file(root.join("bin/claude"))?;
            let claude = root.join("Library/Application Support/Claude/claude-code/1.2/build/claude.app/Contents/MacOS/claude");
            make_executable(&claude)?;
            assert_eq!(
                executable_with_source("claude"),
                Some((claude, "claude_desktop"))
            );
        }
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn reads_xml_and_binary_versions_and_rejects_untrusted_plists() -> anyhow::Result<()> {
        use std::{
            os::unix::fs::{PermissionsExt, symlink},
            process::Command,
        };
        let tmp = tempfile::tempdir()?;
        let bundle = tmp.path().join("Fixture.app");
        let contents = bundle.join("Contents");
        fs::create_dir_all(&contents)?;
        let plist = contents.join("Info.plist");
        let write_info = |short: &str, build: &str| {
            fs::write(
                &plist,
                format!(
                    "<plist version=\"1.0\"><dict><key>CFBundleShortVersionString</key><string>{short}</string><key>CFBundleVersion</key><string>{build}</string></dict></plist>"
                ),
            )
        };
        assert_eq!(desktop_app_version(&bundle), None);
        write_info(" 2.1.0 ", "120")?;
        assert_eq!(desktop_app_version(&bundle).as_deref(), Some("2.1.0"));
        fs::set_permissions(&plist, fs::Permissions::from_mode(0o000))?;
        if fs::File::open(&plist).is_err() {
            assert_eq!(desktop_app_version(&bundle), None);
        }
        fs::set_permissions(&plist, fs::Permissions::from_mode(0o600))?;
        write_info(" ", &"版".repeat(70))?;
        let output = Command::new("/usr/bin/plutil")
            .args(["-convert", "binary1", "--"])
            .arg(&plist)
            .output()?;
        assert!(output.status.success());
        assert!(fs::read(&plist)?.starts_with(b"bplist"));
        assert_eq!(desktop_app_version(&bundle), Some("版".repeat(64)));
        let linked_bundle = tmp.path().join("Linked.app");
        symlink(&bundle, &linked_bundle)?;
        assert_eq!(desktop_app_version(&linked_bundle), None);
        let real_contents = tmp.path().join("Contents");
        fs::rename(&contents, &real_contents)?;
        symlink(&real_contents, &contents)?;
        assert_eq!(desktop_app_version(&bundle), None);
        fs::remove_file(&contents)?;
        fs::rename(real_contents, &contents)?;
        let original = tmp.path().join("original.plist");
        fs::rename(&plist, &original)?;
        symlink(original, &plist)?;
        assert_eq!(desktop_app_version(&bundle), None);
        fs::remove_file(&plist)?;
        fs::write(plist, b"broken")?;
        assert_eq!(desktop_app_version(&bundle), None);
        Ok(())
    }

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
