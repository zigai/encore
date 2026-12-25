//! Integration tests for `encore::tty`.

#![cfg(unix)]

#[path = "support/pty.rs"]
mod pty;

use std::fs::File;
use std::io::{self, Read, Write};
use std::os::unix::process::CommandExt;
use std::process::Stdio;

use encore::tty::{interface_streams, window_size};
use pty::{Pty, Reaped, new_session, scenario, scenario_command};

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
            if libc::ioctl(2, libc::TIOCSCTTY, 0) < 0 {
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
fn window_size_is_that_of_the_given_terminal() {
    let terminal = Pty::open(33);
    let file = File::open("/dev/null").expect("open");

    assert_eq!(window_size(terminal.slave()), Some((33, 24)));
    assert_eq!(window_size(&file), None);
}
