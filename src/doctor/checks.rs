use std::collections::HashSet;
use std::env;
#[cfg(unix)]
use std::ffi::CString;
use std::ffi::{OsStr, OsString};
use std::fmt::Display;
use std::fs;
use std::io;
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
#[cfg(unix)]
use std::os::unix::fs::FileTypeExt;
#[cfg(unix)]
use std::os::unix::net::UnixStream;
use std::path::{Component, Path, PathBuf};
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

const DEFAULT_PATHEXT: &str = ".COM;.EXE;.BAT;.CMD";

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
    let pathext = current_pathext();
    return check_path_copies_with(bin_name, path_var, pathext.as_deref(), cfg!(windows));
}

fn check_path_copies_with(
    bin_name: &str,
    path_var: Option<&OsStr>,
    pathext: Option<&OsStr>,
    use_pathext: bool,
) -> Check {
    let mut seen_canonical = HashSet::new();
    let mut found = Vec::new();
    let names = executable_names(bin_name, pathext, use_pathext);

    if let Some(raw_path) = path_var {
        for dir in env::split_paths(raw_path) {
            if dir.as_os_str().is_empty() {
                continue;
            }
            for name in &names {
                let candidate = dir.join(name);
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

pub(super) fn current_pathext() -> Option<OsString> {
    if cfg!(windows) {
        return env::var_os("PATHEXT");
    }
    return None;
}

pub(super) fn is_explicit_path(name: &str, windows: bool) -> bool {
    if name.contains('/') {
        return true;
    }
    if !windows {
        return false;
    }
    if name.contains('\\') {
        return true;
    }
    let path = Path::new(name);
    if path.is_absolute() {
        return true;
    }
    return path
        .components()
        .any(|component| return matches!(component, Component::Prefix(_) | Component::RootDir));
}

pub(super) fn executable_names(
    name: &str,
    pathext: Option<&OsStr>,
    use_pathext: bool,
) -> Vec<String> {
    if !use_pathext {
        return vec![name.to_owned()];
    }

    let raw = pathext
        .and_then(OsStr::to_str)
        .filter(|value| return !value.trim().is_empty())
        .unwrap_or(DEFAULT_PATHEXT);

    let mut extensions = Vec::new();

    for entry in raw.split(';') {
        let trimmed = entry.trim();
        if trimmed.is_empty() {
            continue;
        }
        let normalized = if trimmed.starts_with('.') {
            trimmed.to_ascii_lowercase()
        } else {
            format!(".{}", trimmed.to_ascii_lowercase())
        };
        if !extensions.contains(&normalized) {
            extensions.push(normalized);
        }
    }

    if extensions.is_empty() {
        for fallback in DEFAULT_PATHEXT.split(';') {
            extensions.push(fallback.to_ascii_lowercase());
        }
    }

    let lower = name.to_ascii_lowercase();
    if extensions.iter().any(|ext| return lower.ends_with(ext)) {
        return vec![name.to_owned()];
    }

    return extensions
        .into_iter()
        .map(|ext| return format!("{name}{ext}"))
        .collect();
}

pub(super) fn find_executable(
    name: &str,
    path_var: Option<&OsStr>,
    pathext: Option<&OsStr>,
    windows: bool,
) -> Option<PathBuf> {
    if is_explicit_path(name, windows) {
        let direct = PathBuf::from(name);
        if is_executable_file(&direct) {
            return Some(direct);
        }
        if windows {
            for candidate_name in executable_names(name, pathext, true) {
                let candidate = PathBuf::from(candidate_name);

                if candidate != direct && is_executable_file(&candidate) {
                    return Some(candidate);
                }
            }
        }
        return None;
    }

    let raw_path = path_var?;
    let names = executable_names(name, pathext, windows);

    for dir in env::split_paths(raw_path) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        for candidate_name in &names {
            let candidate = dir.join(candidate_name);
            if is_executable_file(&candidate) {
                return Some(candidate);
            }
        }
    }
    return None;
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
        return Outcome::fail(format!("{shown} is not writable")).fix(writable_dir_fix(dir));
    }

    if writable {
        return Outcome::info(format!(
            "{shown} does not exist yet (parent {blocked} is writable)"
        ));
    }
    return Outcome::fail(format!(
        "{shown} does not exist and parent {blocked} is not writable"
    ))
    .fix(writable_dir_fix(nearest));
}

fn writable_dir_fix(path: &Path) -> Fix {
    #[cfg(unix)]
    {
        return Fix::command(format!("chmod u+rwx {}", shell_quote(path)));
    }
    #[cfg(not(unix))]
    {
        return Fix::manual(format!("Grant write permissions to {}", path.display()));
    }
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

#[cfg(unix)]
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

#[cfg(test)]
mod tests {
    use std::env;
    use std::ffi::OsStr;
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    use tempfile::TempDir;

    use super::{
        CheckStatus, check_path_copies_with, executable_names, find_executable, is_explicit_path,
    };

    fn write_exec(path: &Path) {
        fs::write(path, b"").expect("write dummy executable");
        #[cfg(unix)]
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod +x");
    }

    #[test]
    fn pathext_candidates_respect_order_and_existing_extensions() {
        let default_names = executable_names("meshvet", None, true);
        assert_eq!(
            default_names,
            ["meshvet.com", "meshvet.exe", "meshvet.bat", "meshvet.cmd"]
        );

        let custom = OsStr::new(".EXE;.CMD;.EXE; ;bat");
        assert_eq!(
            executable_names("git", Some(custom), true),
            ["git.exe", "git.cmd", "git.bat"]
        );
        assert_eq!(executable_names("git.EXE", Some(custom), true), ["git.EXE"]);
        assert_eq!(executable_names("git", Some(custom), false), ["git"]);
    }

    #[test]
    fn explicit_path_detection_handles_windows_separators() {
        assert!(is_explicit_path("/usr/bin/git", false));
        assert!(!is_explicit_path(r"C:\Tools\git.exe", false));
        assert!(is_explicit_path(r"C:\Tools\git.exe", true));
        assert!(is_explicit_path(r".\tool.cmd", true));
        assert!(!is_explicit_path("git", true));
    }

    #[test]
    fn pathext_lookup_finds_exe_and_detects_duplicates() {
        let tmp = TempDir::new().expect("tempdir");
        let dir_a = tmp.path().join("bin-a");
        let dir_b = tmp.path().join("bin-b");

        fs::create_dir_all(&dir_a).expect("mkdir a");

        fs::create_dir_all(&dir_b).expect("mkdir b");

        let exe_a = dir_a.join("mytool.exe");
        write_exec(&exe_a);

        let path_var = env::join_paths([&dir_a, &dir_b]).expect("join PATH");
        let pathext = OsStr::new(".COM;.EXE;.BAT;.CMD");

        let found = find_executable("mytool", Some(&path_var), Some(pathext), true);
        assert_eq!(found.as_deref(), Some(exe_a.as_path()));

        let single = check_path_copies_with("mytool", Some(&path_var), Some(pathext), true);
        assert_eq!(single.status, CheckStatus::Ok);
        assert!(single.message.contains("mytool.exe"));

        let cmd_b = dir_b.join("mytool.cmd");
        write_exec(&cmd_b);

        let dup = check_path_copies_with("mytool", Some(&path_var), Some(pathext), true);
        assert_eq!(dup.status, CheckStatus::Warn);
        assert_eq!(dup.details.len(), 2);

        // Explicit path without extension resolves via PATHEXT when Windows mode is active.
        let explicit_no_ext = dir_a.join("mytool");
        let found_explicit = find_executable(
            &explicit_no_ext.display().to_string(),
            None,
            Some(pathext),
            true,
        );
        assert_eq!(found_explicit.as_deref(), Some(exe_a.as_path()));
    }
}
