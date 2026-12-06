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

/// Append a /dev/fd argument for a checked input file. A subsequent rename or
/// symlink replacement cannot redirect the child to another file.
#[cfg(target_os = "macos")]
pub fn add_regular_file_argument(
    command: &mut std::process::Command,
    path: &Path,
    max_bytes: u64,
) -> Result<()> {
    use std::os::{fd::AsRawFd, unix::process::CommandExt};
    let file = open_regular_nonblocking(path)?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file(),
        "expected a regular file at {}",
        path.display()
    );
    ensure!(
        metadata.len() <= max_bytes,
        "input file exceeds {max_bytes} bytes"
    );
    // A host may start with a standard descriptor closed. File::try_clone
    // duplicates above the standard descriptors before Command sets up stdio.
    let file = if file.as_raw_fd() <= 2 {
        file.try_clone()?
    } else {
        file
    };
    command.arg(format!("/dev/fd/{}", file.as_raw_fd()));
    // SAFETY: the closure owns the open file through spawn. After fork it only
    // reads descriptor flags and clears close-on-exec for this one descriptor.
    unsafe {
        command.pre_exec(move || {
            let fd = file.as_raw_fd();
            let flags = libc::fcntl(fd, libc::F_GETFD);
            if flags < 0 || libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    Ok(())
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

    #[cfg(target_os = "macos")]
    #[test]
    fn inherited_file_argument_retains_the_checked_file() -> Result<()> {
        use std::{
            os::unix::fs::symlink,
            process::{Command, Stdio},
        };
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("info");
        let replacement = tmp.path().join("replacement");
        fs::write(&path, b"checked")?;
        fs::write(&replacement, b"other")?;
        let mut cmd = Command::new("/bin/cat");
        cmd.stdin(Stdio::null()).stderr(Stdio::null());
        assert!(add_regular_file_argument(&mut cmd, &path, 3).is_err());
        add_regular_file_argument(&mut cmd, &path, 7)?;
        fs::remove_file(&path)?;
        symlink(replacement, &path)?;
        assert!(add_regular_file_argument(&mut cmd, &path, 7).is_err());
        let output = cmd.output()?;
        assert!(output.status.success());
        assert_eq!(output.stdout, b"checked");
        Ok(())
    }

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
