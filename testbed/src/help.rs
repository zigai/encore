//! A CLI whose help exercises the renderer. `TESTBED_HELP` selects it.

use std::env;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand, ValueEnum};
use encore_cli::run::{App, Failure};
use encore_cli::version::VersionInfo;

/// Keep a fleet of workers in step with the repository that describes them.
#[derive(Debug, Parser)]
#[command(name = "fleet")]
struct Fleet {
    /// Configuration file
    #[arg(short, long, global = true, env = "FLEET_CONFIG", value_name = "file")]
    config: Option<PathBuf>,

    /// Print JSON
    #[arg(long, global = true)]
    json: bool,

    #[command(subcommand)]
    command: Task,
}

#[derive(Debug, Subcommand)]
enum Task {
    /// Create the description of a new fleet
    Init,
    /// Run a task on the selected workers
    #[command(
        after_help = "Examples:\n  fleet run build --worker alpha\n  fleet run test -- --nocapture    # arguments for the task"
    )]
    Run(Box<RunArgs>),
    /// Show what every worker is doing
    Status,
    /// Show worker logs
    Logs,
    /// Build the artifacts that workers install
    Build,
    /// Check the description and the artifacts
    Check,
    /// Roll the current build out to the fleet
    Deploy,
    /// Copy the description to the workers
    Sync,
    /// List the workers
    #[command(visible_alias = "ls")]
    List,
    /// Write the state of the fleet to a file
    Export,
    /// Read the state of the fleet from a file
    Import,
    /// Inspect and change settings
    Config {
        #[command(subcommand)]
        action: Setting,
    },
    /// Delete cached downloads
    Clean,
    #[command(
        about = "Explain how the workers agree on what to run",
        long_about = "Every worker reads the same description and compares it with what it has installed. A worker that is behind downloads the difference, verifies it, and only then switches over, so an interrupted update leaves the previous version running.\n\nThe stages, in order:\n  1. fetch    the description\n  2. verify   its signature\n  3. switch   to the new version"
    )]
    Explain,
    /// Diagnose the local setup
    Doctor,
}

#[derive(Debug, Subcommand)]
enum Setting {
    /// Show the settings in effect
    Show,
}

#[derive(Debug, Args)]
struct RunArgs {
    /// Task to run
    task: String,

    /// Directory to run it in
    directory: Option<PathBuf>,

    /// Arguments handed to the task unchanged
    #[arg(last = true)]
    args: Vec<String>,

    /// Worker to run on; repeat it to run on several
    #[arg(short, long, value_name = "name")]
    worker: Vec<String>,

    /// Number of tasks running at once
    #[arg(short, long, default_value_t = 4)]
    jobs: u16,

    /// How to treat a worker that fails
    #[arg(long, value_enum, default_value_t = OnFailure::Stop)]
    on_failure: OnFailure,

    /// Format of the report
    #[arg(short, long, value_enum, default_value_t = Format::Table)]
    output: Format,

    /// Give up after this many seconds
    #[arg(long = "timeout", env = "FLEET_TIMEOUT")]
    timeout_s: Option<u64>,

    /// Keep the output of every task in this directory, one file for each worker, and keep earlier files
    #[arg(long, default_value_os_t = home_directory().join(".local/state/fleet"))]
    log_dir: PathBuf,

    /// Show what would run
    #[arg(short = 'n', long)]
    dry_run: bool,

    /// Print more about each step
    #[arg(short, long, action = clap::ArgAction::Count)]
    verbose: u8,

    /// Color the report
    #[arg(long, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    color: Option<bool>,

    /// Token for the artifact store
    #[arg(long, env = "FLEET_TOKEN", help_heading = "Store")]
    token_file: Option<PathBuf>,

    /// Address of the artifact store
    #[arg(
        long,
        default_value = "https://store.example.com",
        help_heading = "Store"
    )]
    store: String,

    /// Label every task with KEY=VALUE pairs
    #[arg(
        long = "label",
        value_name = "key=value",
        value_delimiter = ',',
        help_heading = "Store"
    )]
    labels: Vec<String>,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum OnFailure {
    /// Stop every worker at the first failure
    Stop,
    /// Let the other workers finish
    Continue,
    /// Run the failed task once more on another worker
    Retry,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum Format {
    Table,
    Json,
}

fn home_directory() -> PathBuf {
    return env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
}

pub(crate) fn run() -> ExitCode {
    return App::<Fleet>::new().version(VersionInfo::new("1.4.0")).run(
        |fleet, _| -> Result<(), Failure> {
            writeln!(io::stdout(), "{fleet:?}")?;
            return Ok(());
        },
    );
}
