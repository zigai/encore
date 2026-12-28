//! Validating the flags of `logs` and carrying out what they ask for.

use std::collections::BTreeMap;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use jiff::tz::TimeZone;
use regex::RegexBuilder;
use serde::Serialize;

use super::command::Layout;
use super::filter::{FieldFilter, Filter};
use super::follow::{self, Selection};
use super::level::Level;
use super::output::Output;
use super::render::{Format, Renderer};
use super::source::{Backend, LogFile, Source};
use super::time::{Bound, parse_bound};
use super::{Console, Error, clear, journal};
use crate::cli::{is_broken_pipe, write_json};
use crate::term::{self, color_enabled, confirm_with_io, escape_controls};

const DEFAULT_LINES: usize = 50;
const MAX_LINES: usize = 100_000;
const DEFAULT_WIDTH: usize = 80;

#[derive(Debug, Clone)]
pub(super) enum Flags {
    View(Box<ViewFlags>),
    Path { json: bool, misplaced: bool },
    Clear(ClearFlags),
}

#[derive(Debug, Clone)]
#[expect(clippy::struct_excessive_bools, reason = "one field per switch")]
pub(super) struct ViewFlags {
    pub(super) watch: bool,
    pub(super) lines: Option<String>,
    pub(super) all: bool,
    pub(super) level: Option<String>,
    pub(super) components: Option<Vec<String>>,
    pub(super) exclude_components: Option<Vec<String>>,
    pub(super) fields: Option<Vec<String>>,
    pub(super) since: Option<String>,
    pub(super) until: Option<String>,
    pub(super) grep: Option<String>,
    pub(super) ignore_case: bool,
    pub(super) invert_match: bool,
    pub(super) verbose: bool,
    pub(super) relative: bool,
    pub(super) utc: bool,
    pub(super) no_wrap: bool,
    pub(super) json: bool,
    pub(super) pretty: bool,
}

#[derive(Debug, Clone)]
pub(super) struct ClearFlags {
    pub(super) json: bool,
    pub(super) yes: bool,
    pub(super) components: Option<Vec<String>>,
    pub(super) misplaced: bool,
}

#[derive(Debug, Clone)]
#[expect(clippy::struct_excessive_bools, reason = "one field per switch")]
struct View {
    // `None` shows every record.
    lines: Option<usize>,
    watch: bool,
    filter: Filter,
    format: Format,
    zone: TimeZone,
    now: Option<Timestamp>,
    verbose: bool,
    relative: bool,
    no_wrap: bool,
    hidden_fields: Vec<String>,
    hidden_zero_fields: Vec<String>,
    paged: bool,
}

#[derive(Debug, Clone)]
enum Action {
    View(Box<View>),
    Path {
        json: bool,
    },
    Clear {
        json: bool,
        yes: bool,
        components: Vec<String>,
    },
}

/// A validated `logs` invocation.
#[derive(Debug, Clone)]
pub struct Request {
    action: Action,
    dry_run: bool,
}

#[derive(Serialize)]
struct PathJson<'path> {
    path: &'path Path,
}

#[derive(Serialize)]
struct CommandJson<'command> {
    command: &'command str,
}

#[derive(Serialize)]
struct ClearedFile<'path> {
    cleared: bool,
    path: &'path Path,
}

#[derive(Serialize)]
struct ClearedFiles {
    cleared: bool,
    files: Vec<PathBuf>,
}

impl Request {
    pub(super) fn new(layout: &Layout, flags: Flags) -> Result<Self, Error> {
        let action = match flags {
            Flags::View(flags) => Action::View(Box::new(view(layout, &flags)?)),
            Flags::Path { json, misplaced } => {
                reject_misplaced(misplaced, "path")?;
                Action::Path { json }
            }
            Flags::Clear(flags) => {
                reject_misplaced(flags.misplaced, "clear")?;
                Action::Clear {
                    json: flags.json,
                    yes: flags.yes,
                    components: names(flags.components)?,
                }
            }
        };
        return Ok(Self {
            action,
            dry_run: false,
        });
    }

