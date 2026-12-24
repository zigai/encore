//! Terminal detection, ANSI color policy, cursor restoration, `SIGPIPE`, and confirmations.

use std::borrow::Cow;
use std::env;
use std::ffi::OsStr;
use std::fmt::Write as _;
use std::io::{self, BufRead, IsTerminal, Stderr, Stdout, Write};

use thiserror::Error;

use crate::cli::{EXIT_USAGE, exit_code_for_io};

/// Determines whether ANSI color output should be enabled for the current environment.
///
/// Honors `NO_COLOR != ""` (per `no-color.org`), `NOCOLOR != ""`, `TERM != "dumb"`,
/// and requires `is_tty` to be `true`.
#[must_use]
pub fn color_enabled(is_tty: bool) -> bool {
    return color_enabled_with_env(is_tty, |key| {
        return env::var_os(key);
    });
}

/// Testable color policy helper accepting a custom environment lookup closure.
#[must_use]
pub fn color_enabled_with_env<F, V>(is_tty: bool, mut get_env: F) -> bool
where
    F: FnMut(&str) -> Option<V>,
    V: AsRef<OsStr>,
{
    if !is_tty {
        return false;
    }

    if let Some(val) = get_env("NO_COLOR") {
        if !val.as_ref().is_empty() {
            return false;
        }
    }

    if let Some(val) = get_env("NOCOLOR") {
        if !val.as_ref().is_empty() {
            return false;
        }
    }

    if let Some(val) = get_env("TERM") {
        if val.as_ref() == OsStr::new("dumb") {
            return false;
        }
    }

    return true;
}

/// Escapes control characters so untrusted text can be printed to a terminal.
///
/// Covers C0, DEL, C1 and the bidirectional formatting characters. Newline,
/// carriage return and tab become `\n`, `\r` and `\t`; the others become forms
/// such as `\x1b` or `\u202e`. Backslashes already in the text stay as they are,
/// so the result cannot be decoded back.
#[must_use]
pub fn escape_controls(text: &str) -> Cow<'_, str> {
    if !text.chars().any(needs_escape) {
        return Cow::Borrowed(text);
    }

    let mut escaped = String::with_capacity(text.len());
    for ch in text.chars() {
        push_escaped(&mut escaped, ch);
    }
    return Cow::Owned(escaped);
}

pub(crate) fn needs_escape(ch: char) -> bool {
    return ch.is_control()
        || matches!(
            ch,
            '\u{061c}'
                | '\u{200e}'
                | '\u{200f}'
                | '\u{202a}'..='\u{202e}'
                | '\u{2066}'..='\u{2069}'
        );
}

#[expect(
    clippy::let_underscore_must_use,
    reason = "writing to a String cannot fail"
)]
pub(crate) fn push_escaped(out: &mut String, ch: char) {
    match ch {
        '\n' => out.push_str("\\n"),
        '\r' => out.push_str("\\r"),
        '\t' => out.push_str("\\t"),
        _ if !needs_escape(ch) => out.push(ch),
        _ if u32::from(ch) < 0x100 => {
            let _ = write!(out, "\\x{:02x}", u32::from(ch));
        }
        _ => {
            let _ = write!(out, "\\u{:04x}", u32::from(ch));
        }
    }
}

/// Queries the current terminal dimensions as `(columns, rows)`.
///
/// On Unix, queries `TIOCGWINSZ` on standard output first and falls back to the
/// `COLUMNS` and `LINES` environment variables.
#[must_use]
pub fn terminal_size() -> Option<(u16, u16)> {
    #[cfg(unix)]
    if let Some(size) = unix_winsize(libc::STDOUT_FILENO) {
        return Some(size);
    }

    return terminal_size_from_env(|key| {
        return env::var_os(key);
    });
}

/// Queries the current terminal height in rows (`TIOCGWINSZ` first, `$LINES` fallback).
#[must_use]
pub fn terminal_height() -> Option<u16> {
    #[cfg(unix)]
    if let Some((_, rows)) = unix_winsize(libc::STDOUT_FILENO) {
        return Some(rows);
    }

    return terminal_height_from_env(|key| {
        return env::var_os(key);
    });
}

/// Parses `(columns, rows)` from an environment lookup (`COLUMNS` and `LINES`).
#[must_use]
pub fn terminal_size_from_env<F, V>(mut get_env: F) -> Option<(u16, u16)>
where
    F: FnMut(&str) -> Option<V>,
    V: AsRef<OsStr>,
{
    let cols = parse_positive_u16(get_env("COLUMNS").as_ref().map(AsRef::as_ref))?;
    let rows = parse_positive_u16(get_env("LINES").as_ref().map(AsRef::as_ref))?;
    return Some((cols, rows));
}

