//! What happens to child process groups when the testbed ends.

#![cfg(target_os = "linux")]
#![expect(
    clippy::expect_used,
    reason = "helpers outside test functions fail the test"
)]

#[expect(dead_code, reason = "these tests use only part of the helpers")]
mod support;

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{Child, ChildStdin, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

use support::testbed;
use tempfile::TempDir;

const LIMIT: Duration = Duration::from_secs(10);

/// A member that records its ID and then only ends when something ends it.
const SLEEPER: &str = "sh -c 'echo $$ > sleeper; exec sleep 30' & wait";

/// A member that records its ID and, unless signalled first, writes `alive` once the
/// file `go` exists.
const BEACON: &str = "sh -c 'echo $$ > beacon; n=0; while [ ! -e go ] && [ $n -lt 3000 ]; \
                      do sleep 0.01; n=$((n+1)); done; echo yes > alive'";

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let started = Instant::now();
    while !done() {
        assert!(started.elapsed() < LIMIT, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(2));
    }
}

// The state letter in `/proc`, or `None` once the process is gone.
fn state(pid: libc::pid_t) -> Option<char> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    return stat.rsplit_once(") ")?.1.chars().next();
}

/// Kills a process by exact ID if a failed test left it running.
struct Stray(libc::pid_t);

impl Stray {
    fn is_dead(&self) -> bool {
        return matches!(state(self.0), None | Some('Z' | 'X'));
    }

    fn wait_until_dead(&self) {
        wait_until(&format!("process {} to end", self.0), || {
            return self.is_dead();
        });
    }
}

impl Drop for Stray {
    fn drop(&mut self) {
        if !self.is_dead() {
            // SAFETY: the ID belongs to a process this test started.
            unsafe { libc::kill(self.0, libc::SIGKILL) };
        }
    }
}

// Orphans are handed to this process, in the same session, so the kernel does not
// signal their stopped groups for being orphaned.
fn adopt_orphans() {
    // SAFETY: `PR_SET_CHILD_SUBREAPER` takes an integer and touches no memory.
    let set = unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1) };
    assert_eq!(set, 0, "prctl");
}

struct Testbed {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    directory: TempDir,
}

impl Testbed {
    fn start(then: &str, scripts: &[&str]) -> Self {
        adopt_orphans();

        let directory = tempfile::tempdir().expect("tempdir");

        let mut command = testbed(&["children", "--then", then]);
        for script in scripts {
            command.args(["--script", script]);
        }
        command
            .current_dir(directory.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        // SAFETY: `signal` is async-signal-safe.
        unsafe {
            command.pre_exec(|| {
                // The test runner's parent may ignore signals.
                for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
                    let _ = libc::signal(signal, libc::SIG_DFL);
                }
                return Ok(());
            });
        }
        let mut child = command.spawn().expect("spawn testbed");

        let stdout = BufReader::new(child.stdout.take().expect("stdout"));
        let (sender, lines) = mpsc::channel();
        // The commands that write do so to a pipe whose reading end is closed, which
        // dropping `stdout` does.
        if !then.starts_with("write") {
            thread::spawn(move || {
                for line in stdout.lines().map_while(Result::ok) {
                    if sender.send(line).is_err() {
                        break;
                    }
                }
            });
        }

        return Self {
            stdin: child.stdin.take(),
            child,
            lines,
            directory,
        };
    }

    fn line(&self) -> String {
        return self.lines.recv_timeout(LIMIT).expect("a line from testbed");
    }

    fn path(&self) -> &Path {
        return self.directory.path();
    }

    fn member(&self, name: &str) -> Stray {
        let path = self.path().join(name);
        let mut text = String::new();
        wait_until(name, || {
            text = fs::read_to_string(&path).unwrap_or_default();
            return text.ends_with('\n');
        });
        return Stray(text.trim().parse().expect("pid"));
    }

    fn signal(&self, signal: libc::c_int) {
        let pid = libc::pid_t::try_from(self.child.id()).expect("pid");
        // SAFETY: `pid` is this test's own child, which is not reaped yet.
        assert_eq!(unsafe { libc::kill(pid, signal) }, 0, "kill");
    }

    fn wait(&mut self) -> ExitStatus {
        let mut status = None;
        wait_until("testbed to end", || {
            status = self.child.try_wait().expect("wait");
            return status.is_some();
        });
        return status.expect("status");
    }

