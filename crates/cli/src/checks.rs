use anyhow::Result;
use qiao_core::pipeline::CheckCommand;
use serde::{Deserialize, Serialize};
use std::{
    env,
    ffi::{OsStr, OsString},
    fs,
    io::BufReader,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, clap::ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CheckMode {
    #[default]
    Auto,
    #[serde(alias = "ai-review-only")]
    AiReviewOnly,
    Custom,
}

pub(crate) const NO_TESTS: &str =
    "未检测到自动化测试配置，已完成隔离合并与文件完整性检查，将交由验收节点审查改动。";
pub(crate) const AI_ONLY: &str =
    "已选择仅 AI 审查模式：已完成隔离合并，跳过脚本测试，交由验收节点把关。";

pub(crate) fn deserialize_command<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<String>, D::Error> {
    Ok(match CheckCommand::deserialize(deserializer)? {
        CheckCommand::Argv(argv) => argv,
        command @ CheckCommand::Shell(_) => {
            command.validate().map_err(serde::de::Error::custom)?;
            command.argv()
        }
    })
}

fn npm_test(tree: &Path) -> Result<bool> {
    #[derive(Deserialize)]
    struct Package {
        scripts: Option<Scripts>,
    }
    #[derive(Deserialize)]
    struct Scripts {
        test: Option<String>,
    }

    let path = tree.join("package.json");
    if !fs::symlink_metadata(&path).is_ok_and(|m| m.is_file()) {
        return Ok(false);
    }
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(path)?;
    let package = serde_json::from_reader::<_, Package>(BufReader::new(file)).ok();
    let Some(script) = package.and_then(|p| p.scripts).and_then(|s| s.test) else {
        return Ok(false);
    };
    let script = script.trim().to_ascii_lowercase();
    let message = script.trim_end_matches(';').trim_end();
    let message = message.strip_suffix("exit 1").map_or(message, |prefix| {
        let prefix = prefix.trim_end();
        prefix
            .strip_suffix("&&")
            .or_else(|| prefix.strip_suffix(';'))
            .unwrap_or(message)
            .trim_end()
    });
    let placeholder = message.strip_prefix("echo ").is_some_and(|text| {
        let text = text.trim().trim_matches(['\'', '"']);
        matches!(
            text.strip_prefix("error: ").unwrap_or(text),
            "no test specified" | "no tests specified"
        )
    });
    Ok(!placeholder && !matches!(script.as_str(), "" | ":" | "true" | "exit 0"))
}

/// Inspect the combined candidate so manifests introduced by any worker participate.
pub(crate) fn detect(tree: &Path) -> Result<Option<Vec<String>>> {
    let has = |name| fs::symlink_metadata(tree.join(name)).is_ok_and(|m| m.is_file());
    let argv: &[&str] = if has("Cargo.toml") {
        &["cargo", "test", "--offline"]
    } else if has("Package.swift") {
        &["swift", "test"]
    } else if npm_test(tree)? {
        &["npm", "test"]
    } else if has("pyproject.toml") || has("pytest.ini") {
        &["pytest"]
    } else if has("go.mod") {
        &["go", "test", "./..."]
    } else {
        return Ok(None);
    };
    Ok(Some(argv.iter().map(|s| (*s).into()).collect()))
}

pub(crate) fn executable_path(path: Option<&OsStr>, home: Option<&Path>) -> Result<OsString> {
    let mut dirs: Vec<_> = env::split_paths(path.unwrap_or(OsStr::new("/usr/bin:/bin"))).collect();
    let candidates = [
        home.map(|dir| dir.join(".cargo/bin")),
        Some(PathBuf::from("/opt/homebrew/bin")),
        Some(PathBuf::from("/usr/local/bin")),
        home.map(|dir| dir.join(".local/bin")),
    ];
    for dir in candidates.into_iter().flatten() {
        if dir.is_dir() && !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    Ok(env::join_paths(dirs)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_test_manifests_in_order_and_skips_npm_placeholders() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let tree = dir.path();
        for test in [
            "",
            "echo \"Error: no test specified\" && exit 1",
            "echo 'no tests specified'; exit 1",
            "true",
        ] {
            fs::write(
                tree.join("package.json"),
                serde_json::to_vec(&serde_json::json!({"scripts":{"test":test}}))?,
            )?;
            assert_eq!(detect(tree)?, None);
        }
        for (name, content, command) in [
            ("go.mod", "", vec!["go", "test", "./..."]),
            ("pytest.ini", "", vec!["pytest"]),
            ("pyproject.toml", "", vec!["pytest"]),
            (
                "package.json",
                r#"{"scripts":{"test":"echo 'no test specified'; node --test"}}"#,
                vec!["npm", "test"],
            ),
            ("Package.swift", "", vec!["swift", "test"]),
            ("Cargo.toml", "", vec!["cargo", "test", "--offline"]),
        ] {
            fs::write(tree.join(name), content)?;
            assert_eq!(detect(tree)?.unwrap(), command);
            if name == "pytest.ini" {
                fs::remove_file(tree.join(name))?;
            }
        }
        Ok(())
    }

    #[test]
    fn check_path_keeps_precedence_and_adds_only_existing_directories() -> Result<()> {
        let home = tempfile::tempdir()?;
        let cargo = home.path().join(".cargo/bin");
        let local = home.path().join(".local/bin");
        fs::create_dir_all(&cargo)?;
        let path = env::join_paths([Path::new("/custom/bin"), Path::new("/bin"), &cargo])?;
        let updated = executable_path(Some(&path), Some(home.path()))?;
        let dirs: Vec<PathBuf> = env::split_paths(&updated).collect();
        assert_eq!(
            dirs[..3],
            [
                PathBuf::from("/custom/bin"),
                PathBuf::from("/bin"),
                cargo.clone()
            ]
        );
        assert_eq!(dirs.iter().filter(|d| **d == cargo).count(), 1);
        assert!(!dirs.contains(&local));
        fs::create_dir_all(&local)?;
        let updated = executable_path(Some(&path), Some(home.path()))?;
        assert_eq!(env::split_paths(&updated).last().as_ref(), Some(&local));
        Ok(())
    }

    #[test]
    fn mode_and_command_wire_forms_support_saved_runs_and_keep_argv_literal() -> Result<()> {
        use crate::RunOptions;
        use serde_json::json;
        let legacy: RunOptions = serde_json::from_value(json!({"check":["/bin/echo","a;b"]}))?;
        assert_eq!(legacy.check_mode.unwrap_or_default(), CheckMode::Auto);
        assert_eq!(
            CheckCommand::Argv(legacy.check).argv(),
            ["/bin/echo", "a;b"]
        );
        let ai: RunOptions = serde_json::from_value(json!({"check_mode":"ai_review_only"}))?;
        assert_eq!(serde_json::to_value(ai)?["check_mode"], "ai_review_only");
        for blank in ["", "   \t"] {
            assert!(
                serde_json::from_value::<RunOptions>(json!({"check_mode":"custom","check":blank}))
                    .is_err()
            );
            let opts: RunOptions =
                serde_json::from_value(json!({"check_mode":"custom","check":[blank]}))?;
            assert!(opts.validate().is_err());
        }
        for shell in ["sh", "/bin/bash", "zsh"] {
            for (script, flag, body) in [
                (
                    format!("{shell} -lc 'cd src && make'"),
                    "-lc",
                    "cd src && make",
                ),
                (format!(r#"{shell} -c "echo \"ok\"""#), "-c", "echo \"ok\""),
            ] {
                let expected = [shell, flag, body];
                assert_eq!(CheckCommand::Shell(script.clone()).argv(), expected);
                assert_eq!(CheckCommand::Argv(vec![script]).argv(), expected);
            }
        }
        for script in [
            "bash -c 'true' && echo next",
            r#"sh -c "printf '%s' '$HOME'""#,
            r#"sh -c "printf '%s' '`pwd`'""#,
            "sh -c \"printf '%s' 'line\\\njoin'\"",
        ] {
            let expected = ["/bin/sh", "-c", script];
            assert_eq!(CheckCommand::Argv(vec![script.into()]).argv(), expected);
            assert_eq!(CheckCommand::Shell(script.into()).argv(), expected);
        }
        for script in [
            "env F=abc cmd && echo ok",
            "false || true",
            "echo a | cat",
            "cd ui; make",
            "echo $(pwd)",
            "echo `pwd`",
            "cat <one >two",
            "RUSTFLAGS=-g cargo test",
        ] {
            let opts: RunOptions =
                serde_json::from_value(json!({"check_mode":"custom","check":script}))?;
            let single = CheckCommand::Argv(vec![script.into()]).argv();
            assert_eq!(single, ["/bin/sh", "-c", script]);
            assert_eq!(single, opts.check);
            assert_eq!(CheckCommand::Argv(single.clone()).argv(), single);
        }
        Ok(())
    }
}
