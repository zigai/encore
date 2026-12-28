//! Reading the history of log files and then following them.

use std::collections::VecDeque;
use std::io::{self, Read, Seek, SeekFrom};
use std::mem;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use jiff::Timestamp;

use super::Error;
use super::fs::{file_id, is_removed, path_id};
use super::history::{Opened, Snapshot, Stamp, locate, stamp};
use super::lines::{Line, LineReader, MAX_RECORD, Next};
use super::output::Output;
use super::record::{Origin, ParsedLine, Record, json_object, names_component};
use super::source::{LogFile, Parser};

// Also the longest time before a request to stop is noticed.
const POLL: Duration = Duration::from_millis(40);
const TAIL_CHUNK: usize = 64 * 1024;
// Stops backward scanning on sparse filters so we do not scan the whole file twice.
const TAIL_SCAN_LIMIT: u64 = 2 * 1024 * 1024;

#[derive(Debug, Clone, Copy)]
pub(super) struct Selection {
    // `None` shows every record.
    pub(super) lines: Option<usize>,
    pub(super) watch: bool,
    pub(super) plain_text: bool,
    pub(super) parser: Option<Parser>,
}

struct Tracked<'log> {
    log: &'log LogFile,
    reader: Option<LineReader>,
    // The newest backup that was read, or that existed when following began without
    // history.
    known: Option<Stamp>,
    records: Assembler,
}

// What one line of a file holds.
enum Entry {
    Record(Record),
    Continuation(String),
}

// Joins the lines of one log into records.
#[derive(Default)]
struct Assembler {
    // Whether a further line may join a record, which is then held back.
    holds: bool,
    pending: Option<Record>,
    size_bytes: usize,
    // Time, level and component of the last record, for a line that comes too late.
    last: Option<Record>,
    // Whether a line arrived since this was last cleared.
    grew: bool,
}

impl Assembler {
    fn new(selection: Selection) -> Self {
        return Self {
            holds: selection.parser.is_some(),
            ..Self::default()
        };
    }

    // Returns the record that `entry` completes.
    fn add(
        &mut self,
        entry: Entry,
        log: &LogFile,
        path: &Path,
        output: &mut Output<'_>,
    ) -> Option<Record> {
        self.grew = true;

        let line = match entry {
            Entry::Record(record) if !self.holds => return Some(record),
            Entry::Record(record) => {
                let complete = self.take();
                self.size_bytes = record.raw.len();
                self.pending = Some(record);
                return complete;
            }
            Entry::Continuation(line) => line,
        };

        let size_bytes = self.size_bytes.saturating_add(line.len());

        if let Some(record) = &mut self.pending {
            if size_bytes > MAX_RECORD {
                output.warn_oversized(&path.to_string_lossy(), None);
            } else {
                record.continuation.push(line);
                self.size_bytes = size_bytes;
            }
            return None;
        }

        let mut record = self.last.clone().unwrap_or_else(|| {
            return Record {
                component: log.component.clone(),
                origin: Origin::Parsed,
                ..Record::default()
            };
        });
        record.raw.clone_from(&line);
        record.message.clone_from(&line);
        self.size_bytes = line.len();
        self.pending = Some(record);
        return None;
    }

    fn take(&mut self) -> Option<Record> {
        let record = self.pending.take()?;
        self.last = Some(Record {
            time: record.time,
            level: record.level,
            component: record.component.clone(),
            origin: Origin::Parsed,
            ..Record::default()
        });
        return Some(record);
    }
}

