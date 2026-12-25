//! What file and journal sources share: turning lines into records and printing them.

use std::io::{self, Write};
use std::path::Path;

use super::Error;
use super::filter::Filter;
use super::lines::MAX_RECORD;
use super::record::Record;
use super::render::Renderer;
use crate::term::escape_controls;

pub(super) struct Output<'run> {
    pub(super) out: &'run mut dyn Write,
    pub(super) err: &'run mut dyn Write,
    pub(super) renderer: Renderer,
    pub(super) filter: &'run Filter,
    pub(super) stop: &'run dyn Fn() -> bool,
}

impl Output<'_> {
    pub(super) fn stopped(&self) -> bool {
        return (self.stop)();
    }

    pub(super) fn print(&mut self, record: &Record) -> Result<(), Error> {
        let mut text = self
            .renderer
            .render(record)
            .map_err(|err| return Error::Write(io::Error::other(err)))?;
        text.push('\n');
        return self.out.write_all(text.as_bytes()).map_err(Error::Write);
    }

    pub(super) fn flush(&mut self) -> Result<(), Error> {
        return self.out.flush().map_err(Error::Write);
    }

    pub(super) fn warn(&mut self, origin: &str, number: Option<u64>, reason: &str) {
        let origin = escape_controls(origin);
        let at = number.map_or_else(String::new, |number| return format!(":{number}"));
        // Nothing can be done when the warning cannot be written.
        drop(writeln!(
            self.err,
            "warning: skipped {origin}{at} ({reason})"
        ));
    }

    // Reports something that happened to a log while it was followed.
    pub(super) fn notice(&mut self, event: &str, path: &Path, reason: &str) {
        let path = path.to_string_lossy();
        let path = escape_controls(&path);
        // Nothing can be done when the warning cannot be written.
        drop(writeln!(self.err, "warning: {event} {path} ({reason})"));
    }

    pub(super) fn warn_oversized(&mut self, origin: &str, number: Option<u64>) {
        self.warn(
            origin,
            number,
            &format!("exceeds {MAX_RECORD}-byte record cap"),
        );
    }
}
