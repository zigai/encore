//! The clap definition of `logs`, shared by derive and runtime-built CLIs.

use std::ffi::OsStr;
use std::fmt;
use std::marker::PhantomData;
use std::path::PathBuf;
use std::time::SystemTime;

use clap::builder::{PossibleValue, PossibleValuesParser, TypedValueParser};
use clap::parser::ValueSource;
use clap::{Arg, ArgAction, ArgMatches, Command, FromArgMatches};

use super::request::{ClearFlags, Flags, Request, ViewFlags};
use super::{Error, Level};
use crate::cli::{FORMAT_FLAGS, selects_json};

const ABOUT: &str = "Display diagnostic logs";
const PRIMARY: &str = "Flags";
const FILTER: &str = "Filter Flags";
const OUTPUT: &str = "Output Flags";
// The levels that help and completion offer.
const LEVELS: [&str; 5] = ["trace", "debug", "info", "warn", "error"];

// The flags of `logs` itself that its subcommands do not take.
const VIEW_ONLY: [&str; 17] = [
    "watch",
    "lines",
    "all",
    "level",
    "component",
    "exclude-component",
    "field",
    "since",
    "until",
    "grep",
    "ignore-case",
    "invert-match",
    "verbose",
    "relative",
    "utc",
    "no-wrap",
    "pretty",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Components {
    None,
    Records,
    Files,
}

/// What the `logs` command of one application offers.
///
/// The default has structured fields and `path`, and neither components nor `clear`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent switches set by named methods"
)]
pub struct Layout {
    components: Components,
    fields: bool,
    path: bool,
    clear: bool,
    inherited_json: bool,
    inherited_verbose: bool,
    pub(super) paged: bool,
    pub(super) hidden_fields: Vec<String>,
    pub(super) hidden_zero_fields: Vec<String>,
    taken_shorts: Vec<char>,
    pub(super) now: Option<SystemTime>,
}

impl Default for Layout {
    fn default() -> Self {
        return Self::new();
    }
}

impl Layout {
    /// Creates the default layout.
    #[must_use]
    pub const fn new() -> Self {
        return Self {
            components: Components::None,
            fields: true,
            path: true,
            clear: false,
            inherited_json: false,
            inherited_verbose: false,
            paged: false,
            hidden_fields: Vec::new(),
            hidden_zero_fields: Vec::new(),
            taken_shorts: Vec::new(),
            now: None,
        };
    }

    /// Adds `--component` and `--exclude-component`, for records that name one.
    #[must_use]
    pub const fn components(mut self) -> Self {
        self.components = Components::Records;
        return self;
    }

    /// Like [`Layout::components`] when each component writes its own file, so that
    /// `clear` also takes `--component`.
    #[must_use]
    pub const fn component_files(mut self) -> Self {
        self.components = Components::Files;
        return self;
    }

    /// Leaves out `--field` and `--verbose`, for unstructured plain text.
    #[must_use]
    pub const fn without_fields(mut self) -> Self {
        self.fields = false;
        return self;
    }

    /// Leaves out `logs path`.
    #[must_use]
    pub const fn without_path(mut self) -> Self {
        self.path = false;
        return self;
    }

    /// Adds `logs clear`, for log files that the application owns.
    #[must_use]
    pub const fn clear(mut self) -> Self {
        self.clear = true;
        return self;
    }

    /// Uses the global `--json` flag of the root command instead of adding one. The
    /// flag's id must be `json` and it must be a boolean.
    #[must_use]
    pub const fn inherited_json(mut self) -> Self {
        self.inherited_json = true;
        return self;
    }

    /// Uses the global `--verbose` flag of the root command instead of adding one. The
    /// flag's id must be `verbose` and it must be a switch or a count. JSON output
    /// ignores it.
    #[must_use]
    pub const fn inherited_verbose(mut self) -> Self {
        self.inherited_verbose = true;
        return self;
    }

