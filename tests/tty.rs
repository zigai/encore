//! Integration tests for `encore_cli::tty`.

#![cfg(unix)]
#![expect(
    clippy::expect_used,
    reason = "helpers outside test functions fail the test"
)]

#[path = "support/pty.rs"]
mod pty;

use std::fs::File;
use std::io::{self, Read, Write};
use std::os::unix::process::CommandExt;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use encore_cli::tty::{ResizeWatcher, interface_streams, window_size};
use pty::{LIMIT, Pty, Reaped, new_session, scenario, scenario_command};
use signal_hook::flag;

// Stands for a handler that another library installed with `sigaction`.
static FOREIGN_SEEN: AtomicBool = AtomicBool::new(false);

extern "C" fn foreign_handler(_signal: libc::c_int) {
    FOREIGN_SEEN.store(true, Ordering::SeqCst);
}

// Resizes the terminal on standard input, which signals its foreground group.
fn resize(columns: u16) {
    let size = libc::winsize {
        ws_row: 30,
        ws_col: columns,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: `size` is valid for the call.
    let rc = unsafe { libc::ioctl(0, libc::TIOCSWINSZ, &raw const size) };
    assert_eq!(rc, 0, "resize");
}

fn take(seen: &AtomicBool) {
    let started = Instant::now();
    while !seen.swap(false, Ordering::SeqCst) {
        assert!(started.elapsed() < LIMIT, "a handler was not run");
        thread::sleep(Duration::from_millis(2));
    }
}

fn watch_resizes() {
    let handler: extern "C" fn(libc::c_int) = foreign_handler;
    // SAFETY: the handler only stores to an atomic.
    unsafe { libc::signal(libc::SIGWINCH, handler as *const () as libc::sighandler_t) };

    let mut first = ResizeWatcher::new().expect("first watcher");
    let mut second = ResizeWatcher::new().expect("second watcher");
    let hooked = Arc::new(AtomicBool::new(false));
    flag::register(libc::SIGWINCH, Arc::clone(&hooked)).expect("register");
    assert!(!first.changed() && !second.changed(), "nothing changed yet");

    resize(100);

    assert!(first.wait_timeout(LIMIT), "first watcher missed it");
    assert!(second.wait_timeout(LIMIT), "second watcher missed it");
    assert_eq!(window_size(&io::stdin()), Some((100, 30)));
    take(&FOREIGN_SEEN);
    take(&hooked);
    assert!(!first.changed(), "reported twice");
    assert!(
        !first.wait_timeout(Duration::from_millis(20)),
        "reported twice"
    );

    // A change stays reported until it is looked at, and however many came.
    resize(90);

    take(&hooked);

    resize(70);

    take(&hooked);
    assert!(first.changed());
    assert!(!first.changed());

    drop(first);

    resize(60);
    assert!(
        second.wait_timeout(LIMIT),
        "watching ended with another watcher"
    );
    take(&hooked);
    take(&FOREIGN_SEEN);
}

/// Body of the child process; does nothing in a normal run.
#[test]
fn tty_scenario() {
    let Some(scenario) = scenario() else {
        return;
    };
    match scenario.as_str() {
        "interface" => {
            let mut streams = interface_streams().expect("streams");
            writeln!(streams.output, "MENU {:?}", streams.source).expect("write menu");
            let mut key = [0; 1];
            streams.input.read_exact(&mut key).expect("read key");
            writeln!(streams.output, "KEY {}", char::from(key[0])).expect("write key");
            println!("DATA");
        }
        "resize" => {
            watch_resizes();
            println!("WATCHED");
        }
        "no-terminal" => {
            interface_streams().expect_err("there is no terminal");
            println!("REFUSED");
        }
        other => panic!("unknown scenario {other}"),
    }
}

#[test]
fn piped_stdout_gets_the_data_and_the_terminal_gets_the_interface() {
    let mut terminal = Pty::open(80);
    let mut command = scenario_command("tty_scenario", "interface");
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(terminal.stdio());
    // Standard input is redirected, so the session takes its terminal from stderr.
    new_session(&mut command, false);
    // SAFETY: `ioctl` is async-signal-safe and runs after `setsid` above.
    unsafe {
        command.pre_exec(|| {
            if libc::ioctl(2, libc::TIOCSCTTY as _, 0) < 0 {
                return Err(io::Error::last_os_error());
            }
            return Ok(());
        });
    }
    let mut child = Reaped(command.spawn().expect("spawn"));
    drop(command);

    terminal.wait_for("MENU Terminal");
    terminal.send(b"q\n");
    terminal.wait_for("KEY q");

    assert!(child.wait().success());
    let stdout = io::read_to_string(child.0.stdout.take().expect("stdout")).expect("read");
    assert!(stdout.contains("DATA"), "{stdout:?}");
    assert!(
        !stdout.contains("MENU") && !stdout.contains("KEY"),
        "{stdout:?}"
    );
}

#[test]
fn terminal_streams_are_used_as_they_are() {
    let mut terminal = Pty::open(80);
    let mut command = scenario_command("tty_scenario", "interface");
    command
        .stdin(terminal.stdio())
        .stdout(terminal.stdio())
        .stderr(terminal.stdio());
    new_session(&mut command, false);
    let mut child = Reaped(command.spawn().expect("spawn"));
    drop(command);

    terminal.wait_for("MENU Standard");
    terminal.send(b"x\n");
    terminal.wait_for("KEY x");
    assert!(child.wait().success());
}

#[test]
fn redirected_streams_without_a_terminal_are_an_error() {
    let mut command = scenario_command("tty_scenario", "no-terminal");
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    new_session(&mut command, false);
    let mut child = Reaped(command.spawn().expect("spawn"));

    assert!(child.wait().success());
    let stdout = io::read_to_string(child.0.stdout.take().expect("stdout")).expect("read");
    assert!(stdout.contains("REFUSED"), "{stdout:?}");
}

#[test]
fn every_watcher_sees_each_resize_and_other_handlers_keep_running() {
    let terminal = Pty::open(80);
    let mut command = scenario_command("tty_scenario", "resize");
    command
        .stdin(terminal.stdio())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    new_session(&mut command, true);
    let mut child = Reaped(command.spawn().expect("spawn"));

    let status = child.wait();

    let errors = child.0.stderr.take().map(io::read_to_string);
    let stdout = io::read_to_string(child.0.stdout.take().expect("stdout")).expect("read");
    assert!(status.success(), "{status}: {stdout} {errors:?}");
    assert!(stdout.contains("WATCHED"), "{stdout:?}");
}

#[test]
fn window_size_is_that_of_the_given_terminal() {
    let terminal = Pty::open(33);
    let file = File::open("/dev/null").expect("open");

    assert_eq!(window_size(terminal.slave()), Some((33, 24)));
    assert_eq!(window_size(&file), None);
}
