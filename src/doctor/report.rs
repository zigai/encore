use std::collections::BTreeMap;
use std::env::consts;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::cli::{EXIT_ERROR, EXIT_OK};
use crate::version::VersionInfo;
use crate::xdg::{AppDir, DirSource};

// The values of `FixResult::result`; a failed one has its reason after the prefix.
pub(super) const APPLIED: &str = "applied";
pub(super) const SKIPPED: &str = "skipped";
pub(super) const PLANNED: &str = "planned";
pub(super) const FAILED: &str = "failed: ";

/// Map of non-secret environment variables displayed in a [`Report`].
pub type Env = BTreeMap<String, String>;

/// List of set secret environment variable names redacted in a [`Report`].
pub type EnvSecrets = Vec<String>;

/// Build provenance shown in the `doctor` header.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildInfo {
    /// Short Git commit hash, when available.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// Build date (`YYYY-MM-DD`), when available.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub date: Option<String>,
    /// Whether the source tree had uncommitted changes.
    #[serde(default, skip_serializing_if = "is_false")]
    pub dirty: bool,
    /// Target OS and architecture (for example `linux/amd64`).
    pub target: String,
}

impl From<&VersionInfo> for BuildInfo {
    fn from(info: &VersionInfo) -> Self {
        let os = match consts::OS {
            "macos" => "darwin",
            os => os,
        };
        let arch = match consts::ARCH {
            "x86_64" => "amd64",
            "aarch64" => "arm64",
            "x86" => "386",
            arch => arch,
        };

        return Self {
            commit: info.commit.clone(),
            date: info.date.clone(),
            dirty: info.dirty,
            target: format!("{os}/{arch}"),
        };
    }
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde passes the field by reference"
)]
fn is_false(value: &bool) -> bool {
    return !*value;
}

/// Running executable metadata shown in the `doctor` header.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallInfo {
    /// Path to the running executable.
    pub executable: String,
    /// Detected installation method (`cargo`, `brew`, `pnpm`, system package), when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
}

/// Resolution status of a configuration file entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigStatus {
    /// Configuration file was found and loaded.
    Loaded,
    /// Configuration file does not exist at this location.
    NotFound,
    /// Configuration file exists but failed to parse or validate.
    Invalid,
    /// Configuration file could not be read due to permissions or I/O failure.
    Unreadable,
    /// Configuration loading was skipped (for example via `--no-config`).
    Skipped,
}

impl ConfigStatus {
    pub(super) fn as_label(self) -> &'static str {
        return match self {
            Self::Loaded => "loaded",
            Self::NotFound => "not found",
            Self::Invalid => "invalid",
            Self::Unreadable => "unreadable",
            Self::Skipped => "skipped",
        };
    }
}

/// One configuration file entry in precedence order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigPath {
    /// Display path of the configuration file.
    pub path: String,
    /// Resolution status for this run.
    pub status: ConfigStatus,
    /// Selecting flag or environment variable (for example `APP_CONFIG` or `--no-config`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

/// A directory the tool uses, and what selected it.
///
/// JSON output holds only the path; the source appears in text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "String", into = "String")]
pub struct DirPath {
    /// Display path of the directory.
    pub path: String,
    /// Selecting flag or environment variable, or `None` for the default.
    pub source: Option<String>,
}

impl DirPath {
    /// Sets the selecting flag or environment variable.
    #[must_use]
    pub fn source(mut self, source: impl Into<String>) -> Self {
        self.source = Some(source.into());
        return self;
    }
}

impl From<String> for DirPath {
    fn from(path: String) -> Self {
        return Self { path, source: None };
    }
}

impl From<&str> for DirPath {
    fn from(path: &str) -> Self {
        return Self::from(path.to_owned());
    }
}

impl From<&Path> for DirPath {
    fn from(path: &Path) -> Self {
        return Self::from(path.display().to_string());
    }
}

impl From<AppDir> for DirPath {
    fn from(dir: AppDir) -> Self {
        let source = match dir.source {
            DirSource::Env(variable) => Some(variable.to_owned()),
            DirSource::Default => None,
        };
        return Self {
            path: dir.path.display().to_string(),
            source,
        };
    }
}

impl From<DirPath> for String {
    fn from(dir: DirPath) -> Self {
        return dir.path;
    }
}

