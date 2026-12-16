//! Clap command boundary preparation, tree validation, parsing, and JSON output helpers.

use std::collections::BTreeMap;
use std::env;
use std::ffi::OsString;
use std::fmt::Write as _;
use std::io::{self, Write};

use clap::error::{ContextKind, ErrorKind};
use clap::{Arg, ArgAction, Command, Parser};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Clean success exit code.
pub const EXIT_OK: i32 = 0;

/// General domain or runtime error exit code.
pub const EXIT_ERROR: i32 = 1;

/// Parse or command-line usage error exit code.
pub const EXIT_USAGE: i32 = 2;

/// Process terminated by `SIGINT` (`128 + 2`).
pub const EXIT_SIGINT: i32 = 130;

/// Process terminated by `SIGPIPE` (`128 + 13`).
pub const EXIT_SIGPIPE: i32 = 141;

/// Options controlling how [`prepare_with`] normalizes a [`Command`] tree.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PrepareOptions {
    /// When `true`, the root command keeps `subcommand_required(false)` and
    /// `arg_required_else_help(false)` so bare invocation can run a default action.
    pub default_action_root: bool,
}

impl PrepareOptions {
    /// Creates default preparation options.
    #[must_use]
    pub const fn new() -> Self {
        return Self {
            default_action_root: false,
        };
    }

    /// Configures whether the root command executes a default action when invoked bare.
    #[must_use]
    pub const fn default_action_root(mut self, enabled: bool) -> Self {
        self.default_action_root = enabled;
        return self;
    }
}

/// Normalizes a Clap [`Command`] tree for consistent `--help` and error boundaries.
///
/// Recursively disables Clap's default `-h` help binding so `-h` stays free everywhere,
/// attaches a global `--help` flag, configures parent groups with subcommands to show
/// group help on bare invocation, and sets leaf commands to emit concise usage errors
/// instead of full help when arguments are missing.
#[must_use]
pub fn prepare(cmd: Command) -> Command {
    return prepare_with(cmd, PrepareOptions::default());
}

/// Normalizes a Clap [`Command`] tree with explicit [`PrepareOptions`].
#[must_use]
pub fn prepare_with(cmd: Command, opts: PrepareOptions) -> Command {
    return prepare_node(cmd, true, opts);
}

fn prepare_node(cmd: Command, is_root: bool, opts: PrepareOptions) -> Command {
    let has_subcommands = cmd.has_subcommands();
    let mut cmd = cmd.disable_help_flag(true);

    if has_subcommands {
        if is_root && opts.default_action_root {
            cmd = cmd.subcommand_required(false).arg_required_else_help(false);
        } else {
            cmd = cmd.subcommand_required(true).arg_required_else_help(true);
        }
    } else {
        cmd = cmd.arg_required_else_help(false);
    }

    cmd = cmd.mut_subcommands(|sub| {
        return prepare_node(sub, false, opts);
    });

    if is_root {
        let has_help_flag = cmd.get_arguments().any(|arg| {
            return arg.get_long() == Some("help");
        });
        if !has_help_flag {
            cmd = cmd.arg(
                Arg::new("help")
                    .long("help")
                    .action(ArgAction::Help)
                    .global(true)
                    .help("Show help"),
            );
        }
    }

    return cmd;
}

/// Structural invariant violations detected across a [`Command`] tree.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum CommandTreeError {
    /// `-h` is bound to help on a command instead of remaining free.
    #[error("command '{command}' binds '-h' to help; keep '-h' free and use '--help' only")]
    ShortHelpBound {
        /// Space-separated command path where `-h` was bound to help.
        command: String,
    },
    /// A single short flag maps to different concepts across subcommands.
    #[error(
        "short flag '-{short}' drifts across commands: '{first_concept}' on '{first_command}' vs '{second_concept}' on '{second_command}'"
    )]
    ShortFlagDrift {
        /// The colliding short flag letter.
        short: char,
        /// The first long name or id observed for the short flag.
        first_concept: String,
        /// Command path where the first concept appeared.
        first_command: String,
        /// The conflicting long name or id observed for the short flag.
        second_concept: String,
        /// Command path where the conflicting concept appeared.
        second_command: String,
    },
}

