#![expect(
    clippy::let_underscore_must_use,
    reason = "writing to a String cannot fail"
)]

use std::collections::BTreeMap;
use std::env;
use std::fmt::Write as _;
use std::io::{self, IsTerminal};
use std::mem;
use std::path::{Path, PathBuf};

use serde::Serialize;

use super::report::{
    BuildInfo, Check, CheckStatus, ConfigPath, ConfigStatus, DirPath, Env, EnvSecrets, Fix,
    FixResult, InstallInfo, Paths, Report, Summary,
};
use crate::cli::JsonEncodeError;
use crate::table::clean_cell;
use crate::term;
use crate::width::visible_width;

/// Options controlling [`render_text`] and [`render_json`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderOptions {
    /// Emit 16-color ANSI escapes on status words only.
    pub color: bool,
    /// When `Some(cols)`, wraps messages, details, and fixes with hanging indents.
    /// When `None` (piped), lines stay unwrapped for `grep`.
    pub tty_width: Option<usize>,
    /// Home directory prefix abbreviated to `~`.
    pub home_dir: Option<PathBuf>,
    /// When `true`, text output leaves out `ok` and `info` rows.
    pub quiet: bool,
}

impl Default for RenderOptions {
    fn default() -> Self {
        return Self {
            color: false,
            tty_width: None,
            home_dir: home_from_env(),
            quiet: false,
        };
    }
}

impl RenderOptions {
    /// Detects terminal capability, color policy, width, and the home directory from the
    /// environment.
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
            home_dir: home_from_env(),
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

    /// Enables or disables quiet mode (leaving out `ok` and `info` rows).
    #[must_use]
    pub const fn quiet(mut self, quiet: bool) -> Self {
        self.quiet = quiet;
        return self;
    }
}

// `HOME`, or `USERPROFILE` on Windows.
fn home_from_env() -> Option<PathBuf> {
    let variable = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    return env::var_os(variable).map(PathBuf::from);
}