    /// Shows text history through [the pager](crate::pager) when standard output is a
    /// terminal that it does not fit, in [`Request::run_in`] only. Following and JSON
    /// output are never paged.
    #[must_use]
    pub const fn paged(mut self) -> Self {
        self.paged = true;
        return self;
    }

    /// Leaves the fields `names` out of compact text. `--verbose` shows them, `--field`
    /// matches them and JSON output keeps them.
    #[must_use]
    pub fn hidden_fields<I, S>(mut self, names: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.hidden_fields.extend(names.into_iter().map(Into::into));
        return self;
    }

    /// Like [`Layout::hidden_fields`], but only while the value is zero or false.
    #[must_use]
    pub fn hidden_zero_fields<I, S>(mut self, names: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.hidden_zero_fields
            .extend(names.into_iter().map(Into::into));
        return self;
    }

    /// Makes the flag that would have the short letter `short` long-only, because a
    /// global flag claims it.
    #[must_use]
    pub fn without_short(mut self, short: char) -> Self {
        self.taken_shorts.push(short);
        return self;
    }

    /// Fixes the current time of time filters and relative timestamps.
    #[must_use]
    pub const fn now(mut self, now: SystemTime) -> Self {
        self.now = Some(now);
        return self;
    }

    /// Builds the `logs` command.
    #[must_use]
    pub fn command(&self) -> Command {
        return self.augment(Command::new("logs"));
    }

    /// Adds the arguments and subcommands of `logs` to `command`, which may have any
    /// name.
    #[must_use]
    pub fn augment(&self, command: Command) -> Command {
        let mut command = command
            .about(ABOUT)
            // Marks a group that also runs without a subcommand.
            .subcommand_negates_reqs(true)
            // `--help` is listed with the primary flags, and `-h` stays free.
            .disable_help_flag(true)
            .args(self.primary_args())
            .args(self.filter_args())
            .args(self.output_args());

        if self.path {
            let path = Command::new("path").about("Print the diagnostic log file path");
            command = command.subcommand(self.with_json(path, "Emit path information as JSON"));
        }
        if self.clear {
            let mut clear = Command::new("clear")
                .about("Truncate the active log file and remove rotated backups");
            if self.components == Components::Files {
                clear = clear.arg(
                    self.names("component", "Clear only matching components")
                        .short(self.short('c')),
                );
            }
            clear = clear.arg(switch("yes", "Skip the confirmation prompt").short(self.short('y')));
            command = command.subcommand(self.with_json(clear, "Emit the result as JSON"));
        }
        return command;
    }

    /// Validates the matches of the `logs` command. No file is opened.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Usage`] for invalid values and flag combinations.
    pub fn request(&self, matches: &ArgMatches) -> Result<Request, Error> {
        return Request::new(self, self.flags(matches));
    }

    fn short(&self, short: char) -> Option<char> {
        return (!self.taken_shorts.contains(&short)).then_some(short);
    }

    fn with_json(&self, command: Command, help: &'static str) -> Command {
        if self.inherited_json {
            return command;
        }
        return command.arg(switch("json", help));
    }

    fn names(&self, id: &'static str, help: &'static str) -> Arg {
        return Arg::new(id)
            .long(id)
            .action(ArgAction::Append)
            .value_name("name...")
            .help(format!("{help} (repeatable or comma-separated)"));
    }

    fn primary_args(&self) -> Vec<Arg> {
        let args = [
            switch("watch", "Continue displaying new log records").short(self.short('w')),
            value(
                "lines",
                "count",
                "Most recent lines to display (0 for none, max 100000) [default: 50]",
            )
            .short(self.short('n'))
            .allow_negative_numbers(true),
            switch("all", "Display all historical log lines without limit").short(self.short('a')),
        ];
        return args
            .into_iter()
            .map(|arg| return arg.help_heading(PRIMARY))
            .collect();
    }

