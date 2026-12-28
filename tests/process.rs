//! Integration tests for `encore_cli::process`.

#![cfg(unix)]
#![expect(
    clippy::expect_used,
    reason = "helpers outside test functions fail the test"
)]

#[path = "support/pty.rs"]
mod pty;

use std::fs;
use std::io;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use encore_cli::process::{Completion, ProcessGroup, ProcessOptions};
use pty::{LIMIT, Pty, Reaped, new_session, scenario, scenario_command};

const GRACE: Duration = Duration::from_millis(100);

/// Kills a process by exact ID if a failed test left it running.
struct Stray(libc::pid_t);

impl Stray {
    fn is_alive(&self) -> bool {
        // SAFETY: signal 0 only checks that the process exists.
        return unsafe { libc::kill(self.0, 0) } == 0;
    }
}

impl Drop for Stray {
    fn drop(&mut self) {
        if self.is_alive() {
            // SAFETY: the ID belongs to a process this test started.
            unsafe { libc::kill(self.0, libc::SIGKILL) };
        }
    }
}

fn shell(script: &str, directory: &Path) -> Command {
    let mut command = Command::new("sh");
    command.args(["-c", script]).current_dir(directory);
    return command;
}

fn wait_for_line(path: &Path) -> String {
    let started = Instant::now();
    loop {
        let text = fs::read_to_string(path).unwrap_or_default();
        if let Some(line) = text.strip_suffix('\n') {
            return line.to_owned();
        }
        assert!(started.elapsed() < LIMIT, "{} not written", path.display());
        thread::sleep(Duration::from_millis(5));
    }
}

fn spawn(script: &str, directory: &Path) -> ProcessGroup {
    return ProcessGroup::spawn_with(shell(script, directory), ProcessOptions::new().grace(GRACE))
        .expect("spawn");
}

#[test]
fn terminate_ends_grandchildren_that_ignore_sigterm() {
    let directory = tempfile::tempdir().expect("tempdir");
    let script = "sh -c \"trap '' TERM; echo \\$\\$ > pid; exec sleep 30\" & wait";
    let mut group = spawn(script, directory.path());
    let grandchild = Stray(
        wait_for_line(&directory.path().join("pid"))
            .parse()
            .expect("pid"),
    );

    let status = group.terminate().expect("terminate");

    assert_eq!(status.signal(), Some(libc::SIGTERM));
    assert!(!grandchild.is_alive(), "grandchild survived terminate");
}

#[test]
fn child_that_ignores_sigterm_is_killed_after_the_grace_period() {
    let directory = tempfile::tempdir().expect("tempdir");
    let mut group = spawn(
        "trap '' TERM; echo ready > ready; exec sleep 30",
        directory.path(),
    );
    wait_for_line(&directory.path().join("ready"));

    let started = Instant::now();
    let status = group.terminate().expect("terminate");

    assert_eq!(status.signal(), Some(libc::SIGKILL));
    assert!(started.elapsed() >= GRACE);
}

#[test]
fn child_can_clean_up_on_sigterm() {
    let directory = tempfile::tempdir().expect("tempdir");
    let script = "trap 'echo clean > cleaned; exit 7' TERM; echo ready > ready; \
                  while :; do sleep 0.02; done";
    let mut group = spawn(script, directory.path());
    wait_for_line(&directory.path().join("ready"));

    let status = group.terminate().expect("terminate");

    assert_eq!(status.code(), Some(7));
    assert_eq!(wait_for_line(&directory.path().join("cleaned")), "clean");
}

#[test]
fn timeout_terminates_and_exit_within_it_does_not() {
    let directory = tempfile::tempdir().expect("tempdir");

    let mut quick = spawn("exit 3", directory.path());
    let done = quick.wait_or_terminate(LIMIT).expect("wait");
    assert!(matches!(done, Completion::Exited(status) if status.code() == Some(3)));

    let mut slow = spawn("exec sleep 30", directory.path());
    let started = Instant::now();
    let done = slow.wait_or_terminate(GRACE).expect("wait");
    assert!(started.elapsed() < LIMIT / 2, "timeout was not honored");
    assert!(matches!(done, Completion::TimedOut(status) if status.signal() == Some(libc::SIGTERM)));
}

