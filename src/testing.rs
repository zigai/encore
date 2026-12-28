//! Contract tests that check a Clap [`Command`] against encore's CLI rules.
//!
//! ```
//! use clap::Command;
//! use encore_cli::testing::{Contract, Rule};
//!
//! Contract::new(|| Command::new("demo").about("Demo tool"))
//!     .allow(Rule::Version)
//!     .assert();
//! ```
//!
//! An [`App`](crate::run::App) gives its own with [`App::contract`](crate::run::App::contract).

use std::env;
use std::ffi::OsString;
use std::fmt;
use std::iter;
use std::path::{Path, PathBuf};

use clap::{Arg, ArgAction, Command, Id};

use crate::cli::{
    CODE_INVALID_ARGUMENT, CODE_MISSING_SUBCOMMAND, CommandTreeError, EXIT_OK, EXIT_USAGE,
    ExitOutput, JsonError, ParseOutcome, PrepareOptions, parse_command_uncolored, prepare_with,
    validate_command_tree,
};
#[cfg(feature = "completion")]
use crate::completion;
use crate::doctor::is_own_arg as is_doctor_arg;
use crate::width::escape_sequence_len;

const UNKNOWN_FLAG: &str = "--encore-nonexistent-flag";
const HEADING_THRESHOLD: usize = 20;

/// The rule a [`Violation`] breaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Rule {
    /// `-h` must not print help.
    ShortHelp,
    /// `--help` must print help on stdout and exit `0`.
    HelpOutput,
    /// The root command needs `-V` and `--version`, printed on stdout with exit `0`.
    Version,
    /// A short flag letter means one thing across the CLI.
    ShortFlagDrift,
    /// A long flag has the same short flag on every command.
    ShortFlagConsistency,
    /// A short flag is an ASCII letter.
    ShortFlagLetter,
    /// `--no-*`, `--json`, `--format`, `--yaml` and `--csv` have no short flag.
    LongOnlyFlag,
    /// `doctor` is a top-level command.
    DoctorPlacement,
    /// A command does not take both `--json` and `--format json`.
    JsonAndFormat,
    /// Flags that describe one run have no `--no-*` form.
    BooleanNegation,
    /// Plain output is the default, so there is no `--plain`.
    PlainFlag,
    /// Secrets are not accepted on the command line.
    SecretFlag,
    /// The app has no `completion` command or `--completion` flag besides encore's.
    Completion,
    /// A command does not redefine an inherited global flag.
    ShadowedGlobalFlag,
    /// Command names contain no `:`.
    ColonInName,
    /// Commands keep a deliberate order, with `doctor` second to last and `help` last.
    CommandOrder,
    /// A custom command heading is only on a listing of 20 or more commands.
    CommandHeading,
    /// A custom command heading is one word.
    HeadingWords,
    /// Commands and flags have a description starting with a capital letter.
    Description,
    /// Help lists `--help` last in its section, with `--version` right before it.
    HelpLayout,
    /// Help shows no default that carries no information.
    RedundantDefault,
    /// A switch does not list `true` and `false` as its values.
    BooleanValues,
    /// Help states a default once.
    DuplicateDefault,
    /// A value placeholder does not repeat the flag name.
    StutteringPlaceholder,
    /// Defaults and help contain no path of the machine that built the command.
    HostPath,
    /// A command heading of the app names only commands that exist.
    HeadingCommands,
    /// A command group invoked bare prints its help on stdout and exits `2`.
    BareGroup,
    /// A command below the root with arguments of its own and an optional subcommand sets
    /// `subcommand_negates_reqs`, without which a bare call prints help.
    OptionalSubcommand,
    /// An unknown flag is an error on stderr with exit `2`.
    UsageError,
    /// In JSON mode a usage error is a JSON envelope with the right code.
    JsonError,
}

/// One broken [`Rule`] on one command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Violation {
    command: String,
    rule: Rule,
    message: String,
}

impl Violation {
    /// Space-separated path of the command at fault.
    #[must_use]
    pub fn command(&self) -> &str {
        return &self.command;
    }

    /// The broken rule.
    #[must_use]
    pub const fn rule(&self) -> Rule {
        return self.rule;
    }

    /// What is wrong and what to change.
    #[must_use]
    pub fn message(&self) -> &str {
        return &self.message;
    }
}

impl fmt::Display for Violation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        return write!(f, "'{}' [{:?}]: {}", self.command, self.rule, self.message);
    }
}

type JsonErrorCheck = Box<dyn Fn(&str, &str) -> Result<(), String>>;

/// Checks the command built by a factory against encore's CLI rules.
///
/// The check reads the command tree as [`prepare_with`] leaves it and parses probe
/// command lines with [`encore_cli::cli`](crate::cli). It runs no application handler,
/// but parsing does run the command's value parsers.
pub struct Contract<F> {
    factory: F,
    options: PrepareOptions,
    allowed: Vec<Rule>,
    json_error_check: Option<JsonErrorCheck>,
}

impl<F: Fn() -> Command> Contract<F> {
    /// Creates a check of the command returned by `factory`.
    #[must_use]
    pub fn new(factory: F) -> Self {
        return Self {
            factory,
            options: PrepareOptions::new(),
            allowed: Vec::new(),
            json_error_check: None,
        };
    }