/// Validates a Clap [`Command`] tree for `-h`-for-help regressions and short-flag drift.
///
/// # Errors
///
/// Returns every [`CommandTreeError`] found across the root and all subcommands.
pub fn validate_command_tree(cmd: &Command) -> Result<(), Vec<CommandTreeError>> {
    let mut errors = Vec::new();
    let mut seen_shorts: BTreeMap<char, (String, String)> = BTreeMap::new();
    let root_name = cmd.get_name().to_owned();

    inspect_command_node(cmd, &root_name, &mut seen_shorts, &mut errors);

    if errors.is_empty() {
        return Ok(());
    }

    return Err(errors);
}

fn inspect_command_node(
    cmd: &Command,
    path: &str,
    seen_shorts: &mut BTreeMap<char, (String, String)>,
    errors: &mut Vec<CommandTreeError>,
) {
    if !cmd.is_disable_help_flag_set() {
        errors.push(CommandTreeError::ShortHelpBound {
            command: path.to_owned(),
        });
    }

    for arg in cmd.get_arguments() {
        let Some(short) = arg.get_short() else {
            continue;
        };

        if short == 'h'
            && (matches!(arg.get_action(), ArgAction::Help | ArgAction::HelpShort)
                || arg.get_long() == Some("help"))
        {
            errors.push(CommandTreeError::ShortHelpBound {
                command: path.to_owned(),
            });
            continue;
        }

        let concept = arg.get_long().unwrap_or_else(|| {
            return arg.get_id().as_str();
        });

        if let Some((prev_concept, prev_command)) = seen_shorts.get(&short) {
            if prev_concept != concept {
                errors.push(CommandTreeError::ShortFlagDrift {
                    short,
                    first_concept: prev_concept.clone(),
                    first_command: prev_command.clone(),
                    second_concept: concept.to_owned(),
                    second_command: path.to_owned(),
                });
            }
        } else {
            seen_shorts.insert(short, (concept.to_owned(), path.to_owned()));
        }
    }

    for sub in cmd.get_subcommands() {
        if sub.get_name() == "help" {
            continue;
        }
        let child_path = format!("{path} {}", sub.get_name());
        inspect_command_node(sub, &child_path, seen_shorts, errors);
    }
}

/// Runs Clap's `debug_assert` and enforces [`validate_command_tree`] invariants.
///
/// Call this from a CLI crate's unit tests to catch Clap configuration bugs, `-h`
/// help regressions, and short-flag semantic drift across the subcommand tree.
///
/// # Panics
///
/// Panics if `cmd.clone().debug_assert()` fails or if [`validate_command_tree`]
/// reports any violations.
pub fn assert_command_tree(cmd: &Command) {
    cmd.clone().debug_assert();

    if let Err(violations) = validate_command_tree(cmd) {
        let mut details = String::new();
        for violation in &violations {
            let _ = writeln!(details, "  - {violation}");
        }
        assert!(
            violations.is_empty(),
            "command tree validation failed:\n{details}"
        );
    }
}

/// Output captured when parsing ends early (help, version, bare group, or usage error).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExitOutput {
    /// Text to write to standard output.
    pub stdout: String,
    /// Text to write to standard error.
    pub stderr: String,
    /// Semantic process exit code (`0` or `2`).
    pub exit_code: i32,
}

impl ExitOutput {
    /// Writes `stdout` and `stderr` to the given streams without flushing a broken pipe.
    ///
    /// # Errors
    ///
    /// Returns any non-`BrokenPipe` I/O error from either stream.
    pub fn write_to<O: Write, E: Write>(&self, out: &mut O, err: &mut E) -> io::Result<()> {
        if !self.stdout.is_empty() {
            write_broken_pipe_safe(out, self.stdout.as_bytes())?;
        }
        if !self.stderr.is_empty() {
            write_broken_pipe_safe(err, self.stderr.as_bytes())?;
        }
        return Ok(());
    }

