//! `TESTBED_COMPLETION` turns the testbed into a tool with a required positional that
//! offers completion.

use std::env;
use std::io::{self, Write};
use std::process::ExitCode;

use clap::Parser;
use encore_cli::completion::Completion;
use encore_cli::run::App;

#[derive(Debug, Parser)]
#[command(name = "show-files", about = "Show files")]
struct Files {
    #[arg(required = true, help = "Files to show")]
    paths: Vec<String>,
}

pub(super) fn run() -> Option<ExitCode> {
    let style = match env::var("TESTBED_COMPLETION").ok()?.as_str() {
        "flag" => Completion::Flag,
        "command" => Completion::Command,
        _ => return None,
    };
    let code = App::<Files>::new()
        .completion(style)
        .run(|files, _| -> io::Result<()> {
            return writeln!(io::stdout(), "shown {}", files.paths.join(" "));
        });
    return Some(code);
}