    /// Sets the options the application prepares its command with.
    #[must_use]
    pub fn prepare_options(mut self, options: PrepareOptions) -> Self {
        self.options = options;
        return self;
    }

    /// Waives `rule` on every command.
    ///
    /// Waiving [`Rule::Completion`] also checks a CLI with its own `completion` command
    /// or `--completion` flag without the completion that its options ask for.
    #[must_use]
    pub fn allow(mut self, rule: Rule) -> Self {
        self.allowed.push(rule);
        return self;
    }

    /// Replaces the check of the JSON error envelope, for CLIs with their own schema.
    ///
    /// `check` receives the text written to stderr and the expected error code.
    #[must_use]
    pub fn json_error_check(
        mut self,
        check: impl Fn(&str, &str) -> Result<(), String> + 'static,
    ) -> Self {
        self.json_error_check = Some(Box::new(check));
        return self;
    }

    /// Checks every rule that is not waived, on every visible command.
    ///
    /// # Errors
    ///
    /// Returns all violations found.
    ///
    /// # Panics
    ///
    /// Panics with Clap's own message if Clap rejects the command tree.
    pub fn check(&self) -> Result<(), Vec<Violation>> {
        let prepared = prepare_with((self.factory)(), self.probe_options());
        prepared.clone().debug_assert();
        #[cfg(feature = "completion")]
        if let Some(message) = self
            .probe_options()
            .completion
            .and_then(|style| return completion::conflict(&prepared, style))
        {
            return Err(vec![Violation {
                command: prepared.get_name().to_owned(),
                rule: Rule::Completion,
                message,
            }]);
        }
        let mut built = prepared.clone();
        built.build();

        let mut nodes = Vec::new();
        let root = Node {
            path: Vec::new(),
            label: prepared.get_name().to_owned(),
            declared: &prepared,
            built: &built,
            inherited: Vec::new(),
        };
        collect_nodes(root, &mut nodes);

        let mut report = Report::default();
        check_command_tree(&hide_shared_doctor_args(&prepared, &[]), &mut report);
        let raw = (self.factory)();
        for sub in raw.get_subcommands() {
            check_optional_subcommands(sub, raw.get_name(), &mut report);
        }
        let has_top_level_doctor = prepared.find_subcommand("doctor").is_some();
        let host = HostPaths::detect();

        for node in &nodes {
            check_names(node, has_top_level_doctor, &mut report);
            check_flags(node, &mut report);
            check_descriptions(node, &mut report);
            check_values(node, &host, &mut report);
            self.check_listing(node, &mut report);
            self.check_help(node, &host, &mut report);
            self.check_version(node, &mut report);
            self.check_bare_group(node, &mut report);
            self.check_usage_error(node, &mut report);
            self.check_json_errors(node, &mut report);
        }

        report
            .violations
            .retain(|violation| return !self.allowed.contains(&violation.rule));
        if report.violations.is_empty() {
            return Ok(());
        }
        return Err(report.violations);
    }

    /// Runs [`Contract::check`] for use in a test.
    ///
    /// # Panics
    ///
    /// Panics with every violation listed, or if Clap rejects the command tree.
    pub fn assert(&self) {
        let violations = self.check().err().unwrap_or_default();
        let details: String = violations
            .iter()
            .map(|violation| return format!("  - {violation}\n"))
            .collect();
        assert!(violations.is_empty(), "CLI contract violations:\n{details}");
    }

