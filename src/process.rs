//! Child processes that run in their own process group and end with their descendants.
//!
//! A [`ProcessGroup`] that is terminated, timed out or dropped unwaited ends its whole
//! group. A signal that ends the parent, `process::exit`, returning from `main` and an
//! aborting panic send running groups `SIGTERM` and `SIGCONT`, at most 64 of them.
//! A [`Shutdown`](crate::run::Shutdown) token or another library's handler defers this.
//! Descendants that leave the group are not reached.
//!
//! On Windows a job object ends the child and its descendants; on other non-Unix
//! targets only the direct child is ended.

use std::io;
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, ExitStatus};
use std::thread;
use std::time::{Duration, Instant};

/// Time between `SIGTERM` and `SIGKILL` unless [`ProcessOptions::grace`] changes it.
pub const DEFAULT_GRACE: Duration = Duration::from_millis(500);

const FIRST_POLL: Duration = Duration::from_millis(1);
const LONGEST_POLL: Duration = Duration::from_millis(20);

/// Options for [`ProcessGroup::spawn_with`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessOptions {
    grace: Duration,
    foreground: bool,
}

impl ProcessOptions {
    /// Creates options with [`DEFAULT_GRACE`] for a child that does not use the terminal.
    #[must_use]
    pub const fn new() -> Self {
        return Self {
            grace: DEFAULT_GRACE,
            foreground: false,
        };
    }

    /// Sets the time between `SIGTERM` and `SIGKILL`.
    #[must_use]
    pub const fn grace(mut self, grace: Duration) -> Self {
        self.grace = grace;
        return self;
    }

    /// Gives an interactive child the terminal foreground while it runs.
    ///
    /// The parent takes the terminal back when the child ends or stops. A stopped
    /// child (`Ctrl-Z`) stops the parent's job too, and both continue together.
    #[must_use]
    pub const fn foreground(mut self, foreground: bool) -> Self {
        self.foreground = foreground;
        return self;
    }
}

impl Default for ProcessOptions {
    fn default() -> Self {
        return Self::new();
    }
}

/// How [`ProcessGroup::wait_or_terminate`] ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Completion {
    /// The child exited by itself within the timeout.
    Exited(ExitStatus),
    /// The timeout passed and the group was terminated.
    TimedOut(ExitStatus),
}

/// A running child and its process group.
#[derive(Debug)]
pub struct ProcessGroup {
    child: Child,
    #[cfg(unix)]
    grace: Duration,
    /// Set once the child's exit was observed, so dropping leaves the group alone.
    released: bool,
    #[cfg(unix)]
    group: unix::Group,
    #[cfg(windows)]
    job: Option<windows::Job>,
}

impl ProcessGroup {
    /// Starts `command` in a new process group with default options.
    ///
    /// # Errors
    ///
    /// Returns an [`io::Error`] when the command cannot be started.
    pub fn spawn(command: Command) -> io::Result<Self> {
        return Self::spawn_with(command, ProcessOptions::new());
    }

    /// Starts `command` in a new process group.
    ///
    /// # Errors
    ///
    /// Returns an [`io::Error`] when the command cannot be started.
    pub fn spawn_with(command: Command, options: ProcessOptions) -> io::Result<Self> {
        let mut command = command;
        // Both options describe Unix process groups.
        #[cfg(not(unix))]
        let _ = options;

        #[cfg(unix)]
        let prepared = unix::prepare(&mut command, options.foreground);

        let child = command.spawn()?;
        #[cfg(windows)]
        let job = windows::Job::attach(&child);

        return Ok(Self {
            #[cfg(unix)]
            group: prepared.into_group(child.id())?,
            #[cfg(windows)]
            job,
            child,
            #[cfg(unix)]
            grace: options.grace,
            released: false,
        });
    }

    /// Returns the child's process ID, which is also the process group ID on Unix.
    #[must_use]
    pub fn id(&self) -> u32 {
        return self.child.id();
    }

    /// Takes the pipe to the child's standard input, if one was requested.
    pub fn take_stdin(&mut self) -> Option<ChildStdin> {
        return self.child.stdin.take();
    }

    /// Takes the pipe from the child's standard output, if one was requested.
    pub fn take_stdout(&mut self) -> Option<ChildStdout> {
        return self.child.stdout.take();
    }

    /// Takes the pipe from the child's standard error, if one was requested.
    pub fn take_stderr(&mut self) -> Option<ChildStderr> {
        return self.child.stderr.take();
    }

