//! Delayed spinner and status line on standard error.
//!
//! Both draw only when standard error is a terminal, `TERM` is not `dumb` and the
//! options are not quiet, and only once the work has lasted longer than the delay.

use std::env;
use std::io::{self, IsTerminal, Write};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::term::{self, CursorGuard, escape_controls};
#[cfg(unix)]
use crate::tty;
use crate::width::{clusters, visible_width};

/// Time the work must last before anything is drawn, unless
/// [`ProgressOptions::delay`] changes it.
pub const DEFAULT_DELAY: Duration = Duration::from_millis(500);

const FRAME_TIME: Duration = Duration::from_millis(80);
const FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
const CLEAR_LINE: &str = "\r\x1b[2K";
const DEFAULT_COLUMNS: u16 = 80;

/// Options for [`Spinner`] and [`Status`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgressOptions {
    quiet: bool,
    delay: Duration,
}

impl ProgressOptions {
    /// Creates options that draw after [`DEFAULT_DELAY`].
    #[must_use]
    pub const fn new() -> Self {
        return Self {
            quiet: false,
            delay: DEFAULT_DELAY,
        };
    }

    /// Draws nothing at all, as for `--quiet`.
    #[must_use]
    pub const fn quiet(mut self, quiet: bool) -> Self {
        self.quiet = quiet;
        return self;
    }

    /// Sets how long the work must last before anything is drawn.
    #[must_use]
    pub const fn delay(mut self, delay: Duration) -> Self {
        self.delay = delay;
        return self;
    }
}

impl Default for ProgressOptions {
    fn default() -> Self {
        return Self::new();
    }
}

/// An animated line showing that work is running.
///
/// Dropping it stops it like [`Spinner::stop`].
#[derive(Debug)]
pub struct Spinner {
    line: Line,
}

impl Spinner {
    /// Starts a spinner with default options.
    #[must_use]
    pub fn new(message: &str) -> Self {
        return Self::with_options(message, &ProgressOptions::new());
    }

    /// Starts a spinner.
    #[must_use]
    pub fn with_options(message: &str, options: &ProgressOptions) -> Self {
        return Self {
            line: Line::start(message, options, &FRAMES),
        };
    }

    /// Replaces the message.
    pub fn update(&self, message: &str) {
        self.line.update(message);
    }

    /// Clears the line, shows the cursor again and joins the drawing thread.
    pub fn stop(self) {
        drop(self);
    }

    /// Stops and prints `summary` as a finished line, when progress is shown at all.
    pub fn done(self, summary: &str) {
        self.line.done(summary);
    }
}

/// A line showing the current step, redrawn only when the message changes.
///
/// Dropping it stops it like [`Status::stop`].
#[derive(Debug)]
pub struct Status {
    line: Line,
}

impl Status {
    /// Starts a status line with default options.
    #[must_use]
    pub fn new(message: &str) -> Self {
        return Self::with_options(message, &ProgressOptions::new());
    }

    /// Starts a status line.
    #[must_use]
    pub fn with_options(message: &str, options: &ProgressOptions) -> Self {
        return Self {
            line: Line::start(message, options, &[]),
        };
    }

    /// Replaces the message.
    pub fn update(&self, message: &str) {
        self.line.update(message);
    }

    /// Clears the line, shows the cursor again and joins the drawing thread.
    pub fn stop(self) {
        drop(self);
    }

    /// Stops and prints `summary` as a finished line, when progress is shown at all.
    pub fn done(self, summary: &str) {
        self.line.done(summary);
    }
}

#[derive(Debug)]
struct Line {
    shown: bool,
    /// Dropping the sender tells the thread to stop.
    messages: Option<Sender<String>>,
    thread: Option<JoinHandle<()>>,
}

