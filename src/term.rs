//! Terminal detection, ANSI color policy, cursor restoration, `SIGPIPE`, and confirmations.
//!
//! Guards from [`CursorGuard::stdout`] and [`CursorGuard::stderr`] are also restored by
//! `SIGINT`, `SIGTERM`, `SIGHUP`, panics and `process::exit`.

use std::borrow::Cow;
use std::env;
use std::ffi::OsStr;
use std::fmt::Write as _;
use std::io::{self, BufRead, IsTerminal, Stderr, Stdout, Write};
#[cfg(unix)]
use std::mem;
use std::panic;
#[cfg(unix)]
use std::ptr;
use std::sync::Once;
#[cfg(unix)]
use std::sync::atomic::AtomicPtr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

#[cfg(windows)]
use crossterm::terminal::size;
use thiserror::Error;

#[cfg(all(unix, panic = "abort"))]
use crate::cli::EXIT_ERROR;
use crate::cli::{CODE_INTERNAL_ERROR, EXIT_USAGE, JsonError, exit_code_for_io};
#[cfg(unix)]
use crate::signal;
#[cfg(unix)]
use crate::tty;

const LEAVE_ALT_SCREEN: &[u8] = b"\x1b[?1049l";
const SHOW_CURSOR: &[u8] = b"\x1b[?25h";

// Live registered guards per stream, read by signal handlers.
static ALT_SCREENS: [AtomicUsize; 2] = [AtomicUsize::new(0), AtomicUsize::new(0)];
static HIDDEN_CURSORS: [AtomicUsize; 2] = [AtomicUsize::new(0), AtomicUsize::new(0)];
// Bumped when the registered state is written back while guards are still alive, after
// which those guards have nothing left to restore.
static EPOCH: AtomicUsize = AtomicUsize::new(0);
static JSON_RUNS: AtomicUsize = AtomicUsize::new(0);
// The mode of standard input to go back to. It is never freed, because a handler on
// another thread may still be reading it.
#[cfg(unix)]
static SAVED_MODE: AtomicPtr<libc::termios> = AtomicPtr::new(ptr::null_mut());

#[derive(Debug, Clone, Copy)]
enum Stream {
    Stdout = 0,
    Stderr = 1,
}

fn count(counts: &[AtomicUsize; 2], stream: Stream) -> Option<&AtomicUsize> {
    return counts.get(stream as usize);
}

/// Determines whether ANSI color output should be enabled for the current environment.
///
/// A non-empty `NO_COLOR` (per `no-color.org`) or `NOCOLOR`, or `TERM=dumb`, turns
/// color off. Otherwise a `CLICOLOR_FORCE` that is not empty or `0` turns it on, and
/// without one it follows `is_tty`.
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
    if let Some(val) = get_env("NO_COLOR")
        && !val.as_ref().is_empty()
    {
        return false;
    }

    if let Some(val) = get_env("NOCOLOR")
        && !val.as_ref().is_empty()
    {
        return false;
    }

    if let Some(val) = get_env("TERM")
        && val.as_ref() == OsStr::new("dumb")
    {
        return false;
    }

    let forced = get_env("CLICOLOR_FORCE")
        .is_some_and(|val| return !val.as_ref().is_empty() && val.as_ref() != OsStr::new("0"));

    return forced || is_tty;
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
    return ch.is_control() || is_bidi_control(ch);
}

const fn is_bidi_control(ch: char) -> bool {
    return matches!(
        ch,
        '\u{061c}'
            | '\u{200e}'
            | '\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2066}'..='\u{2069}'
    );
}