/// Parses terminal height in rows from an environment lookup (`LINES`).
#[must_use]
pub fn terminal_height_from_env<F, V>(mut get_env: F) -> Option<u16>
where
    F: FnMut(&str) -> Option<V>,
    V: AsRef<OsStr>,
{
    return parse_positive_u16(get_env("LINES").as_ref().map(AsRef::as_ref));
}

fn parse_positive_u16(value: Option<&OsStr>) -> Option<u16> {
    let text = value?.to_str()?;
    let parsed: u16 = text.trim().parse().ok()?;

    if parsed == 0 {
        return None;
    }
    return Some(parsed);
}

#[cfg(unix)]
fn unix_winsize(fd: libc::c_int) -> Option<(u16, u16)> {
    let mut ws = libc::winsize {
        ws_row: 0,
        ws_col: 0,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };

    // SAFETY: `ws` is a valid, aligned `libc::winsize` initialized on the stack and
    // `TIOCGWINSZ` writes only to that struct pointer.
    let rc = unsafe { libc::ioctl(fd, libc::TIOCGWINSZ, &raw mut ws) };

    if rc == 0 && ws.ws_col > 0 && ws.ws_row > 0 {
        return Some((ws.ws_col, ws.ws_row));
    }

    return None;
}

/// Restores the default `SIGPIPE` disposition (`SIG_DFL`) on Unix.
///
/// Call early in `main` before spawning threads so closed downstream pipelines exit
/// cleanly with status `141` instead of panicking on `println!`. This is a no-op on
/// non-Unix targets.
pub fn reset_sigpipe() {
    #[cfg(unix)]
    {
        // SAFETY: Setting `SIGPIPE` to `SIG_DFL` installs no custom handler function
        // and touches no shared Rust state.
        let _ = unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
    }
}

/// RAII guard tracking hidden-cursor and alternate-screen terminal state.
///
/// Always call [`CursorGuard::restore`] explicitly before calling `std::process::exit`
/// (for example on `SIGINT` exit `130`), because `process::exit` skips destructors.
#[derive(Debug)]
pub struct CursorGuard<W: Write> {
    writer: W,
    is_tty: bool,
    cursor_hidden: bool,
    alt_screen: bool,
}

impl CursorGuard<Stdout> {
    /// Creates a guard targeting standard output using its TTY status.
    #[must_use]
    pub fn stdout() -> Self {
        let out = io::stdout();
        let is_tty = out.is_terminal();
        return Self::new(out, is_tty);
    }
}

impl CursorGuard<Stderr> {
    /// Creates a guard targeting standard error using its TTY status.
    #[must_use]
    pub fn stderr() -> Self {
        let err = io::stderr();
        let is_tty = err.is_terminal();
        return Self::new(err, is_tty);
    }
}

impl<W: Write> CursorGuard<W> {
    /// Creates a guard over an arbitrary writer and explicit TTY flag.
    #[must_use]
    pub const fn new(writer: W, is_tty: bool) -> Self {
        return Self {
            writer,
            is_tty,
            cursor_hidden: false,
            alt_screen: false,
        };
    }

    /// Hides the terminal cursor (`\x1b[?25l`) when attached to a TTY.
    ///
    /// # Errors
    ///
    /// Returns any underlying write or flush error.
    pub fn hide_cursor(&mut self) -> io::Result<()> {
        if !self.is_tty || self.cursor_hidden {
            return Ok(());
        }
        self.writer.write_all(b"\x1b[?25l")?;
        self.writer.flush()?;
        self.cursor_hidden = true;
        return Ok(());
    }

    /// Switches to the alternate screen buffer (`\x1b[?1049h`) when attached to a TTY.
    ///
    /// # Errors
    ///
    /// Returns any underlying write or flush error.
    pub fn enter_alt_screen(&mut self) -> io::Result<()> {
        if !self.is_tty || self.alt_screen {
            return Ok(());
        }
        self.writer.write_all(b"\x1b[?1049h")?;
        self.writer.flush()?;
        self.alt_screen = true;
        return Ok(());
    }

    /// Explicitly leaves the alternate screen (`\x1b[?1049l`), shows the cursor
    /// (`\x1b[?25h`), and flushes the stream. Calling this multiple times is a no-op.
    ///
    /// # Errors
    ///
    /// Returns any underlying write or flush error.
    pub fn restore(&mut self) -> io::Result<()> {
        let mut wrote = false;

        if self.alt_screen {
            self.alt_screen = false;
            self.writer.write_all(b"\x1b[?1049l")?;
            wrote = true;
        }
        if self.cursor_hidden {
            self.cursor_hidden = false;
            self.writer.write_all(b"\x1b[?25h")?;
            wrote = true;
        }
        if wrote {
            self.writer.flush()?;
        }
        return Ok(());
    }

