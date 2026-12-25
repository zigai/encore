//! Reading a journald unit through `journalctl --output=json`.

use std::io::{self, Read};
#[cfg(target_os = "linux")]
use std::os::unix::process::{CommandExt, parent_id};
#[cfg(target_os = "linux")]
use std::process;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::Duration;

use jiff::Timestamp;
use serde_json::Value;

use super::Error;
use super::follow::Selection;
use super::level::Level;
use super::lines::{Line, Splitter};
use super::output::Output;
use super::record::Record;
use super::source::Journal;
use crate::term::escape_controls;

const PROGRAM: &str = "journalctl";
// Also the longest time before a request to stop is noticed.
const POLL: Duration = Duration::from_millis(40);
const STDERR_LIMIT: u64 = 4096;

struct Entry {
    record: Record,
    cursor: Option<String>,
}

// A running `journalctl`, killed when dropped.
struct Stream {
    child: Child,
    chunks: Receiver<io::Result<Vec<u8>>>,
    errors: Receiver<String>,
    chunk: Vec<u8>,
    position: usize,
    splitter: Splitter,
}

impl Drop for Stream {
    fn drop(&mut self) {
        // Both fail only when the process is already gone.
        drop(self.child.kill());
        drop(self.child.wait());
    }
}

impl Stream {
    fn start(journal: &Journal, extra: &[&str]) -> Result<Self, Error> {
        let mut command = Command::new(PROGRAM);
        command
            .args(journal.selection())
            // `--all` keeps long fields, which the JSON output otherwise nulls.
            .args(["--output=json", "--no-pager", "--all"])
            .args(extra)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        end_with_parent(&mut command);
        let mut child = command.spawn().map_err(|err| {
            if err.kind() == io::ErrorKind::NotFound {
                return Error::Journal(format!(
                    "{PROGRAM} was not found in PATH; reading these logs needs systemd"
                ));
            }
            return Error::Journal(format!("cannot run {PROGRAM}: {err}"));
        })?;

        // Threads are never joined: a process that inherited a pipe can outlive the
        // child, and each thread ends once its receiver is gone or the pipe closes.
        let (chunk_sender, chunks) = mpsc::sync_channel(4);
        if let Some(mut stdout) = child.stdout.take() {
            thread::spawn(move || {
                let mut buffer = vec![0; 64 * 1024];
                loop {
                    let read = stdout.read(&mut buffer).map(|count| {
                        return buffer.get(..count).unwrap_or_default().to_vec();
                    });
                    let done = read.as_ref().map_or(true, Vec::is_empty);

                    if chunk_sender.send(read).is_err() || done {
                        break;
                    }
                }
            });
        }

        let (error_sender, errors) = mpsc::channel();
        if let Some(mut stderr) = child.stderr.take() {
            thread::spawn(move || {
                let mut text = Vec::new();
                let head = (&mut stderr).take(STDERR_LIMIT).read_to_end(&mut text);

                if head.is_ok() {
                    // Drained so that a chatty process is not blocked.
                    drop(io::copy(&mut stderr, &mut io::sink()));
                }

                drop(error_sender.send(String::from_utf8_lossy(&text).trim().to_owned()));
            });
        }

        return Ok(Self {
            child,
            chunks,
            errors,
            chunk: Vec::new(),
            position: 0,
            splitter: Splitter::default(),
        });
    }

    // The next line, or `None` when the output ended or a stop was requested.
    fn next_line(&mut self, output: &Output<'_>) -> Result<Option<Line>, Error> {
        while !output.stopped() {
            let mut rest = self.chunk.get(self.position..).unwrap_or_default();
            if !rest.is_empty() {
                let line = self.splitter.push(&mut rest);
                self.position = self.chunk.len() - rest.len();

                if let Some(line) = line {
                    return Ok(Some(line));
                }
                continue;
            }

            match self.chunks.recv_timeout(POLL) {
                Ok(Ok(chunk)) if !chunk.is_empty() => {
                    self.chunk = chunk;
                    self.position = 0;
                }
                Ok(Err(err)) => {
                    return Err(Error::Journal(format!("cannot read {PROGRAM}: {err}")));
                }
                Err(RecvTimeoutError::Timeout) => {}
                Ok(Ok(_)) | Err(RecvTimeoutError::Disconnected) => {
                    if let Some(line) = self.splitter.finish() {
                        return Ok(Some(line));
                    }
                    // `Ctrl-C` reaches `journalctl` too, and its exit is then no error.
                    if !output.stopped() {
                        self.check_exit()?;
                    }
                    return Ok(None);
                }
            }
        }
        return Ok(None);
    }

    // The next entry, warning about lines that are none.
    fn next_entry(&mut self, output: &mut Output<'_>) -> Result<Option<Entry>, Error> {
        while let Some(line) = self.next_line(output)? {
            match line {
                Line::Oversized => output.warn_oversized(PROGRAM, None),
                Line::Text(bytes) => match decode(&bytes) {
                    Some(entry) => return Ok(Some(entry)),
                    None => output.warn(PROGRAM, None, "malformed journal entry"),
                },
            }
        }
        return Ok(None);
    }

