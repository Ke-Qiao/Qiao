//! Bounded regular-file reads and private directory helpers without Unix-only
//! callers leaking into portable crates.

use anyhow::{Result, ensure};
use std::{
    fs::{self, File, OpenOptions},
    io::Read,
    path::Path,
};

/// Read at most `max_bytes` from a regular file without hanging on FIFOs/named pipes
/// or traversing terminal symlinks where supported.
pub fn read_regular_bounded(path: &Path, max_bytes: usize) -> Result<Vec<u8>> {
    let file = open_regular_nonblocking(path)?;
    ensure!(
        file.metadata()?.is_file(),
        "expected a regular file at {}",
        path.display()
    );
    let mut bytes = Vec::new();
    file.take(max_bytes as u64 + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= max_bytes,
        "file {} exceeds {} bytes",
        path.display(),
        max_bytes
    );
    Ok(bytes)
}

#[cfg(unix)]
fn open_regular_nonblocking(path: &Path) -> Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    Ok(OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(path)?)
}

#[cfg(windows)]
fn open_regular_nonblocking(path: &Path) -> Result<File> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{FILE_TYPE_DISK, GetFileType};

    let sym = fs::symlink_metadata(path)?;
    ensure!(
        !sym.file_type().is_symlink() && sym.is_file(),
        "expected a non-symlink regular file at {}",
        path.display()
    );
    let file = OpenOptions::new().read(true).open(path)?;
    let kind = unsafe { GetFileType(file.as_raw_handle() as _) };
    ensure!(
        kind == FILE_TYPE_DISK,
        "refusing non-disk device handle at {}",
        path.display()
    );
    Ok(file)
}

pub fn create_private_dir_all(dir: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
        let meta = fs::symlink_metadata(dir)?;
        ensure!(
            meta.is_dir() && meta.permissions().mode() & 0o077 == 0,
            "directory must be owner-private: {}",
            dir.display()
        );
    }
    #[cfg(windows)]
    {
        fs::create_dir_all(dir)?;
        let meta = fs::symlink_metadata(dir)?;
        ensure!(
            meta.is_dir() && !meta.file_type().is_symlink(),
            "directory must be a non-symlink directory: {}",
            dir.display()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_read_accepts_regular_files_and_rejects_oversized_or_symlinked_targets() -> Result<()>
    {
        let tmp = tempfile::tempdir()?;
        let priv_dir = tmp.path().join("private");
        create_private_dir_all(&priv_dir)?;
        let path = priv_dir.join("catalog.json");
        fs::write(&path, b"{\"codex\":[\"m1\"]}")?;
        assert_eq!(read_regular_bounded(&path, 64)?, b"{\"codex\":[\"m1\"]}");
        assert!(read_regular_bounded(&path, 4).is_err());

        #[cfg(unix)]
        {
            let link = priv_dir.join("alias.json");
            std::os::unix::fs::symlink(&path, &link)?;
            assert!(read_regular_bounded(&link, 64).is_err());
        }
        Ok(())
    }
}