/// A further directory or file of the tool, shown under its own name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NamedPath {
    /// Header label.
    pub name: String,
    /// Display path.
    pub path: String,
    /// Selecting flag or environment variable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

impl NamedPath {
    /// Creates a named path.
    #[must_use]
    pub fn new(name: impl Into<String>, path: impl Into<DirPath>) -> Self {
        let dir = path.into();
        return Self {
            name: name.into(),
            path: dir.path,
            source: dir.source,
        };
    }
}

/// Applicable tool locations resolved for this run.
///
/// Unused directory fields stay `None` and are omitted from both text and JSON output.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Paths {
    /// Configuration files in precedence order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub config: Vec<ConfigPath>,
    /// Applicable XDG data directory.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<DirPath>,
    /// Applicable XDG cache directory.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache: Option<DirPath>,
    /// Applicable XDG state directory.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<DirPath>,
    /// Applicable log directory.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log: Option<DirPath>,
    /// Further named paths.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra: Vec<NamedPath>,
}

impl Paths {
    /// Returns `true` when no configuration or directory locations are populated.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        return self.config.is_empty()
            && self.data.is_none()
            && self.cache.is_none()
            && self.state.is_none()
            && self.log.is_none()
            && self.extra.is_empty();
    }
}

/// Outcome of an individual `doctor` check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    /// Check passed.
    Ok,
    /// Neutral observation from an applicable check.
    Info,
    /// Degraded or likely to break soon.
    Warn,
    /// Core path or configured feature does not work.
    Fail,
    /// Applicable check not run because of a prerequisite or flag such as `--offline`.
    Skip,
}

impl CheckStatus {
    /// Returns the plain lowercase status word.
    #[must_use]
    pub const fn as_word(self) -> &'static str {
        return match self {
            Self::Ok => "ok",
            Self::Info => "info",
            Self::Warn => "warn",
            Self::Fail => "fail",
            Self::Skip => "skip",
        };
    }

    pub(super) const fn ansi_code(self) -> &'static str {
        return match self {
            Self::Ok => "\x1b[32m",
            Self::Info => "\x1b[94m",
            Self::Warn => "\x1b[33m",
            Self::Fail => "\x1b[31m",
            Self::Skip => "\x1b[90m",
        };
    }
}

/// Remediation instructions for a `warn` or `fail` check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fix {
    /// Manual step, for when no command fixes the problem.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub manual: Option<String>,
    /// Exact command that fixes the problem. Text output prefers it to `manual`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// Whether `<app> doctor --fix` can apply this repair automatically.
    pub automatic: bool,
}

impl Fix {
    /// Creates a fix the user carries out by hand.
    #[must_use]
    pub fn manual(step: impl Into<String>) -> Self {
        return Self {
            manual: Some(step.into()),
            command: None,
            automatic: false,
        };
    }

    /// Creates a fix that is a command to run.
    #[must_use]
    pub fn command(command: impl Into<String>) -> Self {
        return Self {
            manual: None,
            command: Some(command.into()),
            automatic: false,
        };
    }
}

/// Record of an automatic repair executed under `doctor --fix`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FixResult {
    /// Dotted check identifier that was repaired.
    pub id: String,
    /// Description of the repair action attempted.
    pub action: String,
    /// `applied`, `skipped`, `planned` for a dry run, or `failed: <reason>`.
    pub result: String,
}

/// One diagnostic check row in a [`Report`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Check {
    /// Stable dotted identifier (`<group>.<name>`).
    pub id: String,
    /// Display group heading (for example `Install`, `Config`, `Cache`).
    pub group: String,
    /// Row name in the text report, instead of the shortened id.
    #[serde(skip)]
    pub label: Option<String>,
    /// Outcome status of the check.
    pub status: CheckStatus,
    /// Single-line summary message.
    pub message: String,
    /// Optional multi-finding detail lines aligned under `message`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub details: Vec<String>,
    /// Blocking check id when `status` is [`CheckStatus::Skip`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub needs: Option<String>,
    /// Remediation hint for `warn` and `fail` checks.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fix: Option<Fix>,
}

/// Aggregated status counts for a [`Report`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Summary {
    /// Count of `ok` checks.
    pub ok: usize,
    /// Count of `info` checks.
    pub info: usize,
    /// Count of `warn` checks.
    pub warn: usize,
    /// Count of `fail` checks.
    pub fail: usize,
    /// Count of `skip` checks.
    pub skip: usize,
}

