//! Per-application config, data, cache, state, and runtime directories following the XDG
//! Base Directory Specification, with the origin of each path.
//!
//! Resolution only looks at environment values. No file or directory is read or created.

use std::env;
use std::ffi::OsStr;
use std::fmt;
use std::path::{Component, Path, PathBuf};

use thiserror::Error;

const XDG_CONFIG_HOME: &str = "XDG_CONFIG_HOME";
const XDG_DATA_HOME: &str = "XDG_DATA_HOME";
const XDG_CACHE_HOME: &str = "XDG_CACHE_HOME";
const XDG_STATE_HOME: &str = "XDG_STATE_HOME";
const XDG_RUNTIME_DIR: &str = "XDG_RUNTIME_DIR";
const APPDATA: &str = "APPDATA";
const LOCALAPPDATA: &str = "LOCALAPPDATA";

/// Platform whose default directory layout applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Platform {
    /// Linux, the BSDs, and other non-macOS Unix systems.
    Unix,
    /// macOS.
    MacOs,
    /// Windows.
    Windows,
}

impl Platform {
    /// Returns the platform this program was compiled for.
    #[must_use]
    pub const fn current() -> Self {
        if cfg!(windows) {
            return Self::Windows;
        }
        if cfg!(target_os = "macos") {
            return Self::MacOs;
        }
        return Self::Unix;
    }
}

/// Where the base of a resolved directory came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DirSource {
    /// The named environment variable.
    Env(&'static str),
    /// The platform default below the home directory.
    Default,
}

impl fmt::Display for DirSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        return match self {
            Self::Env(variable) => f.pad(variable),
            Self::Default => f.pad("default"),
        };
    }
}

/// A resolved application directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppDir {
    /// Directory belonging to the application. It may not exist.
    pub path: PathBuf,
    /// Origin of the base directory containing `path`.
    pub source: DirSource,
}

/// Errors returned when resolving application directories.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum DirsError {
    /// The application name is not a single path component.
    #[error("invalid application name {0:?}: it must be a single path component")]
    InvalidAppName(String),
    /// A default directory is needed but the home directory is unset, empty, or relative.
    #[error("home directory is not set to an absolute path")]
    HomeNotSet,
}

/// Base directories of one application, captured from the environment at construction.
///
/// An absolute `XDG_*` value takes precedence on every platform; empty and relative
/// values are ignored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dirs {
    app: String,
    platform: Platform,
    home: Option<PathBuf>,
    config_home: Option<PathBuf>,
    data_home: Option<PathBuf>,
    cache_home: Option<PathBuf>,
    state_home: Option<PathBuf>,
    runtime_dir: Option<PathBuf>,
    app_data: Option<PathBuf>,
    local_app_data: Option<PathBuf>,
}

impl Dirs {
    /// Captures the directories for `app` from the process environment.
    ///
    /// # Errors
    ///
    /// Returns [`DirsError::InvalidAppName`] when `app` is empty, `.`, `..`, or contains
    /// a path separator.
    pub fn new(app: &str) -> Result<Self, DirsError> {
        return Self::from_env(app, Platform::current(), |key| {
            return env::var_os(key);
        });
    }

    /// Captures the directories for `app` using an explicit platform and environment
    /// lookup closure.
    ///
    /// Whether a value is absolute follows the path rules of the compilation target,
    /// not of `platform`.
    ///
    /// # Errors
    ///
    /// Returns [`DirsError::InvalidAppName`] when `app` is empty, `.`, `..`, or contains
    /// a path separator.
    pub fn from_env<F, V>(app: &str, platform: Platform, mut get_env: F) -> Result<Self, DirsError>
    where
        F: FnMut(&str) -> Option<V>,
        V: AsRef<OsStr>,
    {
        let is_component = !app.contains(['/', '\\'])
            && matches!(
                Path::new(app).components().next(),
                Some(Component::Normal(_))
            );
        if !is_component {
            return Err(DirsError::InvalidAppName(app.to_owned()));
        }

        let mut absolute = |key: &str| {
            let path = PathBuf::from(get_env(key)?.as_ref());
            return path.is_absolute().then_some(path);
        };
        let windows = platform == Platform::Windows;

        return Ok(Self {
            app: app.to_owned(),
            platform,
            home: absolute(if windows { "USERPROFILE" } else { "HOME" }),
            config_home: absolute(XDG_CONFIG_HOME),
            data_home: absolute(XDG_DATA_HOME),
            cache_home: absolute(XDG_CACHE_HOME),
            state_home: absolute(XDG_STATE_HOME),
            runtime_dir: absolute(XDG_RUNTIME_DIR),
            app_data: windows.then(|| return absolute(APPDATA)).flatten(),
            local_app_data: windows.then(|| return absolute(LOCALAPPDATA)).flatten(),
        });
    }