// Serde leaves DEL, C1 and bidirectional controls raw, and only inside strings, where
// `\uXXXX` decodes to the same value.
#[expect(
    clippy::let_underscore_must_use,
    reason = "writing to a String cannot fail"
)]
pub(crate) fn escape_json(json: String) -> String {
    if !json.chars().any(|ch| return ch != '\n' && needs_escape(ch)) {
        return json;
    }

    let mut escaped = String::with_capacity(json.len());
    for ch in json.chars() {
        if ch != '\n' && needs_escape(ch) {
            let _ = write!(escaped, "\\u{:04x}", u32::from(ch));
        } else {
            escaped.push(ch);
        }
    }

    return escaped;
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
/// Asks the terminal on standard output (`TIOCGWINSZ`), or the console on Windows,
/// first and falls back to the `COLUMNS` and `LINES` environment variables.
#[must_use]
pub fn terminal_size() -> Option<(u16, u16)> {
    #[cfg(unix)]
    if let Some(size) = tty::window_size(&io::stdout()) {
        return Some(size);
    }
    #[cfg(windows)]
    if let Some(size) = console_size() {
        return Some(size);
    }

    return terminal_size_from_env(|key| {
        return env::var_os(key);
    });
}

/// Queries the current terminal height in rows (the terminal first, `$LINES` fallback).
#[must_use]
pub fn terminal_height() -> Option<u16> {
    #[cfg(unix)]
    if let Some((_, rows)) = tty::window_size(&io::stdout()) {
        return Some(rows);
    }
    #[cfg(windows)]
    if let Some((_, rows)) = console_size() {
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

#[cfg(windows)]
pub(crate) fn console_size() -> Option<(u16, u16)> {
    return size()
        .ok()
        .filter(|&(columns, rows)| return columns > 0 && rows > 0);
}

pub(crate) fn parse_positive_u16(value: Option<&OsStr>) -> Option<u16> {
    let text = value?.to_str()?;
    let parsed: u16 = text.trim().parse().ok()?;

    if parsed == 0 {
        return None;
    }
    return Some(parsed);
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
/// Guards on standard output and standard error are restored even when destructors do
/// not run. A guard over another writer is not, so call [`CursorGuard::restore`] before
/// `std::process::exit`.
#[derive(Debug)]
pub struct CursorGuard<W: Write> {
    writer: W,
    is_tty: bool,
    cursor_hidden: bool,
    alt_screen: bool,
    stream: Option<Stream>,
    cursor_epoch: usize,
    alt_epoch: usize,
}

impl CursorGuard<Stdout> {
    /// Creates a guard targeting standard output using its TTY status.
    #[must_use]
    pub fn stdout() -> Self {
        let out = io::stdout();
        let is_tty = out.is_terminal();
        let mut guard = Self::new(out, is_tty);
        guard.stream = Some(Stream::Stdout);
        return guard;
    }
}

impl CursorGuard<Stderr> {
    /// Creates a guard targeting standard error using its TTY status.
    #[must_use]
    pub fn stderr() -> Self {
        let err = io::stderr();
        let is_tty = err.is_terminal();
        let mut guard = Self::new(err, is_tty);
        guard.stream = Some(Stream::Stderr);
        return guard;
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
            stream: None,
            cursor_epoch: 0,
            alt_epoch: 0,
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
        // Registered before the write, so a signal in between still restores.
        self.cursor_epoch = self.register(&HIDDEN_CURSORS);
        self.cursor_hidden = true;
        self.writer.write_all(b"\x1b[?25l")?;
        self.writer.flush()?;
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
        self.alt_epoch = self.register(&ALT_SCREENS);
        self.alt_screen = true;
        self.writer.write_all(b"\x1b[?1049h")?;
        self.writer.flush()?;
        return Ok(());
    }

    /// Explicitly leaves the alternate screen (`\x1b[?1049l`), shows the cursor
    /// (`\x1b[?25h`), and flushes the stream. Calling this multiple times is a no-op.
    ///
    /// # Errors
    ///
    /// Returns any underlying write or flush error.
    pub fn restore(&mut self) -> io::Result<()> {
        // A second "leave the alternate screen" would move the cursor back over what
        // was printed since, such as a panic message.
        let epoch = EPOCH.load(Ordering::SeqCst);
        let registered = self.stream.is_some();
        let alt_screen = self.alt_screen && !(registered && self.alt_epoch != epoch);
        let cursor_hidden = self.cursor_hidden && !(registered && self.cursor_epoch != epoch);
        self.alt_screen = false;
        self.cursor_hidden = false;

        let written = self.write_restore(alt_screen, cursor_hidden);

        // Deregistered after the write, so a signal in between still restores.
        if alt_screen {
            self.deregister(&ALT_SCREENS);
        }

        if cursor_hidden {
            self.deregister(&HIDDEN_CURSORS);
        }

        return written;
    }

    fn write_restore(&mut self, alt_screen: bool, cursor_hidden: bool) -> io::Result<()> {
        if alt_screen {
            self.writer.write_all(LEAVE_ALT_SCREEN)?;
        }
        if cursor_hidden {
            self.writer.write_all(SHOW_CURSOR)?;
        }
        if alt_screen || cursor_hidden {
            self.writer.flush()?;
        }
        return Ok(());
    }

    fn register(&self, counts: &[AtomicUsize; 2]) -> usize {
        if let Some(count) = self.stream.and_then(|stream| return count(counts, stream)) {
            install_restore_hooks();

            count.fetch_add(1, Ordering::SeqCst);
        }
        return EPOCH.load(Ordering::SeqCst);
    }

    fn deregister(&self, counts: &[AtomicUsize; 2]) {
        if let Some(count) = self.stream.and_then(|stream| return count(counts, stream)) {
            count.fetch_sub(1, Ordering::SeqCst);
        }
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
        // A destructor cannot report the error.
        drop(self.restore());
    }
}

// Puts signal handlers, the panic hook and the exit handler in place, once each.
pub(crate) fn install_restore_hooks() {
    #[cfg(unix)]
    signal::install_terminating();

    install_panic_hook();
}

pub(crate) fn install_panic_hook() {
    // The hook cannot be changed while unwinding.
    if thread::panicking() {
        return;
    }
    static HOOK: Once = Once::new();
    HOOK.call_once(|| {
        #[cfg(unix)]
        {
            // SAFETY: `restore_at_exit` has the signature `atexit` expects, never
            // unwinds, and only reads statics.
            let _ = unsafe { libc::atexit(restore_at_exit) };
        }

        let previous = panic::take_hook();
        panic::set_hook(Box::new(move |info| {
            restore_and_release(true);

            // No destructor runs before the abort that follows.
            #[cfg(all(unix, panic = "abort"))]
            signal::end_leftovers();

            if JSON_RUNS.load(Ordering::SeqCst) == 0 {
                previous(info);
                return;
            }
            // Without unwinding the runner never regains control to report the panic.
            #[cfg(all(unix, panic = "abort"))]
            {
                report_panic_as_json();
                // SAFETY: `_exit` takes any status and does not return.
                unsafe { libc::_exit(EXIT_ERROR) };
            }
        }));
    });
}

/// Restores like [`restore_terminal`] for a process that carries on, so that live
/// guards do not restore a second time.
pub(crate) fn restore_and_release(mode: bool) {
    restore_terminal(mode);

    EPOCH.fetch_add(1, Ordering::SeqCst);

    for count in ALT_SCREENS.iter().chain(&HIDDEN_CURSORS) {
        count.store(0, Ordering::SeqCst);
    }
}

/// Writes the JSON envelope that stands in for the panic message.
#[expect(
    clippy::let_underscore_must_use,
    reason = "nothing is left to do when standard error itself fails"
)]
pub(crate) fn report_panic_as_json() {
    let envelope = JsonError::new(CODE_INTERNAL_ERROR, "the program failed unexpectedly");
    let _ = io::stderr().write_all(envelope.to_json_pretty_line().as_bytes());
}

/// Hides panic messages for as long as the value lives.
#[derive(Debug)]
pub(crate) struct QuietPanics(());

impl QuietPanics {
    pub(crate) fn new() -> Self {
        JSON_RUNS.fetch_add(1, Ordering::SeqCst);
        return Self(());
    }
}

impl Drop for QuietPanics {
    fn drop(&mut self) {
        JSON_RUNS.fetch_sub(1, Ordering::SeqCst);
    }
}

#[cfg(unix)]
extern "C" fn restore_at_exit() {
    signal::end_leftovers();

    restore_terminal(true);
}

/// The terminal mode of standard input, saved for as long as the value lives.
pub(crate) struct SavedMode {
    #[cfg(unix)]
    owner: bool,
}

impl SavedMode {
    /// Saves nothing when standard input is not a terminal, when the process is in the
    /// background, or when an outer value already holds the mode.
    #[cfg(unix)]
    pub(crate) fn save() -> Self {
        if !in_foreground(libc::STDIN_FILENO) || !SAVED_MODE.load(Ordering::SeqCst).is_null() {
            return Self { owner: false };
        }
        // SAFETY: A zeroed `termios` is a valid output buffer for `tcgetattr`.
        let mut mode: libc::termios = unsafe { mem::zeroed() };
        // SAFETY: `mode` is writable, and `tcgetattr` fails on anything but a terminal.
        if unsafe { libc::tcgetattr(libc::STDIN_FILENO, &raw mut mode) } != 0 {
            return Self { owner: false };
        }
        SAVED_MODE.store(Box::into_raw(Box::new(mode)), Ordering::SeqCst);
        return Self { owner: true };
    }

    #[cfg(not(unix))]
    pub(crate) fn save() -> Self {
        return Self {};
    }

    /// Forgets the saved mode.
    pub(crate) fn release(self) {}
}

#[cfg(unix)]
impl Drop for SavedMode {
    fn drop(&mut self) {
        if self.owner {
            SAVED_MODE.store(ptr::null_mut(), Ordering::SeqCst);
        }
    }
}

/// Restores what live guards changed, and the saved terminal mode when `mode` is set.
///
/// Async-signal-safe: it only loads atomics and calls `tcgetpgrp`, `getpgrp`,
/// `tcsetattr`, `poll` and `write`. Guards stay registered, so calling it again writes
/// the same bytes again.
#[cfg(unix)]
pub(crate) fn restore_terminal(mode: bool) {
    let saved = SAVED_MODE.load(Ordering::SeqCst);

    if mode && !saved.is_null() && in_foreground(libc::STDIN_FILENO) {
        // SAFETY: A non-null `SAVED_MODE` points to an initialized `termios` that is
        // never freed or written again.
        let _ = unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, saved) };
    }

    for (stream, fd) in [
        (Stream::Stdout, libc::STDOUT_FILENO),
        (Stream::Stderr, libc::STDERR_FILENO),
    ] {
        let alt_screen = count(&ALT_SCREENS, stream)
            .is_some_and(|count| return count.load(Ordering::SeqCst) > 0);
        let cursor_hidden = count(&HIDDEN_CURSORS, stream)
            .is_some_and(|count| return count.load(Ordering::SeqCst) > 0);
        if !(alt_screen || cursor_hidden) || !in_foreground(fd) {
            continue;
        }
        if alt_screen {
            write_to_terminal(fd, LEAVE_ALT_SCREEN);
        }

        if cursor_hidden {
            write_to_terminal(fd, SHOW_CURSOR);
        }
    }
}

