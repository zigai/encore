//! A size-rotated log file shared by threads and processes, for JSON Lines diagnostics.
//!
//! [`LogWriter`] implements [`Write`], and each write call is one record. With
//! `tracing-subscriber`, pass `move || return writer.clone()` to `with_writer`.

use std::cell::Cell;
use std::ffi::OsString;
use std::fmt;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Write};
use std::panic::{self, PanicHookInfo};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use jiff::Timestamp;
use serde::Serialize;

const DEFAULT_MAX_BYTES: u64 = 10 * 1024 * 1024;
const DEFAULT_MAX_BACKUPS: usize = 3;
const REPORT_INTERVAL: Duration = Duration::from_secs(30);

thread_local! {
    static APPENDING: Cell<bool> = const { Cell::new(false) };
}

/// Appends records to a log file, rotating it into `<path>.1` (newest) to `<path>.N`.
///
/// Each write call, `write!` or `writeln!` is one record, so end it with a newline. A
/// failed write drops the record and warns on standard error at most once per 30 seconds.
/// A write that interrupts another on its thread is dropped silently.
///
/// Unix processes coordinate through a lock on `<path>.lock`. Elsewhere only clones of
/// one writer are serialized, so processes sharing a file may lose backups.
#[derive(Debug, Clone)]
pub struct LogWriter {
    path: PathBuf,
    max_bytes: u64,
    max_backups: usize,
    shared: Arc<Shared>,
}

#[derive(Debug, Default)]
struct Shared {
    silent: AtomicBool,
    last_report: Mutex<Option<Instant>>,
}

#[derive(Serialize)]
struct PanicRecord<'thread> {
    time: String,
    level: &'static str,
    message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    location: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    thread: Option<&'thread str>,
}

impl LogWriter {
    /// Creates a writer for `path` that rotates at 10 MiB and keeps 3 backups.
    ///
    /// The first record creates the file with mode `0600` and missing directories with
    /// `0700`. A symbolic link or special file at `path` is refused.
    #[must_use]
    pub fn new(path: impl Into<PathBuf>) -> Self {
        return Self {
            path: path.into(),
            max_bytes: DEFAULT_MAX_BYTES,
            max_backups: DEFAULT_MAX_BACKUPS,
            shared: Arc::default(),
        };
    }

    /// Sets the size at which the file moves to a backup. A larger record stays whole.
    #[must_use]
    pub fn max_bytes(mut self, max_bytes: u64) -> Self {
        self.max_bytes = max_bytes;
        return self;
    }

    /// Sets how many backups are kept. With none, rotation empties the file.
    #[must_use]
    pub fn max_backups(mut self, max_backups: usize) -> Self {
        self.max_backups = max_backups;
        return self;
    }

    /// Returns the path of the active log file.
    #[must_use]
    pub fn path(&self) -> &Path {
        return &self.path;
    }

    /// Turns off the warnings about failed writes, as JSON output mode requires.
    pub fn set_silent(&self, silent: bool) {
        self.shared.silent.store(silent, Ordering::Relaxed);
    }

    /// Records every later panic in the log, then runs the hook already installed.
    ///
    /// Each call adds another record per panic, so call it once.
    ///
    /// # Panics
    ///
    /// Panics when called from a panicking thread, like [`std::panic::set_hook`].
    pub fn record_panics(&self) {
        let writer = self.clone();
        let previous = panic::take_hook();

        panic::set_hook(Box::new(move |info| {
            writer.append_panic(info);
            previous(info);
        }));
    }

    fn append_panic(&self, info: &PanicHookInfo<'_>) {
        let payload = info.payload();
        let reason = payload
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| return payload.downcast_ref::<String>().map(String::as_str))
            .unwrap_or("unknown payload");
        let thread = thread::current();
        let record = PanicRecord {
            time: format!("{:.3}", Timestamp::now()),
            level: "error",
            message: format!("panic: {reason}"),
            location: info.location().map(ToString::to_string),
            thread: thread.name(),
        };

