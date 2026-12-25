//! Shell completion scripts for Bash, Zsh, Fish, `PowerShell` and Elvish.
//!
//! [`App::completion`](crate::run::App::completion) or
//! [`PrepareOptions::completion`](crate::cli::PrepareOptions) adds a `completion <shell>`
//! command or a `--completion <shell>` flag. The runner and the parse functions of
//! [`cli`](crate::cli) answer it with the script on standard output, without the app's
//! own type being involved.

use std::ffi::OsString;

use clap::builder::PossibleValuesParser;
use clap::{Arg, ArgAction, Command};
use clap_complete::{Shell as Generator, generate};

const NAME: &str = "completion";
const ARG_ID: &str = "encore_completion";
const ABOUT: &str = "Generate shell completion scripts";
const SHELL_HELP: &str = "Shell to write the script for";

const DEFAULT_SHELLS: [Shell; 3] = [Shell::Bash, Shell::Zsh, Shell::Fish];

/// A shell to offer a completion script for, chosen with
/// [`App::completion_shells`](crate::run::App::completion_shells).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shell {
    /// Bash, named `bash`.
    Bash,
    /// Zsh, named `zsh`.
    Zsh,
    /// Fish, named `fish`.
    Fish,
    /// `PowerShell`, named `powershell`.
    PowerShell,
    /// Elvish, named `elvish`.
    Elvish,
}

impl Shell {
    const fn name(self) -> &'static str {
        return match self {
            Self::Bash => "bash",
            Self::Zsh => "zsh",
            Self::Fish => "fish",
            Self::PowerShell => "powershell",
            Self::Elvish => "elvish",
        };
    }

    const fn generator(self) -> Generator {
        return match self {
            Self::Bash => Generator::Bash,
            Self::Zsh => Generator::Zsh,
            Self::Fish => Generator::Fish,
            Self::PowerShell => Generator::PowerShell,
            Self::Elvish => Generator::Elvish,
        };
    }
}

/// How a CLI offers its completion scripts, for Bash, Zsh and Fish unless
/// [`PrepareOptions::completion_shells`](crate::cli::PrepareOptions::completion_shells)
/// chooses others.
///
/// A CLI that already has the command or flag keeps it, and every run fails until one
/// of the two is removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Completion {
    /// A `completion <shell>` command, listed before `doctor` and `help`.
    Command,
    /// A `--completion <shell>` flag, for a root command that takes positionals.
    /// The rest of the command line is not checked, as with `--help`.
    Flag,
}

// What the command line scan found.
pub(crate) struct Request<'scan> {
    pub(crate) command: Option<&'scan str>,
    pub(crate) flag_value: Option<&'scan str>,
    pub(crate) help: bool,
}

pub(crate) const fn argument_id() -> &'static str {
    return ARG_ID;
}

// Adds the command or flag to a prepared root, unless the app has its own.
pub(crate) fn offer(cmd: Command, style: Completion, shells: &[Shell]) -> Command {
    return match style {
        Completion::Command => offer_command(cmd, shells),
        Completion::Flag => offer_flag(cmd, shells),
    };
}

fn offered(shells: &[Shell]) -> &[Shell] {
    if shells.is_empty() {
        return &DEFAULT_SHELLS;
    }
    return shells;
}

fn shell_argument(shells: &[Shell]) -> Arg {
    let names: Vec<&str> = offered(shells)
        .iter()
        .map(|shell| return shell.name())
        .collect();
    return Arg::new(ARG_ID)
        .value_name("shell")
        .value_parser(PossibleValuesParser::new(names))
        .help(ABOUT);
}

fn offer_command(mut cmd: Command, shells: &[Shell]) -> Command {
    if cmd.find_subcommand(NAME).is_some() {
        return cmd;
    }

    let followers: Vec<String> = ["doctor", "help"]
        .into_iter()
        .filter(|name| {
            return cmd
                .get_subcommands()
                .any(|sub| return sub.get_name() == *name);
        })
        .map(str::to_owned)
        .collect();
    let mut added = Command::new(NAME)
        .about(ABOUT)
        .disable_help_flag(true)
        .arg(shell_argument(shells).required(true).help(SHELL_HELP));
    // The same display order as the first follower sorts before it by name.
    if let Some(first) = followers
        .first()
        .and_then(|name| return cmd.find_subcommand(name))
    {
        added = added.display_order(first.get_display_order());
    }

    cmd = cmd.subcommand(added);
    for name in followers {
        cmd = cmd.mut_subcommand(name, |sub| return sub);
    }

    return cmd;
}

fn offer_flag(cmd: Command, shells: &[Shell]) -> Command {
    let taken = cmd.get_arguments().any(|arg| {
        return arg.get_long() == Some(NAME)
            || arg
                .get_all_aliases()
                .is_some_and(|aliases| return aliases.contains(&NAME));
    });
    if taken {
        return cmd;
    }

    let mut flag = shell_argument(shells).long(NAME).action(ArgAction::Set);
    // Sorts before `--help` by name, so `--help` stays last.
    if let Some(help) = cmd
        .get_arguments()
        .find(|arg| return arg.get_long() == Some("help"))
    {
        flag = flag.display_order(help.get_display_order());
    }

    return cmd.arg(flag);
}

// Why the prepared root does not hold encore's command or flag.
pub(crate) fn conflict(prepared: &Command, style: Completion) -> Option<String> {
    let is_ours = |arg: &Arg| return arg.get_id() == ARG_ID;
    let (offered, taken) = match style {
        Completion::Command => (
            prepared
                .find_subcommand(NAME)
                .is_some_and(|sub| return sub.get_arguments().any(is_ours)),
            "a 'completion' command",
        ),
        Completion::Flag => (
            prepared.get_arguments().any(is_ours),
            "a '--completion' flag",
        ),
    };
    if offered {
        return None;
    }
    return Some(format!(
        "cannot add shell completion: this CLI already has {taken}; remove it or the completion setting"
    ));
}

