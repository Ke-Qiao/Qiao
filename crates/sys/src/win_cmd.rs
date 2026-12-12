//! Deterministic Windows command-line quoting for native `.exe` (MSVCRT `CommandLineToArgvW`)
//! and `.cmd` / `.bat` wrappers (`cmd.exe /d /s /c`, hardened against CVE-2024-24576).
//! Compiled on all platforms so escaping invariants are unit-tested everywhere.

use anyhow::{Result, bail, ensure};
use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
};

const WINDOWS_EXEC_EXTS: &[&str] = &[".exe", ".cmd", ".bat", ".com"];

pub fn is_batch_script(program: &Path) -> bool {
    program
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"))
}

fn has_windows_exec_extension(path: &Path) -> bool {
    path.extension().and_then(OsStr::to_str).is_some_and(|ext| {
        ["exe", "cmd", "bat", "com"]
            .iter()
            .any(|allowed| ext.eq_ignore_ascii_case(allowed))
    })
}

fn parse_pathext(raw: Option<&OsStr>) -> Vec<String> {
    let default_exts = || {
        WINDOWS_EXEC_EXTS
            .iter()
            .map(|&ext| ext.to_owned())
            .collect::<Vec<_>>()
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
        if WINDOWS_EXEC_EXTS.contains(&normalized.as_str()) && !parsed.contains(&normalized) {
            parsed.push(normalized);
        }
    }
    if parsed.is_empty() {
        default_exts()
    } else {
        parsed
    }
}

