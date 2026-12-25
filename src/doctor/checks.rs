use std::collections::HashSet;
use std::env;
#[cfg(unix)]
use std::ffi::CString;
use std::ffi::OsStr;
use std::fmt::Display;
use std::fs;
use std::io;
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
#[cfg(unix)]
use std::os::unix::fs::FileTypeExt;
#[cfg(unix)]
use std::os::unix::net::UnixStream;
use std::path::Path;
#[cfg(unix)]
use std::path::PathBuf;
#[cfg(unix)]
use std::sync::mpsc;
#[cfg(unix)]
use std::thread;
#[cfg(unix)]
use std::time::Duration;

use super::report::{Check, CheckStatus, ConfigStatus, Fix};
use super::runner::{Outcome, isolate};

#[cfg(unix)]
const CONNECT_TIMEOUT: Duration = Duration::from_millis(500);

/// Implements the `install.path` check against the current `PATH` environment variable.
///
/// Canonicalizes symlinks so links pointing to the same binary are counted once.
/// Reports `ok` for one copy, `info` when absent from `PATH`, and `warn` with one
/// detail line per copy in `PATH` order when multiple copies exist.
#[must_use]
pub fn check_path_copies(bin_name: &str) -> Check {
    let path_var = env::var_os("PATH");
    return check_path_copies_in(bin_name, path_var.as_deref());
}

/// Testable variant of [`check_path_copies`] taking an explicit `PATH` value.
#[must_use]
pub fn check_path_copies_in(bin_name: &str, path_var: Option<&OsStr>) -> Check {
    let mut seen_canonical = HashSet::new();
    let mut found = Vec::new();

    if let Some(raw_path) = path_var {
        for dir in env::split_paths(raw_path) {
            if dir.as_os_str().is_empty() {
                continue;
            }
            let candidate = dir.join(bin_name);
            if !is_executable_file(&candidate) {
                continue;
            }
            let canonical = fs::canonicalize(&candidate).unwrap_or_else(|_| {
                return candidate.clone();
            });

            if seen_canonical.insert(canonical) {
                found.push(candidate);
            }
        }
    }

    if let Some(only) = found.first() {
        if found.len() == 1 {
            return Check {
                id: "install.path".to_owned(),
                group: "Install".to_owned(),
                label: None,
                status: CheckStatus::Ok,
                message: format!("{}, no other copies on PATH", only.display()),
                details: Vec::new(),
                needs: None,
                fix: None,
            };
        }

        let details = found
            .iter()
            .map(|path| {
                return path.display().to_string();
            })
            .collect();

        return Check {
            id: "install.path".to_owned(),
            group: "Install".to_owned(),
            label: None,
            status: CheckStatus::Warn,
            message: format!("{} copies of {bin_name} found on PATH", found.len()),
            details,
            needs: None,
            fix: Some(Fix::manual(format!(
                "Remove unused copies of {bin_name} from PATH"
            ))),
        };
    }

    return Check {
        id: "install.path".to_owned(),
        group: "Install".to_owned(),
        label: None,
        status: CheckStatus::Info,
        message: format!("{bin_name} not found on PATH"),
        details: Vec::new(),
        needs: None,
        fix: None,
    };
}

pub(super) fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }

    #[cfg(unix)]
    {
        let Ok(c_path) = CString::new(path.as_os_str().as_bytes()) else {
            return false;
        };

        // SAFETY: `c_path` is a valid NUL-terminated C string and `libc::access` only reads it.
        return unsafe { libc::access(c_path.as_ptr(), libc::X_OK) == 0 };
    }

    #[cfg(not(unix))]
    {
        return true;
    }
}

/// Checks that `dir` is a writable directory or, while it does not exist, that its
/// nearest existing parent is. Only permissions are read; nothing is created or
/// written.
pub fn check_dir_writable(dir: &Path) -> Outcome {
    let shown = dir.display();
    let mut nearest = dir;
    let found = loop {
        match fs::metadata(nearest) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            found => break found,
        }
        nearest = match nearest.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent,
            _ => Path::new("."),
        };
    };
    let is_dir = match found {
        Ok(metadata) => metadata.is_dir(),
        Err(error) => {
            return Outcome::fail(format!("cannot access {shown}: {error}"))
                .fix(Fix::manual(format!("Check the permissions of {shown}")))
                .no_repair();
        }
    };

    let blocked = nearest.display();
    if !is_dir {
        return Outcome::fail(format!("{blocked} is not a directory"))
            .fix(Fix::manual(format!("Move or remove {blocked}")))
            .no_repair();
    }

    let writable = is_writable_dir(nearest);
    if nearest == dir {
        if writable {
            return Outcome::ok(format!("{shown} is writable"));
        }
        return Outcome::fail(format!("{shown} is not writable"))
            .fix(Fix::command(format!("chmod u+rwx {}", shell_quote(dir))));
    }

    if writable {
        return Outcome::info(format!(
            "{shown} does not exist yet (parent {blocked} is writable)"
        ));
    }
    return Outcome::fail(format!(
        "{shown} does not exist and parent {blocked} is not writable"
    ))
    .fix(Fix::command(format!(
        "chmod u+rwx {}",
        shell_quote(nearest)
    )));
}

