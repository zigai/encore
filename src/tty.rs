//! The controlling terminal, streams for interfaces, terminal size per stream and
//! notice of size changes.

use std::fs::File;
use std::io::{self, IsTerminal, Read};
use std::os::fd::{AsFd, AsRawFd};
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use signal_hook::SigId;
use signal_hook::low_level::{self, pipe};

/// Where the streams of [`InterfaceStreams`] come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamSource {
    /// Standard input and standard output, which are both terminals.
    Standard,
    /// The controlling terminal, because standard input or output is redirected.
    Terminal,
}

/// Streams on which a tool can show an interface and read keys.
#[derive(Debug)]
pub struct InterfaceStreams {
    /// Keyboard input. It bypasses the buffer of [`std::io::Stdin`].
    pub input: File,
    /// Screen output. It bypasses the buffer of [`std::io::Stdout`].
    pub output: File,
    /// Where `input` and `output` come from.
    pub source: StreamSource,
}

/// Opens the controlling terminal (`/dev/tty`) for reading and writing.
///
/// # Errors
///
/// Returns an [`io::Error`] when the process has no controlling terminal.
pub fn open() -> io::Result<File> {
    return File::options().read(true).write(true).open("/dev/tty");
}

/// Chooses the streams for an interface, keeping redirected standard streams free
/// for data.
///
/// Uses standard input and output when both are terminals and `/dev/tty` otherwise.
///
/// # Errors
///
/// Returns an [`io::Error`] when a standard stream is redirected and there is no
/// controlling terminal, or when a standard stream cannot be duplicated.
pub fn interface_streams() -> io::Result<InterfaceStreams> {
    let stdin = io::stdin();
    let stdout = io::stdout();

    if stdin.is_terminal() && stdout.is_terminal() {
        return Ok(InterfaceStreams {
            input: File::from(stdin.as_fd().try_clone_to_owned()?),
            output: File::from(stdout.as_fd().try_clone_to_owned()?),
            source: StreamSource::Standard,
        });
    }

    let input = open()?;
    let output = input.try_clone()?;
    return Ok(InterfaceStreams {
        input,
        output,
        source: StreamSource::Terminal,
    });
}

/// Returns `(columns, rows)` of the terminal behind `stream`, or `None` when it is not
/// a terminal or reports no size.
#[must_use]
pub fn window_size(stream: &impl AsFd) -> Option<(u16, u16)> {
    let mut size = libc::winsize {
        ws_row: 0,
        ws_col: 0,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };

    // SAFETY: the descriptor is borrowed from `stream`, so it stays open for the call,
    // and `TIOCGWINSZ` writes only into `size`, a valid and aligned `winsize`.
    let rc = unsafe { libc::ioctl(stream.as_fd().as_raw_fd(), libc::TIOCGWINSZ, &raw mut size) };

    if rc != 0 || size.ws_col == 0 || size.ws_row == 0 {
        return None;
    }

    return Some((size.ws_col, size.ws_row));
}

/// Reports changes of the terminal's size, which arrive as `SIGWINCH`.
///
/// Every watcher sees every change, and dropping a watcher ends its watching. Handlers
/// that other code installed through `signal-hook`, or before the first watcher was
/// created, keep running.
#[derive(Debug)]
pub struct ResizeWatcher {
    // Gets a byte for every `SIGWINCH`.
    changes: UnixStream,
    id: SigId,
}

impl ResizeWatcher {
    /// Starts watching.
    ///
    /// # Errors
    ///
    /// Returns an [`io::Error`] when the signal cannot be watched.
    pub fn new() -> io::Result<Self> {
        let (changes, sender) = UnixStream::pair()?;
        changes.set_nonblocking(true)?;

        let id = pipe::register(libc::SIGWINCH, sender)?;
        return Ok(Self { changes, id });
    }

    /// Returns `true` if the size changed since the watcher was created or last
    /// reported a change.
    pub fn changed(&mut self) -> bool {
        let mut buffer = [0_u8; 64];

        let mut changed = false;
        // Ends with `WouldBlock` once empty.
        while matches!(self.changes.read(&mut buffer), Ok(1..)) {
            changed = true;
        }

        return changed;
    }

    /// Like [`ResizeWatcher::changed`], but waits up to `timeout` for a change.
    pub fn wait_timeout(&mut self, timeout: Duration) -> bool {
        let deadline = Instant::now().checked_add(timeout);

        loop {
            if self.changed() {
                return true;
            }
            let timeout_ms = match deadline {
                None => -1,
                Some(deadline) => {
                    let left = deadline.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        return false;
                    }
                    libc::c_int::try_from(left.as_micros().div_ceil(1000))
                        .unwrap_or(libc::c_int::MAX)
                }
            };
            let mut poll = libc::pollfd {
                fd: self.changes.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: `poll` points to one initialized `pollfd` whose descriptor `self`
            // keeps open. An interrupted or failed call is followed by another look.
            let _ = unsafe { libc::poll(&raw mut poll, 1, timeout_ms) };
        }
    }
}

impl Drop for ResizeWatcher {
    fn drop(&mut self) {
        low_level::unregister(self.id);
    }
}