    fn probe_options(&self) -> PrepareOptions {
        #[cfg_attr(
            not(feature = "completion"),
            expect(unused_mut, reason = "only completion changes the options")
        )]
        let mut options = self.options.clone();
        #[cfg(feature = "completion")]
        if self.allowed.contains(&Rule::Completion) {
            // Offering it on top of the app's own would fail every probe.
            let conflicts = options.completion.is_some_and(|style| {
                let prepared = prepare_with((self.factory)(), options.clone());
                return completion::conflict(&prepared, style).is_some();
            });
            if conflicts {
                options.completion = None;
            }
        }
        return options;
    }

    fn probe(&self, node: &Node<'_>, extra: &[&str]) -> Probe {
        let command = (self.factory)();
        let mut args: Vec<OsString> = Vec::new();
        if !command.is_no_binary_name_set() {
            args.push(OsString::from(command.get_name()));
        }
        args.extend(node.path.iter().map(OsString::from));
        args.extend(extra.iter().map(OsString::from));

        return match parse_command_uncolored(command, &args, self.probe_options()) {
            ParseOutcome::Parsed(_) => Probe::Parsed,
            ParseOutcome::Exit(output) => Probe::Exit(output),
        };
    }

    fn is_bare_group(&self, node: &Node<'_>) -> bool {
        if self.is_flag_action_root(node) {
            return node.declared.has_subcommands();
        }
        let runs_bare = node.path.is_empty() && self.options.default_action_root
            || node.declared.is_subcommand_negates_reqs_set();
        return node.declared.has_subcommands() && !runs_bare;
    }

    // A root that shows help bare but runs with flags alone.
    fn is_flag_action_root(&self, node: &Node<'_>) -> bool {
        return node.path.is_empty() && self.options.flag_action_root;
    }

    fn check_listing(&self, node: &Node<'_>, report: &mut Report) {
        if !node.declared.has_subcommands() {
            return;
        }

        let listed = listed_subcommands(node.built);
        check_command_order(node, &listed, report);

        if node.path.is_empty() {
            for (title, names) in &self.options.command_headings {
                self.check_heading(node, title, listed.len(), report);

                for name in names {
                    if node.built.find_subcommand(name).is_none_or(|sub| {
                        return sub.get_name() != name;
                    }) {
                        report.add(
                            &node.label,
                            Rule::HeadingCommands,
                            format!(
                                "command heading '{title}' names '{name}', which is no command; fix the name in command_heading"
                            ),
                        );
                    }
                }
            }
        }

        if let Some(heading) = node.built.get_subcommand_help_heading() {
            self.check_heading(node, heading, listed.len(), report);
        }
    }

    fn check_heading(&self, node: &Node<'_>, heading: &str, listed: usize, report: &mut Report) {
        if heading == "Commands" {
            return;
        }
        let one_word = heading.split_whitespace().count() == 1;
        if !one_word && !self.allowed.contains(&Rule::HeadingWords) {
            report.add(
                &node.label,
                Rule::HeadingWords,
                format!(
                    "command heading '{heading}' is not one word; rename it in subcommand_help_heading or command_heading, or remove that call"
                ),
            );
        } else if listed < HEADING_THRESHOLD {
            report.add(
                &node.label,
                Rule::CommandHeading,
                format!(
                    "command heading '{heading}' on {listed} commands (fewer than {HEADING_THRESHOLD}); remove subcommand_help_heading or command_heading, or waive Rule::CommandHeading if it separates a namespace"
                ),
            );
        }
    }

    fn check_help(&self, node: &Node<'_>, host: &HostPaths, report: &mut Report) {
        let label = &node.label;
        match self.probe(node, &["--help"]) {
            Probe::Exit(output)
                if output.exit_code == EXIT_OK
                    && !output.stdout.trim().is_empty()
                    && output.stderr.is_empty() =>
            {
                let headings: &[_] = if node.path.is_empty() {
                    &self.options.command_headings
                } else {
                    &[]
                };
                check_rendered(node, &plain_text(&output.stdout), headings, host, report);
            }
            outcome => report.add(
                label,
                Rule::HelpOutput,
                format!(
                    "'{label} --help' {outcome}, not help on stdout with exit 0; remove the argument that takes over '--help'"
                ),
            ),
        }

        let takes_short_h = node.built.get_arguments().any(|arg| {
            return !is_help_arg(arg) && has_short(arg, 'h');
        }) || node.built.get_subcommands().any(|sub| {
            return sub.get_short_flag() == Some('h');
        });
        if takes_short_h || report.has(label, Rule::ShortHelp) {
            return;
        }
        if let Probe::Exit(output) = self.probe(node, &["-h"])
            && output.exit_code == EXIT_OK
        {
            report.add(
                label,
                Rule::ShortHelp,
                format!(
                    "'{label} -h' prints help; remove the 'h' short flag or alias from the help argument"
                ),
            );
        }
    }

    fn check_version(&self, node: &Node<'_>, report: &mut Report) {
        let label = &node.label;
        let version = node.own_built_args().find(|arg| {
            return matches!(arg.get_action(), ArgAction::Version);
        });

        let Some(version) = version else {
            if node.path.is_empty() {
                report.add(
                    label,
                    Rule::Version,
                    "no '-V, --version'; set a version with PrepareOptions::version or Command::version (ArgAction::Version for your own flag), or waive Rule::Version".to_owned(),
                );
            }
            return;
        };

        if version.get_short() != Some('V') || has_short(version, 'v') {
            report.add(
                label,
                Rule::Version,
                "'--version' must have the short flag '-V' and leave '-v' to '--verbose'; set short('V')".to_owned(),
            );
        }

        let mut flags = Vec::new();
        if version.get_short() == Some('V') {
            flags.push("-V");
        }
        if version.get_long() == Some("version") {
            flags.push("--version");
        }
        for flag in flags {
            match self.probe(node, &[flag]) {
                Probe::Exit(output)
                    if output.exit_code == EXIT_OK
                        && !output.stdout.trim().is_empty()
                        && output.stderr.is_empty() => {}
                outcome => report.add(
                    label,
                    Rule::Version,
                    format!(
                        "'{label} {flag}' {outcome}, not the version on stdout with exit 0; check the version argument"
                    ),
                ),
            }
        }
    }

    fn check_bare_group(&self, node: &Node<'_>, report: &mut Report) {
        if !self.is_bare_group(node) {
            return;
        }

        let label = &node.label;
        let output = match self.probe(node, &[]) {
            Probe::Exit(output) if output.exit_code == EXIT_USAGE => output,
            outcome => {
                report.add(
                    label,
                    Rule::BareGroup,
                    format!(
                        "bare '{label}' {outcome}, not group help with exit 2; remove ignore_errors or whatever lets it run without a subcommand"
                    ),
                );
                return;
            }
        };

        // An environment variable or default can select JSON mode.
        if output.stdout.is_empty() && serde_json::from_str::<JsonError>(&output.stderr).is_ok() {
            return;
        }

        let help = match self.probe(node, &["--help"]) {
            Probe::Exit(help) => help.stdout,
            Probe::Parsed => String::new(),
        };
        let shown = plain_text(&output.stdout);
        let words: Vec<&str> = shown
            .split(|c: char| return c.is_whitespace() || c == ',')
            .collect();
        let missing: Vec<&str> = node
            .declared
            .get_subcommands()
            .filter(|sub| return !sub.is_hide_set())
            .map(Command::get_name)
            .filter(|name| return !words.contains(name))
            .collect();

        if !output.stderr.is_empty() || output.stdout != help || !missing.is_empty() {
            report.add(
                label,
                Rule::BareGroup,
                format!(
                    "bare '{label}' must print the same text as '{label} --help' on stdout only, listing every command (missing: {}); fix override_help or help_template",
                    missing.join(", ")
                ),
            );
        }
    }

    fn check_usage_error(&self, node: &Node<'_>, report: &mut Report) {
        let label = &node.label;
        let outcome = self.probe(node, &[UNKNOWN_FLAG]);
        match &outcome {
            Probe::Parsed if takes_unknown_flags(node.built) => {}
            Probe::Exit(output)
                if output.exit_code == EXIT_USAGE
                    && output.stdout.is_empty()
                    && !output.stderr.is_empty()
                    && !output.stderr.contains('\u{1b}') => {}
            _ => report.add(
                label,
                Rule::UsageError,
                format!(
                    "'{label} {UNKNOWN_FLAG}' {outcome}, not a plain error on stderr with exit 2; remove ignore_errors or ANSI codes in override_usage"
                ),
            ),
        }
    }

    fn check_json_errors(&self, node: &Node<'_>, report: &mut Report) {
        if !self.options.json_errors {
            return;
        }

        let json = node.built.get_arguments().find(|arg| {
            return arg.get_long() == Some("json") && !arg.get_action().takes_values();
        });
        let format = node.built.get_arguments().find(|arg| {
            return is_json_format(arg);
        });

        let mut switches: Vec<&[&str]> = Vec::new();
        if json.is_some() {
            switches.push(&["--json"]);
        }
        if format.is_some() {
            switches.push(&["--format", "json"]);
        }

        for switch in switches {
            // Flags alone are a valid call of a flag action root.
            if self.is_bare_group(node) && !self.is_flag_action_root(node) {
                self.check_json_error(node, switch, CODE_MISSING_SUBCOMMAND, report);
            }

            let mut args = switch.to_vec();
            args.push(UNKNOWN_FLAG);
            if takes_unknown_flags(node.built) && matches!(self.probe(node, &args), Probe::Parsed) {
                continue;
            }
            self.check_json_error(node, &args, CODE_INVALID_ARGUMENT, report);
        }
    }

    fn check_json_error(&self, node: &Node<'_>, args: &[&str], code: &str, report: &mut Report) {
        let outcome = self.probe(node, args);
        let problem = match &outcome {
            Probe::Exit(output) if output.exit_code == EXIT_USAGE && output.stdout.is_empty() => {
                self.json_error_check.as_ref().map_or_else(
                    || return envelope_problem(&output.stderr, code),
                    |check| return check(&output.stderr, code).err(),
                )
            }
            _ => Some(format!("it {outcome}, not an error with exit 2")),
        };

        if let Some(problem) = problem {
            let label = &node.label;
            let args = args.join(" ");
            report.add(
                label,
                Rule::JsonError,
                format!(
                    "'{label} {args}' must write a '{code}' JSON error to stderr: {problem}; check ignore_errors and what '--json' or '--format' requires or conflicts with"
                ),
            );
        }
    }
}