// The history of one log, oldest file first.
struct Stream<'log> {
    log: &'log LogFile,
    files: VecDeque<Opened>,
    active: bool,
    // Time of the newest timed record read, which places untimed ones.
    clock: Option<Timestamp>,
    head: Option<Record>,
    records: Assembler,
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
            let end = at_end(log, selection).map_err(|err| return read_error(log.path(), err));
            tracked.push(end?);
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

            // A poll without new lines ends the record that was held back.
            if !mem::take(&mut log.records.grew) {
                follow_up(log.records.take(), output)?;
            }
        }

        output.flush()?;
        if !output.stopped() {
            thread::sleep(POLL);
        }
    }
    for log in &mut tracked {
        follow_up(log.records.take(), output)?;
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

fn at_end(log: &LogFile, selection: Selection) -> io::Result<Tracked<'_>> {
    let mut snapshot = Snapshot::take(log.path(), |_| return false)?;
    let known = snapshot.newest_stamp();
    let reader = match snapshot.active.take() {
        Some(mut active) => {
            active.reader.skip_to_end()?;
            Some(active.reader)
        }
        None => None,
    };
    return Ok(Tracked {
        log,
        reader,
        known,
        records: Assembler::new(selection),
    });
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
            records: Assembler::new(selection),
        });
        streams.push(Stream {
            log,
            files,
            active,
            clock: None,
            head: None,
            records: Assembler::new(selection),
        });
    }

    let need_clock = streams.len() > 1;

    if let Some(limit) = selection.lines {
        for stream in &mut streams {
            stream.seek_tail(limit, need_clock, selection, output)?;
        }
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
        tracked.records = stream.records;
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

struct TailScan {
    limit: usize,
    need_clock: bool,
    matched: usize,
    target: Option<(usize, u64)>,
    found_clock: Option<Timestamp>,
    continuations: Vec<String>,
}

impl TailScan {
    fn inspect(
        &mut self,
        stream: &Stream<'_>,
        mut bytes: &[u8],
        is_unterminated_active: bool,
        file_index: usize,
        line_start: u64,
        selection: Selection,
        output: &Output<'_>,
    ) -> bool {
        if is_unterminated_active && (selection.watch || !is_record(bytes, stream.log, selection)) {
            return false;
        }
        if let Some(stripped) = bytes.strip_suffix(b"\r") {
            bytes = stripped;
        }

        let mut record = match selection.parser {
            Some(Parser(parser)) => {
                let text = String::from_utf8_lossy(bytes);
                match parser(stream.log.component.as_deref(), &text) {
                    Some(ParsedLine::Continuation) => {
                        if self.target.is_none() {
                            self.continuations.push(text.into_owned());
                        }
                        return false;
                    }
                    Some(ParsedLine::Record(parsed)) => {
                        let mut record = Record::parsed(&text, parsed);

                        if let Some((json_text, object)) = json_object(bytes) {
                            json_text.clone_into(&mut record.raw);
                            record.lacks_component = !names_component(&object);
                            record.origin = Origin::ParsedJson;
                        }
                        record
                    }
                    None if selection.plain_text => Record::plain(&text),
                    None => return false,
                }
            }
            None => {
                let Some(record) = Record::json(bytes).or_else(|| {
                    return selection
                        .plain_text
                        .then(|| return Record::plain(&String::from_utf8_lossy(bytes)));
                }) else {
                    return false;
                };
                record
            }
        };

        if !self.continuations.is_empty() {
            let mut size = record.raw.len();
            for line in self.continuations.drain(..).rev() {
                size = size.saturating_add(line.len());
                if size <= MAX_RECORD {
                    record.continuation.push(line);
                }
            }
        }

        if self.target.is_some() {
            if record.time.is_some() {
                self.found_clock = record.time;
                return true;
            }
            return false;
        }
        if record.component.is_none() {
            record.component.clone_from(&stream.log.component);
        }
        if output.filter.matches(&record) {
            self.matched += 1;
            if self.matched == self.limit {
                self.target = Some((file_index, line_start));
                if !self.need_clock || record.time.is_some() {
                    return true;
                }
            }
        }
        return false;
    }
}

impl Stream<'_> {
    // Positions this stream at the earliest byte needed for the last `limit` matches
    // (and resolves the preceding timestamp when merging multiple streams).
    fn seek_tail(
        &mut self,
        limit: usize,
        need_clock: bool,
        selection: Selection,
        output: &Output<'_>,
    ) -> Result<(), Error> {
        let mut scan = TailScan {
            limit,
            need_clock,
            matched: 0,
            target: None,
            found_clock: None,
            continuations: Vec::new(),
        };
        let mut scanned: u64 = 0;
        let mut chunk = Vec::new();
        let mut carry = Vec::new();
        let mut combined = Vec::new();
        let file_count = self.files.len();

        for index in (0..file_count).rev() {
            let is_active = self.active && index + 1 == file_count;
            let Some(file_meta) = self.files.get(index).map(|opened| {
                return opened
                    .reader
                    .file()
                    .metadata()
                    .map(|metadata| return (metadata.len(), opened.path.clone()))
                    .map_err(|err| return read_error(&opened.path, err));
            }) else {
                continue;
            };
            let (length, path) = file_meta?;
            let mut end = length;
            let mut saw_line = false;
            let mut carry_oversized = false;

            carry.clear();

            while end > 0 {
                let start = end.saturating_sub(TAIL_CHUNK as u64);
                let size = usize::try_from(end - start).unwrap_or(TAIL_CHUNK);
                scanned = scanned.saturating_add(size as u64);
                if scanned > TAIL_SCAN_LIMIT {
                    return Ok(());
                }

                chunk.resize(size, 0);

                let Some(opened) = self.files.get(index) else {
                    break;
                };
                let mut file = opened.reader.file();
                let read = file
                    .seek(SeekFrom::Start(start))
                    .and_then(|_| return file.read_exact(&mut chunk));
                read.map_err(|err| return read_error(&path, err))?;

                let mut rem = chunk.as_slice();

                while let Some(nl) = rem.iter().rposition(|&byte| return byte == b'\n') {
                    let Some((before, with_nl)) = rem.split_at_checked(nl) else {
                        break;
                    };
                    let after = with_nl.get(1..).unwrap_or_default();
                    rem = before;
                    let is_last_line = !saw_line;
                    let is_trailing_empty = !saw_line && after.is_empty() && carry.is_empty();
                    saw_line = true;

                    if is_trailing_empty {
                        continue;
                    }
                    let line_start = start + nl as u64 + 1;
                    let line_bytes: Option<&[u8]> = if carry_oversized {
                        None
                    } else if carry.is_empty() {
                        Some(after)
                    } else if after.len() + carry.len() > MAX_RECORD {
                        None
                    } else {
                        combined.clear();
                        combined.extend_from_slice(after);
                        combined.extend_from_slice(&carry);
                        Some(&combined)
                    };
                    carry.clear();
                    carry_oversized = false;

                    if let Some(bytes) = line_bytes
                        && scan.inspect(
                            self,
                            bytes,
                            is_active && is_last_line,
                            index,
                            line_start,
                            selection,
                            output,
                        )
                    {
                        return self.apply_tail_target(scan.target, scan.found_clock);
                    }
                }

                if carry_oversized || rem.len() + carry.len() > MAX_RECORD {
                    carry.clear();
                    carry_oversized = true;
                } else if !rem.is_empty() {
                    let old_len = carry.len();
                    carry.resize(old_len + rem.len(), 0);
                    carry.copy_within(..old_len, rem.len());

                    if let Some(prefix) = carry.get_mut(..rem.len()) {
                        prefix.copy_from_slice(rem);
                    }
                }

                end = start;
            }

            if !carry_oversized
                && (!carry.is_empty() || length > 0)
                && scan.inspect(
                    self,
                    &carry,
                    is_active && !saw_line,
                    index,
                    0,
                    selection,
                    output,
                )
            {
                return self.apply_tail_target(scan.target, scan.found_clock);
            }
        }

        return self.apply_tail_target(scan.target, scan.found_clock);
    }

    fn apply_tail_target(
        &mut self,
        target: Option<(usize, u64)>,
        found_clock: Option<Timestamp>,
    ) -> Result<(), Error> {
        let Some((file_index, offset)) = target else {
            return Ok(());
        };
        if file_index == 0 && offset == 0 {
            return Ok(());
        }
        self.files.drain(..file_index);
        if offset > 0
            && let Some(file) = self.files.front_mut()
        {
            file.reader
                .seek_to(offset)
                .map_err(|err| return read_error(&file.path, err))?;
        }
        self.clock = found_clock;
        return Ok(());
    }

    // Reads on until a record matches or the history ends. The active file stays in
    // the queue so that it can be followed.
    fn advance(&mut self, selection: Selection, output: &mut Output<'_>) -> Result<(), Error> {
        while !output.stopped() {
            let complete = match self.entry(selection, output)? {
                Some((entry, path)) => self.records.add(entry, self.log, &path, output),
                None => match self.records.take() {
                    Some(record) => Some(record),
                    None => return Ok(()),
                },
            };
            if let Some(record) = complete {
                self.clock = record.time.or(self.clock);
                if output.filter.matches(&record) {
                    self.head = Some(record);
                    return Ok(());
                }
            }
        }
        return Ok(());
    }

    // The next readable line and its file, or `None` at the end of the history.
    fn entry(
        &mut self,
        selection: Selection,
        output: &mut Output<'_>,
    ) -> Result<Option<(Entry, PathBuf)>, Error> {
        while !output.stopped() {
            let is_active = self.active && self.files.len() == 1;
            let Some(file) = self.files.front_mut() else {
                return Ok(None);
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
                        || (!selection.watch
                            && is_record(file.reader.partial(), self.log, selection));
                    let last = whole.then(|| return file.reader.finish()).flatten();
                    let Some(line) = last else {
                        if is_active {
                            return Ok(None);
                        }
                        self.files.pop_front();
                        continue;
                    };
                    line
                }
            };

            let number = file.reader.number();
            if let Some(entry) = parse(line, self.log, &file.path, number, selection, output) {
                return Ok(Some((entry, file.path.clone())));
            }
        }
        return Ok(None);
    }
}