#[test]
fn dropping_a_running_group_ends_it() {
    let directory = tempfile::tempdir().expect("tempdir");
    let group = spawn("sleep 30 & echo $! > pid; wait", directory.path());
    let grandchild = Stray(
        wait_for_line(&directory.path().join("pid"))
            .parse()
            .expect("pid"),
    );

    drop(group);

    assert!(!grandchild.is_alive(), "grandchild survived drop");
}

fn foreground_group() -> libc::pid_t {
    // SAFETY: standard input is open and `tcgetpgrp` only reads.
    return unsafe { libc::tcgetpgrp(0) };
}

fn own_group() -> libc::pid_t {
    // SAFETY: `getpgrp` has no arguments and cannot fail.
    return unsafe { libc::getpgrp() };
}

fn run_foreground(command: Command) -> io::Result<ProcessGroup> {
    return ProcessGroup::spawn_with(command, ProcessOptions::new().foreground(true).grace(GRACE));
}

/// Body of the child that owns a controlling terminal; does nothing in a normal run.
#[test]
fn terminal_scenario() {
    let Some(scenario) = scenario() else {
        return;
    };
    let directory = Path::new(".");
    assert_eq!(foreground_group(), own_group());

    match scenario.as_str() {
        "exits" => {
            // Field 5 of `stat` is the process group, field 8 the terminal's foreground.
            let script = "read -r _ _ _ _ group _ _ foreground _ < /proc/$$/stat; \
                          [ \"$group\" = \"$foreground\" ] && [ \"$group\" = \"$$\" ]";
            let status = run_foreground(shell(script, directory))
                .expect("spawn")
                .wait()
                .expect("wait");
            assert!(status.success(), "child was not in the foreground");
        }
        "terminated" => {
            let mut group = run_foreground(shell("exec sleep 30", directory)).expect("spawn");
            assert_eq!(u32::try_from(foreground_group()), Ok(group.id()));
            group.terminate().expect("terminate");
        }
        "not-found" => {
            let missing = Command::new("./no-such-program");
            run_foreground(missing).expect_err("spawn must fail");
        }
        "stops" => {
            let script = "kill -TSTP $$; echo resumed > resumed";
            let mut group = run_foreground(shell(script, directory)).expect("spawn");
            let done = group
                .wait_or_terminate(Duration::from_secs(5))
                .expect("wait");
            assert!(matches!(done, Completion::Exited(status) if status.success()));
            assert_eq!(wait_for_line(Path::new("resumed")), "resumed");
        }
        other => panic!("unknown scenario {other}"),
    }

    assert_eq!(foreground_group(), own_group(), "foreground not returned");
}

fn run_terminal_scenario(name: &str) {
    let directory = tempfile::tempdir().expect("tempdir");
    let terminal = Pty::open(80);
    let mut command = scenario_command("terminal_scenario", name);
    command
        .current_dir(directory.path())
        .stdin(terminal.stdio())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    new_session(&mut command, true);

    let mut child = Reaped(command.spawn().expect("spawn scenario"));
    let status = child.wait();

    let mut report = String::new();
    for stream in [
        child
            .0
            .stdout
            .take()
            .map(|out| return io::read_to_string(out)),
        child
            .0
            .stderr
            .take()
            .map(|err| return io::read_to_string(err)),
    ]
    .into_iter()
    .flatten()
    {
        report.push_str(&stream.expect("read report"));
    }
    assert!(status.success(), "{name}: {status}\n{report}");
}

#[test]
fn foreground_child_owns_the_terminal_until_it_exits() {
    run_terminal_scenario("exits");
}

#[test]
fn terminating_a_foreground_child_returns_the_terminal() {
    run_terminal_scenario("terminated");
}

#[test]
fn failed_start_returns_the_terminal() {
    run_terminal_scenario("not-found");
}

#[test]
fn stopped_foreground_child_is_resumed_instead_of_hanging() {
    run_terminal_scenario("stops");
}
