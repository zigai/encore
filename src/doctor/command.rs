use std::io::{self, Write};

use clap::{Arg, ArgAction, ArgMatches, Args, Command, FromArgMatches};

use super::render::{RenderOptions, abbreviate_home, render_json, render_text};
use super::report::{FAILED, PLANNED, Report, SKIPPED};
use super::runner::{Doctor, DoctorError};
use crate::cli::EXIT_OK;
use crate::run::Failure;
use crate::term;

const FIX_HELP: &str = "Apply automatic repairs";
const YES_HELP: &str = "Skip confirmation prompts for destructive repairs";
const OFFLINE_HELP: &str = "Skip checks that need the network";
const QUIET_HELP: &str = "Show only problems, skipped checks and the summary";
const JSON_HELP: &str = "Print the report as JSON";

/// The `doctor` flags of one invocation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each field is an independent command-line switch"
)]
pub struct Options {
    /// Apply the automatic repairs.
    pub fix: bool,
    /// Do not ask before destructive repairs.
    pub yes: bool,
    /// Skip network checks.
    pub offline: bool,
    /// Leave out `ok` and `info` rows and informational messages.
    pub quiet: bool,
    /// Print JSON.
    pub json: bool,
    /// With `fix`, change and ask nothing, and report the repairs as `planned`.
    ///
    /// No flag sets this; an application with a global `--dry-run` does.
    pub dry_run: bool,
}

/// The `doctor` arguments for a derive CLI, to flatten or to use as a subcommand
/// variant's value.
///
/// `FIX` adds `--fix` and `--yes`, for an application that registers a
/// [`Repair`](super::Repair); `OFFLINE` adds `--offline`, for one that registers a
/// network check. `--json` and `--quiet` are always there and share the value of an
/// application's global arguments of the same id.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DoctorArgs<const FIX: bool = false, const OFFLINE: bool = false> {
    /// The parsed flags.
    pub options: Options,
}

impl<const FIX: bool, const OFFLINE: bool> FromArgMatches for DoctorArgs<FIX, OFFLINE> {
    fn from_arg_matches(matches: &ArgMatches) -> Result<Self, clap::Error> {
        return Ok(Self {
            options: read(matches),
        });
    }

    fn update_from_arg_matches(&mut self, matches: &ArgMatches) -> Result<(), clap::Error> {
        self.options = read(matches);
        return Ok(());
    }
}

impl<const FIX: bool, const OFFLINE: bool> Args for DoctorArgs<FIX, OFFLINE> {
    fn augment_args(cmd: Command) -> Command {
        return augment(cmd, FIX, OFFLINE);
    }

    fn augment_args_for_update(cmd: Command) -> Command {
        return augment(cmd, FIX, OFFLINE);
    }
}

// The one definition of the command, for derive and runtime-built applications.
fn augment(command: Command, fix: bool, offline: bool) -> Command {
    let flag = |id: &'static str, help: &'static str| {
        return Arg::new(id).long(id).action(ArgAction::SetTrue).help(help);
    };
    let mut command = command.about("Diagnose installation, configuration and environment");

    if fix {
        command = command
            .arg(flag("fix", FIX_HELP))
            .arg(flag("yes", YES_HELP).short('y').requires("fix"));
    }
    if offline {
        command = command.arg(flag("offline", OFFLINE_HELP));
    }

    return command
        .arg(flag("quiet", QUIET_HELP).short('q'))
        .arg(flag("json", JSON_HELP));
}

// Whether `arg` is one of the flags `augment` adds.
#[cfg(feature = "testing")]
pub(crate) fn is_own_arg(arg: &Arg) -> bool {
    let help = match arg.get_id().as_str() {
        "fix" => FIX_HELP,
        "yes" => YES_HELP,
        "offline" => OFFLINE_HELP,
        "quiet" => QUIET_HELP,
        "json" => JSON_HELP,
        _ => return false,
    };
    return arg
        .get_help()
        .is_some_and(|own| return own.to_string() == help);
}