    /// Closes the child's standard input, if still held, and waits for it to exit.
    ///
    /// Processes the child left in the group keep running.
    ///
    /// # Errors
    ///
    /// Returns an [`io::Error`] when waiting fails.
    pub fn wait(&mut self) -> io::Result<ExitStatus> {
        drop(self.child.stdin.take());

        // Only a child that was lent the terminal has stops to follow while waiting.
        #[cfg(unix)]
        let blocking = !self.group.has_terminal();
        #[cfg(not(unix))]
        let blocking = true;
        if blocking {
            #[cfg(unix)]
            self.group.retire_after_exit();
            let status = self.child.wait()?;
            self.released = true;
            #[cfg(windows)]
            if let Some(job) = self.job.as_mut() {
                job.release();
            }
            return Ok(status);
        }

        let mut pause = FIRST_POLL;

        loop {
            if let Some(status) = self.try_wait()? {
                return Ok(status);
            }
            back_off(&mut pause);
        }
    }

    /// Returns the child's exit status if it has exited, without blocking.
    ///
    /// For a foreground child this also handles job control: when the child has
    /// stopped, the call stops the parent's job and returns after it continues.
    ///
    /// # Errors
    ///
    /// Returns an [`io::Error`] when waiting fails.
    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        #[cfg(unix)]
        let running = self.group.keeps_running();
        #[cfg(not(unix))]
        let running = false;
        let status = if running {
            None
        } else {
            self.child.try_wait()?
        };

        if status.is_some() {
            self.released = true;
            #[cfg(unix)]
            self.group.take_back_terminal();
            #[cfg(windows)]
            if let Some(job) = self.job.as_mut() {
                job.release();
            }
        } else {
            #[cfg(unix)]
            self.group.follow_stop();
        }

        return Ok(status);
    }

    /// Waits for at most `timeout`, then terminates the group.
    ///
    /// # Errors
    ///
    /// Returns an [`io::Error`] when waiting or signalling fails.
    pub fn wait_or_terminate(&mut self, timeout: Duration) -> io::Result<Completion> {
        drop(self.child.stdin.take());

        let started = Instant::now();

        let mut pause = FIRST_POLL;
        loop {
            if let Some(status) = self.try_wait()? {
                return Ok(Completion::Exited(status));
            }
            if started.elapsed() >= timeout {
                return Ok(Completion::TimedOut(self.terminate()?));
            }
            back_off(&mut pause);
        }
    }

    /// Ends every process in the group and returns the child's exit status.
    ///
    /// Sends `SIGTERM`, waits for the grace period and then sends `SIGKILL` to
    /// whatever is left. Calling this again returns the same status.
    ///
    /// # Errors
    ///
    /// Returns an [`io::Error`] when the group cannot be signalled or the child
    /// cannot be waited for.
    pub fn terminate(&mut self) -> io::Result<ExitStatus> {
        #[cfg(unix)]
        self.group.end(&mut self.child, self.grace)?;
        #[cfg(windows)]
        if let Some(job) = self.job.as_mut() {
            job.terminate()?;
        }
        #[cfg(not(unix))]
        if self.child.try_wait()?.is_none() {
            self.child.kill()?;
        }

        let status = self.child.wait()?;
        self.released = true;

        return Ok(status);
    }
}

impl Drop for ProcessGroup {
    fn drop(&mut self) {
        if !self.released {
            // A destructor cannot report the failure.
            drop(self.terminate());
        }
    }
}

fn back_off(pause: &mut Duration) {
    thread::sleep(*pause);
    *pause = (*pause * 2).min(LONGEST_POLL);
}

#[cfg(windows)]
mod windows {
    use std::ffi::c_void;
    use std::io;
    use std::mem;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::process::Child;
    use std::ptr;

    const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION: i32 = 9;
    const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x2000;

    #[repr(C)]
    #[derive(Default)]
    struct JobObjectBasicLimitInformation {
        per_process_user_time_limit: i64,
        per_job_user_time_limit: i64,
        limit_flags: u32,
        minimum_working_set_size: usize,
        maximum_working_set_size: usize,
        active_process_limit: u32,
        affinity: usize,
        priority_class: u32,
        scheduling_class: u32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct IoCounters {
        read_operation_count: u64,
        write_operation_count: u64,
        other_operation_count: u64,
        read_transfer_count: u64,
        write_transfer_count: u64,
        other_transfer_count: u64,
    }