enum Probe {
    Parsed,
    Exit(ExitOutput),
}

impl fmt::Display for Probe {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        return match self {
            Self::Parsed => f.write_str("is accepted and would run the handler"),
            Self::Exit(output) => write!(
                f,
                "exits {} with stdout {:?} and stderr {:?}",
                output.exit_code, output.stdout, output.stderr
            ),
        };
    }
}

#[derive(Default)]
struct Report {
    violations: Vec<Violation>,
}

impl Report {
    fn add(&mut self, command: &str, rule: Rule, message: String) {
        self.violations.push(Violation {
            command: command.to_owned(),
            rule,
            message,
        });
    }

    fn has(&self, command: &str, rule: Rule) -> bool {
        return self.violations.iter().any(|violation| {
            return violation.command == command && violation.rule == rule;
        });
    }
}

struct Node<'cmd> {
    path: Vec<String>,
    label: String,
    // Holds only what the command itself declares.
    declared: &'cmd Command,
    // Holds what Clap parses with: inherited and generated arguments and commands.
    built: &'cmd Command,
    inherited: Vec<&'cmd Arg>,
}

impl<'cmd> Node<'cmd> {
    fn own_args(&self) -> impl Iterator<Item = (&'cmd Arg, &'cmd Arg)> {
        let built = self.built;
        return self.declared.get_arguments().filter_map(move |declared| {
            let parsed = built.get_arguments().find(|arg| {
                return arg.get_id() == declared.get_id();
            })?;
            return Some((declared, parsed));
        });
    }

