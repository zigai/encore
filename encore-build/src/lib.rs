//! Build script support that records a package's version, commit, date, and dirty state.
//!
//! Call [`emit`] from the `main` function of `build.rs`:
//!
//! ```no_run
//! encore_build::emit();
//! ```

use std::env;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::str;

/// Prints the Cargo directives that set `ENCORE_BUILD_VERSION`, `ENCORE_BUILD_COMMIT`,
/// `ENCORE_BUILD_DATE`, and `ENCORE_BUILD_DIRTY` for the package being built.
///
/// A non-empty environment variable of the same name overrides the detected value.
///
/// Git is consulted only when it tracks the package's `Cargo.toml`. The version is the
/// latest `v<number>` tag without its `v`, or else the package version. The date is the
/// commit date as `YYYY-MM-DD`, and `ENCORE_BUILD_DIRTY` is `true` or `false` for
/// tracked changes. Without a usable repository or commit, the commit, date, and dirty
/// variables stay unset.
pub fn emit() {
    let manifest_dir =
        env::var_os("CARGO_MANIFEST_DIR").map_or_else(|| return PathBuf::from("."), PathBuf::from);
    let lines = directives(&manifest_dir, |name| {
        return env::var_os(name);
    });

    for line in lines {
        println!("{line}");
    }
}

#[derive(Default)]
struct Detected {
    version: Option<String>,
    commit: Option<String>,
    date: Option<String>,
    dirty: Option<String>,
}

fn directives<F>(manifest_dir: &Path, get_env: F) -> Vec<String>
where
    F: Fn(&str) -> Option<OsString>,
{
    let tracked = git(manifest_dir, &["ls-files", "--error-unmatch", "Cargo.toml"]).is_some();
    let (detected, watched) = if tracked {
        (detect(manifest_dir), repository_paths(manifest_dir))
    } else {
        (Detected::default(), vec![manifest_dir.join("build.rs")])
    };

    let package_version = get_env("CARGO_PKG_VERSION").and_then(|value| {
        return value.into_string().ok();
    });
    let variables = [
        ("ENCORE_BUILD_VERSION", detected.version.or(package_version)),
        ("ENCORE_BUILD_COMMIT", detected.commit),
        ("ENCORE_BUILD_DATE", detected.date),
        ("ENCORE_BUILD_DIRTY", detected.dirty),
    ];

    let mut lines = Vec::new();

    for (name, detected_value) in variables {
        lines.push(format!("cargo::rerun-if-env-changed={name}"));

        let override_value = get_env(name)
            .and_then(|value| {
                return value.into_string().ok();
            })
            .filter(|value| return !value.is_empty() && is_single_line(value));
        if let Some(value) = override_value.or(detected_value) {
            if is_single_line(&value) {
                lines.push(format!("cargo::rustc-env={name}={value}"));
            }
        }
    }

    // Cargo reruns the script on every build while a listed path is missing.
    for path in watched {
        if let Some(text) = path.to_str() {
            if is_single_line(text) && path.exists() {
                lines.push(format!("cargo::rerun-if-changed={text}"));
            }
        }
    }

    return lines;
}

fn detect(manifest_dir: &Path) -> Detected {
    let version =
        git_line(manifest_dir, &["describe", "--tags", "--match", "v[0-9]*"]).map(|tag| {
            return tag.strip_prefix('v').map(str::to_owned).unwrap_or(tag);
        });
    let Some(commit) = git_line(manifest_dir, &["rev-parse", "--short", "HEAD"]) else {
        return Detected {
            version,
            ..Detected::default()
        };
    };
    let date = git_line(
        manifest_dir,
        &[
            "show",
            "--no-patch",
            "--no-show-signature",
            "--format=%cs",
            "HEAD",
        ],
    );
    // Without `--no-optional-locks`, `status` may rewrite the watched index.
    let dirty = git(
        manifest_dir,
        &[
            "--no-optional-locks",
            "status",
            "--porcelain",
            "--untracked-files=no",
        ],
    )
    .map(|changes| return (!changes.is_empty()).to_string());

    return Detected {
        version,
        commit: Some(commit),
        date,
        dirty,
    };
}

fn repository_paths(manifest_dir: &Path) -> Vec<PathBuf> {
    let mut paths = Vec::new();

    // `reftable` holds the refs of repositories that do not use the `refs` files.
    for name in ["HEAD", "index", "packed-refs", "refs", "reftable"] {
        if let Some(path) = git_line(manifest_dir, &["rev-parse", "--git-path", name]) {
            paths.push(manifest_dir.join(path));
        }
    }

    // `:/` lists the whole repository, relative to the package directory.
    if let Some(files) = git(manifest_dir, &["ls-files", "-z", "--", ":/"]) {
        for file in files.split(|byte| return *byte == 0) {
            if let Ok(file) = str::from_utf8(file) {
                if !file.is_empty() {
                    paths.push(manifest_dir.join(file));
                }
            }
        }
    }

    return paths;
}

fn git(directory: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let mut command = Command::new("git");
    command.args(args).current_dir(directory);

    // Git hooks export these, which would point Git away from the package's repository.
    for name in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_COMMON_DIR",
        "GIT_INDEX_FILE",
    ] {
        command.env_remove(name);
    }

    let output = command.output().ok()?;
    return output.status.success().then_some(output.stdout);
}

fn git_line(directory: &Path, args: &[&str]) -> Option<String> {
    let text = String::from_utf8(git(directory, args)?).ok()?;
    let line = text.trim_end_matches(['\r', '\n']);
    return (!line.is_empty()).then(|| return line.to_owned());
}

fn is_single_line(text: &str) -> bool {
    return !text.contains(['\r', '\n']);
}
