//! Full `doctor` diagnostic report model, PATH copy checker, and text/JSON renderers.

use std::collections::{BTreeMap, HashSet};
use std::env;
#[cfg(unix)]
use std::ffi::CString;
use std::ffi::OsStr;
use std::fmt::Write as _;
use std::fs;
use std::io::{self, IsTerminal};
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::cli::{EXIT_ERROR, EXIT_OK, JsonEncodeError};
use crate::table::visible_width;
use crate::term;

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
    fn as_label(self) -> &'static str {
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

    const fn ansi_code(self) -> &'static str {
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

/// Options controlling [`render_text`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderOptions {
    /// Emit 16-color ANSI escapes on status words only.
    pub color: bool,
    /// When `Some(cols)`, wraps messages, details, and fixes with hanging indents.
    /// When `None` (piped), lines stay unwrapped for `grep`.
    pub tty_width: Option<usize>,
    /// Home directory prefix abbreviated to `~`.
    pub home_dir: Option<PathBuf>,
    /// When `true`, displays only `warn` and `fail` check rows.
    pub quiet: bool,
}

impl Default for RenderOptions {
    fn default() -> Self {
        return Self {
            color: false,
            tty_width: None,
            home_dir: env::var_os("HOME").map(PathBuf::from),
            quiet: false,
        };
    }
}

impl RenderOptions {
    /// Detects terminal capability, color policy, width, and `$HOME` from the environment.
    #[must_use]
    pub fn detect() -> Self {
        let is_tty = io::stdout().is_terminal();
        let tty_width = if is_tty {
            Some(term::terminal_size().map_or(80, |(cols, _)| {
                return usize::from(cols);
            }))
        } else {
            None
        };
        return Self {
            color: term::color_enabled(is_tty),
            tty_width,
            home_dir: env::var_os("HOME").map(PathBuf::from),
            quiet: false,
        };
    }

    /// Creates plain, non-colored, unwrapped options suitable for pipes and tests.
    #[must_use]
    pub fn plain() -> Self {
        return Self::default();
    }

    /// Enables or disables 16-color status word styling.
    #[must_use]
    pub const fn color(mut self, color: bool) -> Self {
        self.color = color;
        return self;
    }

    /// Sets the TTY wrap width (`None` disables wrapping).
    #[must_use]
    pub const fn tty_width(mut self, width: Option<usize>) -> Self {
        self.tty_width = width;
        return self;
    }

    /// Sets the home directory abbreviated to `~`.
    #[must_use]
    pub fn home_dir(mut self, home: Option<PathBuf>) -> Self {
        self.home_dir = home;
        return self;
    }

    /// Enables or disables quiet mode (showing only `warn` and `fail` rows).
    #[must_use]
    pub const fn quiet(mut self, quiet: bool) -> Self {
        self.quiet = quiet;
        return self;
    }
}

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

/// Renders a [`Report`] in the human-readable `doctor` text layout.
#[must_use]
pub fn render_text(report: &Report, opts: &RenderOptions) -> String {
    let home = opts.home_dir.as_deref();
    let mut out = String::new();

    write_header(&mut out, report, home);
    write_groups(&mut out, report, opts, home);

    let summary = report.summary();
    let _ = writeln!(out);
    let _ = writeln!(out, "{}", report.verdict());
    let _ = writeln!(
        out,
        "{} ok, {} info, {} warn, {} fail, {} skip",
        summary.ok, summary.info, summary.warn, summary.fail, summary.skip
    );
    return out;
}

fn write_header(out: &mut String, report: &Report, home: Option<&Path>) {
    let build_meta = match (&report.build.commit, &report.build.date) {
        (Some(commit), Some(date)) => format!(" ({commit}, {date})"),
        (Some(commit), None) => format!(" ({commit})"),
        (None, Some(date)) => format!(" ({date})"),
        (None, None) => String::new(),
    };
    let _ = writeln!(
        out,
        "{} {}{} {}",
        report.name, report.version, build_meta, report.build.target
    );

    let exec_path = abbreviate_home(&report.install.executable, home);
    let exec_value = match &report.install.method {
        Some(method) => format!("{exec_path} ({method})"),
        None => exec_path,
    };
    write_header_field(out, "executable", &[exec_value]);

    if !report.paths.config.is_empty() {
        let values: Vec<String> = report
            .paths
            .config
            .iter()
            .map(|entry| {
                return format_config_entry(entry, home);
            })
            .collect();
        write_header_field(out, "config", &values);
    }

    if let Some(data) = &report.paths.data {
        write_header_field(out, "data", &[abbreviate_home(data, home)]);
    }

    if let Some(cache) = &report.paths.cache {
        write_header_field(out, "cache", &[abbreviate_home(cache, home)]);
    }

    if let Some(state) = &report.paths.state {
        write_header_field(out, "state", &[abbreviate_home(state, home)]);
    }

    if let Some(log) = &report.paths.log {
        write_header_field(out, "log", &[abbreviate_home(log, home)]);
    }

    if !report.env.is_empty() || !report.env_secrets.is_empty() {
        let mut env_lines = Vec::new();
        for (key, value) in &report.env {
            let value_display = abbreviate_home(value, home);
            env_lines.push(format!("{key}={value_display}"));
        }

        for secret in &report.env_secrets {
            env_lines.push(format!("{secret} (set)"));
        }

        write_header_field(out, "env", &env_lines);
    }
}

