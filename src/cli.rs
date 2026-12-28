//! Clap command boundary preparation, tree validation, parsing, and JSON output helpers.

use std::any::TypeId;
use std::collections::BTreeMap;
use std::env;
use std::ffi::{OsStr, OsString};
use std::io::{self, IsTerminal, Write};
use std::ops::ControlFlow;
use std::ptr;

use clap::error::{ContextKind, ContextValue, ErrorKind};
use clap::{Arg, ArgAction, ArgMatches, ColorChoice, Command, Id, Parser};
use serde::{Deserialize, Serialize};
use thiserror::Error;

#[cfg(feature = "completion")]
use crate::completion::{self, Completion, Shell};
use crate::help;
use crate::term::{color_enabled, escape_controls, escape_json};
use crate::version::VersionInfo;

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

/// JSON error code for a command line that could not be parsed or validated.
pub const CODE_INVALID_ARGUMENT: &str = "invalid_argument";

/// JSON error code for a command group invoked without a subcommand.
pub const CODE_MISSING_SUBCOMMAND: &str = "missing_subcommand";

/// JSON error code for a failure inside the program itself.
pub const CODE_INTERNAL_ERROR: &str = "internal_error";

const HOVER_WIDTH: usize = 80;

// The long names of the flags whose value `json` selects JSON.
pub(crate) const FORMAT_FLAGS: [&str; 2] = ["format", "output"];

/// Options controlling how [`prepare_with`] normalizes a [`Command`] tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrepareOptions {
    /// When `true`, the root command keeps `subcommand_required(false)` and
    /// `arg_required_else_help(false)` so bare invocation can run a default action.
    pub default_action_root: bool,
    /// When `true`, the root command runs with flags alone, while a root without any
    /// argument prints its help and exits `2`.
    pub flag_action_root: bool,
    /// Whether the command line, environment and defaults can make errors JSON.
    /// `true` by default.
    pub json_errors: bool,
    /// Titles of root command headings with the commands under each.
    pub command_headings: Vec<(String, Vec<String>)>,
    /// Version of the root command, which adds `-V` and `--version` to it.
    pub version: Option<VersionInfo>,
    /// Offers shell completion scripts, which encore's parse functions and runner
    /// answer.
    #[cfg(feature = "completion")]
    pub completion: Option<Completion>,
    /// The shells `completion` offers; empty stands for Bash, Zsh and Fish.
    #[cfg(feature = "completion")]
    pub completion_shells: Vec<Shell>,
}

impl Default for PrepareOptions {
    fn default() -> Self {
        return Self::new();
    }
}

impl PrepareOptions {
    /// Creates default preparation options.
    #[must_use]
    pub const fn new() -> Self {
        return Self {
            default_action_root: false,
            flag_action_root: false,
            json_errors: true,
            command_headings: Vec::new(),
            version: None,
            #[cfg(feature = "completion")]
            completion: None,
            #[cfg(feature = "completion")]
            completion_shells: Vec::new(),
        };
    }

    /// Configures whether the root command executes a default action when invoked bare.
    #[must_use]
    pub const fn default_action_root(mut self, enabled: bool) -> Self {
        self.default_action_root = enabled;
        return self;
    }

    /// Configures whether the root command runs with flags alone and shows help
    /// without any argument.
    #[must_use]
    pub const fn flag_action_root(mut self, enabled: bool) -> Self {
        self.flag_action_root = enabled;
        return self;
    }

    /// Sets whether `--json`, `--format json`, `--output json`, or their environment
    /// variables and defaults, make errors JSON.
    #[must_use]
    pub const fn json_errors(mut self, enabled: bool) -> Self {
        self.json_errors = enabled;
        return self;
    }

    /// Lists the named root commands under `title` in help. Call it once per heading.
    #[must_use]
    pub fn command_heading<I, S>(mut self, title: impl Into<String>, names: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let names = names.into_iter().map(Into::into).collect();
        self.command_headings.push((title.into(), names));
        return self;
    }

    /// Sets the shells that `completion` offers.
    #[cfg(feature = "completion")]
    #[must_use]
    pub fn completion_shells(mut self, shells: &[Shell]) -> Self {
        self.completion_shells = shells.to_vec();
        return self;
    }

    /// Sets the version information printed for `--version`, as text or JSON.
    #[must_use]
    pub fn version(mut self, info: VersionInfo) -> Self {
        self.version = Some(info);
        return self;
    }
}

/// Normalizes a Clap [`Command`] tree for consistent `--help` and error boundaries.
///
/// Recursively disables Clap's default `-h` help binding so `-h` stays free everywhere,
/// attaches a global `--help` flag, configures parent groups with subcommands to show
/// group help on bare invocation, and gives leaf commands concise usage errors
/// for missing arguments. A group marked with
/// [`Command::subcommand_negates_reqs`] also runs bare and keeps doing so.
///
/// Parsing through this module renders help that never shows an environment value,
/// unless the command sets its own help or template. Usage lines take the command's
/// name or `bin_name`, not the file's.
#[must_use]
pub fn prepare(cmd: Command) -> Command {
    return prepare_with(cmd, PrepareOptions::default());
}

/// Normalizes a Clap [`Command`] tree with explicit [`PrepareOptions`].
#[must_use]
pub fn prepare_with(cmd: Command, opts: PrepareOptions) -> Command {
    let prepared = prepare_node(cmd, true, &opts);

    #[cfg(feature = "completion")]
    if let Some(style) = opts.completion {
        return completion::offer(prepared, style, &opts.completion_shells);
    }
    return prepared;
}

fn prepare_node(cmd: Command, is_root: bool, opts: &PrepareOptions) -> Command {
    let has_subcommands = cmd.has_subcommands();
    let mut cmd = cmd.disable_help_flag(true);

    if has_subcommands {
        let runs_bare = cmd.is_subcommand_negates_reqs_set();

        if runs_bare || is_root && (opts.default_action_root || opts.flag_action_root) {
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
                    .help_heading(None::<&str>)
                    // Clap's generated `--version` sorts at 999.
                    .display_order(1000)
                    .help("Show help"),
            );
        }
        if let Some(info) = &opts.version {
            cmd = cmd.version(info.to_string());
        }
    }

    return cmd.mut_args(|arg| {
        return arg.hide_env_values(true);
    });
}