    #[repr(C)]
    #[derive(Default)]
    struct JobObjectExtendedLimitInformation {
        basic_limit_information: JobObjectBasicLimitInformation,
        io_info: IoCounters,
        process_memory_limit: usize,
        job_memory_limit: usize,
        peak_process_memory_used: usize,
        peak_job_memory_used: usize,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateJobObjectW(attributes: *mut c_void, name: *const u16) -> *mut c_void;
        fn SetInformationJobObject(
            job: *mut c_void,
            info_class: i32,
            info: *const c_void,
            info_len: u32,
        ) -> i32;
        fn AssignProcessToJobObject(job: *mut c_void, process: *mut c_void) -> i32;
        fn TerminateJobObject(job: *mut c_void, exit_code: u32) -> i32;
    }

    #[derive(Debug)]
    pub(super) struct Job {
        handle: OwnedHandle,
    }

    impl Job {
        pub(super) fn attach(child: &Child) -> Option<Self> {
            // SAFETY: passing null security attributes and name creates an anonymous job object.
            let raw = unsafe { CreateJobObjectW(ptr::null_mut(), ptr::null()) };
            if raw.is_null() {
                return None;
            }
            // SAFETY: `CreateJobObjectW` returned a newly owned non-null kernel handle.
            let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
            if !set_kill_on_close(&handle, true) {
                return None;
            }
            // SAFETY: both `handle` and `child`'s process handle are valid OS handles for this call.
            let assigned =
                unsafe { AssignProcessToJobObject(handle.as_raw_handle(), child.as_raw_handle()) };
            if assigned == 0 {
                let _ = set_kill_on_close(&handle, false);
                return None;
            }
            return Some(Self { handle });
        }

        pub(super) fn release(&mut self) {
            let _ = set_kill_on_close(&self.handle, false);
        }

        pub(super) fn terminate(&mut self) -> io::Result<()> {
            // SAFETY: `self.handle` is a valid job object handle owned by `self`.
            if unsafe { TerminateJobObject(self.handle.as_raw_handle(), 1) } == 0 {
                return Err(io::Error::last_os_error());
            }
            return Ok(());
        }
    }

    fn set_kill_on_close(handle: &OwnedHandle, enabled: bool) -> bool {
        let mut info = JobObjectExtendedLimitInformation::default();
        if enabled {
            info.basic_limit_information.limit_flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        }
        let Ok(size) = u32::try_from(mem::size_of::<JobObjectExtendedLimitInformation>()) else {
            return false;
        };
        // SAFETY: `handle` is a valid job handle and `info` has the layout and size expected by
        // `JobObjectExtendedLimitInformation`.
        return unsafe {
            SetInformationJobObject(
                handle.as_raw_handle(),
                JOB_OBJECT_EXTENDED_LIMIT_INFORMATION,
                (&raw const info).cast::<c_void>(),
                size,
            ) != 0
        };
    }
}

#[cfg(unix)]
mod unix {
    use std::fs::File;
    use std::io;
    use std::mem;
    use std::os::fd::{AsRawFd, RawFd};
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command};
    use std::ptr;
    use std::time::{Duration, Instant};

    use crate::signal::{GroupSlot, Spawning};
    use crate::term;
    use crate::tty;

    use super::{FIRST_POLL, back_off};

    /// Longest wait for killed processes to disappear, which only an
    /// uninterruptible system call can delay.
    const KILL_WAIT: Duration = Duration::from_millis(500);

    /// The controlling terminal of a parent that lends its foreground.
    #[derive(Debug)]
    struct Terminal {
        tty: File,
        parent_group: libc::pid_t,
        lent: bool,
    }

    impl Terminal {
        fn parent_is_foreground(&self) -> bool {
            // SAFETY: `tcgetpgrp` only reads; `tty` is open for the lifetime of `self`.
            let foreground = unsafe { libc::tcgetpgrp(self.tty.as_raw_fd()) };
            return foreground == self.parent_group;
        }

        fn take_back(&mut self) {
            if self.lent {
                set_foreground(self.tty.as_raw_fd(), self.parent_group);
                self.lent = false;
            }
        }
    }

    impl Drop for Terminal {
        fn drop(&mut self) {
            self.take_back();
        }
    }

    pub(super) struct Prepared {
        // Dropped first, so a failed start has the terminal back before signals arrive.
        terminal: Option<Terminal>,
        spawning: Option<Spawning>,
    }