    fn filter_args(&self) -> Vec<Arg> {
        let mut args = vec![
            value(
                "level",
                "choice",
                "Minimum log level [choices: trace, debug, info, warn, error]",
            )
            .short(self.short('l'))
            .value_parser(LevelValues)
            .hide_possible_values(true),
        ];
        if self.components != Components::None {
            args.push(
                self.names("component", "Include only matching components")
                    .short(self.short('c')),
            );
            args.push(self.names("exclude-component", "Exclude matching components"));
        }
        if self.fields {
            args.push(
                value(
                    "field",
                    "key=value...",
                    "Match structured field (key=value or key!=value, repeatable)",
                )
                .action(ArgAction::Append),
            );
        }
        args.extend([
            value(
                "since",
                "time",
                "Records at or after a duration (15m, 2h, 1d, 1w), today, yesterday, or timestamp",
            )
            .short(self.short('s')),
            value(
                "until",
                "time",
                "Records at or before a duration, today, yesterday, or timestamp",
            ),
            value(
                "grep",
                "regex",
                "Match records against a regular expression",
            )
            .short(self.short('g'))
            .allow_hyphen_values(true),
            switch("ignore-case", "Ignore case when matching --grep").short(self.short('i')),
            switch("invert-match", "Select records that do not match --grep"),
        ]);
        return args
            .into_iter()
            .map(|arg| return arg.help_heading(FILTER))
            .collect();
    }

    fn output_args(&self) -> Vec<Arg> {
        let mut args = Vec::new();

        if self.fields && !self.inherited_verbose {
            args.push(
                switch(
                    "verbose",
                    "Show all structured fields without compact pruning",
                )
                .short(self.short('v')),
            );
        }
        args.extend([
            switch(
                "relative",
                "Show relative timestamps (e.g. 2m ago, just now)",
            ),
            switch(
                "utc",
                "Use UTC instead of local time for display and time filters",
            ),
            switch("no-wrap", "Do not wrap long lines to terminal width"),
        ]);
        if !self.inherited_json {
            args.push(switch("json", "Emit raw JSON Lines records"));
        }
        args.push(switch("pretty", "Pretty-print --json output"));
        return args
            .into_iter()
            .map(|arg| return arg.help_heading(OUTPUT))
            .collect();
    }

    fn flags(&self, matches: &ArgMatches) -> Flags {
        let text = |id: &str| {
            return matches.try_get_one::<String>(id).ok().flatten().cloned();
        };
        let given = VIEW_ONLY.iter().any(|&id| {
            return !(id == "verbose" && self.inherited_verbose)
                && matches.try_contains_id(id).unwrap_or(false)
                && matches.value_source(id) == Some(ValueSource::CommandLine);
        });
        let json = is_set(matches, "json") || has_json_format(matches);
        let verbose = if self.inherited_verbose {
            !json && (is_set(matches, "verbose") || is_counted(matches, "verbose"))
        } else {
            is_set(matches, "verbose")
        };

        return match matches.subcommand() {
            Some(("path", path)) => Flags::Path {
                json: json || is_set(path, "json"),
                misplaced: given,
            },
            Some(("clear", clear)) => Flags::Clear(ClearFlags {
                json: json || is_set(clear, "json"),
                yes: is_set(clear, "yes"),
                components: list(clear, "component"),
                misplaced: given,
            }),
            _ => Flags::View(Box::new(ViewFlags {
                watch: is_set(matches, "watch"),
                lines: text("lines"),
                all: is_set(matches, "all"),
                level: text("level"),
                components: list(matches, "component"),
                exclude_components: list(matches, "exclude-component"),
                fields: list(matches, "field"),
                since: text("since"),
                until: text("until"),
                grep: text("grep"),
                ignore_case: is_set(matches, "ignore-case"),
                invert_match: is_set(matches, "invert-match"),
                verbose,
                relative: is_set(matches, "relative"),
                utc: is_set(matches, "utc"),
                no_wrap: is_set(matches, "no-wrap"),
                json,
                pretty: is_set(matches, "pretty"),
            })),
        };
    }
}

fn switch(id: &'static str, help: &'static str) -> Arg {
    return Arg::new(id).long(id).action(ArgAction::SetTrue).help(help);
}