    /// Returns `true` if the cursor is currently hidden by this guard.
    #[must_use]
    pub const fn is_cursor_hidden(&self) -> bool {
        return self.cursor_hidden;
    }

    /// Returns `true` if the alternate screen is currently active under this guard.
    #[must_use]
    pub const fn is_alt_screen(&self) -> bool {
        return self.alt_screen;
    }

    /// Borrows the underlying writer.
    #[must_use]
    pub const fn writer(&self) -> &W {
        return &self.writer;
    }

    /// Mutably borrows the underlying writer.
    #[must_use]
    pub const fn writer_mut(&mut self) -> &mut W {
        return &mut self.writer;
    }
}

impl<W: Write> Drop for CursorGuard<W> {
    fn drop(&mut self) {
        let _ = self.restore();
    }
}

/// Errors returned by [`confirm`] and [`confirm_with_io`].
#[derive(Debug, Error)]
pub enum ConfirmError {
    /// Confirmation was requested without `--yes` while standard input is not a TTY.
    #[error("interactive confirmation requires a terminal; pass --yes to continue")]
    NonInteractive,
    /// Writing or flushing the confirmation prompt failed.
    #[error("failed to write confirmation prompt")]
    WritePrompt(#[source] io::Error),
    /// Reading the confirmation answer failed.
    #[error("failed to read confirmation response")]
    ReadResponse(#[source] io::Error),
}

impl ConfirmError {
    /// Maps this error to its semantic CLI exit code (`2` for non-interactive refusal).
    #[must_use]
    pub fn exit_code(&self) -> i32 {
        return match self {
            Self::NonInteractive => EXIT_USAGE,
            Self::WritePrompt(err) | Self::ReadResponse(err) => exit_code_for_io(err),
        };
    }
}

/// Prompts for confirmation on standard error with a safe `[y/N]` default.
///
/// Returns `Ok(true)` immediately when `yes` is `true`. Fails with
/// [`ConfirmError::NonInteractive`] (exit code `2`) when standard input is not a TTY
/// and `yes` is `false`.
///
/// # Errors
///
/// Returns [`ConfirmError::NonInteractive`] when `stdin` is not a TTY and `yes` is
/// `false`, or [`ConfirmError::WritePrompt`] / [`ConfirmError::ReadResponse`] on stream failure.
pub fn confirm(prompt: &str, yes: bool) -> Result<bool, ConfirmError> {
    let stdin = io::stdin();
    let is_tty = stdin.is_terminal();
    let mut reader = stdin.lock();
    let mut stderr = io::stderr().lock();
    return confirm_with_io(prompt, yes, is_tty, &mut reader, &mut stderr);
}

/// Testable confirmation prompt accepting explicit streams and TTY state.
///
/// Accepts `y`, `yes`, `n`, `no` case-insensitively and defaults empty input or EOF
/// to `false` (`[y/N]`).
///
/// # Errors
///
/// Returns [`ConfirmError::NonInteractive`] when `!is_tty && !yes`, or
/// [`ConfirmError::WritePrompt`] / [`ConfirmError::ReadResponse`] on stream failure.
pub fn confirm_with_io<R: BufRead, W: Write>(
    prompt: &str,
    yes: bool,
    is_tty: bool,
    reader: &mut R,
    writer: &mut W,
) -> Result<bool, ConfirmError> {
    if yes {
        return Ok(true);
    }

    if !is_tty {
        return Err(ConfirmError::NonInteractive);
    }

    let mut line = String::new();
    loop {
        write!(writer, "{prompt} [y/N] ").map_err(ConfirmError::WritePrompt)?;
        writer.flush().map_err(ConfirmError::WritePrompt)?;

        line.clear();
        let bytes = reader
            .read_line(&mut line)
            .map_err(ConfirmError::ReadResponse)?;

        if bytes == 0 {
            return Ok(false);
        }

        let answer = line.trim().to_ascii_lowercase();

        match answer.as_str() {
            "" | "n" | "no" => {
                return Ok(false);
            }
            "y" | "yes" => {
                return Ok(true);
            }
            _ => {
                writeln!(writer, "Please answer yes or no.").map_err(ConfirmError::WritePrompt)?;
            }
        }
    }
}
