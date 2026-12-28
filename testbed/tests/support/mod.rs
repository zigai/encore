//! Runs the testbed on a pseudo-terminal or on pipes, and always ends and reaps it.

#![expect(
    clippy::expect_used,
    clippy::panic,
    reason = "a helper that cannot set up must fail the test"
)]

use std::fs::File;
use std::io::{self, Read, Write};
use std::mem;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const LIMIT: Duration = Duration::from_secs(10);
const TICK: Duration = Duration::from_millis(2);

pub(crate) const SHOW_CURSOR: &str = "\x1b[?25h";
pub(crate) const LEAVE_ALT_SCREEN: &str = "\x1b[?1049l";

/// A testbed command with a predictable environment.
pub(crate) fn testbed(args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_testbed"));
    command
        .args(args)
        .env("TERM", "xterm")
        .env_remove("NO_COLOR")
        .env_remove("NOCOLOR")
        .env_remove("CLICOLOR_FORCE")
        .env_remove("PAGER")
        .env_remove("LINES")
        .env_remove("COLUMNS")
        .env_remove("TESTBED_RUNTIME")
        .env_remove("TESTBED_HELP")
        .env_remove("TESTBED_APP")
        .env_remove("TESTBED_LOGS")
        .env_remove("VIEWER_OUTPUT")
        .env_remove("TESTBED_LOG_UNIT");
    return command;
}

/// A child that is killed with its process group and reaped when dropped.
pub(crate) struct Process {
    child: Child,
    status: Option<ExitStatus>,
}

impl Process {
    /// Starts `command` as given, with `ignored` signals ignored.
    pub(crate) fn spawn(command: &mut Command, ignored: &'static [libc::c_int]) -> Self {
        // SAFETY: The closure only calls `signal`, `setsid` and `isatty`, and `ioctl`
        // on the child's own standard input, and allocates nothing.
        unsafe {
            command.pre_exec(move || {
                // The test runner's parent may ignore signals, which would be
                // inherited.
                for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
                    let _ = libc::signal(signal, libc::SIG_DFL);
                }

                for &signal in ignored {
                    let _ = libc::signal(signal, libc::SIG_IGN);
                }

                if libc::setsid() < 0 {
                    return Err(io::Error::last_os_error());
                }
                if libc::isatty(0) == 1 && libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                    return Err(io::Error::last_os_error());
                }
                return Ok(());
            });
        }

        return Self {
            child: command.spawn().expect("spawn testbed"),
            status: None,
        };
    }

    pub(crate) fn signal(&self, signal: libc::c_int) {
        assert!(self.status.is_none(), "the child was already reaped");
        let pid = libc::pid_t::try_from(self.child.id()).expect("pid");
        // SAFETY: `pid` is this test's own child, which is not reaped yet.
        assert_eq!(unsafe { libc::kill(pid, signal) }, 0, "kill");
    }

    pub(crate) fn wait(&mut self) -> ExitStatus {
        if let Some(status) = self.status {
            return status;
        }
        let started = Instant::now();
        loop {
            if let Some(status) = self.child.try_wait().expect("wait") {
                self.status = Some(status);
                return status;
            }
            assert!(started.elapsed() < LIMIT, "the child did not exit");
            thread::sleep(TICK);
        }
    }

    pub(crate) fn child(&mut self) -> &mut Child {
        return &mut self.child;
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        if self.status.is_some() {
            return;
        }
        if let Ok(pid) = libc::pid_t::try_from(self.child.id()) {
            // SAFETY: The child leads its own process group and is not reaped yet, so
            // the group id cannot have been reused.
            let _ = unsafe { libc::kill(-pid, libc::SIGKILL) };
        }
        drop(self.child.kill());
        drop(self.child.wait());
    }
}

/// Finished output of a command run on pipes.
pub(crate) struct Output {
    pub(crate) status: ExitStatus,
    pub(crate) stdout: String,
    pub(crate) stderr: String,
}

impl Output {
    pub(crate) fn code(&self) -> i32 {
        return self.status.code().unwrap_or_else(|| {
            panic!(
                "ended by signal {:?}: {}",
                self.status.signal(),
                self.stderr
            )
        });
    }
}

fn drain(source: impl Read + Send + 'static) -> JoinHandle<String> {
    let mut source = source;
    return thread::spawn(move || {
        let mut text = Vec::new();
        source.read_to_end(&mut text).expect("read child output");
        return String::from_utf8_lossy(&text).into_owned();
    });
}

/// Runs `command` to completion with piped output and no input.
pub(crate) fn run(command: &mut Command) -> Output {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut process = Process::spawn(command, &[]);
    let stdout = drain(process.child().stdout.take().expect("stdout"));
    let stderr = drain(process.child().stderr.take().expect("stderr"));
    let status = process.wait();
    return Output {
        status,
        stdout: stdout.join().expect("stdout reader"),
        stderr: stderr.join().expect("stderr reader"),
    };
}

/// A child whose standard streams are a pseudo-terminal that is its controlling one.
pub(crate) struct Terminal {
    pub(crate) process: Process,
    master: File,
    // Kept open so the mode can be read after the child is gone.
    _slave: OwnedFd,
    output: Arc<Mutex<Vec<u8>>>,
    reader: Option<JoinHandle<()>>,
    stop: Arc<AtomicBool>,
    initial_mode: (libc::tcflag_t, libc::tcflag_t, libc::tcflag_t),
}