    /// Lets the beacon report, which it does only if nothing signalled it.
    fn expect_beacon_alive(&self) {
        fs::write(self.path().join("go"), "").expect("go");
        let alive = self.path().join("alive");
        wait_until("the beacon to report", || return alive.exists());
    }
}

impl Drop for Testbed {
    fn drop(&mut self) {
        drop(self.child.kill());
        drop(self.child.wait());
    }
}

#[test]
fn a_signal_that_ends_the_program_ends_every_group_with_stopped_members() {
    let family = "sleep 30 & echo $! > grandchild; \
                  sh -c 'echo $$ > stopped; kill -STOP $$; exec sleep 30' & echo $$ > child; wait";

    for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        let mut testbed = Testbed::start("block", &[family, SLEEPER]);
        assert_eq!(testbed.line(), "ready");
        let members = ["child", "grandchild", "stopped", "sleeper"].map(|name| {
            return testbed.member(name);
        });
        let stopped = &members[2];
        wait_until("a stopped member", || return state(stopped.0) == Some('T'));

        testbed.signal(signal);

        assert_eq!(testbed.wait().signal(), Some(signal));

        for member in &members {
            member.wait_until_dead();
        }
    }
}

#[test]
fn a_signal_during_a_spawn_ends_the_new_child() {
    for then in ["spawning", "spawning-on-thread"] {
        let mut testbed = Testbed::start(then, &[]);
        let line = testbed.line();
        let child = Stray(
            line.strip_prefix("pid ")
                .expect("pid line")
                .parse()
                .expect("pid"),
        );

        assert_eq!(testbed.wait().signal(), Some(libc::SIGTERM), "{then}");
        child.wait_until_dead();
    }
}

#[test]
fn a_group_that_was_waited_for_gets_no_signal() {
    // The child exits and leaves the beacon in its group.
    let leaving = format!("{BEACON} &");

    for then in ["finish", "finish-timed"] {
        let mut testbed = Testbed::start(then, &[&leaving, SLEEPER]);
        assert_eq!(testbed.line(), "ready");
        let beacon = testbed.member("beacon");
        let sleeper = testbed.member("sleeper");

        testbed.signal(libc::SIGTERM);

        assert_eq!(testbed.wait().signal(), Some(libc::SIGTERM), "{then}");
        sleeper.wait_until_dead();

        testbed.expect_beacon_alive();

        beacon.wait_until_dead();
    }
}

#[test]
fn the_first_signal_with_a_shutdown_token_leaves_children_and_the_second_ends_them() {
    let both = format!("{BEACON} & {SLEEPER}");
    let mut testbed = Testbed::start("token", &[&both]);
    assert_eq!(testbed.line(), "ready");
    let _beacon = testbed.member("beacon");
    let sleeper = testbed.member("sleeper");

    testbed.signal(libc::SIGTERM);
    assert_eq!(testbed.line(), "cancelled");
    testbed.expect_beacon_alive();
    assert!(!sleeper.is_dead());

    testbed.signal(libc::SIGTERM);

    assert_eq!(testbed.wait().signal(), Some(libc::SIGTERM));
    sleeper.wait_until_dead();
}

#[test]
fn a_signal_owned_by_another_library_leaves_children() {
    for then in ["foreign-first", "foreign-last"] {
        let testbed = Testbed::start(then, &[BEACON]);
        assert_eq!(testbed.line(), "ready");
        let _beacon = testbed.member("beacon");

        testbed.signal(libc::SIGTERM);

        assert_eq!(testbed.line(), "handled", "{then}");
        testbed.expect_beacon_alive();
    }
}

#[test]
fn ending_by_exit_or_a_closed_output_ends_children() {
    for (then, code, signal) in [
        ("exit", Some(3), None),
        ("write", None, Some(libc::SIGPIPE)),
        ("write-exit-zero", Some(0), None),
    ] {
        let mut testbed = Testbed::start(then, &[SLEEPER]);
        let sleeper = testbed.member("sleeper");
        let mut stdin = testbed.stdin.take().expect("stdin");
        stdin.write_all(b"go\n").expect("write");

        let status = testbed.wait();
        assert_eq!(
            (status.code(), status.signal()),
            (code, signal),
            "{then}: {status:?}"
        );
        sleeper.wait_until_dead();
    }
}