    /// Writes `stdout` and `stderr` to process standard streams and returns the exit code.
    ///
    /// Returns [`EXIT_SIGPIPE`] if writing to `stdout` hits a broken pipe, or
    /// [`EXIT_ERROR`] if another I/O error occurs.
    #[must_use]
    pub fn emit(&self) -> i32 {
        let mut out = io::stdout().lock();

        if !self.stdout.is_empty() {
            if let Err(err) = out.write_all(self.stdout.as_bytes()) {
                return exit_code_for_io(&err);
            }
            if let Err(err) = out.flush() {
                return exit_code_for_io(&err);
            }
        }

        let mut err_stream = io::stderr().lock();

        if !self.stderr.is_empty() {
            let _ = err_stream.write_all(self.stderr.as_bytes());
            let _ = err_stream.flush();
        }

        return self.exit_code;
    }
}

/// Outcome of parsing CLI arguments through [`parse`] or [`parse_from`].
#[derive(Debug)]
pub enum ParseOutcome<T> {
    /// Arguments parsed cleanly into `T`.
    Parsed(T),
    /// Parsing stopped early with stream-separated output and a semantic exit code.
    Exit(ExitOutput),
}

/// Parses process arguments (`std::env::args_os`) with [`prepare`] applied.
#[must_use]
pub fn parse<T: Parser>() -> ParseOutcome<T> {
    return parse_from(env::args_os());
}

/// Parses process arguments (`std::env::args_os`) with explicit [`PrepareOptions`].
#[must_use]
pub fn parse_with<T: Parser>(opts: PrepareOptions) -> ParseOutcome<T> {
    return parse_from_with(env::args_os(), opts);
}

/// Parses an iterator of arguments with [`prepare`] applied.
#[must_use]
pub fn parse_from<T, I, S>(itr: I) -> ParseOutcome<T>
where
    T: Parser,
    I: IntoIterator<Item = S>,
    S: Into<OsString>,
{
    return parse_from_with(itr, PrepareOptions::default());
}

/// Parses an iterator of arguments with explicit [`PrepareOptions`].
#[must_use]
pub fn parse_from_with<T, I, S>(itr: I, opts: PrepareOptions) -> ParseOutcome<T>
where
    T: Parser,
    I: IntoIterator<Item = S>,
    S: Into<OsString>,
{
    let args: Vec<OsString> = itr.into_iter().map(Into::into).collect();
    let cmd = prepare_with(T::command(), opts);

    let mut built = cmd.clone();
    built.build();
    let scan = scan_command_args(&built, &args);

    if let Some(help_text) = scan.help_subcommand_output {
        return ParseOutcome::Exit(ExitOutput {
            stdout: help_text,
            stderr: String::new(),
            exit_code: EXIT_OK,
        });
    }

    let json_mode = scan.json_mode;

    match cmd.clone().try_get_matches_from(&args) {
        Ok(matches) => match T::from_arg_matches(&matches) {
            Ok(parsed) => {
                return ParseOutcome::Parsed(parsed);
            }
            Err(err) => {
                return ParseOutcome::Exit(format_clap_error(&cmd, &scan, &err, json_mode));
            }
        },
        Err(err) => {
            return ParseOutcome::Exit(format_clap_error(&cmd, &scan, &err, json_mode));
        }
    }
}

struct CommandScan<'cmd> {
    cmd_path: String,
    leaf_cmd: &'cmd Command,
    help_subcommand_output: Option<String>,
    json_mode: bool,
}

#[derive(Default)]
struct PendingOption {
    remaining: usize,
    allow_hyphen_values: bool,
    allow_negative_numbers: bool,
}

impl PendingOption {
    fn consumes(&self, token: &OsString) -> bool {
        if self.remaining == 0 {
            return false;
        }
        if let Some(text) = token.to_str() {
            if !text.starts_with('-') || text == "-" {
                return true;
            }
            if self.allow_hyphen_values {
                return true;
            }
            return self.allow_negative_numbers && looks_like_negative_number(text);
        }

        if !token.as_encoded_bytes().starts_with(b"-") {
            return true;
        }
        return self.allow_hyphen_values;
    }
}

