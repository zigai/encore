//! The controlling terminal, streams for interfaces and terminal size per stream.

use std::fs::File;
use std::io::{self, IsTerminal};
use std::os::fd::{AsFd, AsRawFd};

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
