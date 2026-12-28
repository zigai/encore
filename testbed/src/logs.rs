//! The `logs` command and a second process that writes the log it shows.
//! `TESTBED_LOGS` turns the testbed into a log viewer with its own global flags.

use std::env;
use std::error::Error;
use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{ArgAction, Parser, Subcommand, ValueEnum};
use encore_cli::completion::Completion;
use encore_cli::log_writer::LogWriter;
use encore_cli::logs::{Args, Journal, Layout, LogFile, Request, Source, Spec};
use encore_cli::run::{App, Context, Failure};
use encore_cli::xdg::{Dirs, DirsError};

// Small enough that a few records rotate the log.
const MAX_BYTES: u64 = 400;
// More than the tests fill, so that rotation itself drops nothing.
const MAX_BACKUPS: usize = 1000;

#[derive(Debug)]
pub(super) struct Testbed;

impl Spec for Testbed {
    fn layout() -> Layout {
        return Layout::new().components().clear().inherited_json();
    }
}

pub(super) fn show(args: &Args<Testbed>, ctx: &Context) -> Result<(), Failure> {
    return run_request(&args.request()?, ctx);
}

fn run_request(request: &Request, ctx: &Context) -> Result<(), Failure> {
    let source = match env::var("TESTBED_LOG_UNIT") {
        Ok(unit) => Source::journal(Journal::unit(unit)),
        Err(_) => Source::file(LogFile::new(path()?)),
    };
    return request.run_in(&source, ctx);
}

#[derive(Debug, Clone)]
struct Paged;

impl Spec for Paged {
    fn layout() -> Layout {
        return Layout::new().clear().inherited_verbose().paged();
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum Format {
    Table,
    Json,
}

#[derive(Debug, Parser)]
#[command(name = "viewer", about = "View logs")]
struct Viewer {
    #[arg(
        short,
        long,
        global = true,
        value_enum,
        default_value_t = Format::Table,
        env = "VIEWER_OUTPUT",
        help = "Output format"
    )]
    output: Format,

    #[arg(short, long, global = true, action = ArgAction::Count, help = "Say more")]
    verbose: u8,

    #[arg(long, global = true, help = "Change nothing")]
    dry_run: bool,

    #[command(subcommand)]
    command: ViewerTask,
}

#[derive(Debug, Subcommand)]
enum ViewerTask {
    Logs(Args<Paged>),
}

pub(super) fn run() -> Option<ExitCode> {
    env::var_os("TESTBED_LOGS")?;

    let code = App::<Viewer>::new().completion(Completion::Command).run(
        |viewer, ctx| -> Result<(), Failure> {
            let ViewerTask::Logs(args) = viewer.command;
            return run_request(&args.request()?.dry_run(viewer.dry_run), ctx);
        },
    );
    return Some(code);
}

// Writes numbered records and says when each batch is in the file.
pub(super) fn write() -> Result<(), Box<dyn Error + Send + Sync>> {
    let mut writer = LogWriter::new(path()?)
        .max_bytes(MAX_BYTES)
        .max_backups(MAX_BACKUPS);
    let mut written = 0;

    for line in io::stdin().lock().lines() {
        let count: u32 = line?.trim().parse()?;
        for _ in 0..count {
            written += 1;
            writeln!(
                writer,
                "{{\"level\":\"info\",\"msg\":\"record-{written}\"}}"
            )?;
        }

        let mut stdout = io::stdout().lock();
        writeln!(stdout, "wrote {written}")?;
        stdout.flush()?;
    }
    return Ok(());
}

fn path() -> Result<PathBuf, DirsError> {
    return Ok(Dirs::new("testbed")?.state()?.path.join("testbed.log"));
}
