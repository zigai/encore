//! The `logs` command and a second process that writes the log it shows.

use std::env;
use std::error::Error;
use std::io::{self, BufRead, Write};
use std::path::PathBuf;

use encore::log_writer::LogWriter;
use encore::logs::{Args, Journal, Layout, LogFile, Source, Spec};
use encore::run::{Context, Failure};
use encore::xdg::{Dirs, DirsError};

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
    let request = args.request()?;
    let source = match env::var("TESTBED_LOG_UNIT") {
        Ok(unit) => Source::journal(Journal::unit(unit)),
        Err(_) => Source::file(LogFile::new(path()?)),
    };
    return request.run_in(&source, ctx);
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
