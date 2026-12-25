//! Reading the history of log files and then following them.

use std::collections::VecDeque;
use std::io;
use std::path::Path;
use std::thread;
use std::time::Duration;

use jiff::Timestamp;

use super::Error;
use super::fs::{file_id, path_id};
use super::history::{Opened, Snapshot, Stamp, locate, stamp};
use super::lines::{Line, LineReader, Next};
use super::output::Output;
use super::record::Record;
use super::source::LogFile;

// Also the longest time before a request to stop is noticed.
const POLL: Duration = Duration::from_millis(40);

#[derive(Debug, Clone, Copy)]
pub(super) struct Selection {
    // `None` shows every record.
    pub(super) lines: Option<usize>,
    pub(super) watch: bool,
    pub(super) plain_text: bool,
}

struct Tracked<'log> {
    log: &'log LogFile,
    reader: Option<LineReader>,
    // The newest backup that was read, or that existed when following began without
    // history.
    known: Option<Stamp>,
}

// The history of one log, oldest file first.
struct Stream<'log> {
    log: &'log LogFile,
    files: VecDeque<Opened>,
    active: bool,
    // Time of the newest timed record read, which places untimed ones.
    clock: Option<Timestamp>,
    head: Option<Record>,
}

pub(super) fn show(
    files: &[LogFile],
    selection: Selection,
    output: &mut Output<'_>,
) -> Result<(), Error> {
    let mut tracked = Vec::new();

    if selection.lines == Some(0) {
        if !selection.watch {
            return Ok(());
        }
        for log in files {
            tracked.push(at_end(log).map_err(|err| return read_error(log.path(), err))?);
        }
    } else {
        tracked = history(files, selection, output)?;
    }

    if !selection.watch {
        return Ok(());
    }
    output.renderer.time_only = false;
    while !output.stopped() {
        for log in &mut tracked {
            poll(log, selection, output)?;
        }

        output.flush()?;
        if !output.stopped() {
            thread::sleep(POLL);
        }
    }
    return Ok(());
}

fn read_error(path: &Path, source: io::Error) -> Error {
    return Error::File {
        action: "read",
        path: path.to_path_buf(),
        source,
    };
}

fn at_end(log: &LogFile) -> io::Result<Tracked<'_>> {
    let mut snapshot = Snapshot::take(log.path(), |_| return false)?;
    let known = snapshot.newest_stamp();
    let reader = match snapshot.active.take() {
        Some(mut active) => {
            active.reader.skip_to_end()?;
            Some(active.reader)
        }
        None => None,
    };
    return Ok(Tracked { log, reader, known });
}

// Prints the history, merging the logs by time, and returns where each one ended.
fn history<'log>(
    files: &'log [LogFile],
    selection: Selection,
    output: &mut Output<'_>,
) -> Result<Vec<Tracked<'log>>, Error> {
    let mut tracked = Vec::new();
    let mut streams = Vec::new();

    for log in files {
        let mut snapshot = Snapshot::take(log.path(), |_| return false)
            .map_err(|err| return read_error(log.path(), err))?;
        let known = snapshot.newest_stamp();
        let mut files: VecDeque<Opened> = snapshot.backups.drain(..).collect();
        let active = snapshot.active.is_some();
        files.extend(snapshot.active);
        tracked.push(Tracked {
            log,
            reader: None,
            known,
        });
        streams.push(Stream {
            log,
            files,
            active,
            clock: None,
            head: None,
        });
    }

    for stream in &mut streams {
        stream.advance(selection, output)?;
    }

    // With a line count the newest records wait here, each with its place in time.
    let mut newest: VecDeque<(Option<Timestamp>, Record)> = VecDeque::new();

    while !output.stopped() {
        let next = streams
            .iter_mut()
            .filter(|stream| return stream.head.is_some())
            .min_by_key(|stream| return stream.clock);
        let Some(stream) = next else {
            break;
        };
        let Some(record) = stream.head.take() else {
            break;
        };

        match selection.lines {
            Some(limit) => {
                if newest.len() == limit {
                    newest.pop_front();
                }
                newest.push_back((stream.clock, record));
            }
            None => output.print(&record)?,
        }
        stream.advance(selection, output)?;
    }

    // What was read so far is not the newest, so an interrupted run prints none of it.
    if output.stopped() {
        return Ok(tracked);
    }
    if files.len() > 1 {
        newest
            .make_contiguous()
            .sort_by_key(|(time, _)| return *time);
    }

    if !selection.watch && !output.renderer.relative {
        output.renderer.time_only = selection.lines.is_some()
            && output
                .renderer
                .all_today(newest.iter().map(|(_, record)| return record));
    }
    for (_, record) in &newest {
        output.print(record)?;
    }
    output.flush()?;

    for (tracked, stream) in tracked.iter_mut().zip(streams) {
        if stream.active {
            tracked.reader = stream
                .files
                .into_iter()
                .next_back()
                .map(|opened| return opened.reader);
        }
    }

    return Ok(tracked);
}