    pub(super) fn prepare(command: &mut Command, foreground: bool) -> Prepared {
        term::install_restore_hooks();

        command.process_group(0);

        // Without a controlling terminal there is no foreground to lend.
        let mut terminal = if foreground {
            tty::open().ok().map(|tty| {
                return Terminal {
                    tty,
                    // SAFETY: `getpgrp` has no arguments and cannot fail.
                    parent_group: unsafe { libc::getpgrp() },
                    lent: false,
                };
            })
        } else {
            None
        };

        let foreground = terminal
            .as_mut()
            .filter(|terminal| return terminal.parent_is_foreground());
        if let Some(terminal) = foreground {
            terminal.lent = true;
            let fd = terminal.tty.as_raw_fd();

            // SAFETY: the closure runs between fork and exec and calls only
            // async-signal-safe functions (`getpid`, `sigemptyset`, `sigaddset`,
            // `pthread_sigmask`, `tcsetpgrp`), without allocating or locking. `fd`
            // stays open until `spawn` has returned, because `Prepared` owns it, and
            // the command is consumed by the same `spawn_with` call.
            unsafe {
                command.pre_exec(move || {
                    set_foreground(fd, libc::getpid());
                    return Ok(());
                });
            }
        }

        let spawning = Spawning::begin(command);

        return Prepared { terminal, spawning };
    }

    impl Prepared {
        pub(super) fn into_group(self, child_id: u32) -> io::Result<Group> {
            let id = libc::pid_t::try_from(child_id).map_err(io::Error::other)?;
            return Ok(Group {
                id,
                slot: self.spawning.map(|spawning| return spawning.started(id)),
                terminal: self.terminal,
                gone: false,
            });
        }
    }

    #[derive(Debug)]
    pub(super) struct Group {
        id: libc::pid_t,
        /// Held while the group ends with the program, and given up before the child is
        /// reaped.
        slot: Option<GroupSlot>,
        terminal: Option<Terminal>,
        /// Set once the group is empty, because its ID may then be reused.
        gone: bool,
    }

    impl Group {
        pub(super) const fn has_terminal(&self) -> bool {
            return self.terminal.is_some();
        }

        /// Waits, without reaping, for a registered child to exit and deregisters it.
        pub(super) fn retire_after_exit(&mut self) {
            if self.slot.is_some() {
                // A failure other than an interruption means the child is already gone.
                while has_exited(self.id, 0).is_err_and(|err| {
                    return err.kind() == io::ErrorKind::Interrupted;
                }) {}
                self.slot = None;
            }
        }

        /// Deregisters a child that has exited, before it is reaped. Returns `true`
        /// while a registered child runs, which must then not be reaped.
        pub(super) fn keeps_running(&mut self) -> bool {
            if self.slot.is_none() {
                return false;
            }
            if matches!(has_exited(self.id, libc::WNOHANG), Ok(false)) {
                return true;
            }
            self.slot = None;
            return false;
        }

        pub(super) fn take_back_terminal(&mut self) {
            if let Some(terminal) = self.terminal.as_mut() {
                terminal.take_back();
            }
        }

        pub(super) fn follow_stop(&mut self) {
            let Some(terminal) = self.terminal.as_mut() else {
                return;
            };
            if !is_stopped(self.id) {
                return;
            }

            terminal.take_back();

            // SAFETY: signals the caller's own process group, as the terminal would.
            let _ = unsafe { libc::kill(0, libc::SIGTSTP) };

            // Execution continues here after `SIGCONT`, or at once when the parent's
            // group is orphaned and the stop is discarded.
            if terminal.parent_is_foreground() {
                terminal.lent = true;
                set_foreground(terminal.tty.as_raw_fd(), self.id);
            }

            // A failure means the group has ended, which the next wait reports.
            drop(signal_group(self.id, libc::SIGCONT));
        }

        pub(super) fn end(&mut self, child: &mut Child, grace: Duration) -> io::Result<()> {
            if self.gone {
                return Ok(());
            }

            signal_group(self.id, libc::SIGTERM)?;
            // A stopped process acts on `SIGTERM` only once it continues.
            signal_group(self.id, libc::SIGCONT)?;
            // The group has what a signal to the parent would send, and waiting for it
            // reaps the child.
            self.slot = None;

            if !wait_until_empty(self.id, child, grace)? {
                signal_group(self.id, libc::SIGKILL)?;

                // Reaches a child that has left the group.
                if child.try_wait()?.is_none() {
                    child.kill()?;
                    child.wait()?;
                }
                wait_until_empty(self.id, child, KILL_WAIT)?;
            }

            self.gone = true;
            self.take_back_terminal();
            return Ok(());
        }
    }