impl Line {
    fn start(message: &str, options: &ProgressOptions, frames: &'static [&'static str]) -> Self {
        let shown = !options.quiet
            && io::stderr().is_terminal()
            && env::var_os("TERM").is_none_or(|value| return value != "dumb");

        if !shown {
            return Self {
                shown,
                messages: None,
                thread: None,
            };
        }

        let (messages, receiver) = mpsc::channel();
        let message = message.to_owned();
        let delay = options.delay;
        // Progress is decoration, so work goes on when no thread can be started.
        let thread = thread::Builder::new()
            .name("progress".to_owned())
            .spawn(move || run(&receiver, message, delay, frames))
            .ok();

        return Self {
            shown,
            messages: Some(messages),
            thread,
        };
    }

    fn update(&self, message: &str) {
        if let Some(messages) = &self.messages {
            // Fails only when the thread has already ended and draws nothing.
            drop(messages.send(message.to_owned()));
        }
    }

    fn done(mut self, summary: &str) {
        self.stop();

        if self.shown && !summary.is_empty() {
            let line = format!("{}\n", escape_controls(summary));
            // A summary that cannot reach the terminal has nowhere else to go.
            drop(io::stderr().write_all(line.as_bytes()));
        }
    }

    fn stop(&mut self) {
        self.messages = None;
        if let Some(thread) = self.thread.take() {
            // The thread does not panic.
            drop(thread.join());
        }
    }
}

impl Drop for Line {
    fn drop(&mut self) {
        self.stop();
    }
}

fn run(messages: &Receiver<String>, message: String, delay: Duration, frames: &[&str]) {
    let mut message = message;
    let started = Instant::now();

    while let Some(remaining) = delay.checked_sub(started.elapsed()) {
        match messages.recv_timeout(remaining) {
            Ok(next) => message = next,
            Err(RecvTimeoutError::Timeout) => break,
            Err(RecvTimeoutError::Disconnected) => {
                return;
            }
        }
    }

    let mut cursor = CursorGuard::stderr();
    // Write failures mean the terminal is gone; there is nowhere to report them.
    drop(cursor.hide_cursor());

    let mut frame = frames.iter().cycle();
    let mut glyph = frame.next();
    loop {
        draw(cursor.writer_mut(), glyph.copied(), &message);

        let next = if frames.is_empty() {
            messages.recv().map_err(RecvTimeoutError::from)
        } else {
            messages.recv_timeout(FRAME_TIME)
        };
        match next {
            Ok(next) => message = next,
            Err(RecvTimeoutError::Timeout) => glyph = frame.next(),
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }

    drop(cursor.writer_mut().write_all(CLEAR_LINE.as_bytes()));
    drop(cursor.restore());
}

fn draw(out: &mut impl Write, glyph: Option<&str>, message: &str) {
    let message = escape_controls(message);
    let text = match glyph {
        Some(glyph) => format!("{glyph} {message}"),
        None => message.into_owned(),
    };
    // The last column stays free so the cursor never wraps to a new line.
    let line = format!("{CLEAR_LINE}{}", fit(&text, columns().saturating_sub(1)));
    drop(
        out.write_all(line.as_bytes())
            .and_then(|()| return out.flush()),
    );
}

fn columns() -> usize {
    #[cfg(unix)]
    let size = tty::window_size(&io::stderr());
    #[cfg(windows)]
    let size = term::console_size();
    #[cfg(not(any(unix, windows)))]
    let size = None;

    let size = size.or_else(|| return term::terminal_size_from_env(|key| return env::var_os(key)));
    return usize::from(size.map_or(DEFAULT_COLUMNS, |(columns, _)| return columns));
}

fn fit(text: &str, width: usize) -> String {
    if visible_width(text) <= width {
        return text.to_owned();
    }
    if width == 0 {
        return String::new();
    }

    let mut used = 0;
    let mut end = 0;
    for cluster in clusters(text) {
        used += cluster.width;
        if used >= width {
            break;
        }
        end = cluster.end;
    }
    return format!("{}…", text.get(..end).unwrap_or_default());
}
