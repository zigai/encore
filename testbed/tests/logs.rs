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
use std::path::Path;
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
    let started = Instant::now();
    // A zombie has ended and only waits to be reaped by whoever adopted it.
    loop {
        let ps = Command::new("ps")
            .args(["-o", "stat=", "-p", pid.trim()])
            .output()
            .expect("ps");
        if ps.stdout.is_empty() || ps.stdout.starts_with(b"Z") {
            return;
        }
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

/// The testbed as a log viewer with global `--output`, `--verbose` and `--dry-run`.
fn viewer(args: &[&str], state: &Path) -> Command {
    let mut command = logs(args, state);
    command.env("TESTBED_LOGS", "1");
    return command;
}

#[test]
fn a_global_output_flag_makes_every_logs_command_speak_json() {
    let state = tempfile::tempdir().expect("tempdir");
    append(state.path(), "first");
    let shown = |args: &[&str]| {
        let output = run(&mut viewer(args, state.path()));
        assert_eq!(output.code(), 0, "{args:?}: {}", output.stderr);
        return output.stdout;
    };

    for args in [
        &["--output", "json", "logs"][..],
        &["logs", "--output", "json"],
        &["-o", "json", "logs", "--verbose"],
        &["--output", "table", "logs", "--json"],
    ] {
        assert_eq!(shown(args), "{\"msg\":\"first\"}\n", "{args:?}");
    }

    let output = run(viewer(&["logs"], state.path()).env("VIEWER_OUTPUT", "json"));
    assert_eq!(output.stdout, "{\"msg\":\"first\"}\n");

    let path = state.path().join("testbed/testbed.log");
    for args in [
        &["--output", "json", "-v", "logs", "path"][..],
        &["logs", "path", "--output", "json"],
    ] {
        let value: serde_json::Value = serde_json::from_str(&shown(args)).expect("JSON");
        assert_eq!(value, serde_json::json!({ "path": path }), "{args:?}");
    }

    let value: serde_json::Value =
        serde_json::from_str(&shown(&["--output", "json", "logs", "clear", "--yes"]))
            .expect("JSON");
    assert_eq!(value, serde_json::json!({ "cleared": true, "path": path }));

    let refused = run(&mut viewer(&["logs", "clear", "-o", "json"], state.path()));
    assert_eq!(refused.code(), 2);
    let value: serde_json::Value = serde_json::from_str(&refused.stderr).expect("JSON");
    assert_eq!(value["error"]["code"], "invalid_argument");
}

#[test]
fn a_counted_verbose_flag_is_inherited_and_a_bad_level_is_a_usage_error() {
    let state = tempfile::tempdir().expect("tempdir");
    fs::create_dir_all(state.path().join("testbed")).expect("mkdir");
    fs::write(
        state.path().join("testbed/testbed.log"),
        "{\"msg\":\"one\",\"pid\":7}\n",
    )
    .expect("write");

    for (args, expected) in [
        (&["logs"][..], "INFO  one\n"),
        (&["-v", "logs"], "INFO  one pid=7\n"),
        (&["logs", "-vv"], "INFO  one pid=7\n"),
    ] {
        let output = run(&mut viewer(args, state.path()));
        assert_eq!(output.stdout, expected, "{args:?}: {}", output.stderr);
    }

    let output = run(&mut viewer(&["-v", "logs", "path"], state.path()));
    assert_eq!(output.code(), 0, "{}", output.stderr);

    let bad = run(&mut viewer(&["logs", "--level", "loud"], state.path()));
    assert_eq!(bad.code(), 2);
    assert_eq!(bad.stdout, "");
    assert!(
        bad.stderr.contains("trace, debug, info, warn, error"),
        "{}",
        bad.stderr
    );
    let help = run(&mut viewer(&["logs", "--help"], state.path()));
    let listed = help.stdout.matches("trace, debug, info, warn").count();
    assert_eq!(listed, 1, "{}", help.stdout);
}

/// Fills the log with `count` records and a line that is warned about.
fn fill(state: &Path, count: u32) {
    for number in 1..=count {
        append(state, &format!("record-{number}."));
    }

    let mut file = OpenOptions::new()
        .append(true)
        .open(state.join("testbed/testbed.log"))
        .expect("open log");
    writeln!(file, "not json").expect("append");
}

/// Runs the viewer on a terminal of 24 lines with a pager that marks its lines.
fn on_terminal(args: &[&str], state: &Path) -> String {
    let mut command = viewer(args, state);
    command.env("PAGER", "sed s/^/PAGED:/");
    let mut terminal = Terminal::spawn(&mut command);
    let (status, text) = terminal.finish();
    assert_eq!(status.code(), Some(0), "{args:?}: {text:?}");

    return text;
}

#[test]
fn only_long_text_history_on_a_terminal_is_paged() {
    let state = tempfile::tempdir().expect("tempdir");
    fill(state.path(), 40);

    let paged = on_terminal(&["logs"], state.path());
    assert_eq!(paged.matches("PAGED:").count(), 40, "{paged:?}");
    // Colored as without a pager, and the warning does not go through it.
    assert!(paged.contains("PAGED:\x1b["), "{paged:?}");
    assert!(paged.contains("warning: skipped"), "{paged:?}");
    assert!(!paged.contains("PAGED:warning"), "{paged:?}");

    for args in [&["logs", "-n", "5"][..], &["logs", "--output", "json"]] {
        let direct = on_terminal(args, state.path());
        assert!(direct.contains("record-40."), "{args:?}: {direct:?}");
        assert!(!direct.contains("PAGED:"), "{args:?}: {direct:?}");
    }

    let piped = run(viewer(&["logs"], state.path()).env("PAGER", "sed s/^/PAGED:/"));
    assert_eq!(piped.stdout.lines().count(), 40, "{}", piped.stdout);
    assert!(!piped.stdout.contains("PAGED:"), "{}", piped.stdout);

    let mut command = viewer(&["logs", "-w"], state.path());
    command.env("PAGER", "sed s/^/PAGED:/");
    let mut terminal = Terminal::spawn(&mut command);
    terminal.wait_for("record-40.");
    terminal.type_bytes(CTRL_C);
    let (_, followed) = terminal.finish();
    assert!(!followed.contains("PAGED:"), "{followed:?}");
}

#[test]
fn quitting_the_pager_of_logs_early_succeeds() {
    let state = tempfile::tempdir().expect("tempdir");
    // Far more than a pipe holds, so the pager leaves while it is being fed.
    fs::create_dir_all(state.path().join("testbed")).expect("mkdir");
    let content = "{\"msg\":\"line\"}\n".repeat(20_000);
    fs::write(state.path().join("testbed/testbed.log"), content).expect("write");

    let mut command = viewer(&["logs", "-a"], state.path());
    command.env("PAGER", "head -n 1");
    let mut terminal = Terminal::spawn(&mut command);
    let (status, text) = terminal.finish();

    assert_eq!(status.code(), Some(0), "{status:?}: {text:?}");
    assert_eq!(text.matches("line").count(), 1, "{text:?}");
}

#[test]
fn a_dry_run_of_clear_asks_nothing_on_a_terminal() {
    let state = tempfile::tempdir().expect("tempdir");
    let path = state.path().join("testbed/testbed.log");

    let missing = run(&mut viewer(&["--dry-run", "logs", "clear"], state.path()));
    assert_eq!(missing.code(), 0, "{}", missing.stderr);
    assert_eq!(missing.stdout, "No log files to clear.\n");
    let missing = run(&mut viewer(
        &["--dry-run", "-o", "json", "logs", "clear"],
        state.path(),
    ));
    let value: serde_json::Value = serde_json::from_str(&missing.stdout).expect("JSON");
    assert_eq!(value, serde_json::json!({ "cleared": false, "path": path }));

    append(state.path(), "kept");

    let stored = fs::read_to_string(&path).expect("read");
    let mut terminal = Terminal::spawn(&mut viewer(&["logs", "clear", "--dry-run"], state.path()));
    let (status, text) = terminal.finish();

    assert_eq!(status.code(), Some(0), "{text:?}");
    assert_eq!(text, format!("Would clear {}\r\n", path.display()));
    assert_eq!(fs::read_to_string(&path).expect("read"), stored);
}