    fn wait_until_empty(
        group: libc::pid_t,
        child: &mut Child,
        limit: Duration,
    ) -> io::Result<bool> {
        let started = Instant::now();

        let mut pause = FIRST_POLL;
        loop {
            // The child counts as a member until it is reaped.
            if child.try_wait()?.is_some() && !has_members(group) {
                return Ok(true);
            }
            if started.elapsed() >= limit {
                return Ok(false);
            }
            back_off(&mut pause);
        }
    }

    fn has_members(group: libc::pid_t) -> bool {
        return match signal(group, 0) {
            Ok(()) => true,
            Err(err) => err.raw_os_error() == Some(libc::EPERM),
        };
    }

    fn signal(group: libc::pid_t, number: libc::c_int) -> io::Result<()> {
        // SAFETY: `killpg` takes plain integers. `group` is the ID of a child spawned
        // by this module, so it is positive and never addresses the caller's group.
        if unsafe { libc::killpg(group, number) } == 0 {
            return Ok(());
        }
        return Err(io::Error::last_os_error());
    }

    fn signal_group(group: libc::pid_t, number: libc::c_int) -> io::Result<()> {
        let Err(err) = signal(group, number) else {
            return Ok(());
        };
        return match err.raw_os_error() {
            Some(libc::ESRCH) => Ok(()),
            // Apple systems answer this for a group whose processes have all ended but
            // are not reaped yet.
            Some(libc::EPERM) if cfg!(target_vendor = "apple") => Ok(()),
            _ => Err(err),
        };
    }

    fn has_exited(child: libc::pid_t, options: libc::c_int) -> io::Result<bool> {
        let id = libc::id_t::try_from(child).map_err(io::Error::other)?;

        // SAFETY: `siginfo_t` is a plain C struct for which all zero bytes are valid.
        let mut info: libc::siginfo_t = unsafe { mem::zeroed() };
        // SAFETY: `info` is a valid `siginfo_t` for `waitid` to fill. `WNOWAIT` leaves
        // the child for `Child` to reap.
        let rc = unsafe {
            libc::waitid(
                libc::P_PID,
                id,
                &raw mut info,
                libc::WEXITED | libc::WNOWAIT | options,
            )
        };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        return Ok(info.si_signo == libc::SIGCHLD);
    }

    fn is_stopped(child: libc::pid_t) -> bool {
        let Ok(id) = libc::id_t::try_from(child) else {
            return false;
        };

        // SAFETY: `siginfo_t` is a plain C struct for which all zero bytes are valid.
        let mut info: libc::siginfo_t = unsafe { mem::zeroed() };
        // SAFETY: `info` is a valid `siginfo_t` for `waitid` to fill. `WSTOPPED`
        // without `WEXITED` leaves the exit status for `Child` to reap.
        let rc = unsafe {
            libc::waitid(
                libc::P_PID,
                id,
                &raw mut info,
                libc::WSTOPPED | libc::WNOHANG,
            )
        };
        return rc == 0 && info.si_signo == libc::SIGCHLD;
    }

    /// Makes `group` the foreground group of `tty`. Async-signal-safe.
    fn set_foreground(tty: RawFd, group: libc::pid_t) {
        // SAFETY: the signal sets are initialized by `sigemptyset` before use and all
        // pointers refer to live locals. `tcsetpgrp` takes plain integers and fails
        // harmlessly on a bad descriptor. Blocking `SIGTTOU` lets a background
        // process change the foreground group without being stopped.
        unsafe {
            let mut blocked: libc::sigset_t = mem::zeroed();
            let mut previous: libc::sigset_t = mem::zeroed();
            let _ = libc::sigemptyset(&raw mut blocked);
            let _ = libc::sigaddset(&raw mut blocked, libc::SIGTTOU);
            let masked =
                libc::pthread_sigmask(libc::SIG_BLOCK, &raw const blocked, &raw mut previous) == 0;
            let _ = libc::tcsetpgrp(tty, group);

            if masked {
                let _ =
                    libc::pthread_sigmask(libc::SIG_SETMASK, &raw const previous, ptr::null_mut());
            }
        }
    }
}