/// The help of the command at `path`, as `<app> <path> --help` prints it on a terminal
/// `width` columns wide, or 80 without one, always without color.
///
/// `path` holds the command names or aliases below the root. Returns `None` when there
/// is no such command.
#[must_use]
pub fn render_help(
    command: &Command,
    path: &[&str],
    options: PrepareOptions,
    width: Option<usize>,
) -> Option<String> {
    let headings = options.command_headings.clone();
    let mut built = prepare_with(command.clone(), options);
    built.build();

    let mut chain = vec![&built];
    let mut current = &built;

    for name in path {
        current = find_subcommand(current, name)?;
        chain.push(current);
    }

    return Some(help::render_plain(
        &chain,
        &headings,
        width.unwrap_or(HOVER_WIDTH),
    ));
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
    /// A long flag does not have the same short flag everywhere.
    #[error(
        "'--{long}' has {} on '{command}' but '-{expected}' on '{expected_command}'",
        .found.map_or_else(|| return "no short flag".to_owned(), |short| return format!("'-{short}'"))
    )]
    ShortFlagInconsistency {
        /// The long flag without its dashes.
        long: String,
        /// Command path where the flag differs.
        command: String,
        /// The short flag it has there, if any.
        found: Option<char>,
        /// The short flag it has on `expected_command`.
        expected: char,
        /// Command path where the flag first has a short flag.
        expected_command: String,
    },
}

/// Validates a Clap [`Command`] tree for `-h` bound to help and for short flags that
/// drift or are missing on some commands.
///
/// Hidden items and the `tail` and `grep` letters under `logs` are exempt.
///
/// # Errors
///
/// Returns every [`CommandTreeError`] found across the root and all subcommands.
pub fn validate_command_tree(cmd: &Command) -> Result<(), Vec<CommandTreeError>> {
    let mut walk = TreeWalk::default();
    let root_name = cmd.get_name().to_owned();

    walk.inspect(cmd, &root_name, Scope::default());
    walk.check_long_flags();

    if walk.errors.is_empty() {
        return Ok(());
    }

    return Err(walk.errors);
}

// What the commands above a command decide about its short flags.
#[derive(Clone, Copy, Default)]
struct Scope {
    in_logs: bool,
    hidden: bool,
}

#[derive(Default)]
struct TreeWalk {
    errors: Vec<CommandTreeError>,
    // The first concept and command seen for each short flag.
    shorts: BTreeMap<char, (String, String)>,
    // The short flag and command of every use of each long flag.
    longs: BTreeMap<String, Vec<(Option<char>, String)>>,
}

impl TreeWalk {
    fn inspect(&mut self, cmd: &Command, path: &str, above: Scope) {
        let scope = Scope {
            in_logs: above.in_logs || cmd.get_name() == "logs",
            hidden: above.hidden || cmd.is_hide_set(),
        };

        if !cmd.is_disable_help_flag_set() {
            self.errors.push(CommandTreeError::ShortHelpBound {
                command: path.to_owned(),
            });
        }

        for arg in cmd.get_arguments() {
            let short = arg.get_short();

            if short == Some('h')
                && (matches!(arg.get_action(), ArgAction::Help | ArgAction::HelpShort)
                    || arg.get_long() == Some("help"))
            {
                self.errors.push(CommandTreeError::ShortHelpBound {
                    command: path.to_owned(),
                });
                continue;
            }

            let logs_letter = scope.in_logs
                && arg
                    .get_long()
                    .zip(short)
                    .is_some_and(|(long, short)| return is_logs_flag(long, short));
            let hidden = scope.hidden || arg.is_hide_set();

            if logs_letter {
                continue;
            }
            if let Some(short) = short.filter(|&short| return !hidden || short == 'h') {
                self.check_short_flag(short, arg, path);
            }

            let generated = matches!(
                arg.get_action(),
                ArgAction::Help | ArgAction::HelpShort | ArgAction::HelpLong | ArgAction::Version
            ) || arg.get_long() == Some("help");

            if let Some(long) = arg.get_long().filter(|_| return !hidden && !generated) {
                self.longs
                    .entry(long.to_owned())
                    .or_default()
                    .push((short, path.to_owned()));
            }
        }

        for sub in cmd.get_subcommands() {
            if sub.get_name() == "help" {
                continue;
            }
            let child_path = format!("{path} {}", sub.get_name());
            self.inspect(sub, &child_path, scope);
        }
    }

    fn check_short_flag(&mut self, short: char, arg: &Arg, path: &str) {
        let concept = arg.get_long().unwrap_or_else(|| {
            return arg.get_id().as_str();
        });

        if let Some((prev_concept, prev_command)) = self.shorts.get(&short) {
            if prev_concept != concept {
                self.errors.push(CommandTreeError::ShortFlagDrift {
                    short,
                    first_concept: prev_concept.clone(),
                    first_command: prev_command.clone(),
                    second_concept: concept.to_owned(),
                    second_command: path.to_owned(),
                });
            }
        } else {
            self.shorts
                .insert(short, (concept.to_owned(), path.to_owned()));
        }
    }

    fn check_long_flags(&mut self) {
        for (long, uses) in &self.longs {
            let Some((expected, expected_command)) = uses.iter().find_map(|(short, command)| {
                return short.map(|short| return (short, command));
            }) else {
                continue;
            };
            for (found, command) in uses {
                if *found != Some(expected) {
                    self.errors.push(CommandTreeError::ShortFlagInconsistency {
                        long: long.clone(),
                        command: command.clone(),
                        found: *found,
                        expected,
                        expected_command: expected_command.clone(),
                    });
                }
            }
        }
    }
}