#[cfg(not(unix))]
pub(crate) fn restore_terminal(_mode: bool) {
    let streams: [(Stream, &mut dyn Write); 2] = [
        (Stream::Stdout, &mut io::stdout()),
        (Stream::Stderr, &mut io::stderr()),
    ];
    for (stream, writer) in streams {
        for (counts, bytes) in [
            (&ALT_SCREENS, LEAVE_ALT_SCREEN),
            (&HIDDEN_CURSORS, SHOW_CURSOR),
        ] {
            if count(counts, stream).is_some_and(|count| return count.load(Ordering::SeqCst) > 0) {
                drop(writer.write_all(bytes));
            }
        }
        drop(writer.flush());
    }
}

// A background process that touches its terminal is stopped, and would change the
// mode under the foreground program. A descriptor that is not the controlling terminal
// has no process group to compare.
#[cfg(unix)]
fn in_foreground(fd: libc::c_int) -> bool {
    // SAFETY: Both calls take no pointers and are async-signal-safe.
    let (foreground, own) = unsafe { (libc::tcgetpgrp(fd), libc::getpgrp()) };
    return foreground < 0 || foreground == own;
}

#[cfg(unix)]
fn write_to_terminal(fd: libc::c_int, bytes: &[u8]) {
    let mut poll = libc::pollfd {
        fd,
        events: libc::POLLOUT,
        revents: 0,
    };
    // A stopped terminal must not keep a signal from ending the process.
    // SAFETY: `poll` points to one initialized `pollfd`.
    let ready = unsafe { libc::poll(&raw mut poll, 1, 100) };

    if ready > 0 && poll.revents & libc::POLLOUT != 0 {
        // SAFETY: `bytes` is readable for the length passed.
        let _ = unsafe { libc::write(fd, bytes.as_ptr().cast(), bytes.len()) };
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
