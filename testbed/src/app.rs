//! `TESTBED_APP` turns the testbed into a CLI that sets every option of [`App`] that
//! changes parsing or help, and that reports errors through a wrapper hiding their type.

use std::error::Error;
use std::fmt;
use std::io::{self, Write};
use std::process::ExitCode;

use clap::{Parser, Subcommand, ValueEnum};
use encore_cli::completion::{Completion, Shell};
use encore_cli::logs;
use encore_cli::run::{App, Failure};
use encore_cli::term::ConfirmError;

#[derive(Debug, Parser)]
#[command(name = "lets", about = "Run tasks")]
struct Tasks {
    #[arg(long, help = "Print the schema")]
    schema: bool,

    #[command(subcommand)]
    task: Option<Task>,
}

#[derive(Debug, Subcommand)]
enum Task {
    #[command(about = "Report the state")]
    Report {
        #[arg(long, help = "Report as JSON")]
        json: bool,
    },
    #[command(about = "Fail through the wrapper")]
    Fail {
        #[arg(value_enum)]
        kind: Kind,
        #[arg(long, default_value_t = 0, help = "Layers of context around the error")]
        depth: u8,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum Kind {
    Confirm,
    Logs,
    Pipe,
}

#[derive(Debug)]
struct Context(Box<dyn Error + Send + Sync>);

impl fmt::Display for Context {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        return f.write_str("cannot finish the task");
    }
}

impl Error for Context {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        return Some(self.0.as_ref());
    }
}

// Stands for `anyhow::Error`, which is no `Error` and lends one through `as_ref`.
struct Report(Box<dyn Error + Send + Sync>);

impl<E: Error + Send + Sync + 'static> From<E> for Report {
    fn from(error: E) -> Self {
        return Self(Box::new(error));
    }
}

fn report(error: Report) -> Failure {
    let failure = Failure::from_chain(error.0.as_ref());
    assert!(failure.source_error().is_none());
    return failure;
}

pub(super) fn run() -> ExitCode {
    return App::<Tasks>::new()
        .flag_action_root()
        .json_errors(false)
        .command_heading("Diagnostics", ["fail"])
        .completion(Completion::Command)
        .completion_shells(&[Shell::Elvish])
        .map_error(report)
        .run(|tasks, _| -> Result<(), Report> {
            let Some(Task::Fail { kind, depth }) = tasks.task else {
                writeln!(io::stdout(), "schema={}", tasks.schema)?;
                return Ok(());
            };

            let mut error: Box<dyn Error + Send + Sync> = match kind {
                Kind::Confirm => Box::new(ConfirmError::NonInteractive),
                Kind::Logs => Box::new(logs::Error::Usage("no such level".to_owned())),
                Kind::Pipe => Box::new(io::Error::from(io::ErrorKind::BrokenPipe)),
            };
            for _ in 0..depth {
                error = Box::new(Context(error));
            }
            return Err(Report(error));
        });
}