    /// Returns `true` when the invocation asks for JSON, so that its errors should be
    /// JSON as well.
    #[must_use]
    pub fn is_json(&self) -> bool {
        return match &self.action {
            Action::View(view) => view.format != Format::Text,
            Action::Path { json } | Action::Clear { json, .. } => *json,
        };
    }

    /// Makes `clear` only say what it would clear, without asking or needing `--yes`.
    /// The view and `path` do the same either way.
    #[must_use]
    pub const fn dry_run(mut self, dry_run: bool) -> Self {
        self.dry_run = dry_run;
        return self;
    }

    // Whether text history goes through the pager on a terminal.
    pub(super) fn pages(&self) -> bool {
        return matches!(
            &self.action,
            Action::View(view) if view.paged && !view.watch && view.format == Format::Text
        );
    }

    pub(super) fn follows(&self) -> bool {
        return matches!(&self.action, Action::View(view) if view.watch);
    }

    /// Carries out the request.
    ///
    /// A closed output pipe and a request to stop end the run successfully.
    ///
    /// # Errors
    ///
    /// Returns an [`enum@Error`], which carries the exit code, without printing it. Lines
    /// that cannot be shown are warned about on the error stream and do not fail.
    pub fn run(&self, source: &Source, console: &mut Console<'_>) -> Result<(), Error> {
        let result = match &self.action {
            Action::View(view) => run_view(view, source, console),
            Action::Path { json } => run_path(*json, source, console),
            Action::Clear {
                json,
                yes,
                components,
            } => {
                let consent = if self.dry_run {
                    Consent::DryRun
                } else if *yes {
                    Consent::Given
                } else {
                    Consent::Ask
                };
                run_clear(*json, consent, components, source, console)
            }
        };
        return match result {
            Err(Error::Write(err)) if is_broken_pipe(&err) => Ok(()),
            result => result,
        };
    }
}

fn reject_misplaced(misplaced: bool, subcommand: &str) -> Result<(), Error> {
    if misplaced {
        return Err(Error::usage(format!(
            "flags before '{subcommand}' are not accepted; pass them after it"
        )));
    }
    return Ok(());
}

fn view(layout: &Layout, flags: &ViewFlags) -> Result<View, Error> {
    let conflicts = [
        (
            flags.all && flags.lines.is_some(),
            "--all and --lines cannot be used together",
        ),
        (
            flags.watch && flags.until.is_some(),
            "--watch and --until cannot be used together",
        ),
        (
            flags.relative && flags.utc,
            "--relative and --utc cannot be used together",
        ),
        (flags.pretty && !flags.json, "--pretty requires --json"),
        (
            flags.json && (flags.verbose || flags.relative || flags.no_wrap),
            "--verbose, --relative, and --no-wrap cannot be used with --json",
        ),
        (
            flags.ignore_case && flags.grep.is_none(),
            "--ignore-case requires --grep",
        ),
        (
            flags.invert_match && flags.grep.is_none(),
            "--invert-match requires --grep",
        ),
    ];
    if let Some((_, message)) = conflicts.iter().find(|(broken, _)| return *broken) {
        return Err(Error::usage(*message));
    }

    let lines = match &flags.lines {
        Some(text) => line_count(text)?,
        None => DEFAULT_LINES,
    };
    let level = flags
        .level
        .as_deref()
        .map(str::parse::<Level>)
        .transpose()?;
    let components = names(flags.components.clone())?;
    let exclude_components = names(flags.exclude_components.clone())?;
    let fields = flags
        .fields
        .iter()
        .flatten()
        .map(|expression| return field(expression))
        .collect::<Result<Vec<_>, _>>()?;

    let zone = if flags.utc {
        TimeZone::UTC
    } else {
        TimeZone::system()
    };
    let now = layout
        .now
        .and_then(|now| return Timestamp::try_from(now).ok());
    let bound = |text: &Option<String>, bound| {
        return text
            .as_deref()
            .map(|text| {
                return parse_bound(text, bound, now.unwrap_or_else(Timestamp::now), &zone);
            })
            .transpose();
    };
    let since = bound(&flags.since, Bound::Since)?;
    let until = bound(&flags.until, Bound::Until)?;
    if since
        .zip(until)
        .is_some_and(|(since, until)| return since > until)
    {
        return Err(Error::usage(
            "invalid time filter: --since must not be after --until",
        ));
    }

    let grep = flags
        .grep
        .as_deref()
        .map(|pattern| return grep(pattern, flags.ignore_case))
        .transpose()?;

    let format = match (flags.json, flags.pretty) {
        (false, _) => Format::Text,
        (true, false) => Format::Json,
        (true, true) => Format::PrettyJson,
    };

    return Ok(View {
        lines: (!flags.all).then_some(lines),
        watch: flags.watch,
        filter: Filter {
            level,
            components,
            exclude_components,
            fields,
            since,
            until,
            grep,
            invert: flags.invert_match,
        },
        format,
        zone,
        now,
        verbose: flags.verbose,
        relative: flags.relative,
        no_wrap: flags.no_wrap,
        hidden_fields: layout.hidden_fields.clone(),
        hidden_zero_fields: layout.hidden_zero_fields.clone(),
        paged: layout.paged,
    });
}

