// Writing a config file: a lock for read-check-write, atomic replacement, permissions,
// and reading a value from standard input.

#[cfg(not(unix))]
use std::env;
#[cfg(unix)]
use std::ffi::CString;
use std::fs::{self, File};
#[cfg(not(unix))]
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{self, BufRead, IsTerminal, Read, Write};
#[cfg(unix)]
use std::mem;
#[cfg(unix)]
use std::os::fd::AsRawFd;
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use crate::files;

// Most symbolic links followed from one path, as in Linux path resolution.
const MAX_LINKS: usize = 40;

// The file that `path` names, following symbolic links.
pub(super) fn follow_links(path: &Path) -> io::Result<PathBuf> {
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
            Ok(_) => return Ok(current),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(current),
            Err(error) => return Err(error),
        }
    }
    return Err(io::Error::other("too many symbolic links"));
}

pub(super) fn directory(file: &Path) -> &Path {
    return match file.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
}

// Holds an exclusive lock on the folder of `file`, which creates no lock file, until
// the returned handle is dropped.
#[cfg(unix)]
pub(super) fn lock(file: &Path) -> io::Result<File> {
    let folder = File::open(directory(file))?;

    loop {
        // SAFETY: The descriptor is open for as long as `folder` lives, and `flock`
        // takes no pointer.
        if unsafe { libc::flock(folder.as_raw_fd(), libc::LOCK_EX) } == 0 {
            return Ok(folder);
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

// Windows cannot lock a folder, so a file named after it in the temporary folder is
// locked until the returned handle is dropped.
#[cfg(not(unix))]
pub(super) fn lock(file: &Path) -> io::Result<File> {
    let mut hasher = DefaultHasher::new();
    fs::canonicalize(directory(file))?.hash(&mut hasher);
    let path = env::temp_dir().join(format!("encore-{:016x}.lock", hasher.finish()));

    let lock = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)?;
    lock.lock()?;
    return Ok(lock);
}

// A rename would replace a file that its mode or owner protects.
fn check_writable(file: &Path) -> io::Result<()> {
    let metadata = fs::metadata(file)?;
    let denied = || return io::Error::from(io::ErrorKind::PermissionDenied);
    if metadata.permissions().readonly() {
        return Err(denied());
    }
    #[cfg(unix)]
    {
        let path = CString::new(file.as_os_str().as_bytes())?;
        // SAFETY: `path` is a NUL-terminated string that outlives the call.
        if unsafe { libc::access(path.as_ptr(), libc::W_OK) } != 0 {
            return Err(denied());
        }
    }
    return Ok(());
}

/// Returns `true` when others than the owner may read `file`.
pub(super) fn readable_by_others(file: &Path) -> bool {
    #[cfg(unix)]
    {
        return fs::metadata(file)
            .is_ok_and(|metadata| return metadata.permissions().mode() & 0o044 != 0);
    }
    #[cfg(not(unix))]
    {
        let _ = file;
        return false;
    }
}

// Replaces `file`, whose links are already followed, keeping its mode. A new file that
// is `private` is readable by its owner only.
pub(super) fn save(file: &Path, text: &str, private: bool) -> io::Result<()> {
    let exists = match fs::metadata(file) {
        Ok(_) => true,
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) => return Err(error),
    };
    if exists {
        check_writable(file)?;
        return files::atomic_write(file, text);
    }

    let mode = if private { 0o600 } else { 0o644 };
    return files::atomic_write_with_mode(file, text.as_bytes(), mode);
}

#[cfg(unix)]
struct EchoOff(libc::termios);

#[cfg(unix)]
impl EchoOff {
    fn new() -> io::Result<Self> {
        // SAFETY: A zeroed `termios` is a valid output buffer.
        let mut mode: libc::termios = unsafe { mem::zeroed() };
        // SAFETY: `mode` is writable for the duration of the call.
        if unsafe { libc::tcgetattr(libc::STDIN_FILENO, &raw mut mode) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let saved = Self(mode);
        mode.c_lflag &= !libc::ECHO;

        // SAFETY: `mode` was filled by `tcgetattr` and is only read.
        if unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &raw const mode) } != 0 {
            return Err(io::Error::last_os_error());
        }
        return Ok(saved);
    }
}

#[cfg(unix)]
impl Drop for EchoOff {
    fn drop(&mut self) {
        // SAFETY: The saved mode was filled by `tcgetattr` and is only read. A terminal
        // that is gone needs no mode.
        let _ = unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &raw const self.0) };
    }
}

fn prompted_line(prompt: &str, hidden: bool) -> io::Result<String> {
    #[cfg(unix)]
    let echo = hidden.then(EchoOff::new).transpose()?;
    #[cfg(not(unix))]
    if hidden {
        return Err(io::Error::other(
            "cannot hide typed input here; pipe the value instead",
        ));
    }

    let mut stderr = io::stderr();
    write!(stderr, "{prompt}")?;
    stderr.flush()?;

    let mut line = String::new();
    io::stdin().lock().read_line(&mut line)?;

    #[cfg(unix)]
    if echo.is_some() {
        // The newline that was typed did not show.
        writeln!(stderr)?;
    }
    return Ok(line);
}

/// Reads one value from standard input: a line typed at a terminal, hidden when
/// `hidden`, or all of a pipe. One final newline is not part of it. Returns `None`
/// when nothing was given.
pub(super) fn read_value(prompt: &str, hidden: bool) -> io::Result<Option<String>> {
    let terminal = io::stdin().is_terminal();
    let mut text = if terminal {
        prompted_line(prompt, hidden)?
    } else {
        let mut text = String::new();
        io::stdin().lock().read_to_string(&mut text)?;
        text
    };
    if text.is_empty() {
        return Ok(None);
    }
    if text.ends_with('\n') {
        text.pop();
        if text.ends_with('\r') {
            text.pop();
        }
    }
    return Ok((!terminal || !text.is_empty()).then_some(text));
}