// The `logs` namespace keeps the letters of `tail` and `grep`.
fn is_logs_flag(long: &str, short: char) -> bool {
    return matches!(
        (long, short),
        ("lines", 'n')
            | ("level", 'l')
            | ("since", 's')
            | ("grep", 'g')
            | ("ignore-case", 'i')
            | ("component", 'c')
            | ("watch", 'w')
    );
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
        let details: Vec<String> = violations
            .iter()
            .map(|violation| return format!("  - {violation}"))
            .collect();
        assert!(
            violations.is_empty(),
            "command tree validation failed:\n{}",
            details.join("\n")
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
            // A failed write to stderr has nowhere left to be reported.
            drop(err_stream.write_all(self.stderr.as_bytes()));
            drop(err_stream.flush());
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
///
/// Like every parse function here, it returns text ready to print: an error is colored
/// as [`App`](crate::run::App) colors it when standard error is a terminal that takes
/// color, and is plain otherwise.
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
    let extract = |matches: ArgMatches| return T::from_arg_matches(&matches);
    let (_, outcome) = parse_invocation(T::command(), &args, opts, extract, true);
    return outcome;
}

/// Parses process arguments for a [`Command`] built at runtime, with [`prepare`] applied.
#[must_use]
pub fn parse_command(cmd: Command) -> ParseOutcome<ArgMatches> {
    return parse_command_from(cmd, env::args_os());
}

/// Parses process arguments for a [`Command`] with explicit [`PrepareOptions`].
#[must_use]
pub fn parse_command_with(cmd: Command, opts: PrepareOptions) -> ParseOutcome<ArgMatches> {
    return parse_command_from_with(cmd, env::args_os(), opts);
}

/// Parses an iterator of arguments for a [`Command`], with [`prepare`] applied.
#[must_use]
pub fn parse_command_from<I, S>(cmd: Command, itr: I) -> ParseOutcome<ArgMatches>
where
    I: IntoIterator<Item = S>,
    S: Into<OsString>,
{
    return parse_command_from_with(cmd, itr, PrepareOptions::default());
}

/// Parses an iterator of arguments for a [`Command`] with explicit [`PrepareOptions`].
#[must_use]
pub fn parse_command_from_with<I, S>(
    cmd: Command,
    itr: I,
    opts: PrepareOptions,
) -> ParseOutcome<ArgMatches>
where
    I: IntoIterator<Item = S>,
    S: Into<OsString>,
{
    let args: Vec<OsString> = itr.into_iter().map(Into::into).collect();
    let (_, outcome) = parse_invocation(cmd, &args, opts, Ok, true);
    return outcome;
}

// What `parse_command_from_with` does, with errors left plain.
#[cfg(feature = "testing")]
pub(crate) fn parse_command_uncolored(
    cmd: Command,
    args: &[OsString],
    opts: PrepareOptions,
) -> ParseOutcome<ArgMatches> {
    let (_, outcome) = parse_invocation(cmd, args, opts, Ok, false);
    return outcome;
}

// The one text layout of an error, for parse errors and a handler's failures.
pub(crate) fn render_error(
    color: bool,
    app_name: &str,
    message: &str,
    usage: Option<&str>,
    hint: Option<&str>,
) -> String {
    let paint = |style: &str, text: String| {
        if color {
            return format!("{style}{text}\x1b[0m");
        }
        return text;
    };

    let name = paint("\x1b[1;31m", format!("{app_name}:"));
    let mut text = format!("{name} {}\n", escape_lines(message));
    if let Some(usage) = usage {
        text.push('\n');
        text.push_str(usage.trim_end());
        text.push('\n');
    }
    if let Some(hint) = hint {
        text.push('\n');
        text.push_str(&paint("\x1b[2m", escape_lines(hint)));
        text.push('\n');
    }
    return text;
}

// Escapes control characters but keeps the text's line breaks.
fn escape_lines(text: &str) -> String {
    return text
        .lines()
        .map(|line| return escape_controls(line).into_owned())
        .collect::<Vec<_>>()
        .join("\n");
}

// What the runner needs to know about an invocation to report its failures.
pub(crate) struct Invocation {
    pub(crate) json: bool,
    pub(crate) app_name: String,
    pub(crate) command_path: String,
    // Whether error text is styled.
    pub(crate) color: bool,
    root: Command,
    path: Vec<String>,
}

impl Invocation {
    pub(crate) fn usage(&self) -> String {
        let mut chain = vec![&self.root];

        let mut current = &self.root;
        for name in &self.path {
            let Some(sub) = current.find_subcommand(name) else {
                break;
            };
            chain.push(sub);
            current = sub;
        }
        return help::usage(&chain);
    }
}

pub(crate) fn parse_invocation<T>(
    cmd: Command,
    args: &[OsString],
    opts: PrepareOptions,
    extract: impl FnOnce(ArgMatches) -> Result<T, clap::Error>,
    styled: bool,
) -> (Invocation, ParseOutcome<T>) {
    let version = opts.version.clone();
    #[cfg(feature = "completion")]
    let style = opts.completion;
    #[cfg(feature = "completion")]
    let shells = opts.completion_shells.clone();
    let headings = opts.command_headings.clone();
    let flag_action_root = opts.flag_action_root;
    let json_errors = opts.json_errors;
    let cmd = prepare_with(cmd, opts);

    let mut built = cmd.clone();
    built.build();
    let mut scan = scan_command_args(&built, args, &headings);
    scan.json_errors = json_errors && scan.json_mode;

    let json = scan.json_errors;
    let color = styled
        && built.get_color() != ColorChoice::Never
        && color_enabled(io::stderr().is_terminal());
    let command_path = scan.cmd_path.clone();
    let path: Vec<String> = scan
        .commands
        .iter()
        .skip(1)
        .map(|command| return command.get_name().to_owned())
        .collect();

    #[cfg(feature = "completion")]
    let completed = style.and_then(|style| {
        return completion_output(&cmd, args, (style, &shells), &scan, version.as_ref(), color);
    });
    #[cfg(not(feature = "completion"))]
    let completed = None;
    let bare_root = flag_action_root && args.len() <= usize::from(!built.is_no_binary_name_set());

    let outcome = if bare_root {
        ParseOutcome::Exit(missing_output(&scan, "No subcommand or flag given"))
    } else if let Some(output) = completed {
        ParseOutcome::Exit(output)
    } else if scan.asks_help_of_help_topic {
        ParseOutcome::Exit(help_output(&scan.help_chain, scan.headings, EXIT_OK))
    } else {
        match cmd.try_get_matches_from(args).and_then(extract) {
            Ok(parsed) => ParseOutcome::Parsed(parsed),
            Err(err) => ParseOutcome::Exit(format_clap_error(&scan, err, version.as_ref(), color)),
        }
    };

    let invocation = Invocation {
        json,
        app_name: built.get_name().to_owned(),
        command_path,
        color,
        root: built,
        path,
    };
    return (invocation, outcome);
}

#[cfg(feature = "completion")]
fn completion_output(
    cmd: &Command,
    args: &[OsString],
    (style, shells): (Completion, &[Shell]),
    scan: &CommandScan<'_>,
    version: Option<&VersionInfo>,
    color: bool,
) -> Option<ExitOutput> {
    if let Some(message) = completion::conflict(cmd, style) {
        let stderr = if scan.json_errors {
            JsonError::new(CODE_INTERNAL_ERROR, message).to_json_pretty_line()
        } else {
            render_error(color, scan.root_cmd.get_name(), &message, None, None)
        };
        return Some(ExitOutput {
            stdout: String::new(),
            stderr,
            exit_code: EXIT_ERROR,
        });
    }

    let request = completion::Request {
        command: scan
            .commands
            .get(1)
            .map(|command| return command.get_name()),
        flag_value: scan.completion_value.as_deref(),
        help: scan
            .seen
            .iter()
            .any(|seen| return matches!(seen.arg.get_action(), ArgAction::Help)),
    };
    let answer = completion::answer(cmd, args, (style, shells), &request)?;
    return Some(match answer {
        Ok(stdout) => ExitOutput {
            stdout,
            stderr: String::new(),
            exit_code: EXIT_OK,
        },
        Err(error) => format_clap_error(scan, error, version, color),
    });
}

fn help_output(
    chain: &[&Command],
    headings: &[(String, Vec<String>)],
    exit_code: i32,
) -> ExitOutput {
    return ExitOutput {
        stdout: help::render(chain, headings),
        stderr: String::new(),
        exit_code,
    };
}

struct CommandScan<'cmd> {
    cmd_path: String,
    root_cmd: &'cmd Command,
    leaf_cmd: &'cmd Command,
    version_cmd: Option<&'cmd Command>,
    // Set when `--help` follows the `help` command, which Clap does not handle.
    asks_help_of_help_topic: bool,
    // The commands down to the one whose help was asked for.
    help_chain: Vec<&'cmd Command>,
    // What the command line selects, and whether errors follow it.
    json_mode: bool,
    json_errors: bool,
    headings: &'cmd [(String, Vec<String>)],
    // The commands the invocation passed through, the arguments given on the command
    // line, and the command line itself.
    commands: Vec<&'cmd Command>,
    seen: Vec<SeenArg<'cmd>>,
    args: &'cmd [OsString],
    #[cfg(feature = "completion")]
    completion_value: Option<String>,
}