    fn check_exit(&mut self) -> Result<(), Error> {
        let status = self
            .child
            .wait()
            .map_err(|err| return Error::Journal(format!("cannot wait for {PROGRAM}: {err}")))?;
        if status.success() {
            return Ok(());
        }
        let said = self
            .errors
            .recv_timeout(Duration::from_secs(1))
            .unwrap_or_default();
        let said = escape_controls(&said);

        return Err(Error::Journal(format!(
            "{PROGRAM} failed ({status}): {said}"
        )));
    }
}

// A signal can end this program without running destructors, and an idle
// `journalctl --follow` would stay behind, so the kernel is told to kill it.
#[cfg(target_os = "linux")]
fn end_with_parent(command: &mut Command) {
    let parent = process::id();
    let ask = move || {
        // SAFETY: `prctl` with this option takes a signal number and no pointers.
        if unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // The parent may have ended before the request was made.
        if parent_id() != parent {
            return Err(io::Error::from(io::ErrorKind::Interrupted));
        }
        return Ok(());
    };
    // SAFETY: between `fork` and `exec` the closure only calls `prctl` and `getppid`,
    // which are async-signal-safe, and allocates nothing.
    unsafe { command.pre_exec(ask) };
}

// journald exists only on Linux.
#[cfg(not(target_os = "linux"))]
fn end_with_parent(_command: &mut Command) {}

pub(super) fn show(
    journal: &Journal,
    selection: Selection,
    output: &mut Output<'_>,
) -> Result<(), Error> {
    if selection.lines == Some(0) {
        if !selection.watch {
            return Ok(());
        }
        return follow(journal, "--lines=0", output);
    }

    // Where following resumes: the newest entry read, whether or not it matched.
    let mut cursor: Option<String> = None;
    let mut seen = false;
    match selection.lines {
        Some(limit) => {
            // Newest first, so that reading can end at the limit.
            let mut stream = Stream::start(journal, &["--reverse"])?;
            let mut newest = Vec::new();

            while newest.len() < limit {
                let Some(entry) = stream.next_entry(output)? else {
                    break;
                };
                seen = true;
                cursor = cursor.or(entry.cursor);

                if output.filter.matches(&entry.record) {
                    newest.push(entry.record);
                }
            }
            drop(stream);

            if output.stopped() {
                return Ok(());
            }

            newest.reverse();
            if !selection.watch && !output.renderer.relative {
                output.renderer.time_only = output.renderer.all_today(&newest);
            }
            for record in &newest {
                output.print(record)?;
            }
        }
        None => {
            let mut stream = Stream::start(journal, &[])?;
            while let Some(entry) = stream.next_entry(output)? {
                seen = true;
                cursor = entry.cursor.or(cursor);

                if output.filter.matches(&entry.record) {
                    output.print(&entry.record)?;
                }
            }
        }
    }
    output.flush()?;

    if !selection.watch || output.stopped() {
        return Ok(());
    }
    output.renderer.time_only = false;
    let resume = match &cursor {
        Some(cursor) => format!("--after-cursor={cursor}"),
        // Nothing was there, so whatever comes is new.
        None if !seen => "--lines=all".to_owned(),
        None => "--lines=0".to_owned(),
    };

    return follow(journal, &resume, output);
}

fn follow(journal: &Journal, resume: &str, output: &mut Output<'_>) -> Result<(), Error> {
    let mut stream = Stream::start(journal, &["--follow", resume])?;
    while let Some(entry) = stream.next_entry(output)? {
        if output.filter.matches(&entry.record) {
            output.print(&entry.record)?;
            output.flush()?;
        }
    }
    return Ok(());
}

// A message that is itself a JSON record keeps its own fields; the journal only fills
// in what it does not say.
fn decode(line: &[u8]) -> Option<Entry> {
    let entry: Value = serde_json::from_slice(line).ok()?;
    let entry = entry.as_object()?;
    let text = |key: &str| return entry.get(key).and_then(Value::as_str);

    let message = match entry.get("MESSAGE") {
        Some(Value::String(message)) => message.clone(),
        // A message that is not UTF-8 arrives as its bytes.
        Some(Value::Array(bytes)) => {
            let bytes: Vec<u8> = bytes
                .iter()
                .filter_map(|byte| return u8::try_from(byte.as_u64()?).ok())
                .collect();
            String::from_utf8_lossy(&bytes).into_owned()
        }
        _ => String::new(),
    };
    let mut record = Record::json(message.as_bytes()).unwrap_or_else(|| {
        return Record::plain(&message);
    });

    record.component = record
        .component
        .or_else(|| return text("SYSLOG_IDENTIFIER").map(str::to_owned));
    record.time = record.time.or_else(|| {
        let micros = text("__REALTIME_TIMESTAMP")?.parse().ok()?;
        return Timestamp::from_microsecond(micros).ok();
    });
    record.level = record.level.or_else(|| {
        return match text("PRIORITY")?.trim() {
            "0" | "1" | "2" => Some(Level::Fatal),
            "3" => Some(Level::Error),
            "4" => Some(Level::Warn),
            "5" | "6" => Some(Level::Info),
            "7" => Some(Level::Debug),
            _ => None,
        };
    });

    return Some(Entry {
        record,
        cursor: text("__CURSOR").map(str::to_owned),
    });
}