impl Terminal {
    pub(crate) fn spawn(command: &mut Command) -> Self {
        return Self::spawn_ignoring(command, &[]);
    }

    /// Like [`Terminal::spawn`], with standard output in a pipe that nothing reads.
    pub(crate) fn spawn_with_piped_stdout(command: &mut Command) -> Self {
        return Self::start(command, &[], true);
    }

    pub(crate) fn spawn_ignoring(command: &mut Command, ignored: &'static [libc::c_int]) -> Self {
        return Self::start(command, ignored, false);
    }

    fn start(command: &mut Command, ignored: &'static [libc::c_int], pipe_stdout: bool) -> Self {
        let mut master = -1;
        let mut slave = -1;
        let mut size = libc::winsize {
            ws_row: 24,
            ws_col: 80,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: Both descriptors and the size are valid for the call, and the name
        // and mode pointers may be null.
        let opened = unsafe {
            libc::openpty(
                &raw mut master,
                &raw mut slave,
                ptr::null_mut(),
                ptr::null_mut(),
                &raw mut size,
            )
        };
        assert_eq!(opened, 0, "openpty: {}", io::Error::last_os_error());
        for fd in [master, slave] {
            // SAFETY: `fd` was just opened and `FD_CLOEXEC` takes no pointer.
            let set = unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
            assert_eq!(set, 0);
        }
        // SAFETY: `openpty` returned both descriptors and nothing else owns them.
        let (master, slave) = unsafe { (File::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) };
        let initial_mode = mode(master.as_raw_fd());

        command
            .stdin(Stdio::from(slave.try_clone().expect("clone slave")))
            .stdout(Stdio::from(slave.try_clone().expect("clone slave")))
            .stderr(Stdio::from(slave.try_clone().expect("clone slave")));
        if pipe_stdout {
            command.stdout(Stdio::piped());
        }
        let process = Process::spawn(command, ignored);

        let output = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let reader = {
            let output = Arc::clone(&output);
            let stop = Arc::clone(&stop);
            let mut master = master.try_clone().expect("clone master");
            thread::spawn(move || {
                let mut buffer = [0_u8; 4096];

                loop {
                    let mut poll = libc::pollfd {
                        fd: master.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    };
                    // SAFETY: `poll` points to one initialized `pollfd`.
                    if unsafe { libc::poll(&raw mut poll, 1, 10) } <= 0 {
                        if stop.load(Ordering::SeqCst) {
                            return;
                        }
                        continue;
                    }
                    // macOS reports the end of the terminal's session as an empty read.
                    let Ok(read @ 1..) = master.read(&mut buffer) else {
                        return;
                    };
                    output
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .extend(buffer.iter().take(read));
                }
            })
        };

        return Self {
            process,
            master,
            _slave: slave,
            output,
            reader: Some(reader),
            stop,
            initial_mode,
        };
    }

    pub(crate) fn text(&self) -> String {
        let output = self.output.lock().unwrap_or_else(PoisonError::into_inner);
        return String::from_utf8_lossy(&output).into_owned();
    }

    pub(crate) fn wait_for(&self, needle: &str) {
        let started = Instant::now();
        while !self.text().contains(needle) {
            assert!(
                started.elapsed() < LIMIT,
                "no {needle:?} in {:?}",
                self.text()
            );
            thread::sleep(TICK);
        }
    }

    pub(crate) fn type_bytes(&mut self, bytes: &[u8]) {
        self.master.write_all(bytes).expect("type");
    }

    /// Waits for the child and for everything it wrote.
    pub(crate) fn finish(&mut self) -> (ExitStatus, String) {
        let status = self.process.wait();
        self.stop.store(true, Ordering::SeqCst);

        if let Some(reader) = self.reader.take() {
            reader.join().expect("pty reader");
        }
        return (status, self.text());
    }

    pub(crate) fn mode_is_initial(&self) -> bool {
        return mode(self.master.as_raw_fd()) == self.initial_mode;
    }

    /// Asserts that the cursor, screen and mode were put back after `ready`.
    pub(crate) fn assert_restored(&self) {
        let text = self.text();
        let after = text
            .split_once("ready")
            .map_or("", |(_, after)| return after);
        assert!(after.contains(SHOW_CURSOR), "cursor left hidden: {text:?}");
        assert!(
            after.contains(LEAVE_ALT_SCREEN),
            "alternate screen left on: {text:?}"
        );
        assert!(self.mode_is_initial(), "terminal mode left changed");
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(reader) = self.reader.take() {
            drop(reader.join());
        }
    }
}

fn mode(fd: libc::c_int) -> (libc::tcflag_t, libc::tcflag_t, libc::tcflag_t) {
    // SAFETY: A zeroed `termios` is a valid output buffer for `tcgetattr`.
    let mut mode: libc::termios = unsafe { mem::zeroed() };
    // SAFETY: `mode` is writable for the duration of the call.
    let read = unsafe { libc::tcgetattr(fd, &raw mut mode) };
    assert_eq!(read, 0, "tcgetattr");
    return (mode.c_iflag, mode.c_oflag, mode.c_lflag);
}