#[derive(Clone, Copy)]
struct SeenArg<'cmd> {
    command: &'cmd Command,
    arg: &'cmd Arg,
}

#[derive(Clone, Copy)]
enum Expecting<'cmd> {
    Nothing,
    OptionValues { arg: &'cmd Arg, remaining: usize },
    PositionalValues(&'cmd Arg),
}

#[derive(Clone, Copy)]
struct HelpRequest<'cmd> {
    parent: &'cmd Command,
    target: Option<&'cmd Command>,
}

// Mirrors the state of clap's parse loop, but carries on past errors so that a
// later `--json` is still seen.
struct Scanner<'cmd> {
    current: &'cmd Command,
    path: Vec<String>,
    expecting: Expecting<'cmd>,
    position: usize,
    valid_arg_found: bool,
    descending: bool,
    help: Option<HelpRequest<'cmd>>,
    // The commands to the parent of `help` and then the topics named after it.
    topics: Vec<&'cmd Command>,
    // The commands to the first one given a help flag.
    flag_help: Option<Vec<&'cmd Command>>,
    asks_help_of_help_topic: bool,
    version_cmd: Option<&'cmd Command>,
    json_flag: Option<bool>,
    // A `--json` given to a group that only the commands below it take.
    group_json: Option<bool>,
    commands: Vec<&'cmd Command>,
    seen: Vec<SeenArg<'cmd>>,
    #[cfg(feature = "completion")]
    completion_value: Option<String>,
}

impl<'cmd> Scanner<'cmd> {
    fn new(root: &'cmd Command) -> Self {
        return Self {
            current: root,
            path: vec![root.get_name().to_owned()],
            expecting: Expecting::Nothing,
            position: 1,
            valid_arg_found: false,
            descending: true,
            help: None,
            topics: Vec::new(),
            flag_help: None,
            asks_help_of_help_topic: false,
            version_cmd: None,
            json_flag: None,
            group_json: None,
            commands: vec![root],
            seen: Vec::new(),
            #[cfg(feature = "completion")]
            completion_value: None,
        };
    }

    fn step(&mut self, token: &OsStr, next: Option<&OsStr>) -> ControlFlow<()> {
        let may_be_subcommand = matches!(self.expecting, Expecting::Nothing)
            || self.current.is_subcommand_precedence_over_arg_set();
        if self.help.is_none()
            && self.descending
            && may_be_subcommand
            && let Some(sub) = token.to_str().and_then(|name| {
                return self.matching_subcommand(name);
            })
        {
            self.enter(sub);
            return ControlFlow::Continue(());
        }

        let text = token.to_string_lossy();
        let takes_hyphen = self
            .pending_arg()
            .is_some_and(Arg::is_allow_hyphen_values_set);

        if text == "--" {
            if !takes_hyphen {
                return ControlFlow::Break(());
            }
        } else if let Some(body) = text.strip_prefix("--") {
            if !takes_hyphen && self.long_flag(body) {
                return ControlFlow::Continue(());
            }
        } else if let Some(body) = text.strip_prefix('-')
            && !body.is_empty()
            && !self.is_hyphen_value(body)
        {
            self.short_flags(body);
            return ControlFlow::Continue(());
        }

        return self.value(token, next);
    }

