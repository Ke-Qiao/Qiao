//! Deterministic Windows command-line quoting for native `.exe` (MSVCRT `CommandLineToArgvW`)
//! and `.cmd` / `.bat` wrappers (`cmd.exe /d /s /c`, hardened against CVE-2024-24576).
//! Compiled on all platforms so escaping invariants are unit-tested everywhere.

use anyhow::{Result, bail, ensure};
use std::path::{Path, PathBuf};

pub fn is_batch_script(program: &Path) -> bool {
    program
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"))
}

pub fn system_cmd_exe(system_root: Option<&Path>) -> PathBuf {
    match system_root.and_then(|p| p.to_str()).filter(|s| !s.is_empty()) {
        Some(root) => PathBuf::from(format!(
            r"{}\System32\cmd.exe",
            root.trim_end_matches(['\\', '/'])
        )),
        None => PathBuf::from(r"C:\Windows\System32\cmd.exe"),
    }
}

pub fn encode_msvcrt_command_line(program: &str, args: &[String]) -> Result<String> {
    ensure!(!program.is_empty() && !program.contains('\0'), "invalid program path");
    let mut out = String::new();
    push_msvcrt_quoted(&mut out, program, true);
    for arg in args {
        ensure!(!arg.contains('\0'), "NUL byte in command argument");
        out.push(' ');
        push_msvcrt_quoted(&mut out, arg, false);
    }
    Ok(out)
}

/// Build `(cmd_exe_path, full_command_line)` for running a `.cmd`/`.bat` file under
/// `cmd.exe /d /s /c "..."`. Rejects `\0`, `\r`, `\n` which `cmd.exe` treats as command
/// separators even inside quotes, and escapes `%` / batch metacharacters safely.
pub fn encode_batch_command_line(
    system_root: Option<&Path>,
    script: &Path,
    args: &[String],
) -> Result<(PathBuf, String)> {
    let script_str = script
        .to_str()
        .ok_or_else(|| anyhow::anyhow!("batch script path must be valid UTF-8"))?;
    ensure!(
        !script_str.is_empty() && !script_str.contains(['\0', '\r', '\n', '"', '%']),
        "unsafe characters in batch script path"
    );
    let cmd_exe = system_cmd_exe(system_root);
    let cmd_exe_str = cmd_exe
        .to_str()
        .ok_or_else(|| anyhow::anyhow!("SystemRoot path must be valid UTF-8"))?;

    let mut inner = String::new();
    push_msvcrt_quoted(&mut inner, script_str, true);
    for arg in args {
        if arg.contains(['\0', '\r', '\n']) {
            bail!("newline or NUL cannot be passed safely as a Windows batch argument");
        }
        inner.push(' ');
        push_cmd_safe_arg(&mut inner, arg);
    }
    let mut full = String::new();
    push_msvcrt_quoted(&mut full, cmd_exe_str, true);
    full.push_str(" /d /s /c \"");
    full.push_str(&inner);
    full.push('"');
    Ok((cmd_exe, full))
}

fn push_msvcrt_quoted(out: &mut String, arg: &str, force_quotes: bool) {
    let needs_quotes =
        force_quotes || arg.is_empty() || arg.contains([' ', '\t', '\n', '\x0b', '"']);
    if !needs_quotes {
        out.push_str(arg);
        return;
    }
    out.push('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        if ch == '\\' {
            backslashes += 1;
        } else if ch == '"' {
            for _ in 0..(backslashes * 2 + 1) {
                out.push('\\');
            }
            out.push('"');
            backslashes = 0;
        } else {
            for _ in 0..backslashes {
                out.push('\\');
            }
            backslashes = 0;
            out.push(ch);
        }
    }
    for _ in 0..(backslashes * 2) {
        out.push('\\');
    }
    out.push('"');
}

fn push_cmd_safe_arg(out: &mut String, arg: &str) {
    // Expand `%` -> `%%` so cmd.exe never expands `%VAR%`, and quote + escape `"` as `""`
    // while escaping trailing backslashes so downstream MSVCRT parsers decode the exact string.
    let needs_quotes = arg.is_empty()
        || arg
            .chars()
            .any(|c| matches!(c, ' ' | '\t' | '"' | '&' | '|' | '<' | '>' | '(' | ')' | '^' | '!' | '%' | ';' | ',' | '='));
    if !needs_quotes {
        out.push_str(arg);
        return;
    }
    out.push('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        match ch {
            '\\' => backslashes += 1,
            '"' => {
                for _ in 0..(backslashes * 2) {
                    out.push('\\');
                }
                backslashes = 0;
                out.push_str("\"\"");
            }
            '%' => {
                for _ in 0..backslashes {
                    out.push('\\');
                }
                backslashes = 0;
                out.push_str("%%");
            }
            other => {
                for _ in 0..backslashes {
                    out.push('\\');
                }
                backslashes = 0;
                out.push(other);
            }
        }
    }
    for _ in 0..(backslashes * 2) {
        out.push('\\');
    }
    out.push('"');
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn msvcrt_and_batch_encoders_quote_metacharacters_and_reject_newlines() -> Result<()> {
        assert!(is_batch_script(Path::new(r"C:\Users\dev\AppData\Roaming\npm\codex.cmd")));
        assert!(!is_batch_script(Path::new(r"C:\Tools\codex.exe")));

        let line = encode_msvcrt_command_line(
            r"C:\Program Files\Codex\codex.exe",
            &[
                "exec".into(),
                "-c".into(),
                "approval_policy=\"never\"".into(),
                r"path\with trailing\".into(),
            ],
        )?;
        assert_eq!(
            line,
            r#""C:\Program Files\Codex\codex.exe" exec -c "approval_policy=\"never\"" "path\with trailing\\""#
        );

        let (exe, batch) = encode_batch_command_line(
            Some(Path::new(r"C:\Windows")),
            Path::new(r"C:\Users\a b\npm\codex.cmd"),
            &[
                "exec".into(),
                "-c".into(),
                "approval_policy=\"never\"".into(),
                "%PATH%&calc".into(),
            ],
        )?;
        assert_eq!(exe, PathBuf::from(r"C:\Windows\System32\cmd.exe"));
        assert!(batch.contains(r#" /d /s /c ""C:\Users\a b\npm\codex.cmd" exec -c "approval_policy=""never""" "%%PATH%%&calc"""#));

        assert!(
            encode_batch_command_line(
                None,
                Path::new(r"C:\npm\codex.cmd"),
                &["bad\ninjection".into()],
            )
            .is_err()
        );
        Ok(())
    }
}