fn has_path_separator_or_drive(program: &str) -> bool {
    let bytes = program.as_bytes();
    program.contains('/')
        || program.contains('\\')
        || (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
}

fn is_windows_absolute(program: &str) -> bool {
    let bytes = program.as_bytes();
    (bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/'))
        || program.starts_with(r"\\")
        || program.starts_with("//")
}

fn append_extension(path: &Path, ext: &str) -> PathBuf {
    let mut s = path.as_os_str().to_os_string();
    s.push(ext);
    PathBuf::from(s)
}

fn is_regular_file(path: &Path) -> bool {
    path.metadata().is_ok_and(|m| m.is_file())
}

/// Resolve a Windows program name or path using the child process's `PATH` and `PATHEXT`
/// (defaulting to `.exe;.cmd;.bat;.com`) before passing an explicit `lpApplicationName`
/// to `CreateProcessW`.
///
/// - If `program` contains a path separator or drive prefix, resolves relative paths against
///   `cwd` and checks exact executable extensions, `PATHEXT` suffixes, and finally the exact file.
/// - If `program` is a bare command name, searches only absolute directories listed in `PATH`
///   (never implicitly searching `cwd`) using `PATHEXT` order, avoiding extensionless POSIX shims.
pub fn resolve_windows_executable(
    program: &Path,
    cwd: &Path,
    path_env: Option<&OsStr>,
    pathext_env: Option<&OsStr>,
) -> Result<PathBuf> {
    let prog_str = program
        .to_str()
        .ok_or_else(|| anyhow::anyhow!("non-UTF8 Windows executable path"))?;
    ensure!(
        !prog_str.trim().is_empty() && !prog_str.contains('\0'),
        "invalid Windows executable path"
    );
    let exts = parse_pathext(pathext_env);

    if has_path_separator_or_drive(prog_str) {
        let base = if program.is_absolute() || is_windows_absolute(prog_str) {
            program.to_path_buf()
        } else {
            cwd.join(program)
        };
        if has_windows_exec_extension(&base) && is_regular_file(&base) {
            return Ok(base);
        }
        for ext in &exts {
            let candidate = append_extension(&base, ext);
            if is_regular_file(&candidate) {
                return Ok(candidate);
            }
        }
        if is_regular_file(&base) {
            return Ok(base);
        }
        bail!("Windows executable not found: {}", program.display());
    }

    let path_str = path_env.and_then(OsStr::to_str).unwrap_or("");
    for raw_entry in path_str.split(';') {
        let trimmed = raw_entry.trim();
        let dir_str = trimmed
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .unwrap_or(trimmed);
        if dir_str.is_empty() {
            continue;
        }
        let dir = Path::new(dir_str);
        if !dir.is_absolute() {
            continue;
        }
        let joined = dir.join(program);
        if has_windows_exec_extension(&joined) {
            if is_regular_file(&joined) {
                return Ok(joined);
            }
            continue;
        }
        for ext in &exts {
            let candidate = append_extension(&joined, ext);
            if is_regular_file(&candidate) {
                return Ok(candidate);
            }
        }
    }

    bail!("Windows executable not found in PATH: {prog_str}")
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

    #[test]
    fn resolve_windows_executable_handles_path_pathext_batch_relative_and_missing() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let cwd = tmp.path().join("workspace");
        let bin1 = tmp.path().join("bin1");
        let bin2 = tmp.path().join("bin two");
        let scripts = cwd.join("scripts");
        std::fs::create_dir_all(&scripts)?;
        std::fs::create_dir_all(&bin1)?;
        std::fs::create_dir_all(&bin2)?;

        // Seed files across PATH and cwd.
        let cargo_exe = bin1.join("cargo.exe");
        let npm_shim = bin1.join("npm");
        let npm_cmd = bin1.join("npm.cmd");
        let npm_vbs = bin1.join("npm.vbs");
        let py_exe = bin2.join("python3.12.exe");
        let dual_exe = bin1.join("dual.exe");
        let dual_cmd = bin1.join("dual.cmd");
        let rel_shim = scripts.join("check");
        let rel_cmd = scripts.join("check.cmd");
        let rel_bat = scripts.join("alt.bat");
        let rogue_cwd_exe = cwd.join("rogue.exe");

        for f in [
            &cargo_exe,
            &npm_shim,
            &npm_cmd,
            &npm_vbs,
            &py_exe,
            &dual_exe,
            &dual_cmd,
            &rel_shim,
            &rel_cmd,
            &rel_bat,
            &rogue_cwd_exe,
        ] {
            std::fs::write(f, b"stub")?;
        }

        // Include quoted PATH entry and relative "." entry (which must be skipped).
        let path_val = format!(".;{};\"{}\"", bin1.display(), bin2.display());
        let path_os = OsStr::new(&path_val);

        // 1. Bare command resolves .exe from PATH with default PATHEXT.
        let resolved_cargo = resolve_windows_executable(Path::new("cargo"), &cwd, Some(path_os), None)?;
        assert_eq!(resolved_cargo, cargo_exe);
        assert!(!is_batch_script(&resolved_cargo));

        // 2. Explicit extension bare command resolves directly.
        assert_eq!(
            resolve_windows_executable(Path::new("cargo.exe"), &cwd, Some(path_os), None)?,
            cargo_exe
        );
        assert_eq!(
            resolve_windows_executable(Path::new("npm.cmd"), &cwd, Some(path_os), None)?,
            npm_cmd
        );

        // 3. Bare command skips extensionless POSIX shim and non-executable .vbs, resolving .cmd.
        let resolved_npm = resolve_windows_executable(
            Path::new("npm"),
            &cwd,
            Some(path_os),
            Some(OsStr::new(".VBS;.JS;.EXE;.CMD;.BAT")),
        )?;
        assert_eq!(resolved_npm, npm_cmd);
        assert!(is_batch_script(&resolved_npm));

        // 4. Dotted command name appends .exe without stripping ".12", and handles quoted PATH dirs.
        assert_eq!(
            resolve_windows_executable(Path::new("python3.12"), &cwd, Some(path_os), None)?,
            py_exe
        );

        // 5. Custom PATHEXT order (.CMD before .EXE) is respected.
        assert_eq!(
            resolve_windows_executable(
                Path::new("dual"),
                &cwd,
                Some(path_os),
                Some(OsStr::new(".CMD;.EXE")),
            )?,
            dual_cmd
        );
        assert_eq!(
            resolve_windows_executable(
                Path::new("dual"),
                &cwd,
                Some(path_os),
                Some(OsStr::new(".EXE;.CMD")),
            )?,
            dual_exe
        );

        // 6. Relative path resolves against cwd and prefers PATHEXT (.cmd) over extensionless shim.
        let resolved_rel = resolve_windows_executable(
            Path::new("scripts/check"),
            &cwd,
            Some(path_os),
            None,
        )?;
        assert_eq!(resolved_rel, rel_cmd);
        assert!(is_batch_script(&resolved_rel));
        assert_eq!(
            resolve_windows_executable(Path::new("scripts/alt.bat"), &cwd, Some(path_os), None)?,
            rel_bat
        );

        // 7. Absolute path without extension resolves with PATHEXT.
        let abs_no_ext = bin1.join("cargo");
        assert_eq!(
            resolve_windows_executable(&abs_no_ext, &cwd, Some(path_os), None)?,
            cargo_exe
        );

        // 8. Bare command never implicitly searches cwd (anti-hijacking).
        assert!(resolve_windows_executable(Path::new("rogue"), &cwd, Some(path_os), None).is_err());

        // 9. Missing command returns clear error.
        let err = resolve_windows_executable(Path::new("does-not-exist"), &cwd, Some(path_os), None)
            .unwrap_err();
        assert!(err.to_string().contains("not found in PATH"));
        let rel_err = resolve_windows_executable(
            Path::new("scripts/missing"),
            &cwd,
            Some(path_os),
            None,
        )
        .unwrap_err();
        assert!(rel_err.to_string().contains("not found"));

        Ok(())
    }
}
