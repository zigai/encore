//! Opening log files without following a symbolic link or blocking on a special file,
//! and telling files apart across renames.

use std::fs::{self, File, Metadata};
use std::io;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::str;

#[cfg(unix)]
use unix as platform;
#[cfg(not(unix))]
use windows as platform;

pub(super) use platform::{Directory, FileId, file_id};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Access {
    Read,
    Write,
}

// Opens a regular file; `None` when the file or its directory does not exist.
pub(super) fn open_regular(path: &Path, access: Access) -> io::Result<Option<File>> {
    let Some(directory) = Directory::containing(path)? else {
        return Ok(None);
    };
    return directory.open(path, access);
}

// Whether no name is left for the open `file`.
#[cfg(unix)]
pub(super) fn is_removed(file: &File) -> io::Result<bool> {
    return Ok(file.metadata()?.nlink() == 0);
}

// Windows does not tell, so a file that was not found is taken to be gone.
#[cfg(not(unix))]
pub(super) fn is_removed(_file: &File) -> io::Result<bool> {
    return Ok(true);
}

// What `path` names now, without following a link in the last component.
pub(super) fn path_id(path: &Path) -> io::Result<Option<FileId>> {
    return match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(Some(file_id(&metadata))),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    };
}

pub(super) fn parent_of(path: &Path) -> &Path {
    return match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
}

// The name of the backup `<path>.<number>`.
pub(super) fn backup(path: &Path, number: u32) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(format!(".{number}"));
    return PathBuf::from(name);
}

// The rotated backups `<path>.1` to `<path>.N` that exist, newest first, with their
// numbers.
pub(super) fn backups(path: &Path) -> io::Result<Vec<(u32, PathBuf)>> {
    let Some(name) = path.file_name() else {
        return Ok(Vec::new());
    };
    let mut prefix = name.as_encoded_bytes().to_vec();
    prefix.push(b'.');

    let entries = match fs::read_dir(parent_of(path)) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err),
    };

    let mut numbered = Vec::new();

    for entry in entries {
        let entry = entry?;
        let file_name = entry.file_name();
        let number = file_name
            .as_encoded_bytes()
            .strip_prefix(prefix.as_slice())
            .filter(|digits| {
                return digits.first().is_some_and(|&first| return first != b'0')
                    && digits.iter().all(u8::is_ascii_digit);
            })
            .and_then(|digits| return str::from_utf8(digits).ok()?.parse::<u32>().ok());
        if let Some(number) = number {
            numbered.push((number, path.with_file_name(&file_name)));
        }
    }

    numbered.sort_unstable();
    return Ok(numbered);
}

fn not_regular() -> io::Error {
    return io::Error::new(io::ErrorKind::InvalidInput, "not a regular file");
}

fn symlink_refused() -> io::Error {
    return io::Error::new(
        io::ErrorKind::InvalidInput,
        "refusing to follow a symbolic link",
    );
}

fn regular(file: File, metadata: &Metadata) -> io::Result<Option<File>> {
    if !metadata.is_file() {
        return Err(not_regular());
    }
    return Ok(Some(file));
}

#[cfg(unix)]
mod unix {
    use std::ffi::CString;
    use std::fs::{File, Metadata, OpenOptions};
    use std::io;
    use std::mem::MaybeUninit;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    use std::path::Path;

    use super::{Access, not_regular, parent_of, regular, symlink_refused};

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(in crate::logs) struct FileId(u64, u64);

    pub(in crate::logs) fn file_id(metadata: &Metadata) -> FileId {
        return FileId(metadata.dev(), metadata.ino());
    }

    // The directory of a log file, held open so that it cannot be swapped.
    pub(in crate::logs) struct Directory(File);

    impl Directory {
        pub(in crate::logs) fn containing(path: &Path) -> io::Result<Option<Self>> {
            let opened = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
                .open(parent_of(path));
            return match opened {
                Ok(file) => Ok(Some(Self(file))),
                Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
                Err(err) => Err(io::Error::new(
                    err.kind(),
                    format!("its directory is a symbolic link or cannot be opened: {err}"),
                )),
            };
        }

