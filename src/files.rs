//! Atomic file replacement and input or output paths where `-` means a standard stream.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

/// Most symbolic links followed from one path, as in Linux path resolution.
const MAX_LINKS: usize = 40;

/// Opens `path` for reading, or standard input when `path` is `-`.
///
/// Write `./-` to open a file named `-`.
///
/// # Errors
///
/// Returns an [`io::Error`] when the file cannot be opened.
pub fn open_input(path: impl AsRef<Path>) -> io::Result<Box<dyn Read + Send>> {
    let path = path.as_ref();
    if path.as_os_str() == "-" {
        return Ok(Box::new(io::stdin()));
    }
    return Ok(Box::new(File::open(path)?));
}

/// Creates or truncates `path` for writing, or returns standard output when `path` is `-`.
///
/// Write `./-` to create a file named `-`. Use [`atomic_write`] to replace a file
/// without a moment where it is incomplete.
///
/// # Errors
///
/// Returns an [`io::Error`] when the file cannot be created.
pub fn create_output(path: impl AsRef<Path>) -> io::Result<Box<dyn Write + Send>> {
    let path = path.as_ref();
    if path.as_os_str() == "-" {
        return Ok(Box::new(io::stdout()));
    }
    return Ok(Box::new(File::create(path)?));
}

/// Replaces the content of `path` so that readers see the old or the new file, never a
/// partial one.
///
/// Writes a temporary file next to the target, syncs it and renames it over the target.
/// Missing parent directories are created. An existing file keeps its permissions, and
/// a new one gets `0644` as restricted by the umask. A symbolic link stays in place and
/// its target is replaced. Ownership, extended attributes and hard links of the old
/// file are not carried over.
///
/// # Errors
///
/// Returns an [`io::Error`] when the target is not a regular file or any step fails.
/// The old file is then unchanged, except when only syncing the directory after the
/// rename failed.
pub fn atomic_write(path: impl AsRef<Path>, contents: impl AsRef<[u8]>) -> io::Result<()> {
    return atomic_write_with_mode(path.as_ref(), contents.as_ref(), 0o644);
}

pub(crate) fn atomic_write_with_mode(
    path: &Path,
    contents: &[u8],
    new_mode: u32,
) -> io::Result<()> {
    let target = follow_links(path)?;
    let existing = match fs::metadata(&target) {
        Ok(metadata) if !metadata.is_file() => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{} is not a regular file", target.display()),
            ));
        }
        Ok(metadata) => Some(metadata.permissions()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => None,
        Err(err) => {
            return Err(err);
        }
    };

    let directory = match target.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    fs::create_dir_all(directory)?;

    let mut builder = tempfile::Builder::new();
    builder.prefix(".").suffix(".tmp");

    #[cfg(unix)]
    if existing.is_none() {
        use std::os::unix::fs::PermissionsExt;

        builder.permissions(fs::Permissions::from_mode(new_mode));
    }
    #[cfg(not(unix))]
    let _ = new_mode;

    // Removed on drop unless the rename succeeds.
    let mut file = builder.tempfile_in(directory)?;
    file.write_all(contents)?;

    if let Some(permissions) = existing {
        file.as_file().set_permissions(permissions)?;
    }

    file.as_file().sync_all()?;
    file.persist(&target).map_err(|err| return err.error)?;

    return sync_directory(directory);
}

fn follow_links(path: &Path) -> io::Result<PathBuf> {
    let mut current = path.to_path_buf();

    for _ in 0..MAX_LINKS {
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.is_symlink() => {
                let link = fs::read_link(&current)?;
                current = match current.parent() {
                    Some(parent) => parent.join(link),
                    None => link,
                };
            }
            Ok(_) => {
                return Ok(current);
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return Ok(current);
            }
            Err(err) => {
                return Err(err);
            }
        }
    }

    return Err(io::Error::other(format!(
        "too many symbolic links at {}",
        path.display()
    )));
}

#[cfg(unix)]
fn sync_directory(directory: &Path) -> io::Result<()> {
    return match File::open(directory)?.sync_all() {
        // Some file systems cannot sync a directory.
        Err(err) if err.raw_os_error() == Some(libc::EINVAL) => Ok(()),
        result => result,
    };
}

#[cfg(not(unix))]
fn sync_directory(_directory: &Path) -> io::Result<()> {
    return Ok(());
}