fn scan_command_args<'cmd>(built: &'cmd Command, args: &[OsString]) -> CommandScan<'cmd> {
    let mut path_parts = vec![built.get_name().to_owned()];
    let mut current = built;
    let mut pending = PendingOption::default();
    let mut descending = true;
    let mut json_mode = false;
    let mut help_parent: Option<&'cmd Command> = None;
    let mut help_subcmd: Option<&'cmd Command> = None;
    let mut help_target: Option<&'cmd Command> = None;
    let mut help_subcommand_output: Option<String> = None;

    for token in args.iter().skip(1) {
        if pending.consumes(token) {
            pending.remaining -= 1;
            continue;
        }
        pending = PendingOption::default();

        if token == "--" {
            break;
        }

        let Some(text) = token.to_str() else {
            descending = false;
            continue;
        };

        if text.starts_with('-') && text != "-" {
            if text == "--json" {
                json_mode = true;
            }

            if text == "--help" && help_subcommand_output.is_none() && descending {
                if let Some(help_cmd) = help_subcmd {
                    let mut target = help_target.unwrap_or(help_cmd).clone();
                    let mut rendered = target.render_help().to_string();
                    if !rendered.ends_with('\n') {
                        rendered.push('\n');
                    }
                    help_subcommand_output = Some(rendered);
                }
            }

            pending = consume_option_token(current, text);
            continue;
        }

        if !descending {
            continue;
        }

        if help_subcmd.is_some() {
            let search_root = help_target.or(help_parent).unwrap_or(built);
            if let Some(sub) = find_subcommand(search_root, text) {
                help_target = Some(sub);
                current = sub;
            } else {
                descending = false;
            }
            continue;
        }

        if let Some(sub) = find_subcommand(current, text) {
            path_parts.push(sub.get_name().to_owned());
            if sub.get_name() == "help" {
                help_parent = Some(current);
                help_subcmd = Some(sub);
            }
            current = sub;
        } else {
            descending = false;
        }
    }

    return CommandScan {
        cmd_path: path_parts.join(" "),
        leaf_cmd: current,
        help_subcommand_output,
        json_mode,
    };
}

fn consume_option_token(cmd: &Command, text: &str) -> PendingOption {
    if let Some(long_body) = text.strip_prefix("--") {
        if long_body.contains('=') {
            return PendingOption::default();
        }
        let Some(arg) = find_long_arg(cmd, long_body) else {
            return PendingOption::default();
        };
        return pending_for_arg(arg);
    }

    let Some(short_body) = text.strip_prefix('-') else {
        return PendingOption::default();
    };

    let mut chars = short_body.chars();
    while let Some(ch) = chars.next() {
        let Some(arg) = find_short_arg(cmd, ch) else {
            continue;
        };
        let pending = pending_for_arg(arg);
        if pending.remaining > 0 {
            if chars.as_str().is_empty() {
                return pending;
            }
            return PendingOption::default();
        }
    }

    return PendingOption::default();
}

fn pending_for_arg(arg: &Arg) -> PendingOption {
    if !arg.get_action().takes_values() || arg.is_require_equals_set() {
        return PendingOption::default();
    }
    let min_values = match arg.get_num_args() {
        Some(range) => range.min_values(),
        None => 1,
    };
    return PendingOption {
        remaining: min_values,
        allow_hyphen_values: arg.is_allow_hyphen_values_set(),
        allow_negative_numbers: arg.is_allow_negative_numbers_set(),
    };
}

fn find_long_arg<'cmd>(cmd: &'cmd Command, name: &str) -> Option<&'cmd Arg> {
    return cmd.get_arguments().find(|arg| {
        return arg.get_long() == Some(name)
            || arg.get_all_aliases().is_some_and(|aliases| {
                return aliases.contains(&name);
            });
    });
}

