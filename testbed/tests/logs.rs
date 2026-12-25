//! The `logs` command under the runner, driven through the testbed binary.

#![cfg(unix)]
#![expect(
    clippy::expect_used,
    reason = "helpers outside test functions fail the test"
)]

#[expect(dead_code, reason = "the support module also serves the runner tests")]
mod support;

use std::env;
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

use support::{Process, Terminal, run, testbed};

const LIMIT: Duration = Duration::from_secs(10);
const CTRL_C: &[u8] = b"\x03";

/// The testbed with its state directory in `state`.
fn logs(args: &[&str], state: &Path) -> Command {
    let mut command = testbed(args);
    command.env("XDG_STATE_HOME", state);
    return command;
}

fn append(state: &Path, message: &str) {
    fs::create_dir_all(state.join("testbed")).expect("mkdir");
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(state.join("testbed/testbed.log"))
        .expect("open log");
    writeln!(file, "{{\"msg\":\"{message}\"}}").expect("append");
}

/// Sends the lines of `source` as they arrive.
fn lines(source: impl Read + Send + 'static) -> Receiver<String> {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        for line in BufReader::new(source).lines() {
            if sender.send(line.expect("read line")).is_err() {
                break;
            }
        }
    });
    return receiver;
}

fn next(lines: &Receiver<String>) -> String {
    return lines.recv_timeout(LIMIT).expect("a line");
}

/// A command with its standard streams in pipes.
struct Piped {
    process: Process,
    stdout: Receiver<String>,
}

fn piped(command: &mut Command) -> Piped {
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut process = Process::spawn(command, &[]);
    let stdout = lines(process.child().stdout.take().expect("stdout"));
    return Piped { process, stdout };
}

fn stderr_of(process: &mut Process) -> String {
    let stderr = process.child().stderr.take().expect("stderr");
    return io::read_to_string(stderr).expect("read stderr");
}

#[test]
fn viewing_and_path_leave_the_state_directory_alone() {
    let state = tempfile::tempdir().expect("tempdir");
    let path = state.path().join("testbed/testbed.log");

    for args in [&["logs"][..], &["logs", "-a"]] {
        let output = run(&mut logs(args, state.path()));
        assert_eq!(output.code(), 0, "{}", output.stderr);
        assert_eq!(output.stdout, "", "{args:?}");
    }

    let output = run(&mut logs(&["logs", "path"], state.path()));
    assert_eq!(output.stdout, format!("{}\n", path.display()));
    let output = run(&mut logs(&["logs", "path", "--json"], state.path()));
    let value: serde_json::Value = serde_json::from_str(&output.stdout).expect("JSON");
    assert_eq!(value, serde_json::json!({ "path": path }));

    assert_eq!(fs::read_dir(state.path()).expect("read_dir").count(), 0);
}

#[test]
fn invalid_flags_are_usage_errors_of_the_runner() {
    let state = tempfile::tempdir().expect("tempdir");
    let refused = "clearing logs requires --yes in non-interactive or --json mode";
    for (args, command, message) in [
        (
            &["logs", "--all", "--lines", "5"][..],
            "testbed logs",
            "--all and --lines cannot be used together",
        ),
        (&["logs", "clear"][..], "testbed logs clear", refused),
    ] {
        let hint = format!("Run '{command} --help' for details.");

        let text = run(&mut logs(args, state.path()));
        assert_eq!(text.code(), 2, "{args:?}");
        assert_eq!(text.stdout, "", "{args:?}");
        let start = format!("testbed: {message}\n\nUsage: {command}");
        assert!(text.stderr.starts_with(&start), "{:?}", text.stderr);
        assert!(
            text.stderr.ends_with(&format!("\n\n{hint}\n")),
            "{:?}",
            text.stderr
        );

        let json = run(&mut logs(&[args, &["--json"]].concat(), state.path()));
        assert_eq!(json.code(), 2, "{args:?}");
        assert_eq!(json.stdout, "", "{args:?}");
        let value: serde_json::Value = serde_json::from_str(&json.stderr).expect("JSON");
        assert_eq!(
            value["error"],
            serde_json::json!({"code": "invalid_argument", "message": message, "hint": hint}),
        );
    }
}