fn read(matches: &ArgMatches) -> Options {
    let flag = |id: &str| {
        // A flag the command does not offer has no entry at all.
        return matches
            .try_get_one::<bool>(id)
            .ok()
            .flatten()
            .is_some_and(|&set| return set);
    };

    return Options {
        fix: flag("fix"),
        yes: flag("yes"),
        offline: flag("offline"),
        quiet: flag("quiet"),
        json: flag("json"),
        dry_run: false,
    };
}

impl Doctor {
    /// Returns the `doctor` subcommand for a runtime-built CLI, with the flags the
    /// registered checks call for. Pass its matches to [`Doctor::run_matches`].
    #[must_use]
    pub fn command(&self) -> Command {
        return augment(
            Command::new("doctor"),
            self.has_repairs(),
            self.has_network_checks(),
        );
    }

    /// Runs `doctor` for a derive CLI as [`Doctor::run_with`] does.
    ///
    /// # Errors
    ///
    /// As [`Doctor::run_with`], and a reported failure when the checks call for a
    /// flag that `FIX` or `OFFLINE` leaves out.
    pub fn run<const FIX: bool, const OFFLINE: bool>(
        &self,
        args: &DoctorArgs<FIX, OFFLINE>,
    ) -> Result<(), Failure> {
        let missing = [
            ("--fix", !FIX && self.has_repairs()),
            ("--offline", !OFFLINE && self.has_network_checks()),
        ];
        if let Some((flag, _)) = missing.into_iter().find(|(_, missing)| return *missing) {
            return Err(DoctorError::FlagNotOffered { flag }.into());
        }

        return self.run_with(&args.options);
    }

    /// Runs `doctor` with the matches of [`Doctor::command`].
    ///
    /// # Errors
    ///
    /// As [`Doctor::run`].
    pub fn run_matches(&self, matches: &ArgMatches) -> Result<(), Failure> {
        return self.run_with(&read(matches));
    }

    /// Runs `doctor` with `options`, such as parsed ones merged with an
    /// application's global flags, and prints the report to standard output.
    ///
    /// In text mode, one line per repair follows on standard error, and with
    /// [`Options::quiet`] only the failed ones.
    ///
    /// # Errors
    ///
    /// Returns [`Failure::silent`] with exit code `1` when a check or a repair
    /// fails, and a reported failure when the checks are inconsistent with each
    /// other or the output cannot be written.
    pub fn run_with(&self, options: &Options) -> Result<(), Failure> {
        let report = self.collect(options)?;
        let render = RenderOptions::detect().quiet(options.quiet);
        let output = if options.json {
            render_json(&report, &render)?
        } else {
            render_text(&report, &render)
        };

        let mut stdout = io::stdout().lock();
        stdout.write_all(output.as_bytes())?;
        stdout.flush()?;

        if !options.json {
            write_repairs(&mut io::stderr(), &report, &render)?;
        }

        let fixes = report.automatic_fix_count();
        if fixes > 0 && !options.fix && !options.quiet && !options.json {
            let noun = if fixes == 1 { "fix" } else { "fixes" };
            writeln!(
                io::stderr(),
                "Run '{}' to apply {fixes} {noun}.",
                term::escape_controls(&report.fix_command)
            )?;
        }

        if report.exit_code() != EXIT_OK {
            return Err(Failure::silent(report.exit_code()));
        }
        return Ok(());
    }
}

fn write_repairs(
    writer: &mut impl Write,
    report: &Report,
    render: &RenderOptions,
) -> io::Result<()> {
    let shown = |text: &str| {
        let text = abbreviate_home(text, render.home_dir.as_deref());
        return term::escape_controls(&text).into_owned();
    };

    for fix in &report.fixes {
        let action = shown(&fix.action);
        let line = if let Some(reason) = fix.result.strip_prefix(FAILED) {
            format!("Failed: {action}: {}", shown(reason))
        } else if render.quiet {
            continue;
        } else if fix.result == PLANNED {
            format!("Would apply: {action}")
        } else if fix.result == SKIPPED {
            format!("Skipped: {action}")
        } else {
            format!("Applied: {action}")
        };
        writeln!(writer, "{line}")?;
    }
    return Ok(());
}