/// Complete diagnostic report rendered identically to text and `--json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    /// CLI binary name.
    pub name: String,
    /// Application version string.
    pub version: String,
    /// Build provenance metadata.
    pub build: BuildInfo,
    /// Executable path and install method.
    pub install: InstallInfo,
    /// Applicable config and XDG directories.
    pub paths: Paths,
    /// Non-secret environment variables read by the tool.
    pub env: Env,
    /// Names of set secret environment variables (kept separate from `env`).
    pub env_secrets: EnvSecrets,
    /// Ordered list of applicable diagnostic checks.
    pub checks: Vec<Check>,
    /// Optional list of repairs executed under `--fix`.
    pub fixes: Vec<FixResult>,
    /// The command that text output names for applying the repairs.
    pub fix_command: String,
}

impl Report {
    /// Creates a new report with empty paths, environment, checks, and fixes.
    #[must_use]
    pub fn new(
        name: impl Into<String>,
        version: impl Into<String>,
        build: BuildInfo,
        install: InstallInfo,
    ) -> Self {
        let name = name.into();
        let fix_command = format!("{name} doctor --fix");

        return Self {
            name,
            version: version.into(),
            build,
            install,
            paths: Paths::default(),
            env: Env::new(),
            env_secrets: EnvSecrets::new(),
            checks: Vec::new(),
            fixes: Vec::new(),
            fix_command,
        };
    }

    /// Records a non-secret environment variable value.
    ///
    /// The value of a name already recorded as secret is dropped.
    pub fn set_env(&mut self, key: impl Into<String>, value: impl Into<String>) {
        let key = key.into();

        if !self.env_secrets.contains(&key) {
            self.env.insert(key, value.into());
        }
    }

    /// Records a set secret environment variable name without storing its value.
    pub fn set_env_secret(&mut self, key: impl Into<String>) {
        let key = key.into();
        self.env.remove(&key);

        if !self.env_secrets.contains(&key) {
            self.env_secrets.push(key);
            self.env_secrets.sort();
        }
    }

    /// Appends a diagnostic check to the report.
    pub fn add_check(&mut self, check: Check) {
        self.checks.push(check);
    }

    /// Computes summary counts across all checks in the report.
    #[must_use]
    pub fn summary(&self) -> Summary {
        let mut summary = Summary::default();
        for check in &self.checks {
            match check.status {
                CheckStatus::Ok => summary.ok += 1,
                CheckStatus::Info => summary.info += 1,
                CheckStatus::Warn => summary.warn += 1,
                CheckStatus::Fail => summary.fail += 1,
                CheckStatus::Skip => summary.skip += 1,
            }
        }
        return summary;
    }

    /// Computes the human-readable closing verdict sentence.
    #[must_use]
    pub fn verdict(&self) -> String {
        let s = self.summary();
        return match (s.fail, s.warn) {
            (0, 0) => "No problems found.".to_owned(),
            (0, 1) => "No failures; 1 warning.".to_owned(),
            (0, w) => format!("No failures; {w} warnings."),
            (1, 0) => "1 failure needs attention.".to_owned(),
            (f, 0) => format!("{f} failures need attention."),
            (1, 1) => "1 failure and 1 warning need attention.".to_owned(),
            (1, w) => format!("1 failure and {w} warnings need attention."),
            (f, 1) => format!("{f} failures and 1 warning need attention."),
            (f, w) => format!("{f} failures and {w} warnings need attention."),
        };
    }

    /// Returns `1` when at least one check or repair failed, or `0` otherwise.
    #[must_use]
    pub fn exit_code(&self) -> i32 {
        let repair_failed = self
            .fixes
            .iter()
            .any(|fix| return fix.result.starts_with(FAILED));
        if self.summary().fail > 0 || repair_failed {
            return EXIT_ERROR;
        }
        return EXIT_OK;
    }

    /// Counts `warn` and `fail` checks that carry an automatic repair.
    #[must_use]
    pub fn automatic_fix_count(&self) -> usize {
        return self
            .checks
            .iter()
            .filter(|check| {
                return matches!(check.status, CheckStatus::Warn | CheckStatus::Fail)
                    && check.fix.as_ref().is_some_and(|fix| {
                        return fix.automatic;
                    });
            })
            .count();
    }
}
