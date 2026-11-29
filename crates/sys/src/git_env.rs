//! Sanitized cross-platform `git` command construction.
//! Isolates caller-inherited `GIT_*`, global/system configs and hooks while preserving
//! Windows `SystemRoot` so Winsock/DLL initialization cannot fail with `0xC0000135`.

use std::{path::Path, process::Command};

pub const fn null_device() -> &'static str {
    if cfg!(windows) { "NUL" } else { "/dev/null" }
}

pub fn isolated_object_git(root: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new("git");
    cmd.current_dir(root).env_clear();

    #[cfg(unix)]
    cmd.env("PATH", "/usr/bin:/bin:/usr/local/bin:/opt/homebrew/bin");

    #[cfg(windows)]
    {
        for key in ["SystemRoot", "SYSTEMROOT", "WINDIR", "PATH", "TEMP", "TMP"] {
            if let Some(val) = std::env::var_os(key) {
                cmd.env(key, val);
            }
        }
    }

    let null_dev = null_device();
    let hooks = format!("core.hooksPath={null_dev}");
    cmd.env("LC_ALL", "C")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", null_dev)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "Qiao Snapshot")
        .env("GIT_COMMITTER_NAME", "Qiao Snapshot")
        .env("GIT_AUTHOR_EMAIL", "snapshot@localhost")
        .env("GIT_COMMITTER_EMAIL", "snapshot@localhost")
        .env("GIT_AUTHOR_DATE", "2000-01-01T00:00:00Z")
        .env("GIT_COMMITTER_DATE", "2000-01-01T00:00:00Z")
        .arg("--git-dir")
        .arg(root.join(".git"))
        .args([
            "-c",
            &hooks,
            "-c",
            "core.fsmonitor=false",
            "-c",
            "commit.gpgSign=false",
            "-c",
            "gc.auto=0",
            "-c",
            "i18n.commitEncoding=UTF-8",
        ])
        .args(args);
    cmd
}