/// Renders a [`Report`] in the human-readable `doctor` text layout.
///
/// Untrusted text is escaped like table cells.
#[must_use]
pub fn render_text(report: &Report, opts: &RenderOptions) -> String {
    let report = &abbreviated(report, opts.home_dir.as_deref());
    let mut out = String::new();

    write_header(&mut out, report);
    write_groups(&mut out, report, opts);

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

// The single place that shortens home paths, so text and JSON cannot differ.
fn abbreviated(report: &Report, home: Option<&Path>) -> Report {
    let mut report = report.clone();
    let short = |text: &mut String| *text = abbreviate_home(text, home);

    short(&mut report.install.executable);

    for entry in &mut report.paths.config {
        short(&mut entry.path);
    }

    let paths = &mut report.paths;
    for dir in [
        &mut paths.data,
        &mut paths.cache,
        &mut paths.state,
        &mut paths.log,
    ]
    .into_iter()
    .flatten()
    {
        short(&mut dir.path);
    }

    for extra in &mut report.paths.extra {
        short(&mut extra.path);
    }

    report.env.values_mut().for_each(short);

    for check in &mut report.checks {
        short(&mut check.message);
        check.details.iter_mut().for_each(short);

        if let Some(Fix {
            manual, command, ..
        }) = &mut check.fix
        {
            if let Some(manual) = manual {
                short(manual);
            }

            // A shell does not expand `~` inside quotes.
            if let Some(command) = command {
                *command = abbreviate(command, home, false);
            }
        }
    }

    for fix in &mut report.fixes {
        short(&mut fix.action);
        short(&mut fix.result);
    }

    report.fix_command = abbreviate(&report.fix_command, home, false);
    return report;
}

fn write_header(out: &mut String, report: &Report) {
    let build = &report.build;
    let details: Vec<&str> = [
        build.commit.as_deref(),
        build.dirty.then_some("dirty"),
        build.date.as_deref(),
    ]
    .into_iter()
    .flatten()
    .collect();
    let build_meta = if details.is_empty() {
        String::new()
    } else {
        format!(" ({})", details.join(", "))
    };
    let identity = format!(
        "{} {}{} {}",
        report.name, report.version, build_meta, build.target
    );
    let _ = writeln!(out, "{}", clean_cell(&identity));

    let paths = &report.paths;
    let label_width = paths
        .extra
        .iter()
        .map(|extra| return visible_width(&clean_cell(&extra.name)))
        .max()
        .unwrap_or(0)
        .max(10);
    let mut field = |label: &str, values: &[String]| {
        write_header_field(out, label_width, label, values);
    };

    let executable = &report.install.executable;
    let executable = report.install.method.as_ref().map_or_else(
        || return executable.clone(),
        |method| return format!("{executable} ({method})"),
    );
    field("executable", &[executable]);

    let config: Vec<String> = paths.config.iter().map(format_config_entry).collect();
    field("config", &config);

    for (label, dir) in [
        ("data", &paths.data),
        ("cache", &paths.cache),
        ("state", &paths.state),
        ("log", &paths.log),
    ] {
        if let Some(DirPath { path, source }) = dir {
            field(label, &[with_source(path, source.as_deref())]);
        }
    }

    for extra in &paths.extra {
        field(
            &extra.name,
            &[with_source(&extra.path, extra.source.as_deref())],
        );
    }

    let mut variables: Vec<(&str, String)> = report
        .env
        .iter()
        .map(|(key, value)| return (key.as_str(), format!("{key}={value}")))
        .chain(
            report
                .env_secrets
                .iter()
                .map(|key| return (key.as_str(), format!("{key} (set)"))),
        )
        .collect();
    variables.sort();
    let variables: Vec<String> = variables.into_iter().map(|(_, line)| return line).collect();
    field("env", &variables);
}

fn with_source(path: &str, source: Option<&str>) -> String {
    return source.map_or_else(
        || return path.to_owned(),
        |source| return format!("{path} (via {source})"),
    );
}

fn format_config_entry(entry: &ConfigPath) -> String {
    let note = match (entry.status, &entry.source) {
        (ConfigStatus::Skipped, Some(source)) => format!("skipped ({source})"),
        (status, Some(source)) => format!("{}, via {source}", status.as_label()),
        (status, None) => status.as_label().to_owned(),
    };
    return format!("{} ({note})", entry.path);
}

fn write_header_field(out: &mut String, label_width: usize, label: &str, values: &[String]) {
    let label = clean_cell(label);
    let pad = " ".repeat(label_width.saturating_sub(visible_width(&label)));
    let indent = " ".repeat(2 + label_width + 2);

    for (idx, value) in values.iter().enumerate() {
        let value = clean_cell(value);

        if idx == 0 {
            let _ = writeln!(out, "  {label}{pad}  {value}");
        } else {
            let _ = writeln!(out, "{indent}{value}");
        }
    }
}

fn write_groups(out: &mut String, report: &Report, opts: &RenderOptions) {
    let visible_checks: Vec<&Check> = report
        .checks
        .iter()
        .filter(|check| {
            return !opts.quiet || !matches!(check.status, CheckStatus::Ok | CheckStatus::Info);
        })
        .collect();

    if visible_checks.is_empty() {
        return;
    }

    let name_width = visible_checks
        .iter()
        .map(|check| {
            return visible_width(&clean_cell(short_check_name(check)));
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

    for group in group_order {
        let _ = writeln!(out);
        let _ = writeln!(out, "{}", clean_cell(group));

        for check in &visible_checks {
            if check.group != group {
                continue;
            }
            write_check_row(out, &report.fix_command, check, name_width, opts);
        }
    }
}

fn write_check_row(
    out: &mut String,
    automatic: &str,
    check: &Check,
    name_width: usize,
    opts: &RenderOptions,
) {
    let word = check.status.as_word();
    let pad = " ".repeat(4usize.saturating_sub(word.len()));
    let styled_status = if opts.color {
        format!("{}{word}\x1b[0m{pad}", check.status.ansi_code())
    } else {
        format!("{word}{pad}")
    };

    let name = clean_cell(short_check_name(check));
    let name_pad = " ".repeat(name_width.saturating_sub(visible_width(&name)));
    let prefix = format!("  {styled_status}  {name}{name_pad}  ");
    let msg_col = 2 + 4 + 2 + name_width + 2;

    write_wrapped(out, &prefix, msg_col, &check.message, opts.tty_width);

    let detail_indent = " ".repeat(msg_col);
    for detail in &check.details {
        write_wrapped(out, &detail_indent, msg_col, detail, opts.tty_width);
    }

    if let Some(fix) = &check.fix {
        let step = fix.command.as_deref().or(fix.manual.as_deref());
        let fix_text = match step {
            Some(step) if fix.automatic && !step.contains(automatic) => {
                format!("{step} (or: {automatic})")
            }
            Some(step) => step.to_owned(),
            None if fix.automatic => automatic.to_owned(),
            None => return,
        };
        let fix_prefix = "        fix: ";
        write_wrapped(out, fix_prefix, fix_prefix.len(), &fix_text, opts.tty_width);
    }
}

fn write_wrapped(out: &mut String, prefix: &str, column: usize, text: &str, width: Option<usize>) {
    let text = clean_cell(text);
    let text = match width {
        Some(width) => wrap_with_indent(&text, column, width),
        None => text,
    };
    let _ = writeln!(out, "{prefix}{text}");
}

fn short_check_name(check: &Check) -> &str {
    if let Some(label) = &check.label {
        return label;
    }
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
                lines.push(mem::take(&mut current));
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

// Serde leaves DEL, C1 and bidirectional controls raw, and only inside strings.
pub(crate) fn escape_json(json: &str) -> String {
    let mut escaped = String::with_capacity(json.len() + 1);
    for ch in json.chars() {
        if ch != '\n' && term::needs_escape(ch) {
            let _ = write!(escaped, "\\u{:04x}", u32::from(ch));
        } else {
            escaped.push(ch);
        }
    }

    return escaped;
}

/// Abbreviates occurrences of `home` directory prefixes inside `text` to `~`.
#[must_use]
pub fn abbreviate_home(text: &str, home: Option<&Path>) -> String {
    return abbreviate(text, home, true);
}

fn abbreviate(text: &str, home: Option<&Path>, inside_quotes: bool) -> String {
    let Some(home_path) = home else {
        return text.to_owned();
    };
    let Some(home_str) = home_path.to_str() else {
        return text.to_owned();
    };
    let home_trimmed = home_str.trim_end_matches(|c| return c == '/' || cfg!(windows) && c == '\\');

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
        let leading_ok = prev_char.is_none_or(|ch| {
            return matches!(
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
            );
        });
        let trailing_ok = after.chars().next().is_none_or(|ch| {
            return matches!(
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
            );
        });

        let quoted = matches!(prev_char, Some('"' | '\''));

        if leading_ok && trailing_ok && (inside_quotes || !quoted) {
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
/// in `summary`. Home paths are abbreviated as in text, and no control character is
/// left unescaped.
///
/// # Errors
///
/// Returns [`JsonEncodeError`] if JSON serialization fails.
pub fn render_json(report: &Report, opts: &RenderOptions) -> Result<String, JsonEncodeError> {
    let report = &abbreviated(report, opts.home_dir.as_deref());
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

    let json = serde_json::to_string_pretty(&dto).map_err(JsonEncodeError::new)?;
    let mut rendered = escape_json(&json);
    rendered.push('\n');
    return Ok(rendered);
}
