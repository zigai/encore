use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::cli::{EXIT_ERROR, EXIT_OK};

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
    /// Target OS and architecture (for example `linux/amd64`).
    pub target: String,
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
    pub data: Option<String>,
    /// Applicable XDG cache directory.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache: Option<String>,
    /// Applicable XDG state directory.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    /// Applicable log directory.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log: Option<String>,
}

impl Paths {
    /// Returns `true` when no configuration or directory locations are populated.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        return self.config.is_empty()
            && self.data.is_none()
            && self.cache.is_none()
            && self.state.is_none()
            && self.log.is_none();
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
    /// Exact command or manual step to fix the problem.
    pub manual: String,
    /// Whether `<app> doctor --fix` can apply this repair automatically.
    pub automatic: bool,
}

/// Record of an automatic repair executed under `doctor --fix`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FixResult {
    /// Dotted check identifier that was repaired.
    pub id: String,
    /// Description of the repair action attempted.
    pub action: String,
    /// Result of the repair attempt (for example `applied` or an error summary).
    pub result: String,
}

/// One diagnostic check row in a [`Report`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Check {
    /// Stable dotted identifier (`<group>.<name>`).
    pub id: String,
    /// Display group heading (for example `Install`, `Config`, `Cache`).
    pub group: String,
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
        return Self {
            name: name.into(),
            version: version.into(),
            build,
            install,
            paths: Paths::default(),
            env: Env::new(),
            env_secrets: EnvSecrets::new(),
            checks: Vec::new(),
            fixes: Vec::new(),
        };
    }

    /// Records a non-secret environment variable value.
    pub fn set_env(&mut self, key: impl Into<String>, value: impl Into<String>) {
        let key = key.into();
        self.env_secrets.retain(|existing| {
            return existing != &key;
        });
        self.env.insert(key, value.into());
    }

    /// Records a set secret environment variable name without storing its value.
    pub fn set_env_secret(&mut self, key: impl Into<String>) {
        let key = key.into();
        self.env.remove(&key);

        if !self.env_secrets.contains(&key) {
            self.env_secrets.push(key);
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

    /// Returns `1` when at least one check failed, or `0` otherwise.
    #[must_use]
    pub fn exit_code(&self) -> i32 {
        if self.summary().fail > 0 {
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