#[test]
fn a_signal_stops_following_quietly() {
    for (signal, code) in [
        (None, 130),
        (Some(libc::SIGINT), 130),
        (Some(libc::SIGTERM), 0),
    ] {
        let state = tempfile::tempdir().expect("tempdir");
        append(state.path(), "first");
        let mut terminal = Terminal::spawn(&mut logs(&["logs", "-w"], state.path()));
        terminal.wait_for("first\r\n");

        match signal {
            Some(signal) => terminal.process.signal(signal),
            None => terminal.type_bytes(CTRL_C),
        }
        let (status, text) = terminal.finish();

        assert_eq!(status.code(), Some(code), "{signal:?}: {text:?}");
        let after = text.split_once('\n').expect("a line").1;
        assert!(matches!(after, "" | "^C"), "{signal:?}: {text:?}");
    }
}

#[test]
fn a_closed_pipe_ends_viewing_and_following_quietly() {
    let state = tempfile::tempdir().expect("tempdir");
    append(state.path(), "first");

    for args in [&["logs", "-w"][..], &["logs", "-a"]] {
        let mut reader = Process::spawn(Command::new("true").stdin(Stdio::piped()), &[]);
        let closed = reader.child().stdin.take().expect("stdin");
        reader.wait();

        let mut command = logs(args, state.path());
        command
            .stdin(Stdio::null())
            .stdout(Stdio::from(closed))
            .stderr(Stdio::piped());
        let mut process = Process::spawn(&mut command, &[]);

        let status = process.wait();

        assert_eq!(status.signal(), Some(libc::SIGPIPE), "{args:?}: {status:?}");
        assert_eq!(stderr_of(&mut process), "", "{args:?}");
    }

    // The reader leaves while the follower is waiting for more.
    let mut command = logs(&["logs", "-w"], state.path());
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut process = Process::spawn(command.stdin(Stdio::null()), &[]);
    let mut stdout = BufReader::new(process.child().stdout.take().expect("stdout"));
    let mut line = String::new();
    stdout.read_line(&mut line).expect("first record");
    drop(stdout);

    append(state.path(), "second");

    assert_eq!(process.wait().signal(), Some(libc::SIGPIPE));
    assert_eq!(stderr_of(&mut process), "");
}

/// Stands in for `journalctl`: says its pid, prints an entry and then stays, printing
/// one more once the file `go` exists.
const JOURNALCTL: &str = r#"#!/bin/sh
cd "${0%/*}"
echo $$ > pid
echo '{"__CURSOR":"c1","MESSAGE":"from-journal"}'
while [ ! -e go ]; do sleep 0.02; done
echo '{"__CURSOR":"c2","MESSAGE":"more"}'
exec sleep 30
"#;

fn journal(args: &[&str], directory: &Path) -> Command {
    let script = directory.join("journalctl");
    fs::write(&script, JOURNALCTL).expect("write script");
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).expect("chmod");

    let mut path = directory.as_os_str().to_owned();
    path.push(":");
    path.push(env::var_os("PATH").expect("PATH"));

    let mut command = logs(args, directory);
    command
        .env("PATH", path)
        .env("TESTBED_LOG_UNIT", "demo.service");
    return command;
}

fn wait_until_started(directory: &Path) {
    let started = Instant::now();
    while !fs::read_to_string(directory.join("pid")).is_ok_and(|pid| return pid.ends_with('\n')) {
        assert!(started.elapsed() < LIMIT, "journalctl did not start");
        thread::sleep(Duration::from_millis(5));
    }
}

fn wait_until_gone(directory: &Path) {
    let pid = fs::read_to_string(directory.join("pid")).expect("pid");
    let status = PathBuf::from(format!("/proc/{}/stat", pid.trim()));
    let started = Instant::now();
    // A zombie has ended and only waits to be reaped by whoever adopted it.
    while fs::read_to_string(&status).is_ok_and(|status| return !status.contains(") Z ")) {
        assert!(started.elapsed() < LIMIT, "journalctl is still running");
        thread::sleep(Duration::from_millis(5));
    }
}