fn line_count(text: &str) -> Result<usize, Error> {
    let count = text
        .bytes()
        .all(|byte| return byte.is_ascii_digit())
        .then(|| return text.parse().ok())
        .flatten()
        .filter(|count| return *count <= MAX_LINES);
    return count.ok_or_else(|| {
        return Error::usage("invalid line count: expected an integer from 0 to 100000");
    });
}

fn names(values: Option<Vec<String>>) -> Result<Vec<String>, Error> {
    let mut names = Vec::new();
    for value in values.into_iter().flatten() {
        for name in value.split(',').map(str::trim) {
            if name.is_empty() {
                return Err(Error::usage(
                    "invalid component filter: component name cannot be empty",
                ));
            }
            names.push(name.to_owned());
        }
    }
    return Ok(names);
}

fn field(expression: &str) -> Result<FieldFilter, Error> {
    let filter = expression.split_once('=').map(|(key, value)| {
        let (key, negated) = key
            .strip_suffix('!')
            .map_or((key, false), |key| return (key, true));
        return FieldFilter {
            key: key.trim().to_owned(),
            value: value.to_owned(),
            negated,
        };
    });
    return filter
        .filter(|filter| return !filter.key.is_empty())
        .ok_or_else(|| {
            return Error::usage("invalid field filter: expected key=value or key!=value");
        });
}

fn grep(pattern: &str, ignore_case: bool) -> Result<regex::Regex, Error> {
    if pattern.is_empty() {
        return Err(Error::usage(
            "invalid grep pattern: pattern cannot be empty",
        ));
    }
    return RegexBuilder::new(pattern)
        .case_insensitive(ignore_case)
        .build()
        .map_err(|err| {
            // A syntax error is a drawing of the pattern with the reason last.
            let text = err.to_string();
            let last = text.lines().last().unwrap_or_default();
            let reason = last.strip_prefix("error: ").unwrap_or(last);
            return Error::usage(format!("invalid grep pattern: {reason}"));
        });
}

fn run_view(view: &View, source: &Source, console: &mut Console<'_>) -> Result<(), Error> {
    let text = view.format == Format::Text;
    let wrap = (text && console.output_terminal && !view.no_wrap).then(|| {
        return console.width.unwrap_or_else(|| {
            return term::terminal_size()
                .map_or(DEFAULT_WIDTH, |(columns, _)| return usize::from(columns));
        });
    });
    let mut output = Output {
        renderer: Renderer {
            format: view.format,
            zone: view.zone.clone(),
            now: view.now,
            color: text && color_enabled(console.output_terminal),
            wrap,
            verbose: view.verbose,
            relative: view.relative,
            time_only: false,
            hidden_fields: view.hidden_fields.clone(),
            hidden_zero_fields: view.hidden_zero_fields.clone(),
        },
        out: &mut *console.out,
        err: &mut *console.err,
        filter: &view.filter,
        stop: console.stop,
    };
    let selection = Selection {
        lines: view.lines,
        watch: view.watch,
        plain_text: source.plain_text,
        parser: source.parser,
    };
    return match &source.backend {
        Backend::Files(files) => follow::show(files, selection, &mut output),
        Backend::Journal(unit) => journal::show(unit, selection, &mut output),
    };
}