    // Unlike `own_args`, includes the arguments Clap generates for this command.
    fn own_built_args(&self) -> impl Iterator<Item = &'cmd Arg> {
        let declared = self.declared;
        let inherited = self.inherited.clone();
        return self.built.get_arguments().filter(move |arg| {
            let is_declared = declared.get_arguments().any(|own| {
                return own.get_id() == arg.get_id();
            });
            return is_declared
                || !inherited.iter().any(|global| {
                    return global.get_id() == arg.get_id();
                });
        });
    }

    fn visible_options(&self) -> impl Iterator<Item = (&'cmd str, &'cmd Arg)> {
        return self.own_args().filter_map(|(_, arg)| {
            if arg.is_hide_set() || is_help_arg(arg) {
                return None;
            }
            return Some((arg.get_long()?, arg));
        });
    }
}

fn collect_nodes<'cmd>(node: Node<'cmd>, nodes: &mut Vec<Node<'cmd>>) {
    let mut inherited = node.inherited.clone();
    inherited.extend(
        node.declared
            .get_arguments()
            .filter(|arg| return arg.is_global_set()),
    );
    let (declared, built) = (node.declared, node.built);
    let path = node.path.clone();
    let label = node.label.clone();
    nodes.push(node);

    for sub in declared.get_subcommands() {
        if sub.is_hide_set() {
            continue;
        }
        let Some(built_sub) = built.find_subcommand(sub.get_name()) else {
            continue;
        };
        let mut sub_path = path.clone();
        sub_path.push(sub.get_name().to_owned());
        let child = Node {
            path: sub_path,
            label: format!("{label} {}", sub.get_name()),
            declared: sub,
            built: built_sub,
            inherited: inherited.clone(),
        };
        collect_nodes(child, nodes);
    }
}

// The doctor's flags that share their value with a global flag are not flags of
// their own, so the short-flag rules must not see them.
fn hide_shared_doctor_args(command: &Command, inherited: &[&Id]) -> Command {
    let mut globals = inherited.to_vec();
    globals.extend(
        command
            .get_arguments()
            .filter(|arg| return arg.is_global_set())
            .map(Arg::get_id),
    );

    let mut hidden = command.clone();
    let shared = command
        .get_arguments()
        .filter(|arg| return is_doctor_arg(arg) && inherited.contains(&arg.get_id()));
    for arg in shared {
        hidden = hidden.mut_arg(arg.get_id(), |arg| return arg.hide(true));
    }
    for sub in command.get_subcommands() {
        hidden = hidden.mut_subcommand(sub.get_name(), |_| {
            return hide_shared_doctor_args(sub, &globals);
        });
    }
    return hidden;
}

// Takes the app's own command, as preparing it makes every subcommand required.
fn check_optional_subcommands(command: &Command, parent: &str, report: &mut Report) {
    let label = format!("{parent} {}", command.get_name());
    let takes_arguments = command
        .get_arguments()
        .any(|arg| return !arg.is_global_set());

    if command.has_subcommands()
        && takes_arguments
        && !command.is_subcommand_required_set()
        && !command.is_subcommand_negates_reqs_set()
    {
        report.add(
            &label,
            Rule::OptionalSubcommand,
            format!(
                "bare '{label}' prints help although its subcommand is optional; set subcommand_negates_reqs(true) to run it bare, or subcommand_required(true)"
            ),
        );
    }

    for sub in command.get_subcommands() {
        check_optional_subcommands(sub, &label, report);
    }
}

fn check_command_tree(prepared: &Command, report: &mut Report) {
    let Err(errors) = validate_command_tree(prepared) else {
        return;
    };

    for error in errors {
        let message = error.to_string();
        match error {
            CommandTreeError::ShortHelpBound { command } => report.add(
                &command,
                Rule::ShortHelp,
                format!("{message}; remove short('h') from the help argument"),
            ),
            CommandTreeError::ShortFlagDrift { second_command, .. } => report.add(
                &second_command,
                Rule::ShortFlagDrift,
                format!("{message}; give one of the two another letter or no short flag"),
            ),
            CommandTreeError::ShortFlagInconsistency {
                command, expected, ..
            } => report.add(
                &command,
                Rule::ShortFlagConsistency,
                format!("{message}; add short('{expected}') here or drop it there"),
            ),
        }
    }
}

fn check_names(node: &Node<'_>, has_top_level_doctor: bool, report: &mut Report) {
    let label = &node.label;
    let name = node.declared.get_name();

    let colon = iter::once(name)
        .chain(node.declared.get_visible_aliases())
        .find(|name| return name.contains(':'));
    if let Some(colon) = colon {
        report.add(
            label,
            Rule::ColonInName,
            format!("command name '{colon}' contains ':'; nest the commands instead"),
        );
    }

    if name == "doctor" && node.path.len() >= 2 && !has_top_level_doctor {
        report.add(
            label,
            Rule::DoctorPlacement,
            "'doctor' is buried under another command; make it a top-level command".to_owned(),
        );
    }
}