#[cfg(target_os = "linux")]
#[test]
fn journalctl_never_outlives_the_program() {
    // Following ends gracefully on `Ctrl-C` and `SIGTERM`; a finite run does not.
    for (args, signal, code, ended_by) in [
        (&["logs", "-w", "-n", "0"][..], None, Some(130), None),
        (
            &["logs", "-w", "-n", "0"][..],
            Some(libc::SIGTERM),
            Some(0),
            None,
        ),
        (
            &["logs", "-w", "-n", "0"][..],
            Some(libc::SIGHUP),
            None,
            Some(libc::SIGHUP),
        ),
        (
            &["logs", "-w", "-n", "0"][..],
            Some(libc::SIGKILL),
            None,
            Some(libc::SIGKILL),
        ),
        (&["logs", "-a"][..], None, None, Some(libc::SIGINT)),
        (
            &["logs", "-a"][..],
            Some(libc::SIGTERM),
            None,
            Some(libc::SIGTERM),
        ),
    ] {
        let directory = tempfile::tempdir().expect("tempdir");
        let mut terminal = Terminal::spawn(&mut journal(args, directory.path()));
        terminal.wait_for("from-journal");

        match signal {
            Some(signal) => terminal.process.signal(signal),
            None => terminal.type_bytes(CTRL_C),
        }
        let (status, text) = terminal.finish();

        assert_eq!(status.code(), code, "{args:?} {signal:?}: {text:?}");
        assert_eq!(status.signal(), ended_by, "{args:?} {signal:?}: {text:?}");
        assert!(!text.contains("journalctl"), "{text:?}");
        wait_until_gone(directory.path());
    }

    // Interrupted while the history is still being read: none of it is printed, and the
    // `journalctl` that the terminal interrupted too is not reported as a failure.
    let directory = tempfile::tempdir().expect("tempdir");
    let mut terminal = Terminal::spawn(&mut journal(&["logs", "-w"], directory.path()));
    wait_until_started(directory.path());

    terminal.type_bytes(CTRL_C);
    let (status, text) = terminal.finish();
    assert_eq!(status.code(), Some(130), "{text:?}");
    assert_eq!(text, "^C");
    wait_until_gone(directory.path());

    // The reader of a followed journal leaves, and the next entry finds the pipe
    // closed.
    let directory = tempfile::tempdir().expect("tempdir");
    let mut command = journal(&["logs", "-w", "-n", "0"], directory.path());
    command.stdin(Stdio::null()).stdout(Stdio::piped());
    let mut process = Process::spawn(&mut command, &[]);
    let mut stdout = BufReader::new(process.child().stdout.take().expect("stdout"));
    let mut line = String::new();
    stdout.read_line(&mut line).expect("first entry");
    assert!(line.ends_with("from-journal\n"), "{line:?}");
    drop(stdout);

    fs::write(directory.path().join("go"), "").expect("go");

    assert_eq!(process.wait().signal(), Some(libc::SIGPIPE));
    wait_until_gone(directory.path());
}

#[test]
fn following_another_process_that_rotates_loses_and_repeats_nothing() {
    let state = tempfile::tempdir().expect("tempdir");
    let mut writer = piped(&mut logs(&["log-write"], state.path()));
    let mut input = writer.process.child().stdin.take().expect("stdin");
    let mut write = |count: u32| {
        writeln!(input, "{count}").expect("ask for records");
    };
    write(1);

    next(&writer.stdout);

    let follower = piped(&mut logs(&["logs", "-w"], state.path()));
    let mut seen = 0;
    let mut expect_through = |last: u32| {
        while seen < last {
            seen += 1;
            let line = next(&follower.stdout);
            assert_eq!(line, format!("INFO  record-{seen}"));
        }
    };
    expect_through(1);

    write(2000);

    expect_through(2001);
    assert!(state.path().join("testbed/testbed.log.50").exists());

    let cleared = run(&mut logs(&["logs", "clear", "--yes"], state.path()));
    assert_eq!(cleared.code(), 0, "{}", cleared.stderr);
    assert!(!state.path().join("testbed/testbed.log.1").exists());

    write(1000);

    expect_through(3001);

    // Nothing follows the last record.
    write(1);

    expect_through(3002);
}