impl Stream<'_> {
    // Reads on until a record matches or the history ends. The active file stays in
    // the queue so that it can be followed.
    fn advance(&mut self, selection: Selection, output: &mut Output<'_>) -> Result<(), Error> {
        while !output.stopped() {
            let is_active = self.active && self.files.len() == 1;
            let Some(file) = self.files.front_mut() else {
                return Ok(());
            };
            let next = file
                .reader
                .next_line()
                .map_err(|err| return read_error(&file.path, err))?;
            let line = match next {
                Next::Line(line) => line,
                Next::End | Next::Replaced => {
                    // A half-written line of the active file is left for later, unless
                    // nothing will follow and it is already a whole record.
                    let whole = !is_active
                        || (!selection.watch && Record::json(file.reader.partial()).is_some());
                    let last = whole.then(|| return file.reader.finish()).flatten();
                    let Some(line) = last else {
                        if is_active {
                            return Ok(());
                        }
                        self.files.pop_front();
                        continue;
                    };
                    line
                }
            };

            let number = file.reader.number();
            let parsed = parse(line, self.log, &file.path, number, selection, output);
            if let Some(record) = parsed {
                self.clock = record.time.or(self.clock);
                if output.filter.matches(&record) {
                    self.head = Some(record);
                    return Ok(());
                }
            }
        }
        return Ok(());
    }
}

fn parse(
    line: Line,
    log: &LogFile,
    path: &Path,
    number: Option<u64>,
    selection: Selection,
    output: &mut Output<'_>,
) -> Option<Record> {
    let origin = path.to_string_lossy();

    let Line::Text(mut bytes) = line else {
        output.warn_oversized(&origin, number);
        return None;
    };
    if bytes.last() == Some(&b'\r') {
        bytes.pop();
    }

    let record = Record::json(&bytes).or_else(|| {
        return selection
            .plain_text
            .then(|| return Record::plain(&String::from_utf8_lossy(&bytes)));
    });
    let Some(mut record) = record else {
        output.warn(&origin, number, "malformed JSON record");
        return None;
    };
    if record.component.is_none() {
        record.component.clone_from(&log.component);
    }
    return Some(record);
}

// Prints every complete line that the reader has not returned yet.
fn drain(
    reader: &mut LineReader,
    log: &LogFile,
    selection: Selection,
    output: &mut Output<'_>,
) -> Result<(), Error> {
    while !output.stopped() {
        let next = reader
            .next_line()
            .map_err(|err| return read_error(log.path(), err))?;
        match next {
            Next::Line(line) => emit(line, reader.number(), log, selection, output)?,
            Next::Replaced => reader.rewind(),
            Next::End => break,
        }
    }
    return Ok(());
}

fn emit(
    line: Line,
    number: Option<u64>,
    log: &LogFile,
    selection: Selection,
    output: &mut Output<'_>,
) -> Result<(), Error> {
    let Some(record) = parse(line, log, log.path(), number, selection, output) else {
        return Ok(());
    };
    if !output.filter.matches(&record) {
        return Ok(());
    }
    output.print(&record)?;
    return output.flush();
}

// Reads a file to its end, for one that was rotated away.
fn drain_finished(
    reader: &mut LineReader,
    log: &LogFile,
    selection: Selection,
    output: &mut Output<'_>,
) -> Result<(), Error> {
    drain(reader, log, selection, output)?;

    if let Some(line) = reader.finish() {
        emit(line, reader.number(), log, selection, output)?;
    }
    return Ok(());
}

fn poll(
    tracked: &mut Tracked<'_>,
    selection: Selection,
    output: &mut Output<'_>,
) -> Result<(), Error> {
    let log = tracked.log;
    let failed = |err| return read_error(log.path(), err);

    let held = match &tracked.reader {
        Some(reader) => Some(file_id(&reader.file().metadata().map_err(failed)?)),
        None => None,
    };
    let named = path_id(log.path()).map_err(failed)?;

    if let Some(reader) = &mut tracked.reader {
        // While the path is missing, the writer may still add to the file it holds.
        if named.is_none() || named == held {
            return drain(reader, log, selection, output);
        }
    }

    let known = tracked.known;
    // Files that came and went between two polls are now backups not read before.
    let snapshot = Snapshot::take(log.path(), |file| {
        return Some(file.id) == held || Some(file.stamp) == known;
    })
    .map_err(failed)?;
    let replaced = snapshot
        .active
        .as_ref()
        .is_some_and(|active| return Some(active.id) != held);
    if tracked.reader.is_some() && !replaced {
        return Ok(());
    }

    if let Some(mut reader) = tracked.reader.take() {
        drain_finished(&mut reader, log, selection, output)?;
        // A removed file can mark no place among the backups.
        let finished = stamp(reader.file()).map_err(failed)?;

        if locate(log.path(), finished.id, 0)
            .map_err(failed)?
            .is_some()
        {
            tracked.known = Some(finished);
        }
    }
    tracked.known = snapshot.newest_stamp().or(tracked.known);
    for mut backup in snapshot.backups {
        drain_finished(&mut backup.reader, log, selection, output)?;
    }

    if let Some(mut active) = snapshot.active {
        drain(&mut active.reader, log, selection, output)?;
        tracked.reader = Some(active.reader);
    }
    return Ok(());
}