        pub(in crate::logs) fn open(
            &self,
            path: &Path,
            access: Access,
        ) -> io::Result<Option<File>> {
            let name = name_of(path)?;
            let mode = match access {
                Access::Read => libc::O_RDONLY,
                Access::Write => libc::O_WRONLY,
            };
            let flags = mode | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;

            // SAFETY: the directory descriptor is open and `name` is a terminated
            // string; without `O_CREAT` no mode argument is read.
            let fd = unsafe { libc::openat(self.0.as_raw_fd(), name.as_ptr(), flags) };
            if fd < 0 {
                let err = io::Error::last_os_error();
                return match err.raw_os_error() {
                    Some(libc::ENOENT) => Ok(None),
                    Some(libc::ELOOP) => Err(symlink_refused()),
                    Some(libc::EISDIR | libc::ENXIO) => Err(not_regular()),
                    _ => Err(err),
                };
            }

            // SAFETY: `openat` returned a new descriptor that nothing else owns.
            let file = unsafe { File::from_raw_fd(fd) };
            let metadata = file.metadata()?;
            return regular(file, &metadata);
        }

        // Checks that `path` is a regular non-symlink file; `false` when absent.
        pub(in crate::logs) fn check_regular(&self, path: &Path) -> io::Result<bool> {
            let name = name_of(path)?;
            let mut status = MaybeUninit::<libc::stat>::uninit();

            // SAFETY: the descriptor is open, `name` is terminated and `status` is
            // writable memory of the right type.
            let rc = unsafe {
                libc::fstatat(
                    self.0.as_raw_fd(),
                    name.as_ptr(),
                    status.as_mut_ptr(),
                    libc::AT_SYMLINK_NOFOLLOW,
                )
            };
            if rc != 0 {
                return missing(io::Error::last_os_error());
            }
            // SAFETY: `fstatat` succeeded, so it filled `status`.
            let kind = unsafe { status.assume_init() }.st_mode & libc::S_IFMT;
            if kind == libc::S_IFLNK {
                return Err(symlink_refused());
            }
            if kind != libc::S_IFREG {
                return Err(not_regular());
            }
            return Ok(true);
        }

        // Removes a regular file; `false` when there is none.
        pub(in crate::logs) fn remove(&self, path: &Path) -> io::Result<bool> {
            if !self.check_regular(path)? {
                return Ok(false);
            }
            let name = name_of(path)?;

            // SAFETY: the descriptor is open and `name` is terminated.
            let rc = unsafe { libc::unlinkat(self.0.as_raw_fd(), name.as_ptr(), 0) };
            if rc != 0 {
                return missing(io::Error::last_os_error());
            }
            return Ok(true);
        }
    }

    fn missing(err: io::Error) -> io::Result<bool> {
        if err.kind() == io::ErrorKind::NotFound {
            return Ok(false);
        }
        return Err(err);
    }

    fn name_of(path: &Path) -> io::Result<CString> {
        let name = path.file_name().ok_or_else(not_regular)?;
        return CString::new(name.as_bytes()).map_err(io::Error::other);
    }
}

#[cfg(not(unix))]
mod windows {
    use std::fs::{self, File, Metadata, OpenOptions};
    use std::io;
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::path::Path;

    use super::{Access, not_regular, regular, symlink_refused};

    // Opens a reparse point itself instead of its target.
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;

    // There is no stable file index in `std`; the creation time survives renames.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(in crate::logs) struct FileId(u64);

    pub(in crate::logs) fn file_id(metadata: &Metadata) -> FileId {
        return FileId(metadata.creation_time());
    }

    pub(in crate::logs) struct Directory;

    impl Directory {
        pub(in crate::logs) fn containing(_path: &Path) -> io::Result<Option<Self>> {
            return Ok(Some(Self));
        }

        pub(in crate::logs) fn open(
            &self,
            path: &Path,
            access: Access,
        ) -> io::Result<Option<File>> {
            let opened = OpenOptions::new()
                .read(access == Access::Read)
                .write(access == Access::Write)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
                .open(path);
            let file = match opened {
                Ok(file) => file,
                Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
                Err(err) => return Err(err),
            };
            let metadata = file.metadata()?;
            if metadata.is_symlink() {
                return Err(symlink_refused());
            }
            return regular(file, &metadata);
        }

        pub(in crate::logs) fn check_regular(&self, path: &Path) -> io::Result<bool> {
            let metadata = match fs::symlink_metadata(path) {
                Ok(metadata) => metadata,
                Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
                Err(err) => return Err(err),
            };
            if metadata.is_symlink() {
                return Err(symlink_refused());
            }
            if !metadata.is_file() {
                return Err(not_regular());
            }
            return Ok(true);
        }

        pub(in crate::logs) fn remove(&self, path: &Path) -> io::Result<bool> {
            if !self.check_regular(path)? {
                return Ok(false);
            }
            fs::remove_file(path)?;
            return Ok(true);
        }
    }
}