    fn flag_cmd(&self) -> &'cmd Command {
        return self.help.map_or(self.current, |help| {
            return help.parent;
        });
    }

    fn pending_arg(&self) -> Option<&'cmd Arg> {
        return match self.expecting {
            Expecting::Nothing => None,
            Expecting::OptionValues { arg, .. } | Expecting::PositionalValues(arg) => Some(arg),
        };
    }

    fn matching_subcommand(&self, name: &str) -> Option<&'cmd Command> {
        if self.current.is_args_conflicts_with_subcommands_set() && self.valid_arg_found {
            return None;
        }
        return find_subcommand(self.current, name);
    }

    fn enter(&mut self, sub: &'cmd Command) {
        self.path.push(sub.get_name().to_owned());
        if sub.get_name() == "help" && !self.current.is_disable_help_subcommand_set() {
            self.help = Some(HelpRequest {
                parent: self.current,
                target: None,
            });
            self.topics = self.commands.clone();
        }
        self.current = sub;
        self.commands.push(sub);
        self.expecting = Expecting::Nothing;
        self.position = 1;
        self.valid_arg_found = false;
    }

    // Returns `false` when clap would read the token as a value instead.
    fn long_flag(&mut self, body: &str) -> bool {
        if body == "help" {
            self.request_help_of_help_topic();
        }

        let (name, attached) = match body.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (body, None),
        };

        if let Some(arg) = find_long_arg(self.flag_cmd(), name) {
            self.see_flag(arg, attached);
            return true;
        }

        if self.help.is_none() && self.descending {
            let flag_subcommand = self.current.get_subcommands().find(|sub| {
                return sub.get_long_flag() == Some(name)
                    || sub.get_all_long_flag_aliases().any(|alias| {
                        return alias == name;
                    });
            });
            if let Some(sub) = flag_subcommand {
                self.enter(sub);
                return true;
            }
        }

        let positional_takes_it = find_positional(self.current, self.position)
            .is_some_and(|arg| return arg.is_allow_hyphen_values_set() && !arg.is_last_set());
        if positional_takes_it {
            return false;
        }

        if name == "json" && self.help.is_none() && takes_json_below(self.current) {
            self.group_json = Some(attached.is_none_or(is_truthy));
        }

        self.expecting = Expecting::Nothing;
        return true;
    }

    fn request_help_of_help_topic(&mut self) {
        if self.help.is_some() && self.descending {
            self.asks_help_of_help_topic = true;
        }
    }

    // What `--help` after `help` describes: the topic, or `help` itself without one.
    fn help_chain(&self) -> Vec<&'cmd Command> {
        let Some(help) = self.help else {
            return self
                .flag_help
                .clone()
                .unwrap_or_else(|| return self.commands.clone());
        };
        if help.target.is_none() && self.asks_help_of_help_topic {
            return self.commands.clone();
        }
        return self.topics.clone();
    }

    fn is_hyphen_value(&self, body: &str) -> bool {
        let negative_number = is_number(body);
        let taken_by_pending = self.pending_arg().is_some_and(|arg| {
            return arg.is_allow_hyphen_values_set()
                || (negative_number && arg.is_allow_negative_numbers_set());
        });
        if taken_by_pending {
            return true;
        }

        let Some(arg) = find_positional(self.current, self.position) else {
            return false;
        };
        if negative_number && arg.is_allow_negative_numbers_set() {
            return true;
        }
        return arg.is_allow_hyphen_values_set()
            && !arg.is_last_set()
            && body.chars().any(|short| {
                return find_short_arg(self.flag_cmd(), short).is_none();
            });
    }

    fn short_flags(&mut self, body: &str) {
        self.expecting = Expecting::Nothing;

        let mut chars = body.chars();
        while let Some(short) = chars.next() {
            let Some(arg) = find_short_arg(self.flag_cmd(), short) else {
                if self.help.is_none() && self.descending {
                    let flag_subcommand = self.current.get_subcommands().find(|sub| {
                        return sub.get_short_flag() == Some(short)
                            || sub.get_all_short_flag_aliases().any(|alias| {
                                return alias == short;
                            });
                    });
                    if let Some(sub) = flag_subcommand {
                        self.enter(sub);
                    }
                }

                continue;
            };

            let rest = chars.as_str();

            if max_values(arg) == 0 {
                self.see_flag(arg, None);
                continue;
            }
            if rest.is_empty() {
                self.see_flag(arg, None);
            } else if let Some(value) = rest.strip_prefix('=') {
                self.see_flag(arg, Some(value));
            } else if arg.is_require_equals_set() {
                self.see_flag(arg, None);
                if arg.get_num_args().is_some_and(|range| {
                    return range.min_values() == 0;
                }) {
                    continue;
                }
            } else {
                self.see_flag(arg, Some(rest));
            }

            return;
        }
    }

    fn see_flag(&mut self, arg: &'cmd Arg, attached: Option<&str>) {
        self.valid_arg_found = true;
        self.seen.push(SeenArg {
            command: self.flag_cmd(),
            arg,
        });
        if matches!(arg.get_action(), ArgAction::Version) {
            let cmd = self.flag_cmd();
            self.version_cmd.get_or_insert(cmd);
        }

        if matches!(
            arg.get_action(),
            ArgAction::Help | ArgAction::HelpShort | ArgAction::HelpLong
        ) && self.flag_help.is_none()
        {
            self.flag_help = Some(self.commands.clone());
        }
        if is_json_switch(arg) {
            self.json_flag = Some(attached.is_none_or(is_truthy));
        }
        if let Some(value) = attached {
            self.see_value(arg, value);
        }

        let remaining = max_values(arg);
        self.expecting = if attached.is_none() && remaining > 0 && !arg.is_require_equals_set() {
            Expecting::OptionValues { arg, remaining }
        } else {
            Expecting::Nothing
        };
    }

    fn see_value(&mut self, arg: &Arg, value: &str) {
        #[cfg(feature = "completion")]
        if arg.get_id() == completion::argument_id() {
            self.completion_value = Some(value.to_owned());
        }
        if is_json_format_arg(arg) {
            self.json_flag = Some(selects_json(value));
        }
    }

    fn value(&mut self, token: &OsStr, next: Option<&OsStr>) -> ControlFlow<()> {
        if let Expecting::OptionValues { arg, remaining } = self.expecting {
            self.expecting = Expecting::Nothing;
            if !is_terminator(arg, token) {
                self.see_value(arg, &token.to_string_lossy());
                if remaining > 1 {
                    self.expecting = Expecting::OptionValues {
                        arg,
                        remaining: remaining - 1,
                    };
                }
            }
            return ControlFlow::Continue(());
        }

        if let Some(help) = self.help {
            self.help_topic(help, token);
            return ControlFlow::Continue(());
        }

        return self.positional_value(token, next);
    }

    fn help_topic(&mut self, help: HelpRequest<'cmd>, token: &OsStr) {
        if !self.descending {
            return;
        }

        let search_root = help.target.unwrap_or(help.parent);
        let Some(sub) = token.to_str().and_then(|name| {
            return find_subcommand(search_root, name);
        }) else {
            self.descending = false;
            return;
        };

        self.help = Some(HelpRequest {
            target: Some(sub),
            ..help
        });
        self.topics.push(sub);
        self.current = sub;
    }

    fn positional_value(&mut self, token: &OsStr, next: Option<&OsStr>) -> ControlFlow<()> {
        self.skip_to_last_positional(next);

        let Some(arg) = find_positional(self.current, self.position) else {
            if self.current.is_allow_external_subcommands_set() {
                return ControlFlow::Break(());
            }
            self.descending = false;
            self.expecting = Expecting::Nothing;
            return ControlFlow::Continue(());
        };

        // A `last` positional is only reachable after `--`, where the scan stops.
        if arg.is_last_set() {
            self.expecting = Expecting::Nothing;
            return ControlFlow::Continue(());
        }

        self.valid_arg_found = true;
        self.seen.push(SeenArg {
            command: self.current,
            arg,
        });
        let terminated = is_terminator(arg, token);

        if !terminated && is_multiple(arg) {
            self.expecting = Expecting::PositionalValues(arg);
        } else {
            self.expecting = Expecting::Nothing;
            self.position += 1;
        }

        if arg.is_trailing_var_arg_set() {
            return ControlFlow::Break(());
        }
        return ControlFlow::Continue(());
    }

    // Clap gives the current value to the last positional when the one before it
    // cannot take it: `allow_missing_positional`, or `<src>... <dst>`.
    fn skip_to_last_positional(&mut self, next: Option<&OsStr>) {
        let count = self.current.get_positionals().count();

        if self.position + 1 != count {
            return;
        }

        let multiple_before_last = self.current.get_positionals().any(|arg| {
            return is_multiple(arg) && arg.get_index() != Some(count);
        }) && self
            .current
            .get_positionals()
            .last()
            .is_some_and(|arg| return !arg.is_last_set());
        if !multiple_before_last && !self.current.is_allow_missing_positional_set() {
            return;
        }

        let Some(arg) = find_positional(self.current, self.position) else {
            return;
        };
        if arg.get_value_terminator().is_some() {
            return;
        }

        let skip = next.is_none_or(|next| {
            let text = next.to_string_lossy();
            let is_flag = text.starts_with('-')
                && text != "-"
                && text != "--"
                && !arg.is_allow_hyphen_values_set()
                && !(arg.is_allow_negative_numbers_set()
                    && text.strip_prefix('-').is_some_and(is_number));
            return is_flag
                || next.to_str().is_some_and(|name| {
                    return self.matching_subcommand(name).is_some();
                });
        });

        if skip {
            self.position += 1;
        }
    }
}