fn check_flags(node: &Node<'_>, report: &mut Report) {
    let label = &node.label;

    for (declared, arg) in node.own_args() {
        if arg.is_hide_set() || is_help_arg(arg) {
            continue;
        }

        let shadowed = node.inherited.iter().find(|global| {
            return global.get_id() == declared.get_id()
                || (global.get_long().is_some() && global.get_long() == declared.get_long());
        });
        let shares_value = is_doctor_arg(declared)
            && shadowed.is_some_and(|global| return global.get_id() == declared.get_id());
        if shadowed.is_some() && !shares_value {
            report.add(
                label,
                Rule::ShadowedGlobalFlag,
                format!(
                    "argument '{}' redefines an inherited global flag; remove it here or rename it",
                    declared.get_id()
                ),
            );
        }

        if let Some(short) = arg.get_short()
            && !short.is_ascii_alphabetic()
        {
            report.add(
                label,
                Rule::ShortFlagLetter,
                format!("short flag '-{short}' is not an ASCII letter; use a letter or none"),
            );
        }
    }

    for (long, arg) in node.visible_options() {
        if let Some(short) = arg.get_short()
            && (long.starts_with("no-") || matches!(long, "json" | "format" | "yaml" | "csv"))
        {
            report.add(
                label,
                Rule::LongOnlyFlag,
                format!("'--{long}' must be long-only; remove its short flag '-{short}'"),
            );
        }
        if matches!(
            long,
            "no-json" | "no-dry-run" | "no-force" | "no-yes" | "no-all" | "no-fix"
        ) {
            report.add(
                label,
                Rule::BooleanNegation,
                format!("'--{long}' negates a per-run flag that is already off; remove it"),
            );
        }
        if long == "plain" {
            report.add(
                label,
                Rule::PlainFlag,
                "'--plain' is not needed; make plain text the default and remove it".to_owned(),
            );
        }

        let names = iter::once(long).chain(arg.get_all_aliases().unwrap_or_default());
        let secret = names.into_iter().find(|name| return is_secret_name(name));
        if let Some(secret) = secret
            && arg.get_action().takes_values()
        {
            report.add(
                label,
                Rule::SecretFlag,
                format!(
                    "'--{secret}' takes a secret on the command line; read it from stdin, a file or an environment variable"
                ),
            );
        }
    }

    let json = node
        .built
        .get_arguments()
        .find(|arg| return arg.get_long() == Some("json") && !arg.is_hide_set());
    let format = node.built.get_arguments().find(|arg| {
        return is_json_format(arg) && !arg.is_hide_set();
    });
    if let (Some(json), Some(format)) = (json, format) {
        let declares_either = node.own_args().any(|(_, arg)| {
            return arg.get_id() == json.get_id() || arg.get_id() == format.get_id();
        });
        if declares_either {
            report.add(
                label,
                Rule::JsonAndFormat,
                "takes both '--json' and '--format json'; keep one of them".to_owned(),
            );
        }
    }
}

fn check_descriptions(node: &Node<'_>, report: &mut Report) {
    let label = &node.label;
    let about = node
        .declared
        .get_about()
        .or_else(|| return node.declared.get_long_about())
        .map(ToString::to_string)
        .unwrap_or_default();

    if about.trim().is_empty() {
        report.add(
            label,
            Rule::Description,
            "command has no description; add about or a doc comment".to_owned(),
        );
    } else if starts_lowercase(&about) {
        report.add(
            label,
            Rule::Description,
            format!("description {about:?} must start with a capital letter"),
        );
    }

    for (_, arg) in node.own_args() {
        if arg.is_hide_set() || is_help_arg(arg) {
            continue;
        }
        let name = display_name(arg);
        let help = help_text(arg);
        if help.trim().is_empty() {
            if !arg.is_positional() {
                report.add(
                    label,
                    Rule::Description,
                    format!("'{name}' has no description; add help or a doc comment"),
                );
            }
        } else if starts_lowercase(&help) {
            report.add(
                label,
                Rule::Description,
                format!("'{name}' description {help:?} must start with a capital letter"),
            );
        }
    }
}

fn check_values(node: &Node<'_>, host: &HostPaths, report: &mut Report) {
    let label = &node.label;

    for (declared, arg) in node.own_args() {
        if arg.is_hide_set() || is_help_arg(arg) {
            continue;
        }
        let name = display_name(arg);
        let takes_values = arg.get_action().takes_values();
        let shows_default = takes_values
            && !arg.is_hide_default_value_set()
            && !arg.get_default_values().is_empty();
        let help = help_text(arg);

        if shows_default && (help.contains("(default ") || help.contains("[default:")) {
            report.add(
                label,
                Rule::DuplicateDefault,
                format!("'{name}' states its default twice; remove it from the help text"),
            );
        }

        if let Some(placeholder) = stuttering_placeholder(declared) {
            report.add(
                label,
                Rule::StutteringPlaceholder,
                format!(
                    "'{name}' has the placeholder '{placeholder}', which repeats its name; name the kind of value instead"
                ),
            );
        }

        let default_leak = arg
            .get_default_values()
            .iter()
            .filter(|_| return shows_default)
            .find_map(|value| return host.containing(Path::new(value)));
        if let Some(path) = default_leak.or_else(|| return host.mentioned(&help)) {
            report.add(
                label,
                Rule::HostPath,
                format!(
                    "'{name}' holds the local path '{}'; resolve it at run time and describe it in the help text",
                    path.display()
                ),
            );
        }
    }
}

// Clap's derive sets the upper-cased field name as the placeholder, so only a
// placeholder the author wrote differently is reported.
fn stuttering_placeholder(arg: &Arg) -> Option<String> {
    let long = arg.get_long()?.replace('-', "_");
    let generated = arg.get_id().as_str().replace('-', "_").to_uppercase();

    return arg.get_value_names()?.iter().find_map(|value_name| {
        let written = value_name.as_str().replace('-', "_");
        let inner = written
            .trim_matches(['<', '>', '[', ']'])
            .trim_end_matches("...");
        let is_type_name = matches!(
            inner.to_lowercase().as_str(),
            "string" | "int" | "float" | "duration" | "path" | "dir" | "ip" | "bytes"
        );
        if written == generated || is_type_name || !inner.eq_ignore_ascii_case(&long) {
            return None;
        }
        return Some(value_name.to_string());
    });
}

