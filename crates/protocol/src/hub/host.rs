//! Conservative local capability detection. Only absolute PATH entries are considered.
//! Looking for a compiler/client does not launch it or inspect user credentials.
use super::Capabilities;
use crate::{
    NATIVE_AGENT_IDS,
    placement::{TargetArch, TargetOs},
};
use anyhow::{Context, Result};
use std::{
    collections::BTreeSet,
    env, fs,
    path::{Path, PathBuf},
};

fn executable(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(windows)]
    {
        meta.is_file()
    }
}

fn on_path(tool: &str) -> bool {
    let names: Vec<PathBuf> = if cfg!(windows) {
        ["exe", "cmd", "bat", "com"]
            .iter()
            .map(|ext| PathBuf::from(format!("{tool}.{ext}")))
            .collect()
    } else {
        vec![PathBuf::from(tool)]
    };
    env::split_paths(&env::var_os("PATH").unwrap_or_default())
        .filter(|dir| dir.is_absolute())
        .any(|dir| names.iter().any(|n| executable(&dir.join(n))))
}

pub fn basic_native_tool(id: &str) -> bool {
    let (name, variable) = match id {
        "codex" => ("codex", "QIAO_CODEX_BIN"),
        "claude" => ("claude", "QIAO_CLAUDE_BIN"),
        "agy-cli" => ("agy", "QIAO_AGY_BIN"),
        _ => return false,
    };
    env::var_os(variable).map_or_else(
        || on_path(name),
        |path| Path::new(&path).is_absolute() && executable(Path::new(&path)),
    )
}

pub fn detect(
    labels: &BTreeSet<String>,
    max_concurrency: u32,
    native: impl Fn(&str) -> bool,
) -> Result<Capabilities> {
    let os = TargetOs::current().context("unsupported worker OS")?;
    let arch = TargetArch::current().context("unsupported worker architecture")?;
    let tools: BTreeSet<_> = NATIVE_AGENT_IDS
        .iter()
        .filter(|id| native(id))
        .map(|id| (*id).to_owned())
        .collect();
    let mut labels = labels.clone();
    labels.insert(os.as_str().into());
    labels.insert(arch.as_str().into());
    labels.extend(tools.iter().cloned());
    for (bin, label) in [
        ("docker", "docker"),
        ("xcodebuild", "xcode"),
        ("nvcc", "cuda-toolkit"),
        ("cargo", "rust"),
        ("cl", "msvc"),
    ] {
        if on_path(bin) {
            labels.insert(label.to_owned());
        }
    }
    if cfg!(target_os = "linux")
        && fs::read_dir("/proc/driver/nvidia/gpus")
            .is_ok_and(|mut entries| entries.any(|e| e.is_ok()))
    {
        labels.insert("gpu=cuda".into());
    }
    let caps = Capabilities {
        os,
        arch,
        labels,
        tools,
        max_concurrency,
    };
    caps.validate()?;
    Ok(caps)
}