fn find_short_arg<'cmd>(cmd: &'cmd Command, short: char) -> Option<&'cmd Arg> {
    return cmd.get_arguments().find(|arg| {
        return arg.get_short() == Some(short)
            || arg.get_all_short_aliases().is_some_and(|aliases| {
                return aliases.contains(&short);
            });
    });
}

fn looks_like_negative_number(text: &str) -> bool {
    return text.starts_with('-') && text.parse::<f64>().is_ok();
}

fn find_subcommand<'cmd>(cmd: &'cmd Command, token: &str) -> Option<&'cmd Command> {
    return cmd.get_subcommands().find(|sub| {
        return sub.get_name() == token
            || sub.get_all_aliases().any(|alias| {
                return alias == token;
            });
    });
}

fn format_clap_error(
    cmd: &Command,
    scan: &CommandScan<'_>,
    err: &clap::Error,
    json_mode: bool,
) -> ExitOutput {
    match err.kind() {
        ErrorKind::DisplayHelp | ErrorKind::DisplayVersion => {
            let mut text = err.to_string();
            if !text.ends_with('\n') {
                text.push('\n');
            }
            return ExitOutput {
                stdout: text,
                stderr: String::new(),
                exit_code: EXIT_OK,
            };
        }
        ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand => {
            if json_mode {
                let cmd_path = &scan.cmd_path;
                let hint = format!("Run '{cmd_path} --help' for details.");
                let payload = JsonError::with_hint("usage", "Missing required subcommand", hint);
                let json = payload.to_json_pretty_line();
                return ExitOutput {
                    stdout: String::new(),
                    stderr: json,
                    exit_code: EXIT_USAGE,
                };
            }

            let mut text = err.to_string();
            if !text.ends_with('\n') {
                text.push('\n');
            }
            return ExitOutput {
                stdout: text,
                stderr: String::new(),
                exit_code: EXIT_USAGE,
            };
        }
        _ => {
            let cmd_path = &scan.cmd_path;
            let mut leaf_cmd = scan.leaf_cmd.clone();
            let bin_name = cmd.get_name();
            let hint = format!("Run '{cmd_path} --help' for details.");
            let message = extract_concise_message(err);

            if json_mode {
                let payload = JsonError::with_hint("usage", message, hint);
                let json = payload.to_json_pretty_line();
                return ExitOutput {
                    stdout: String::new(),
                    stderr: json,
                    exit_code: EXIT_USAGE,
                };
            }

            let usage = extract_usage(err).unwrap_or_else(|| {
                return leaf_cmd.render_usage().to_string();
            });
            let usage = usage.trim();
            let stderr = format!("{bin_name}: {message}\n\n{usage}\n\n{hint}\n");

            return ExitOutput {
                stdout: String::new(),
                stderr,
                exit_code: EXIT_USAGE,
            };
        }
    }
}