fn takes_json_below(cmd: &Command) -> bool {
    return cmd.get_subcommands().any(|sub| {
        return sub.get_arguments().any(is_json_switch) || takes_json_below(sub);
    });
}

fn scan_command_args<'cmd>(
    built: &'cmd Command,
    args: &'cmd [OsString],
    headings: &'cmd [(String, Vec<String>)],
) -> CommandScan<'cmd> {
    let mut scanner = Scanner::new(built);
    let binary_names = usize::from(!built.is_no_binary_name_set());
    let mut tokens = args.iter().skip(binary_names).peekable();

    while let Some(token) = tokens.next() {
        let next = tokens.peek().map(|next| return next.as_os_str());
        if scanner.step(token, next).is_break() {
            break;
        }
    }

    let help_chain = scanner.help_chain();
    // It counts only where the run ends at a group.
    let group_json = scanner
        .group_json
        .filter(|_| return scanner.current.has_subcommands());
    let json_mode = scanner
        .json_flag
        .or(group_json)
        .unwrap_or_else(|| return default_json_mode(scanner.flag_cmd()));

    return CommandScan {
        cmd_path: scanner.path.join(" "),
        root_cmd: built,
        leaf_cmd: scanner.current,
        version_cmd: scanner.version_cmd,
        asks_help_of_help_topic: scanner.asks_help_of_help_topic,
        help_chain,
        json_mode,
        json_errors: json_mode,
        headings,
        commands: scanner.commands,
        seen: scanner.seen,
        args,
        #[cfg(feature = "completion")]
        completion_value: scanner.completion_value,
    };
}

// The JSON mode that the environment or default values of `cmd` select.
fn default_json_mode(cmd: &Command) -> bool {
    return cmd.get_arguments().any(|arg| {
        let json_flag = is_json_switch(arg);

        if !json_flag && !is_json_format_arg(arg) {
            return false;
        }

        let from_env = arg.get_env().and_then(env::var_os);
        let value: Option<&OsStr> = from_env.as_deref().or_else(|| {
            return arg
                .get_default_values()
                .first()
                .map(|value| return &**value);
        });

        return value.is_some_and(|value| {
            let text = value.to_string_lossy();

            if json_flag {
                return is_truthy(&text);
            }
            return selects_json(&text);
        });
    });
}

pub(crate) fn selects_json(value: &str) -> bool {
    return value.eq_ignore_ascii_case("json");
}

fn is_truthy(value: &str) -> bool {
    return !["", "false", "f", "no", "n", "off", "0"]
        .iter()
        .any(|falsey| {
            return value.eq_ignore_ascii_case(falsey);
        });
}

// `--json` alone or with an optional boolean, not a `--json <file>`.
fn is_json_switch(arg: &Arg) -> bool {
    return arg.get_long() == Some("json")
        && (max_values(arg) == 0
            || !arg.get_action().takes_values()
            || arg.get_value_parser().type_id() == TypeId::of::<bool>());
}

// `--format`, free-form or listing `json`, or `--output` listing it, as a free-form
// `--output` names a file.
fn is_json_format_arg(arg: &Arg) -> bool {
    let long = arg.get_long();
    if !long.is_some_and(|long| return FORMAT_FLAGS.contains(&long)) || max_values(arg) == 0 {
        return false;
    }

    let possible = arg.get_possible_values();
    if possible.is_empty() {
        return long == Some("format");
    }
    return possible.iter().any(|value| {
        return value.matches("json", true);
    });
}

fn max_values(arg: &Arg) -> usize {
    return arg.get_num_args().map_or(1, |range| {
        return range.max_values();
    });
}