fn run_path(json: bool, source: &Source, console: &mut Console<'_>) -> Result<(), Error> {
    let out = &mut console.out;
    let written = match &source.backend {
        Backend::Journal(unit) => {
            let command = format!("journalctl {}", unit.selection().join(" "));
            if json {
                write_json(out, &CommandJson { command: &command })
            } else {
                writeln!(out, "{}", escape_controls(&command))
            }
        }
        Backend::Files(files) => match files.as_slice() {
            [file] if json => write_json(out, &PathJson { path: file.path() }),
            [file] => writeln!(out, "{}", escape_controls(&file.path().to_string_lossy())),
            files if json => {
                let by_name: BTreeMap<String, &Path> = files
                    .iter()
                    .map(|file| return (name_of(file), file.path()))
                    .collect();
                write_json(out, &by_name)
            }
            files => write_named(out, files),
        },
    };
    return written
        .and_then(|()| return console.out.flush())
        .map_err(Error::Write);
}

fn write_named(out: &mut dyn Write, files: &[LogFile]) -> io::Result<()> {
    for file in files {
        let name = name_of(file);
        let path = file.path().to_string_lossy();
        writeln!(
            out,
            "{}: {}",
            escape_controls(&name),
            escape_controls(&path)
        )?;
    }
    return Ok(());
}

fn write_planned(out: &mut dyn Write, files: &[PathBuf]) -> io::Result<()> {
    for path in files {
        let path = path.to_string_lossy();
        writeln!(out, "Would clear {}", escape_controls(&path))?;
    }
    return Ok(());
}

// The component of a file, or else its name without the extension.
fn name_of(file: &LogFile) -> String {
    return file.component.clone().unwrap_or_else(|| {
        return file
            .path()
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
    });
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Consent {
    Ask,
    Given,
    // Nothing is changed, so there is nothing to consent to.
    DryRun,
}

fn run_clear(
    json: bool,
    consent: Consent,
    components: &[String],
    source: &Source,
    console: &mut Console<'_>,
) -> Result<(), Error> {
    if consent == Consent::Ask && (json || !console.input_terminal) {
        return Err(Error::usage(
            "clearing logs requires --yes in non-interactive or --json mode",
        ));
    }
    let Backend::Files(files) = &source.backend else {
        return Err(Error::NotClearable);
    };
    let selected: Vec<&LogFile> = files
        .iter()
        .filter(|file| {
            return components.is_empty()
                || file.component.as_ref().is_some_and(|component| {
                    return components
                        .iter()
                        .any(|name| return name.eq_ignore_ascii_case(component));
                });
        })
        .collect();

    if consent == Consent::Ask && !selected.is_empty() {
        let prompt = match selected.as_slice() {
            [file] => format!(
                "Truncate {} and remove rotated backups?",
                escape_controls(&file.path().to_string_lossy())
            ),
            files => format!(
                "Truncate {} log files and remove rotated backups?",
                files.len()
            ),
        };

        let agreed = confirm_with_io(&prompt, false, true, &mut console.input, &mut console.err)?;
        if !agreed {
            return Ok(());
        }
    }

    let dry_run = consent == Consent::DryRun;
    let cleared = clear::clear(&selected, dry_run)?;
    let out = &mut console.out;
    let written = match selected.as_slice() {
        [file] if json => write_json(
            out,
            &ClearedFile {
                cleared: !dry_run,
                path: file.path(),
            },
        ),
        _ if json => write_json(
            out,
            &ClearedFiles {
                cleared: !dry_run,
                files: cleared,
            },
        ),
        _ if cleared.is_empty() => writeln!(out, "No log files to clear."),
        _ if dry_run => write_planned(out, &cleared),
        _ => writeln!(out, "Cleared {} log file(s).", cleared.len()),
    };
    return written
        .and_then(|()| return console.out.flush())
        .map_err(Error::Write);
}
