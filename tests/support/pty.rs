//! Pseudo-terminal helpers shared by the terminal tests.

#![allow(dead_code, reason = "each test file uses part of these helpers")]
#![expect(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    reason = "a test helper fails the test by panicking"
)]

use std::env;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::ptr;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

/// Upper limit of every wait in these tests.
pub(crate) const LIMIT: Duration = Duration::from_secs(10);

/// Names the scenario a re-executed test binary runs.
const SCENARIO: &str = "ENCORE_TEST_SCENARIO";

pub(crate) struct Pty {
    master: File,
    slave: Option<File>,
    chunks: Receiver<Vec<u8>>,
    seen: Vec<u8>,
}

impl Pty {
    pub(crate) fn open(columns: u16) -> Self {
        let mut master = -1;
        let mut slave = -1;
        let mut size = libc::winsize {
            ws_row: 24,
            ws_col: columns,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: both descriptor pointers and `size` are valid for the call, and the
        // name and termios arguments may be null.
        let rc = unsafe {
            libc::openpty(
                &raw mut master,
                &raw mut slave,
                ptr::null_mut(),
                ptr::null_mut(),
                &raw mut size,
            )
        };
        assert_eq!(rc, 0, "openpty failed");

        // SAFETY: `openpty` succeeded, so both are open descriptors owned only here.
        let (master, slave) =
            unsafe { (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) };
        for fd in [&master, &slave] {
            // SAFETY: `fd` is open; setting close-on-exec touches no memory.
            let rc = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) };
            assert_eq!(rc, 0, "fcntl failed");
        }

        let master = File::from(master);
        let mut reader = master.try_clone().expect("clone master");
        let (sender, chunks) = mpsc::channel();
        thread::spawn(move || {
            let mut buffer = [0; 4096];
            // Ends with an error once every slave descriptor is closed.
            while let Ok(count @ 1..) = reader.read(&mut buffer) {
                if sender.send(buffer[..count].to_vec()).is_err() {
                    break;
                }
            }
        });

        return Self {
            master,
            slave: Some(File::from(slave)),
            chunks,
            seen: Vec::new(),
        };
    }

    pub(crate) fn slave(&self) -> &File {
        return self.slave.as_ref().expect("slave is open");
    }

    pub(crate) fn stdio(&self) -> Stdio {
        return Stdio::from(self.slave().try_clone().expect("clone slave"));
    }

    /// Types `bytes` into the terminal.
    pub(crate) fn send(&mut self, bytes: &[u8]) {
        self.master.write_all(bytes).expect("write to terminal");
    }

    /// Waits until `needle` has appeared and returns everything seen so far.
    pub(crate) fn wait_for(&mut self, needle: &str) -> String {
        let started = Instant::now();
        loop {
            let text = String::from_utf8_lossy(&self.seen).into_owned();

            if text.contains(needle) {
                return text;
            }
            let remaining = LIMIT.saturating_sub(started.elapsed());
            match self.chunks.recv_timeout(remaining) {
                Ok(chunk) => self.seen.extend(chunk),
                Err(err) => panic!("{needle:?} did not appear ({err}); saw {text:?}"),
            }
        }
    }

    /// Returns everything written once all processes have closed the terminal.
    pub(crate) fn finish(mut self) -> String {
        self.slave = None;
        loop {
            match self.chunks.recv_timeout(LIMIT) {
                Ok(chunk) => self.seen.extend(chunk),
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => panic!("terminal stayed open"),
            }
        }

        return String::from_utf8_lossy(&self.seen).into_owned();
    }
}

/// A child that is killed and reaped if the test ends before it does.
pub(crate) struct Reaped(pub(crate) Child);

impl Reaped {
    pub(crate) fn wait(&mut self) -> ExitStatus {
        let started = Instant::now();
        loop {
            if let Some(status) = self.0.try_wait().expect("wait for child") {
                return status;
            }
            assert!(started.elapsed() < LIMIT, "child did not exit");
            thread::sleep(Duration::from_millis(5));
        }
    }
}

impl Drop for Reaped {
    fn drop(&mut self) {
        drop(self.0.kill());
        drop(self.0.wait());
    }
}

/// Returns the scenario when this process was started by [`scenario_command`].
pub(crate) fn scenario() -> Option<String> {
    return env::var(SCENARIO).ok();
}

/// Re-runs this test binary so that only the test `entry` runs, with `scenario` set.
pub(crate) fn scenario_command(entry: &str, scenario: &str) -> Command {
    let mut command = Command::new(env::current_exe().expect("test binary"));
    command
        .args(["--exact", entry, "--nocapture", "--test-threads=1", "-q"])
        .env(SCENARIO, scenario);
    return command;
}

/// Makes `command` lead a new session, with the terminal on its standard input as the
/// controlling terminal when `controlling` is `true`.
pub(crate) fn new_session(command: &mut Command, controlling: bool) {
    // SAFETY: the closure calls only `setsid` and `ioctl`, which are
    // async-signal-safe, and allocates nothing.
    unsafe {
        command.pre_exec(move || {
            if libc::setsid() < 0 {
                return Err(io::Error::last_os_error());
            }
            if controlling && libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                return Err(io::Error::last_os_error());
            }
            return Ok(());
        });
    }
}