    /// Resolves the configuration directory.
    ///
    /// Uses `XDG_CONFIG_HOME`, then `APPDATA` on Windows, then `~/.config`.
    ///
    /// # Errors
    ///
    /// Returns [`DirsError::HomeNotSet`] when the default is needed without an absolute
    /// home directory.
    pub fn config(&self) -> Result<AppDir, DirsError> {
        if let Some(dir) = self.in_env_base(self.config_home.as_deref(), XDG_CONFIG_HOME) {
            return Ok(dir);
        }
        if let Some(dir) = self.in_env_base(self.app_data.as_deref(), APPDATA) {
            return Ok(dir);
        }
        return self.in_home(&[".config"]);
    }

    /// Resolves the data directory.
    ///
    /// Uses `XDG_DATA_HOME`, then `LOCALAPPDATA` on Windows, then `~/.local/share`.
    ///
    /// # Errors
    ///
    /// Returns [`DirsError::HomeNotSet`] when the default is needed without an absolute
    /// home directory.
    pub fn data(&self) -> Result<AppDir, DirsError> {
        if let Some(dir) = self.in_env_base(self.data_home.as_deref(), XDG_DATA_HOME) {
            return Ok(dir);
        }
        if let Some(dir) = self.in_env_base(self.local_app_data.as_deref(), LOCALAPPDATA) {
            return Ok(dir);
        }
        return self.in_home(&[".local", "share"]);
    }

    /// Resolves the cache directory.
    ///
    /// Uses `XDG_CACHE_HOME`, then `Cache` below the application folder in
    /// `LOCALAPPDATA` on Windows, then `~/Library/Caches` on macOS and `~/.cache`
    /// elsewhere.
    ///
    /// # Errors
    ///
    /// Returns [`DirsError::HomeNotSet`] when the default is needed without an absolute
    /// home directory.
    pub fn cache(&self) -> Result<AppDir, DirsError> {
        if let Some(dir) = self.in_env_base(self.cache_home.as_deref(), XDG_CACHE_HOME) {
            return Ok(dir);
        }
        if let Some(mut dir) = self.in_env_base(self.local_app_data.as_deref(), LOCALAPPDATA) {
            dir.path.push("Cache");
            return Ok(dir);
        }
        if self.platform == Platform::MacOs {
            return self.in_home(&["Library", "Caches"]);
        }
        return self.in_home(&[".cache"]);
    }

    /// Resolves the state directory, meant for logs, history, and similar files.
    ///
    /// Uses `XDG_STATE_HOME`, then `State` below the application folder in
    /// `LOCALAPPDATA` on Windows, then `~/.local/state`.
    ///
    /// # Errors
    ///
    /// Returns [`DirsError::HomeNotSet`] when the default is needed without an absolute
    /// home directory.
    pub fn state(&self) -> Result<AppDir, DirsError> {
        if let Some(dir) = self.in_env_base(self.state_home.as_deref(), XDG_STATE_HOME) {
            return Ok(dir);
        }
        if let Some(mut dir) = self.in_env_base(self.local_app_data.as_deref(), LOCALAPPDATA) {
            dir.path.push("State");
            return Ok(dir);
        }
        return self.in_home(&[".local", "state"]);
    }

    /// Resolves the runtime directory from `XDG_RUNTIME_DIR`.
    ///
    /// Returns `None` when the variable is not an absolute path, as there is no default.
    #[must_use]
    pub fn runtime(&self) -> Option<AppDir> {
        return self.in_env_base(self.runtime_dir.as_deref(), XDG_RUNTIME_DIR);
    }

    fn in_env_base(&self, base: Option<&Path>, variable: &'static str) -> Option<AppDir> {
        return Some(AppDir {
            path: base?.join(&self.app),
            source: DirSource::Env(variable),
        });
    }

    fn in_home(&self, components: &[&str]) -> Result<AppDir, DirsError> {
        let mut path = self.home.clone().ok_or(DirsError::HomeNotSet)?;
        path.extend(components);
        path.push(&self.app);
        return Ok(AppDir {
            path,
            source: DirSource::Default,
        });
    }
}