#[cfg(unix)]
fn is_writable_dir(dir: &Path) -> bool {
    let Ok(c_path) = CString::new(dir.as_os_str().as_bytes()) else {
        return false;
    };
    let mode = libc::R_OK | libc::W_OK | libc::X_OK;

    // SAFETY: `c_path` is a valid NUL-terminated C string and `libc::access` only reads it.
    return unsafe { libc::access(c_path.as_ptr(), mode) == 0 };
}

#[cfg(not(unix))]
fn is_writable_dir(dir: &Path) -> bool {
    return fs::metadata(dir).is_ok_and(|metadata| return !metadata.permissions().readonly());
}

fn shell_quote(path: &Path) -> String {
    let text = path.display().to_string();
    let plain = !text.is_empty()
        && text
            .chars()
            .all(|ch| return ch.is_ascii_alphanumeric() || "/._-:+@".contains(ch));

    if plain {
        return text;
    }
    return format!("'{}'", text.replace('\'', r"'\''"));
}

/// Checks that a service is listening on the Unix socket at `path`.
///
/// It connects and disconnects without sending anything, and never removes a stale
/// socket file.
#[cfg(unix)]
pub fn check_socket(path: &Path) -> Outcome {
    let shown = path.display();
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Outcome::warn(format!("socket {shown} does not exist"))
                .fix(Fix::manual(format!("Start the service that owns {shown}")));
        }
        Err(error) => {
            return Outcome::fail(format!("cannot access socket {shown}: {error}"))
                .fix(Fix::manual(format!("Check the permissions of {shown}")))
                .no_repair();
        }
    };
    if !metadata.file_type().is_socket() {
        return Outcome::fail(format!("{shown} is not a socket"))
            .fix(Fix::manual(format!(
                "Move or remove {shown} and restart the service"
            )))
            .no_repair();
    }

    // Connecting blocks while the listener's backlog is full.
    let (sender, connected) = mpsc::channel();
    let target = PathBuf::from(path);
    thread::spawn(move || {
        // The receiver is gone only when the time limit already passed.
        drop(sender.send(UnixStream::connect(target).map(drop)));
    });

    let restart = Fix::manual(format!("Restart the service that owns {shown}"));

    return match connected.recv_timeout(CONNECT_TIMEOUT) {
        Ok(Ok(())) => Outcome::ok(format!("socket {shown} is listening")),
        Ok(Err(error)) => {
            Outcome::fail(format!("socket {shown} is not listening: {error}")).fix(restart)
        }
        Err(_) => Outcome::fail(format!("socket {shown} did not accept a connection")).fix(restart),
    };
}

/// Returns the state of the configuration file at `path`, for
/// [`ConfigPath::status`](super::ConfigPath::status). `parse` validates its text.
#[must_use]
pub fn config_status<E: Display>(
    path: &Path,
    parse: impl FnOnce(&str) -> Result<(), E>,
) -> ConfigStatus {
    return read_config(path, parse).0;
}

/// Checks that the configuration file at `path` can be read and that `parse` accepts
/// its text. A file that does not exist is `info`.
pub fn check_config_file<E: Display>(
    path: &Path,
    parse: impl FnOnce(&str) -> Result<(), E>,
) -> Outcome {
    let shown = path.display();
    let (status, problem) = read_config(path, parse);
    let mut lines = problem
        .lines()
        .filter(|line| return !line.trim().is_empty());
    let outcome = match status {
        ConfigStatus::Loaded => return Outcome::ok(format!("{shown} loaded")),
        ConfigStatus::NotFound | ConfigStatus::Skipped => {
            return Outcome::info(format!("{shown} not found"));
        }
        ConfigStatus::Unreadable => Outcome::fail(format!("{shown} cannot be read"))
            .fix(Fix::manual(format!("Make {shown} a readable file"))),
        ConfigStatus::Invalid => Outcome::fail(format!("{shown} is invalid"))
            .fix(Fix::manual(format!("Correct the errors in {shown}"))),
    };

    return lines.by_ref().fold(outcome, Outcome::detail);
}

fn read_config<E: Display>(
    path: &Path,
    parse: impl FnOnce(&str) -> Result<(), E>,
) -> (ConfigStatus, String) {
    // Reading a pipe or a device could block forever.
    match fs::metadata(path) {
        Ok(metadata) if !metadata.is_file() => {
            return (ConfigStatus::Unreadable, "not a regular file".to_owned());
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return (ConfigStatus::NotFound, String::new());
        }
        _ => {}
    }

    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) => return (ConfigStatus::Unreadable, error.to_string()),
    };
    let parsed = isolate(|| return parse(&text).map_err(|error| return error.to_string()));

    return match parsed {
        Ok(Ok(())) => (ConfigStatus::Loaded, String::new()),
        Ok(Err(problem)) => (ConfigStatus::Invalid, problem),
        Err(panic) => (ConfigStatus::Invalid, format!("parser panicked: {panic}")),
    };
}