struct HostPaths {
    temp_dir: Option<PathBuf>,
    home_dir: Option<PathBuf>,
    executable: Option<PathBuf>,
}

impl HostPaths {
    fn detect() -> Self {
        // A root directory would match every absolute path.
        let usable = |path: PathBuf| return path.parent().is_some().then_some(path);
        return Self {
            temp_dir: usable(env::temp_dir()),
            home_dir: env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
                .map(PathBuf::from)
                .and_then(usable),
            executable: env::current_exe().ok().and_then(usable),
        };
    }

    fn containing(&self, value: &Path) -> Option<&Path> {
        return [&self.temp_dir, &self.home_dir, &self.executable]
            .into_iter()
            .flatten()
            .map(PathBuf::as_path)
            .find(|path| return value.starts_with(path));
    }

    // Prose may well name the temporary directory, so only private paths count.
    fn mentioned(&self, text: &str) -> Option<&Path> {
        // Windows paths contain a colon and lists separate them with semicolons.
        let separators = if cfg!(windows) {
            "\"'`()[]=,;"
        } else {
            "\"'`()[]=,:"
        };
        return text
            .split(|c: char| return c.is_whitespace() || separators.contains(c))
            .find_map(|word| {
                return [&self.home_dir, &self.executable]
                    .into_iter()
                    .flatten()
                    .map(PathBuf::as_path)
                    .find(|path| return Path::new(word).starts_with(path));
            });
    }
}

fn plain_text(text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    let mut rest = text;

    while let Some(ch) = rest.chars().next() {
        let len = if ch == '\x1b' {
            escape_sequence_len(rest)
        } else {
            plain.push(ch);
            ch.len_utf8()
        };
        rest = rest.get(len..).unwrap_or_default();
    }

    return plain;
}

// The titles of the help sections with their indented lines.
fn help_sections(help: &str) -> Vec<(&str, Vec<&str>)> {
    let mut sections: Vec<(&str, Vec<&str>)> = Vec::new();

    for line in help.lines() {
        if line.starts_with(' ') {
            if let Some((_, lines)) = sections.last_mut() {
                lines.push(line);
            }
        } else if let Some(title) = line.strip_suffix(':') {
            sections.push((title, Vec::new()));
        }
    }

    return sections;
}

// The long name of each flag row in a section.
fn listed_flags<'help>(lines: &[&'help str]) -> Vec<&'help str> {
    return lines
        .iter()
        .filter_map(|line| {
            let row = line.trim_start();
            // Flag rows start at column 2, or 6 to align past the short flags.
            if line.len() - row.len() > 6 || !row.starts_with('-') {
                return None;
            }
            let (_, long) = row.split_once("--")?;
            return long
                .split(|c: char| return c != '-' && !c.is_alphanumeric())
                .next();
        })
        .collect();
}

fn check_rendered(
    node: &Node<'_>,
    help: &str,
    headings: &[(String, Vec<String>)],
    host: &HostPaths,
    report: &mut Report,
) {
    let label = &node.label;

    for noise in [
        "[default: false]",
        "[default: 0]",
        "[default: 0s]",
        "[default: ]",
        "[default: []]",
    ] {
        if help.contains(noise) {
            report.add(
                label,
                Rule::RedundantDefault,
                format!("help shows '{noise}'; set hide_default_value(true) on that argument"),
            );
        }
    }
    for listing in [
        "[possible values: true, false]",
        "[choices: true, false]",
        "<true|false>",
    ] {
        if help.contains(listing) {
            report.add(
                label,
                Rule::BooleanValues,
                format!(
                    "help shows '{listing}'; make that argument a switch with ArgAction::SetTrue, or set hide_possible_values(true)"
                ),
            );
        }
    }

    let has_version = node.built.get_arguments().any(|arg| {
        return arg.get_long() == Some("version") && matches!(arg.get_action(), ArgAction::Version);
    });
    let sections = help_sections(help);
    for (title, lines) in &sections {
        if *title == "Global Flags" {
            continue;
        }
        let flags = listed_flags(lines);
        let Some(position) = flags.iter().position(|long| return *long == "help") else {
            continue;
        };
        let version = flags.iter().position(|long| return *long == "version");
        let misplaced_version =
            has_version && version.is_some_and(|index| return index + 1 != position);
        if position + 1 != flags.len() || misplaced_version {
            report.add(
                label,
                Rule::HelpLayout,
                format!(
                    "'{title}:' lists [{}]; put '--help' last and '--version' right before it",
                    flags.join(", ")
                ),
            );
        }
    }

    let heading = node
        .built
        .get_subcommand_help_heading()
        .unwrap_or("Commands");
    let expected: Vec<&str> = listed_subcommands(node.built)
        .iter()
        .map(|sub| return sub.get_name())
        .collect();
    // Under the app's command headings, each section keeps the command order.
    let titles = iter::once(heading).chain(headings.iter().map(|(title, _)| {
        return title.strip_suffix(':').unwrap_or(title);
    }));
    for title in titles {
        let Some((_, lines)) = sections.iter().find(|(other, _)| return *other == title) else {
            continue;
        };
        let shown: Vec<&str> = lines
            .iter()
            .filter_map(|line| {
                let row = line.strip_prefix("  ")?;
                return row.split([' ', ',']).next();
            })
            .filter(|name| return expected.contains(name))
            .collect();
        let in_order: Vec<&str> = expected
            .iter()
            .filter(|name| return shown.contains(name))
            .copied()
            .collect();
        if shown != in_order {
            report.add(
                label,
                Rule::CommandOrder,
                format!(
                    "help lists the commands as [{}], not as [{}]; fix override_help or help_template",
                    shown.join(", "),
                    in_order.join(", ")
                ),
            );
        }
    }

    let already_reported = report
        .violations
        .iter()
        .any(|violation| return violation.rule == Rule::HostPath);
    if let Some(path) = host.mentioned(help).filter(|_| return !already_reported) {
        report.add(
            label,
            Rule::HostPath,
            format!(
                "help shows the local path '{}'; describe it without the path",
                path.display()
            ),
        );
    }
}