fn extract_usage(err: &clap::Error) -> Option<String> {
    for (kind, value) in err.context() {
        if kind == ContextKind::Usage {
            let text = value.to_string();
            let trimmed = text.trim();

            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    return None;
}

fn extract_concise_message(err: &clap::Error) -> String {
    let raw = err.render().to_string();
    let without_footer = raw
        .split("\n\nFor more information")
        .next()
        .unwrap_or(raw.as_str());
    let without_usage = without_footer
        .split("\n\nUsage:")
        .next()
        .unwrap_or(without_footer);
    let trimmed = without_usage.trim();
    let stripped = trimmed.strip_prefix("error: ").unwrap_or(trimmed);
    return stripped.to_owned();
}

/// Canonical `--json` error envelope emitted on `stderr`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JsonError {
    /// Structured error details.
    pub error: JsonErrorDetail,
}

/// Inner payload of [`JsonError`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JsonErrorDetail {
    /// Stable `snake_case` error code (for example `usage`, `invalid_argument`, `not_found`).
    pub code: String,
    /// Human-readable description of the problem.
    pub message: String,
    /// Optional concrete remediation hint.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

/// Failure while serializing a value to JSON.
#[derive(Debug, Error)]
#[error("failed to serialize JSON")]
pub struct JsonEncodeError(#[source] serde_json::Error);

impl JsonEncodeError {
    pub(crate) const fn new(source: serde_json::Error) -> Self {
        return Self(source);
    }
}

impl JsonError {
    /// Creates a [`JsonError`] without a hint.
    #[must_use]
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        return Self {
            error: JsonErrorDetail {
                code: code.into(),
                message: message.into(),
                hint: None,
            },
        };
    }

    /// Creates a [`JsonError`] with a concrete remediation hint.
    #[must_use]
    pub fn with_hint(
        code: impl Into<String>,
        message: impl Into<String>,
        hint: impl Into<String>,
    ) -> Self {
        return Self {
            error: JsonErrorDetail {
                code: code.into(),
                message: message.into(),
                hint: Some(hint.into()),
            },
        };
    }

    /// Serializes this error as 2-space indented JSON.
    ///
    /// # Errors
    ///
    /// Returns [`JsonEncodeError`] if JSON serialization fails.
    pub fn to_json_pretty(&self) -> Result<String, JsonEncodeError> {
        return serde_json::to_string_pretty(self).map_err(JsonEncodeError::new);
    }

    fn to_json_pretty_line(&self) -> String {
        return match serde_json::to_string_pretty(self) {
            Ok(mut text) => {
                text.push('\n');
                text
            }
            Err(_) => {
                format!(
                    "{{\n  \"error\": {{\n    \"code\": \"{}\",\n    \"message\": \"{}\"\n  }}\n}}\n",
                    self.error.code, self.error.message
                )
            }
        };
    }
}

/// Writes `value` as 2-space indented JSON followed by a newline, safely ignoring `BrokenPipe`.
///
/// # Errors
///
/// Returns an [`io::Error`] if serialization fails or if writing fails with any error
/// other than [`io::ErrorKind::BrokenPipe`].
pub fn write_json<W: Write, T: Serialize>(writer: &mut W, value: &T) -> io::Result<()> {
    let mut rendered = serde_json::to_string_pretty(value).map_err(|err| {
        return io::Error::new(io::ErrorKind::InvalidData, err);
    })?;
    rendered.push('\n');
    let _ = write_broken_pipe_safe(writer, rendered.as_bytes())?;
    return Ok(());
}

/// Writes `value` as a single compact NDJSON line and flushes immediately, safely handling `BrokenPipe`.
///
/// Returns `Ok(true)` if the line was written and flushed, or `Ok(false)` if the
/// downstream reader closed the pipe (`BrokenPipe`).
///
/// # Errors
///
/// Returns an [`io::Error`] if serialization fails or if writing fails with any error
/// other than [`io::ErrorKind::BrokenPipe`].
pub fn write_json_line<W: Write, T: Serialize>(writer: &mut W, value: &T) -> io::Result<bool> {
    let mut rendered = serde_json::to_string(value).map_err(|err| {
        return io::Error::new(io::ErrorKind::InvalidData, err);
    })?;
    rendered.push('\n');
    return write_broken_pipe_safe(writer, rendered.as_bytes());
}

pub(crate) fn write_broken_pipe_safe<W: Write>(writer: &mut W, bytes: &[u8]) -> io::Result<bool> {
    if let Err(err) = writer.write_all(bytes) {
        if is_broken_pipe(&err) {
            return Ok(false);
        }
        return Err(err);
    }
    if let Err(err) = writer.flush() {
        if is_broken_pipe(&err) {
            return Ok(false);
        }
        return Err(err);
    }
    return Ok(true);
}

/// Returns `true` when `err` represents a closed downstream pipe (`BrokenPipe`).
#[must_use]
pub fn is_broken_pipe(err: &io::Error) -> bool {
    return err.kind() == io::ErrorKind::BrokenPipe;
}

/// Maps an [`io::Error`] to a semantic process exit code (`141` for broken pipe, `1` otherwise).
#[must_use]
pub fn exit_code_for_io(err: &io::Error) -> i32 {
    if is_broken_pipe(err) {
        return EXIT_SIGPIPE;
    }
    return EXIT_ERROR;
}
