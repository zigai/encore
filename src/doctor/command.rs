use std::io::{self, Write};

use clap::{Arg, ArgAction, ArgMatches, Args, Command, FromArgMatches};

use super::render::{RenderOptions, render_json, render_text};
use super::runner::{Doctor, DoctorError};
use crate::cli::EXIT_OK;
use crate::run::Failure;
use crate::term;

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
        command = command.arg(flag("fix", "Apply automatic repairs")).arg(
            flag("yes", "Skip confirmation prompts for destructive repairs")
                .short('y')
                .requires("fix"),
        );
    }
    if offline {
        command = command.arg(flag("offline", "Skip checks that need the network"));
    }

    return command
        .arg(
            flag(
                "quiet",
                "Show only problems, skipped checks and the summary",
            )
            .short('q'),
        )
        .arg(flag("json", "Print the report as JSON"));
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

    /// Runs `doctor` for a derive CLI and prints the report to standard output.
    ///
    /// # Errors
    ///
    /// Returns [`Failure::silent`] with exit code `1` when a check fails, and a
    /// reported failure when the checks are inconsistent with each other or with
    /// `FIX` and `OFFLINE`, or standard output cannot be written.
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

        return self.report_to_stdout(&args.options);
    }

    /// Runs `doctor` with the matches of [`Doctor::command`].
    ///
    /// # Errors
    ///
    /// As [`Doctor::run`].
    pub fn run_matches(&self, matches: &ArgMatches) -> Result<(), Failure> {
        return self.report_to_stdout(&read(matches));
    }

    fn report_to_stdout(&self, options: &Options) -> Result<(), Failure> {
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

        let fixes = report.automatic_fix_count();
        if fixes > 0 && !options.fix && !options.quiet && !options.json {
            let noun = if fixes == 1 { "fix" } else { "fixes" };
            writeln!(
                io::stderr(),
                "Run '{} doctor --fix' to apply {fixes} {noun}.",
                term::escape_controls(&report.name)
            )?;
        }

        if report.exit_code() != EXIT_OK {
            return Err(Failure::silent(report.exit_code()));
        }
        return Ok(());
    }
}