fn value(id: &'static str, name: &'static str, help: &'static str) -> Arg {
    return Arg::new(id).long(id).value_name(name).help(help);
}

// The ids may be left out of a layout, so missing ones read as unset.
fn is_set(matches: &ArgMatches, id: &str) -> bool {
    return matches.try_get_one::<bool>(id).ok().flatten() == Some(&true);
}

fn is_counted(matches: &ArgMatches, id: &str) -> bool {
    let count = matches.try_get_one::<u8>(id).ok().flatten();
    return count.is_some_and(|&count| return count > 0);
}

// Whether a global format flag of the root command selects JSON. A path typed value
// names a file, whatever it is.
fn has_json_format(matches: &ArgMatches) -> bool {
    return FORMAT_FLAGS.iter().any(|&id| {
        let is_file = matches!(matches.try_get_one::<PathBuf>(id), Ok(Some(_)));
        let value = matches
            .try_get_raw(id)
            .ok()
            .flatten()
            .and_then(|mut values| return values.next_back());
        return !is_file && value.and_then(OsStr::to_str).is_some_and(selects_json);
    });
}

// Takes every spelling that `Level` parses and offers only the usual names.
#[derive(Debug, Clone)]
struct LevelValues;

impl TypedValueParser for LevelValues {
    type Value = String;

    fn parse_ref(
        &self,
        cmd: &Command,
        arg: Option<&Arg>,
        value: &OsStr,
    ) -> Result<String, clap::Error> {
        if let Some(text) = value
            .to_str()
            .filter(|text| return text.parse::<Level>().is_ok())
        {
            return Ok(text.to_owned());
        }
        return PossibleValuesParser::new(LEVELS).parse_ref(cmd, arg, value);
    }

    fn possible_values(&self) -> Option<Box<dyn Iterator<Item = PossibleValue> + '_>> {
        return Some(Box::new(LEVELS.into_iter().map(PossibleValue::new)));
    }
}

fn list(matches: &ArgMatches, id: &str) -> Option<Vec<String>> {
    let values = matches.try_get_many::<String>(id).ok().flatten()?;
    return Some(values.cloned().collect());
}

/// The [`Layout`] of a derive CLI, named by the type parameter of [`Args`].
pub trait Spec {
    /// Returns what the command offers.
    fn layout() -> Layout;
}

/// The default [`Layout`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Standard;

impl Spec for Standard {
    fn layout() -> Layout {
        return Layout::new();
    }
}

/// The `logs` command of a derive CLI, used as `Logs(logs::Args<MySpec>)` in a
/// subcommand enum.
pub struct Args<S: Spec = Standard> {
    flags: Flags,
    spec: PhantomData<fn() -> S>,
}

impl<S: Spec> Args<S> {
    /// Validates the parsed flags. No file is opened.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Usage`] for invalid values and flag combinations.
    pub fn request(&self) -> Result<Request, Error> {
        return Request::new(&S::layout(), self.flags.clone());
    }
}

impl<S: Spec> Clone for Args<S> {
    fn clone(&self) -> Self {
        return Self {
            flags: self.flags.clone(),
            spec: PhantomData,
        };
    }
}

impl<S: Spec> fmt::Debug for Args<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        return f
            .debug_struct("Args")
            .field("flags", &self.flags)
            .finish_non_exhaustive();
    }
}

impl<S: Spec> FromArgMatches for Args<S> {
    fn from_arg_matches(matches: &ArgMatches) -> Result<Self, clap::Error> {
        return Ok(Self {
            flags: S::layout().flags(matches),
            spec: PhantomData,
        });
    }

    fn update_from_arg_matches(&mut self, matches: &ArgMatches) -> Result<(), clap::Error> {
        self.flags = S::layout().flags(matches);
        return Ok(());
    }
}

impl<S: Spec> clap::Args for Args<S> {
    fn augment_args(cmd: Command) -> Command {
        return S::layout().augment(cmd);
    }

    fn augment_args_for_update(cmd: Command) -> Command {
        return Self::augment_args(cmd);
    }
}