fn is_multiple(arg: &Arg) -> bool {
    let multiple_values = arg.get_num_args().is_some_and(|range| {
        return range.min_values() != range.max_values() || range.min_values() > 1;
    });
    return multiple_values || matches!(arg.get_action(), ArgAction::Append);
}

fn is_terminator(arg: &Arg, token: &OsStr) -> bool {
    return arg.get_value_terminator().is_some_and(|terminator| {
        return token == OsStr::new(terminator.as_str());
    });
}

// Clap's own test for a negative number, applied to the text after `-`.
fn is_number(text: &str) -> bool {
    let mut seen_dot = false;
    let mut exponent = None;
    for (index, byte) in text.bytes().enumerate() {
        match byte {
            b'0'..=b'9' => {}
            b'.' if !seen_dot && exponent.is_none() && index > 0 => seen_dot = true,
            b'e' | b'E' if exponent.is_none() && index > 0 => exponent = Some(index),
            _ => return false,
        }
    }

    return !text.is_empty() && exponent.is_none_or(|index| return index + 1 != text.len());
}

fn find_positional(cmd: &Command, index: usize) -> Option<&Arg> {
    return cmd.get_positionals().find(|arg| {
        return arg.get_index() == Some(index);
    });
}

fn find_long_arg<'cmd>(cmd: &'cmd Command, name: &str) -> Option<&'cmd Arg> {
    return cmd.get_arguments().find(|arg| {
        return arg.get_long() == Some(name)
            || arg.get_all_aliases().is_some_and(|aliases| {
                return aliases.contains(&name);
            });
    });
}

fn find_short_arg(cmd: &Command, short: char) -> Option<&Arg> {
    return cmd.get_arguments().find(|arg| {
        return arg.get_short() == Some(short)
            || arg.get_all_short_aliases().is_some_and(|aliases| {
                return aliases.contains(&short);
            });
    });
}

fn find_subcommand<'cmd>(cmd: &'cmd Command, token: &str) -> Option<&'cmd Command> {
    return cmd.get_subcommands().find(|sub| {
        return sub.get_name() == token
            || sub.get_all_aliases().any(|alias| {
                return alias == token;
            });
    });
}

fn missing_output(scan: &CommandScan<'_>, message: &str) -> ExitOutput {
    if !scan.json_errors {
        return help_output(&scan.commands, scan.headings, EXIT_USAGE);
    }

    let cmd_path = &scan.cmd_path;
    let hint = format!("Run '{cmd_path} --help' for details.");
    let payload = JsonError::with_hint(CODE_MISSING_SUBCOMMAND, message, hint);
    return ExitOutput {
        stdout: String::new(),
        stderr: payload.to_json_pretty_line(),
        exit_code: EXIT_USAGE,
    };
}

// Puts the names help uses into the parts of `err` that name an argument. Values and
// unknown arguments come from the user and stay as they are.
fn name_arguments_as_help(scan: &CommandScan<'_>, err: &mut clap::Error) {
    if err.kind() == ErrorKind::UnknownArgument {
        return;
    }

    let mut names: Vec<(String, String)> = Vec::new();

    // The deepest command wins where two commands name an argument alike.
    for command in scan.commands.iter().rev() {
        for arg in command.get_arguments() {
            let ours = help::argument_label(arg);
            names.push((arg.to_string(), ours.clone()));
            names.push((arg.clone().required(true).to_string(), ours));
        }
        for group in command.get_groups() {
            names.push(group_names(command, group.get_id()));
        }
    }

    let rename = |name: &String| {
        return names
            .iter()
            .find(|(clap_name, _)| return clap_name == name)
            .map_or_else(|| return name.clone(), |(_, ours)| return ours.clone());
    };

    for kind in [ContextKind::InvalidArg, ContextKind::PriorArg] {
        let renamed = match err.get(kind) {
            Some(ContextValue::String(name)) => ContextValue::String(rename(name)),
            Some(ContextValue::Strings(many)) => {
                ContextValue::Strings(many.iter().map(rename).collect())
            }
            _ => continue,
        };
        err.insert(kind, renamed);
    }
}

// Clap's name of a required group, and help's.
fn group_names(command: &Command, group: &Id) -> (String, String) {
    let mut groups = vec![group];
    let mut members: Vec<&Arg> = Vec::new();

    // Clap's order of nested groups.
    while let Some(id) = groups.pop() {
        let Some(group) = command
            .get_groups()
            .find(|group| return group.get_id() == id)
        else {
            continue;
        };
        for id in group.get_args() {
            if let Some(arg) = command
                .get_arguments()
                .find(|arg| return arg.get_id() == id)
            {
                if !members.iter().any(|member| return member.get_id() == id) {
                    members.push(arg);
                }
            } else {
                groups.push(id);
            }
        }
    }

    let clap_names: Vec<String> = members
        .iter()
        .map(|arg| {
            if !arg.is_positional() {
                return arg.to_string();
            }
            return match arg.get_value_names() {
                Some([name]) => name.to_string(),
                Some(many) => many
                    .iter()
                    .map(|name| return format!("<{name}>"))
                    .collect::<Vec<_>>()
                    .join(" "),
                None => arg.get_id().to_string(),
            };
        })
        .collect();

    return (
        format!("<{}>", clap_names.join("|")),
        help::group_label(&members),
    );
}