fn format_config_entry(entry: &ConfigPath, home: Option<&Path>) -> String {
    let path = abbreviate_home(&entry.path, home);
    let note = match (entry.status, &entry.source) {
        (ConfigStatus::Skipped, Some(source)) => format!("skipped ({source})"),
        (status, Some(source)) => format!("{}, via {source}", status.as_label()),
        (status, None) => status.as_label().to_owned(),
    };
    return format!("{path} ({note})");
}

fn write_header_field(out: &mut String, label: &str, values: &[String]) {
    let label_width = 10;
    let indent = " ".repeat(2 + label_width + 2);

    for (idx, value) in values.iter().enumerate() {
        if idx == 0 {
            let _ = writeln!(out, "  {label:<label_width$}  {value}");
        } else {
            let _ = writeln!(out, "{indent}{value}");
        }
    }
}

fn write_groups(out: &mut String, report: &Report, opts: &RenderOptions, home: Option<&Path>) {
    let visible_checks: Vec<&Check> = report
        .checks
        .iter()
        .filter(|check| {
            return !opts.quiet || matches!(check.status, CheckStatus::Warn | CheckStatus::Fail);
        })
        .collect();

    if visible_checks.is_empty() {
        return;
    }

    let name_width = visible_checks
        .iter()
        .map(|check| {
            return visible_width(short_check_name(check));
        })
        .max()
        .unwrap_or(0)
        .max(8);

    let mut group_order: Vec<&str> = Vec::new();
    for check in &visible_checks {
        if !group_order.contains(&check.group.as_str()) {
            group_order.push(check.group.as_str());
        }
    }

    let msg_col = 2 + 4 + 2 + name_width + 2;

    for group in group_order {
        let _ = writeln!(out);
        let _ = writeln!(out, "{group}");

        for check in &visible_checks {
            if check.group != group {
                continue;
            }
            write_check_row(out, report, check, name_width, msg_col, opts, home);
        }
    }
}

fn write_check_row(
    out: &mut String,
    report: &Report,
    check: &Check,
    name_width: usize,
    msg_col: usize,
    opts: &RenderOptions,
    home: Option<&Path>,
) {
    let word = check.status.as_word();
    let pad = " ".repeat(4usize.saturating_sub(word.len()));
    let styled_status = if opts.color {
        format!("{}{word}\x1b[0m{pad}", check.status.ansi_code())
    } else {
        format!("{word}{pad}")
    };

    let name = short_check_name(check);
    let name_pad = " ".repeat(name_width.saturating_sub(visible_width(name)));
    let prefix = format!("  {styled_status}  {name}{name_pad}  ");
    let message = abbreviate_home(&check.message, home);

    match opts.tty_width {
        Some(width) => {
            let wrapped = wrap_with_indent(&message, msg_col, width);
            let _ = writeln!(out, "{prefix}{wrapped}");
        }
        None => {
            let _ = writeln!(out, "{prefix}{message}");
        }
    }

    let detail_indent = " ".repeat(msg_col);
    for detail in &check.details {
        let detail_text = abbreviate_home(detail, home);
        match opts.tty_width {
            Some(width) => {
                let wrapped = wrap_with_indent(&detail_text, msg_col, width);
                let _ = writeln!(out, "{detail_indent}{wrapped}");
            }
            None => {
                let _ = writeln!(out, "{detail_indent}{detail_text}");
            }
        }
    }

    if let Some(fix) = &check.fix {
        let manual = abbreviate_home(&fix.manual, home);
        let fix_text = if fix.automatic && !manual.contains("--fix") {
            format!("{manual} (or: {} doctor --fix)", report.name)
        } else {
            manual
        };
        let fix_prefix = "        fix: ";
        match opts.tty_width {
            Some(width) => {
                let wrapped = wrap_with_indent(&fix_text, fix_prefix.len(), width);
                let _ = writeln!(out, "{fix_prefix}{wrapped}");
            }
            None => {
                let _ = writeln!(out, "{fix_prefix}{fix_text}");
            }
        }
    }
}