// The order Clap lists commands in: by display order, then by name.
fn listed_subcommands(built: &Command) -> Vec<&Command> {
    let mut listed: Vec<&Command> = built
        .get_subcommands()
        .filter(|sub| return !sub.is_hide_set())
        .collect();
    listed.sort_by_key(|sub| return (sub.get_display_order(), sub.get_name()));
    return listed;
}

fn check_command_order(node: &Node<'_>, listed: &[&Command], report: &mut Report) {
    let label = &node.label;
    let names: Vec<&str> = listed.iter().map(|sub| return sub.get_name()).collect();
    let help = names.iter().position(|name| return *name == "help");
    let doctor = names.iter().position(|name| return *name == "doctor");

    let declared: Vec<&Command> = node
        .declared
        .get_subcommands()
        .filter(|sub| return !sub.is_hide_set())
        .collect();
    let unordered = declared.iter().all(|sub| {
        return sub.get_display_order() == Command::new("").get_display_order();
    });
    let sorted = declared.is_sorted_by_key(|sub| return sub.get_name());

    let problem = if unordered && !sorted {
        Some("are listed alphabetically; remove next_display_order(None)")
    } else if help.is_some_and(|index| return index + 1 != names.len()) {
        Some("must end with 'help'; lower the display_order of the commands after it")
    } else if doctor.is_some_and(|index| {
        return index + 1 + usize::from(help.is_some()) != names.len();
    }) {
        Some("must have 'doctor' second to last; declare it after the other commands")
    } else {
        None
    };

    if let Some(problem) = problem {
        report.add(
            label,
            Rule::CommandOrder,
            format!("commands [{}] {problem}", names.join(", ")),
        );
    }
}

// Whether a positional would take an unknown flag as its value, as in a wrapper
// that passes arguments through.
fn takes_unknown_flags(cmd: &Command) -> bool {
    return cmd
        .get_positionals()
        .any(|arg| return arg.is_allow_hyphen_values_set() && !arg.is_last_set());
}

fn envelope_problem(stderr: &str, code: &str) -> Option<String> {
    return match serde_json::from_str::<JsonError>(stderr) {
        Err(source) => Some(format!("{stderr:?} is not the envelope ({source})")),
        Ok(payload) if payload.error.code != code => {
            Some(format!("the code is '{}'", payload.error.code))
        }
        Ok(payload) if payload.error.message.trim().is_empty() => {
            Some("the message is empty".to_owned())
        }
        Ok(_) => None,
    };
}

fn is_help_arg(arg: &Arg) -> bool {
    return arg.get_long() == Some("help")
        || matches!(
            arg.get_action(),
            ArgAction::Help | ArgAction::HelpShort | ArgAction::HelpLong
        );
}

fn has_short(arg: &Arg, short: char) -> bool {
    return arg.get_short() == Some(short)
        || arg
            .get_all_short_aliases()
            .is_some_and(|aliases| return aliases.contains(&short));
}

fn is_json_format(arg: &Arg) -> bool {
    if arg.get_long() != Some("format") || !arg.get_action().takes_values() {
        return false;
    }
    let possible = arg.get_possible_values();
    if possible.is_empty() {
        return arg.get_default_values().first().is_some_and(|value| {
            return value == "json" || value == "table";
        });
    }
    return possible
        .iter()
        .any(|value| return value.matches("json", true));
}

fn is_secret_name(name: &str) -> bool {
    return matches!(
        name.to_lowercase().as_str(),
        "token"
            | "password"
            | "passwd"
            | "secret"
            | "api-key"
            | "apikey"
            | "auth-token"
            | "access-token"
            | "private-key"
    );
}

fn display_name(arg: &Arg) -> String {
    return arg.get_long().map_or_else(
        || return format!("<{}>", arg.get_id()),
        |long| return format!("--{long}"),
    );
}

fn help_text(arg: &Arg) -> String {
    return arg
        .get_help()
        .or_else(|| return arg.get_long_help())
        .map(ToString::to_string)
        .unwrap_or_default();
}

fn starts_lowercase(text: &str) -> bool {
    return text
        .chars()
        .find(|c| return c.is_alphanumeric())
        .is_some_and(char::is_lowercase);
}