fn format_clap_error(
    scan: &CommandScan<'_>,
    mut err: clap::Error,
    version: Option<&VersionInfo>,
    color: bool,
) -> ExitOutput {
    match err.kind() {
        ErrorKind::DisplayVersion if scan.json_mode => {
            return json_version_output(scan, version);
        }
        ErrorKind::DisplayHelp => {
            return help_output(&scan.help_chain, scan.headings, EXIT_OK);
        }
        ErrorKind::DisplayVersion => {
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
        ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand | ErrorKind::MissingSubcommand => {
            return missing_output(scan, "Missing required subcommand");
        }
        _ => {
            let cmd_path = &scan.cmd_path;
            let bin_name = scan.root_cmd.get_name();
            let hint = format!("Run '{cmd_path} --help' for details.");
            let message = rejected_env_message(scan, &err).unwrap_or_else(|| {
                name_arguments_as_help(scan, &mut err);
                return extract_concise_message(&err);
            });

            if scan.json_errors {
                let payload = JsonError::with_hint(CODE_INVALID_ARGUMENT, message, hint);
                let json = payload.to_json_pretty_line();
                return ExitOutput {
                    stdout: String::new(),
                    stderr: json,
                    exit_code: EXIT_USAGE,
                };
            }

            let usage = help::usage(&scan.commands);
            let stderr = render_error(color, bin_name, &message, Some(&usage), Some(&hint));

            return ExitOutput {
                stdout: String::new(),
                stderr,
                exit_code: EXIT_USAGE,
            };
        }
    }
}

// Whether `rejected` is on the command line and is not what the variable holds, for
// spellings the scan does not follow, such as after `--` or an inferred long flag.
fn was_typed(args: &[OsString], arg: &Arg, variable: &str, rejected: Option<&str>) -> bool {
    let Some(rejected) = rejected.filter(|rejected| return !rejected.is_empty()) else {
        return false;
    };
    let from_variable = arg.get_value_delimiter().map_or_else(
        || return variable == rejected,
        |delimiter| {
            return variable
                .split(delimiter)
                .any(|piece| return piece == rejected);
        },
    );
    return !from_variable
        && args
            .iter()
            .skip(1)
            .any(|token| return token.to_string_lossy().ends_with(rejected));
}

// Clap's message repeats the rejected value, and an environment value may be a secret,
// so such a rejection gets a message of its own.
fn rejected_env_message(scan: &CommandScan<'_>, err: &clap::Error) -> Option<String> {
    let context = |kind| {
        return match err.get(kind) {
            Some(ContextValue::String(text)) => Some(text.as_str()),
            _ => None,
        };
    };
    let named = context(ContextKind::InvalidArg);
    let rejected = context(ContextKind::InvalidValue);
    // Clap's other messages, such as for conflicts, hold no values.
    let value_error = matches!(
        err.kind(),
        ErrorKind::InvalidValue | ErrorKind::ValueValidation | ErrorKind::TooManyValues
    );
    let known_name = named.is_some_and(|named| {
        return scan.commands.iter().any(|command| {
            return command
                .get_arguments()
                .any(|arg| return arg.to_string() == named);
        });
    });
    let rendered = err.render().to_string();

    for command in &scan.commands {
        for arg in command.get_arguments() {
            let Some(variable) = arg.get_env() else {
                continue;
            };
            let Some(value) = env::var_os(variable) else {
                continue;
            };
            let value = value.to_string_lossy();
            // A custom parser may report without naming the argument.
            let culprit = if known_name {
                value_error && named.is_some_and(|named| return arg.to_string() == named)
            } else {
                (value_error || named.is_none())
                    && !value.is_empty()
                    && rendered.contains(value.as_ref())
            };
            let on_command_line = scan.seen.iter().any(|seen| {
                return seen.arg.get_id() == arg.get_id()
                    && (ptr::eq(seen.command, *command) || arg.is_global_set());
            });
            if !culprit || on_command_line || was_typed(scan.args, arg, &value, rejected) {
                continue;
            }

            let mut message = format!(
                "invalid value in environment variable {} for '{}'",
                variable.to_string_lossy(),
                help::argument_label(arg)
            );
            let possible: Vec<String> = arg
                .get_possible_values()
                .iter()
                .filter(|value| return !value.is_hide_set())
                .map(|value| return value.get_name().to_owned())
                .collect();
            if !possible.is_empty() && !matches!(arg.get_action(), ArgAction::SetTrue) {
                message.push_str("\n  [possible values: ");
                message.push_str(&possible.join(", "));
                message.push(']');
            }

            return Some(message);
        }
    }
    return None;
}

fn json_version_output(scan: &CommandScan<'_>, version: Option<&VersionInfo>) -> ExitOutput {
    let version_of = |cmd: &Command| {
        return cmd
            .get_version()
            .or_else(|| return cmd.get_long_version())
            .map(str::to_owned);
    };
    let root_version = version_of(scan.root_cmd);
    let reached = scan.version_cmd.unwrap_or(scan.leaf_cmd);
    let own = version_of(reached).filter(|own| return root_version.as_ref() != Some(own));
    let info = own.map_or_else(
        || {
            return version.cloned().unwrap_or_else(|| {
                return VersionInfo::new(root_version.clone().unwrap_or_default());
            });
        },
        VersionInfo::new,
    );

    return match serde_json::to_string_pretty(&info) {
        Ok(rendered) => {
            let mut stdout = escape_json(rendered);
            stdout.push('\n');
            ExitOutput {
                stdout,
                stderr: String::new(),
                exit_code: EXIT_OK,
            }
        }
        Err(err) => ExitOutput {
            stdout: String::new(),
            stderr: JsonError::new(CODE_INTERNAL_ERROR, err.to_string()).to_json_pretty_line(),
            exit_code: EXIT_ERROR,
        },
    };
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
    /// Stable `snake_case` error code (for example `invalid_argument`, `missing_subcommand`, `not_found`).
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
        return serde_json::to_string_pretty(self)
            .map(escape_json)
            .map_err(JsonEncodeError::new);
    }

    pub(crate) fn to_json_pretty_line(&self) -> String {
        return self.to_json_pretty().map_or_else(
            |_| {
                return format!(
                    "{{\n  \"error\": {{\n    \"code\": \"{}\",\n    \"message\": \"{}\"\n  }}\n}}\n",
                    self.error.code, self.error.message
                );
            },
            |mut text| {
                text.push('\n');
                return text;
            },
        );
    }
}

/// Writes `value` as 2-space indented JSON followed by a newline, safely ignoring `BrokenPipe`.
///
/// Control and bidirectional formatting characters are written as `\uXXXX`, so the text
/// cannot act on or reorder what a terminal shows.
///
/// # Errors
///
/// Returns an [`io::Error`] if serialization fails or if writing fails with any error
/// other than [`io::ErrorKind::BrokenPipe`].
pub fn write_json<W: Write, T: Serialize>(writer: &mut W, value: &T) -> io::Result<()> {
    let rendered = serde_json::to_string_pretty(value).map_err(|err| {
        return io::Error::new(io::ErrorKind::InvalidData, err);
    })?;
    let mut rendered = escape_json(rendered);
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
    let rendered = serde_json::to_string(value).map_err(|err| {
        return io::Error::new(io::ErrorKind::InvalidData, err);
    })?;
    let mut rendered = escape_json(rendered);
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