// The script or usage error for a completion request, or `None` for a command line that
// Clap should handle as usual.
pub(crate) fn answer(
    prepared: &Command,
    args: &[OsString],
    (style, shells): (Completion, &[Shell]),
    request: &Request<'_>,
) -> Option<Result<String, clap::Error>> {
    match style {
        Completion::Flag => {
            if request.help {
                return None;
            }
            let shell = shell_named(shells, request.flag_value?)?;
            return Some(Ok(script(prepared, shell)));
        }
        Completion::Command => {
            if request.command != Some(NAME) {
                return None;
            }
            let parsed = prepared
                .clone()
                .subcommand_negates_reqs(true)
                .try_get_matches_from(args);
            return match parsed {
                Ok(matches) => {
                    let name = matches
                        .subcommand_matches(NAME)?
                        .get_one::<String>(ARG_ID)?;
                    let shell = shell_named(shells, name)?;
                    Some(Ok(script(prepared, shell)))
                }
                Err(error) => Some(Err(error)),
            };
        }
    }
}

fn shell_named(shells: &[Shell], name: &str) -> Option<Shell> {
    return offered(shells)
        .iter()
        .find(|shell| return shell.name() == name)
        .copied();
}

fn script(prepared: &Command, shell: Shell) -> String {
    let name = prepared
        .get_bin_name()
        .unwrap_or_else(|| return prepared.get_name())
        .to_owned();
    if shell == Shell::Bash {
        return bash_script(prepared, &name);
    }
    return generated(prepared, shell.generator(), &name);
}

fn generated(prepared: &Command, shell: Generator, name: &str) -> String {
    let mut buffer = Vec::new();
    generate(shell, &mut visible(prepared), name, &mut buffer);
    return String::from_utf8_lossy(&buffer).into_owned();
}

// Clap's Bash generator looks up the subcommands of a hyphenated binary name under a
// function name that it never sets, so the script is generated under a name without
// hyphens and then registered for the real one.
fn bash_script(prepared: &Command, name: &str) -> String {
    let stand_in = name.replace('-', "_");
    let registered = format!(" {stand_in}");

    let mut script = String::new();

    for line in generated(prepared, Generator::Bash, &stand_in).lines() {
        match line.strip_suffix(&registered) {
            Some(start) if line.trim_start().starts_with("complete -F ") => {
                script.push_str(start);
                script.push(' ');
                script.push_str(name);
            }
            _ => script.push_str(line),
        }
        script.push('\n');
    }
    return script;
}

// Clap's generators offer hidden commands, flags and values, and `Command` cannot drop
// them, so they get a copy built from what is visible. Relationships between arguments
// are left out, since they may name a hidden one.
fn visible(source: &Command) -> Command {
    let mut copy = Command::new(source.get_name().to_owned())
        .disable_help_flag(true)
        .disable_help_subcommand(source.is_disable_help_subcommand_set())
        .disable_version_flag(source.is_disable_version_flag_set())
        .propagate_version(source.is_propagate_version_set())
        .allow_external_subcommands(source.is_allow_external_subcommands_set())
        .allow_missing_positional(source.is_allow_missing_positional_set())
        .visible_aliases(source.get_visible_aliases().map(str::to_owned));
    if let Some(about) = source.get_about() {
        copy = copy.about(about.clone());
    }
    if let Some(version) = source.get_version() {
        copy = copy.version(version.to_owned());
    }
    if let Some(version) = source.get_long_version() {
        copy = copy.long_version(version.to_owned());
    }

    for arg in source
        .get_arguments()
        .filter(|arg| return !arg.is_hide_set())
    {
        copy = copy.arg(visible_argument(arg));
    }

    for sub in source
        .get_subcommands()
        .filter(|sub| return !sub.is_hide_set())
    {
        copy = copy.subcommand(visible(sub));
    }

    return copy;
}

fn visible_argument(source: &Arg) -> Arg {
    let mut copy = Arg::new(source.get_id().clone())
        .action(source.get_action().clone())
        .global(source.is_global_set())
        .value_hint(source.get_value_hint())
        .require_equals(source.is_require_equals_set())
        .last(source.is_last_set())
        .trailing_var_arg(source.is_trailing_var_arg_set());

    if source.is_positional() {
        copy = copy.required(source.is_required_set());
        if let Some(index) = source.get_index() {
            copy = copy.index(index);
        }
    }
    if let Some(long) = source.get_long() {
        copy = copy.long(long.to_owned());
    }
    if let Some(short) = source.get_short() {
        copy = copy.short(short);
    }
    if let Some(aliases) = source.get_visible_aliases() {
        copy = copy.visible_aliases(aliases.into_iter().map(str::to_owned));
    }
    if let Some(aliases) = source.get_visible_short_aliases() {
        copy = copy.visible_short_aliases(aliases);
    }
    if let Some(help) = source.get_help() {
        copy = copy.help(help.clone());
    }
    if let Some(range) = source.get_num_args() {
        copy = copy.num_args(range);
    }
    if let Some(names) = source.get_value_names() {
        copy = copy.value_names(names.iter().cloned());
    }
    if let Some(terminator) = source.get_value_terminator() {
        copy = copy.value_terminator(terminator.clone());
    }

    if source.get_action().takes_values() {
        let values: Vec<_> = source
            .get_possible_values()
            .into_iter()
            .filter(|value| return !value.is_hide_set())
            .collect();
        if !values.is_empty() {
            copy = copy.value_parser(PossibleValuesParser::new(values));
        }
    }

    return copy;
}