fn short_check_name(check: &Check) -> &str {
    let group_prefix = format!("{}.", check.group.to_ascii_lowercase());
    if let Some(rest) = check.id.strip_prefix(&group_prefix) {
        if !rest.is_empty() {
            return rest;
        }
    }
    return check.id.as_str();
}

fn wrap_with_indent(text: &str, hang_col: usize, max_width: usize) -> String {
    let available = max_width.saturating_sub(hang_col).max(20);
    let indent = " ".repeat(hang_col);
    let mut lines = Vec::new();

    for paragraph in text.split('\n') {
        let mut current = String::new();
        let mut current_len = 0;

        for word in paragraph.split_whitespace() {
            let word_len = visible_width(word);

            if current_len == 0 {
                current.push_str(word);
                current_len = word_len;
            } else if current_len + 1 + word_len <= available {
                current.push(' ');
                current.push_str(word);
                current_len += 1 + word_len;
            } else {
                lines.push(std::mem::take(&mut current));
                current.push_str(word);
                current_len = word_len;
            }
        }
        lines.push(current);
    }

    let mut result = String::new();

    for (idx, line) in lines.iter().enumerate() {
        if idx > 0 {
            result.push('\n');
            result.push_str(&indent);
        }
        result.push_str(line);
    }

    return result;
}

/// Abbreviates occurrences of `home` directory prefixes inside `text` to `~`.
#[must_use]
pub fn abbreviate_home(text: &str, home: Option<&Path>) -> String {
    let Some(home_path) = home else {
        return text.to_owned();
    };
    let Some(home_str) = home_path.to_str() else {
        return text.to_owned();
    };
    let home_trimmed = home_str.trim_end_matches('/');

    if home_trimmed.is_empty() || home_trimmed == "/" {
        return text.to_owned();
    }

    let mut result = String::with_capacity(text.len());
    let mut remaining = text;

    while let Some(pos) = remaining.find(home_trimmed) {
        let Some((before, from_match)) = remaining.split_at_checked(pos) else {
            break;
        };
        let Some(after) = from_match.strip_prefix(home_trimmed) else {
            break;
        };

        result.push_str(before);

        let prev_char = before.chars().next_back().or_else(|| {
            return result.chars().next_back();
        });
        let leading_ok = match prev_char {
            None => true,
            Some(ch) => matches!(
                ch,
                ' ' | '\t'
                    | '\n'
                    | '\r'
                    | '='
                    | ':'
                    | ';'
                    | ','
                    | '('
                    | '['
                    | '{'
                    | '<'
                    | '"'
                    | '\''
            ),
        };
        let trailing_ok = match after.chars().next() {
            None => true,
            Some(ch) => matches!(
                ch,
                '/' | '\\'
                    | ' '
                    | '\t'
                    | '\n'
                    | '\r'
                    | ':'
                    | ';'
                    | ','
                    | ')'
                    | ']'
                    | '}'
                    | '>'
                    | '"'
                    | '\''
            ),
        };

        if leading_ok && trailing_ok {
            result.push('~');
        } else {
            result.push_str(home_trimmed);
        }

        remaining = after;
    }

    result.push_str(remaining);
    return result;
}

#[derive(Serialize)]
struct ReportJson<'report> {
    version: &'report str,
    build: &'report BuildInfo,
    install: &'report InstallInfo,
    #[serde(skip_serializing_if = "Option::is_none")]
    paths: Option<&'report Paths>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    env: &'report Env,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    env_secrets: &'report EnvSecrets,
    checks: &'report [Check],
    #[serde(skip_serializing_if = "is_empty_slice")]
    fixes: &'report [FixResult],
    verdict: String,
    summary: Summary,
}

fn is_empty_slice<T>(slice: &[T]) -> bool {
    return slice.is_empty();
}

/// Renders a [`Report`] as 2-space indented JSON conforming to the `doctor` schema.
///
/// Omits absent optional fields (`paths` when empty, `env` when empty, `env_secrets`
/// when empty, `fixes` when empty, and optional check fields) while keeping zero counts
/// in `summary`.
///
/// # Errors
///
/// Returns [`JsonEncodeError`] if JSON serialization fails.
pub fn render_json(report: &Report) -> Result<String, JsonEncodeError> {
    let dto = ReportJson {
        version: &report.version,
        build: &report.build,
        install: &report.install,
        paths: (!report.paths.is_empty()).then_some(&report.paths),
        env: &report.env,
        env_secrets: &report.env_secrets,
        checks: &report.checks,
        fixes: &report.fixes,
        verdict: report.verdict(),
        summary: report.summary(),
    };
    let mut rendered = serde_json::to_string_pretty(&dto).map_err(JsonEncodeError::new)?;
    rendered.push('\n');
    return Ok(rendered);
}
