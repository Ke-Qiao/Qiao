use anyhow::{Context, Result, ensure};
use std::{
    ffi::OsStr,
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

/// Resolve one named desktop run. The MCP client chooses a name, never a database path.
pub(crate) fn run_paths(library: &Path, run: &str) -> Result<(PathBuf, PathBuf)> {
    ensure!(
        Path::new(run).file_name() == Some(OsStr::new(run))
            && !run.starts_with('.')
            && !run.chars().any(char::is_control),
        "expected one run directory name, for example backend-demo"
    );
    let library = library
        .canonicalize()
        .context("open configured coding library")?;
    let dir = library.join(run);
    let meta =
        fs::symlink_metadata(&dir).context("named run does not exist in the configured library")?;
    ensure!(
        meta.is_dir() && meta.mode() & 0o077 == 0,
        "expected a private run directory"
    );
    let db = dir.join("run.sqlite");
    let meta = fs::symlink_metadata(&db).context("named run has no run.sqlite")?;
    ensure!(
        meta.is_file() && meta.nlink() == 1 && meta.mode() & 0o077 == 0,
        "expected a private, unaliased run database"
    );
    let work = dir.join("worktrees");
    match fs::symlink_metadata(&work) {
        Ok(meta) => ensure!(meta.is_dir(), "worktrees must be a real directory"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
        Err(error) => return Err(error.into()),
    }
    Ok((db, work))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    #[test]
    fn resolves_only_one_existing_run_inside_the_configured_library() -> Result<()> {
        let library = tempfile::tempdir()?;
        let dir = library.path().join("backend-demo");
        fs::create_dir(&dir)?;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
        let db = dir.join("run.sqlite");
        fs::write(&db, [])?;
        fs::set_permissions(&db, fs::Permissions::from_mode(0o600))?;
        assert_eq!(
            run_paths(library.path(), "backend-demo")?.0,
            db.canonicalize()?
        );
        for invalid in [
            "",
            "..",
            "../backend-demo",
            "/tmp",
            "backend-demo/",
            "missing",
        ] {
            assert!(run_paths(library.path(), invalid).is_err(), "{invalid}");
        }
        symlink(&dir, library.path().join("alias"))?;
        assert!(run_paths(library.path(), "alias").is_err());
        symlink(library.path(), dir.join("worktrees"))?;
        assert!(run_paths(library.path(), "backend-demo").is_err());
        let renamed = library.path().join("后端 验收");
        fs::remove_file(dir.join("worktrees"))?;
        fs::rename(&dir, &renamed)?;
        assert_eq!(
            run_paths(library.path(), "后端 验收")?.0,
            renamed.canonicalize()?.join("run.sqlite")
        );
        Ok(())
    }
}