fn is_record(line: &[u8], log: &LogFile, selection: Selection) -> bool {
    return match selection.parser {
        Some(Parser(parser)) => matches!(
            parser(log.component.as_deref(), &String::from_utf8_lossy(line)),
            Some(ParsedLine::Record(_))
        ),
        None => Record::json(line).is_some(),
    };
}

fn parse(
    line: Line,
    log: &LogFile,
    path: &Path,
    number: Option<u64>,
    selection: Selection,
    output: &mut Output<'_>,
) -> Option<Entry> {
    let origin = path.to_string_lossy();

    let Line::Text(mut bytes) = line else {
        output.warn_oversized(&origin, number);
        return None;
    };
    if bytes.last() == Some(&b'\r') {
        bytes.pop();
    }

    let plain = |text: &str| return selection.plain_text.then(|| return Record::plain(text));

    let (record, problem) = match selection.parser {
        Some(Parser(parser)) => {
            let text = String::from_utf8_lossy(&bytes);
            let record = match parser(log.component.as_deref(), &text) {
                Some(ParsedLine::Continuation) => {
                    return Some(Entry::Continuation(text.into_owned()));
                }
                Some(ParsedLine::Record(record)) => {
                    let mut record = Record::parsed(&text, record);

                    if let Some((text, object)) = json_object(&bytes) {
                        text.clone_into(&mut record.raw);
                        record.lacks_component = !names_component(&object);
                        record.origin = Origin::ParsedJson;
                    }
                    Some(record)
                }
                None => plain(&text),
            };
            (record, "unrecognized record")
        }
        None => (
            Record::json(&bytes).or_else(|| return plain(&String::from_utf8_lossy(&bytes))),
            "malformed JSON record",
        ),
    };
    let Some(mut record) = record else {
        output.warn(&origin, number, problem);
        return None;
    };
    if record.component.is_none() {
        record.component.clone_from(&log.component);
    }
    return Some(Entry::Record(record));
}

