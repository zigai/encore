use std::collections::BTreeMap;
use std::env;
use std::fmt::Write as _;
use std::io::{self, IsTerminal};
use std::path::{Path, PathBuf};

use serde::Serialize;

use super::report::{
    BuildInfo, Check, CheckStatus, ConfigPath, ConfigStatus, Env, EnvSecrets, FixResult,
    InstallInfo, Paths, Report, Summary,
};
use crate::cli::JsonEncodeError;
use crate::term;
use crate::width::visible_width;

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
