use std::collections::HashSet;
use std::env;
#[cfg(unix)]
use std::ffi::CString;
use std::ffi::OsStr;
use std::fs;
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use super::report::{Check, CheckStatus, Fix};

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
            status: CheckStatus::Warn,
            message: format!("{} copies of {bin_name} found on PATH", found.len()),
            details,
            needs: None,
            fix: Some(Fix {
                manual: format!("Remove unused copies of {bin_name} from PATH"),
                automatic: false,
            }),
        };
    }

    return Check {
        id: "install.path".to_owned(),
        group: "Install".to_owned(),
        status: CheckStatus::Info,
        message: format!("{bin_name} not found on PATH"),
        details: Vec::new(),
        needs: None,
        fix: None,
    };
}

fn is_executable_file(path: &Path) -> bool {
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