        if let Ok(mut line) = serde_json::to_vec(&record) {
            line.push(b'\n');
            self.append(&line);
        }
    }

    fn append(&self, record: &[u8]) {
        struct AppendingGuard;

        impl Drop for AppendingGuard {
            fn drop(&mut self) {
                APPENDING.set(false);
            }
        }

        // The mutex and the file lock are not reentrant.
        if record.is_empty() || APPENDING.replace(true) {
            return;
        }
        let _guard = AppendingGuard;

        let mut last_report = self
            .shared
            .last_report
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Err(err) = self.write_record(record) {
            let due = last_report.is_none_or(|at| return at.elapsed() >= REPORT_INTERVAL);
            if due && !self.shared.silent.load(Ordering::Relaxed) {
                *last_report = Some(Instant::now());
                // There is nowhere left to report a failure to write the warning.
                drop(writeln!(
                    io::stderr(),
                    "warning: log write failed: {}: {err}",
                    self.path.display()
                ));
            }
        }
    }

    fn write_record(&self, record: &[u8]) -> io::Result<()> {
        if let Some(directory) = self.path.parent() {
            create_directory(directory)?;
        }

        #[cfg(unix)]
        let _lock = FileLock::acquire(&with_suffix(&self.path, "lock"))?;

        // Opened for each record, so that a file renamed or removed by anyone else is
        // never written to.
        let mut file = open_log(&self.path)?;
        let mut length = file.metadata()?.len();
        let size = u64::try_from(record.len()).unwrap_or(u64::MAX);
        let mut rotation = Ok(());

        if length > 0 && length.saturating_add(size) > self.max_bytes {
            drop(file);

            // A failed rotation is reported, but the record is still written.
            rotation = self.rotate();
            file = open_log(&self.path)?;
            length = file.metadata()?.len();
        }

        if let Err(err) = file.write_all(record) {
            // Part of the record may be on disk, and the next one would join its line.
            if file.metadata().is_ok_and(|now| return now.len() > length) {
                drop(truncate(&self.path, length));
            }

            return Err(err);
        }

        return rotation;
    }

    fn rotate(&self) -> io::Result<()> {
        // Left over from a writer with a higher limit.
        let mut last = self.max_backups;

        while let Some(excess) = last.checked_add(1) {
            if fs::remove_file(self.backup(excess)).is_err() {
                break;
            }
            last = excess;
        }

        if self.max_backups == 0 {
            return truncate(&self.path, 0);
        }

        for index in (1..self.max_backups).rev() {
            rename_existing(&self.backup(index), &self.backup(index + 1))?;
        }

        return rename_existing(&self.path, &self.backup(1));
    }

    fn backup(&self, index: usize) -> PathBuf {
        return with_suffix(&self.path, &index.to_string());
    }
}

impl Write for LogWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.append(buf);
        return Ok(buf.len());
    }

    fn write_fmt(&mut self, args: fmt::Arguments<'_>) -> io::Result<()> {
        // The provided method would make one record of every formatted piece.
        let mut record = Vec::new();
        record.write_fmt(args)?;
        return self.write_all(&record);
    }

    fn flush(&mut self) -> io::Result<()> {
        return Ok(());
    }
}

#[cfg(unix)]
struct FileLock(File);

#[cfg(unix)]
impl FileLock {
    fn acquire(path: &Path) -> io::Result<Self> {
        let file = open_log(path)?;
        flock(&file, libc::LOCK_EX)?;
        return Ok(Self(file));
    }
}

#[cfg(unix)]
impl Drop for FileLock {
    fn drop(&mut self) {
        // Closing alone would not release a lock that a forked child also holds.
        drop(flock(&self.0, libc::LOCK_UN));
    }
}

#[cfg(unix)]
fn flock(file: &File, operation: libc::c_int) -> io::Result<()> {
    use std::os::fd::AsRawFd;

    loop {
        // SAFETY: the descriptor stays open while `file` is borrowed, and `flock`
        // accesses no memory of this process.
        if unsafe { libc::flock(file.as_raw_fd(), operation) } == 0 {
            return Ok(());
        }

        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::Interrupted {
            return Err(err);
        }
    }
}

fn open_log(path: &Path) -> io::Result<File> {
    return open_regular(path, OpenOptions::new().append(true).create(true));
}

// An append handle cannot change the length on Windows.
fn truncate(path: &Path, length: u64) -> io::Result<()> {
    return open_regular(path, OpenOptions::new().write(true))?.set_len(length);
}

fn open_regular(path: &Path, options: &mut OpenOptions) -> io::Result<File> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;

        // Without `O_NONBLOCK`, opening a FIFO waits for a reader.
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }

    #[cfg(not(unix))]
    if fs::symlink_metadata(path).is_ok_and(|metadata| return metadata.is_symlink()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "is a symbolic link",
        ));
    }

    let file = options.open(path)?;

    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }

    return Ok(file);
}

fn create_directory(directory: &Path) -> io::Result<()> {
    let mut builder = DirBuilder::new();
    builder.recursive(true);

    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;

        builder.mode(0o700);
    }

    return builder.create(directory);
}

fn rename_existing(from: &Path, to: &Path) -> io::Result<()> {
    return match fs::rename(from, to) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    };
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = OsString::from(path);
    name.push(".");
    name.push(suffix);
    return PathBuf::from(name);
}
