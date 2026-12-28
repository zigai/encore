//! Integration tests for `encore_cli::progress`.

#![cfg(all(unix, feature = "progress"))]
#![expect(
    clippy::expect_used,
    reason = "helpers outside test functions fail the test"
)]

#[path = "support/pty.rs"]
mod pty;

use std::io::{self, BufRead, Write};
use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;

use encore_cli::progress::{ProgressOptions, Spinner, Status};
use pty::{Pty, Reaped, scenario, scenario_command};

const HIDE_CURSOR: &str = "\x1b[?25l";
const SHOW_CURSOR: &str = "\x1b[?25h";
const CLEAR_LINE: &str = "\r\x1b[2K";

fn mark(text: &str) {
    io::stderr()
        .write_all(text.as_bytes())
        .expect("write marker");
}

/// Blocks until the parent sends a line.
fn wait_for_parent() {
    io::stdin()
        .lock()
        .read_line(&mut String::new())
        .expect("read");
}

/// Long enough for several frames, to show that nothing draws them any more.
fn let_frames_pass() {
    thread::sleep(Duration::from_millis(250));
}

/// Body of the child whose standard error is under test; does nothing in a normal run.
#[test]
fn progress_scenario() {
    let Some(scenario) = scenario() else {
        return;
    };
    let now = ProgressOptions::new().delay(Duration::ZERO);

    match scenario.as_str() {
        "immediate" | "quiet" => {
            let options = now.quiet(scenario == "quiet");
            let spinner = Spinner::with_options("working", &options);
            let status = Status::with_options("checking", &options);
            let_frames_pass();
            spinner.done("summary");
            status.stop();
        }
        "short" => {
            let spinner = Spinner::new("working");
            let status = Status::new("checking");
            spinner.update("still working");
            spinner.stop();
            drop(status);
        }
        "spinner" => {
            let spinner = Spinner::with_options("working", &now);
            wait_for_parent();
            spinner.stop();
            mark("STOPPED");
            let_frames_pass();
        }
        "dropped-status" => {
            let status = Status::with_options("checking", &now);
            wait_for_parent();
            drop(status);
            mark("STOPPED");
        }
        "escapes" => {
            let status = Status::with_options("a\x1b[31mb\nc", &now);
            wait_for_parent();
            status.update("d\re\u{202e}f");
            wait_for_parent();
            status.done("g\x1b]0;h\x07\ni");
        }
        "long" => {
            let status = Status::with_options("abcdefghijklmnopqrstuvwxyz", &now);
            wait_for_parent();
            status.update("界界界界界界界界界界界界");
            wait_for_parent();
        }
        "delayed" => {
            let spinner = Spinner::new("first");
            spinner.update("latest");
            wait_for_parent();
            spinner.stop();
        }
        other => panic!("unknown scenario {other}"),
    }
    mark("END");
}

fn command(scenario: &str) -> Command {
    let mut command = scenario_command("progress_scenario", scenario);
    command
        .env("TERM", "xterm")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    return command;
}

struct Running {
    child: Reaped,
    terminal: Pty,
}

impl Running {
    fn start(mut command: Command, columns: u16) -> Self {
        let terminal = Pty::open(columns);
        command.stderr(terminal.stdio());
        let child = Reaped(command.spawn().expect("spawn"));
        return Self { child, terminal };
    }

    fn proceed(&mut self) {
        let stdin = self.child.0.stdin.as_mut().expect("stdin");
        stdin.write_all(b"\n").expect("write");
    }

    /// Waits for the child and returns everything its terminal received.
    fn finish(mut self) -> String {
        let status = self.child.wait();
        let report = self.child.0.stdout.take().map(io::read_to_string);
        assert!(status.success(), "{status}: {report:?}");
        return self.terminal.finish();
    }
}

#[test]
fn nothing_is_written_to_a_redirected_stderr() {
    let mut command = command("immediate");
    command.stderr(Stdio::piped());
    let mut child = Reaped(command.spawn().expect("spawn"));

    assert!(child.wait().success());
    let stderr = io::read_to_string(child.0.stderr.take().expect("stderr")).expect("read");
    assert_eq!(stderr, "END");
}

#[test]
fn nothing_is_written_when_quiet() {
    assert_eq!(Running::start(command("quiet"), 80).finish(), "END");
}

#[test]
fn nothing_is_written_on_a_dumb_terminal() {
    let mut command = command("immediate");
    command.env("TERM", "dumb");

    assert_eq!(Running::start(command, 80).finish(), "END");
}

#[test]
fn nothing_is_written_when_work_ends_before_the_delay() {
    assert_eq!(Running::start(command("short"), 80).finish(), "END");
}

#[test]
fn work_that_outlasts_the_delay_shows_the_latest_message() {
    let mut running = Running::start(command("delayed"), 80);
    running.terminal.wait_for("latest");
    running.proceed();

    assert!(!running.finish().contains("first"));
}

#[test]
fn stop_clears_the_line_shows_the_cursor_and_ends_drawing() {
    let mut running = Running::start(command("spinner"), 80);
    running.terminal.wait_for("working");
    running.proceed();

    let output = running.finish();

    assert!(output.starts_with(HIDE_CURSOR), "{output:?}");
    let end = format!("{CLEAR_LINE}{SHOW_CURSOR}STOPPEDEND");
    assert!(output.ends_with(&end), "{output:?}");
}

#[test]
fn dropping_cleans_up_like_stop() {
    let mut running = Running::start(command("dropped-status"), 80);
    running.terminal.wait_for("checking");
    running.proceed();

    let output = running.finish();

    let expected = format!("{HIDE_CURSOR}{CLEAR_LINE}checking{CLEAR_LINE}{SHOW_CURSOR}STOPPEDEND");
    assert_eq!(output, expected);
}

#[test]
fn escapes_and_line_breaks_never_reach_the_terminal_raw() {
    let mut running = Running::start(command("escapes"), 80);
    running.terminal.wait_for(r"a\x1b[31mb\nc");
    running.proceed();
    running.terminal.wait_for(r"d\re\u202ef");
    running.proceed();

    let output = running.finish();

    // The terminal turns the newline that ends the summary into `\r\n`.
    let summary = format!("{SHOW_CURSOR}g\\x1b]0;h\\x07\\ni\r\nEND");
    assert!(output.ends_with(&summary), "{output:?}");
    for raw in ["\x1b[31m", "\x1b]0;", "\x07", "\u{202e}", "b\r\nc"] {
        assert!(!output.contains(raw), "{raw:?} in {output:?}");
    }
}

#[test]
fn messages_are_cut_to_the_terminal_width() {
    let mut running = Running::start(command("long"), 10);
    running.terminal.wait_for("…");
    running.proceed();
    running.terminal.wait_for("界…");
    running.proceed();

    let output = running.finish();

    // Nine columns, so that the cursor never reaches the last one.
    assert!(
        output.contains(&format!("{CLEAR_LINE}abcdefgh…{CLEAR_LINE}")),
        "{output:?}"
    );
    assert!(
        output.contains(&format!("{CLEAR_LINE}界界界界…{CLEAR_LINE}")),
        "{output:?}"
    );
}