// Prints a record read while following, if the filters let it through.
fn follow_up(record: Option<Record>, output: &mut Output<'_>) -> Result<(), Error> {
    let Some(record) = record.filter(|record| return output.filter.matches(record)) else {
        return Ok(());
    };
    output.print(&record)?;
    return output.flush();
}

// Prints every complete line that the reader has not returned yet.
fn drain(
    reader: &mut LineReader,
    log: &LogFile,
    records: &mut Assembler,
    selection: Selection,
    output: &mut Output<'_>,
) -> Result<(), Error> {
    while !output.stopped() {
        let next = reader
            .next_line()
            .map_err(|err| return read_error(log.path(), err))?;
        match next {
            Next::Line(line) => emit(line, reader.number(), log, records, selection, output)?,
            Next::Replaced => {
                follow_up(records.take(), output)?;
                output.notice("truncated", log.path(), "reading it from the start");
                reader.rewind();
            }
            Next::End => break,
        }
    }
    return Ok(());
}

fn emit(
    line: Line,
    number: Option<u64>,
    log: &LogFile,
    records: &mut Assembler,
    selection: Selection,
    output: &mut Output<'_>,
) -> Result<(), Error> {
    let Some(entry) = parse(line, log, log.path(), number, selection, output) else {
        return Ok(());
    };
    let complete = records.add(entry, log, log.path(), output);
    return follow_up(complete, output);
}

// Reads a file to its end, for one that was rotated away.
fn drain_finished(
    reader: &mut LineReader,
    log: &LogFile,
    records: &mut Assembler,
    selection: Selection,
    output: &mut Output<'_>,
) -> Result<(), Error> {
    drain(reader, log, records, selection, output)?;

    if let Some(line) = reader.finish() {
        emit(line, reader.number(), log, records, selection, output)?;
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
            return drain(reader, log, &mut tracked.records, selection, output);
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

    // Backups that nothing already read leads up to.
    let detached = !snapshot.joined && !snapshot.backups.is_empty();

    if let Some(mut reader) = tracked.reader.take() {
        drain_finished(&mut reader, log, &mut tracked.records, selection, output)?;
        // A removed file can mark no place among the backups.
        let finished = stamp(reader.file()).map_err(failed)?;

        if locate(log.path(), finished.id, 0)
            .map_err(failed)?
            .is_some()
        {
            tracked.known = Some(finished);
        } else if detached && is_removed(reader.file()).map_err(failed)? {
            // Files that came after it may have been removed without ever being read.
            output.notice(
                "gap in",
                log.path(),
                "rotation may have removed records before they were read",
            );
        }
    }
    tracked.known = snapshot.newest_stamp().or(tracked.known);
    for mut backup in snapshot.backups {
        drain_finished(
            &mut backup.reader,
            log,
            &mut tracked.records,
            selection,
            output,
        )?;
    }

    if let Some(mut active) = snapshot.active {
        drain(
            &mut active.reader,
            log,
            &mut tracked.records,
            selection,
            output,
        )?;
        tracked.reader = Some(active.reader);
    }
    return Ok(());
}
