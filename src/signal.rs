//! Signal handlers: end by signal with the terminal restored, graceful shutdown, and
//! broken pipes. Everything a handler reaches is async-signal-safe.

#[cfg(not(unix))]
use std::thread;
use std::time::Duration;
#[cfg(unix)]
use std::time::Instant;

#[cfg(unix)]
use self::unix::{arm, disarm, wait_for_signal};
#[cfg(unix)]
pub(crate) use self::unix::{
    install_pipe, install_terminating, pipe_policy, received, reset_received, set_pipe_policy,
};

/// What happens when a write to standard output finds that its reader is gone.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum BrokenPipePolicy {
    /// End by `SIGPIPE`, which a shell reports as exit code `141`.
    #[default]
    Terminate,
    /// Exit with code `0`.
    ExitZero,
    /// Keep running; the write returns a `BrokenPipe` error.
    Ignore,
}

/// A signal that asked for a graceful shutdown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signal {
    /// `SIGINT`, usually Ctrl-C.
    Interrupt,
    /// `SIGTERM`.
    Terminate,
}

/// Token for graceful shutdown, returned by [`Context::shutdown`](crate::run::Context::shutdown).
///
/// While a token or one of its clones is alive, the first `SIGINT` or `SIGTERM` only
/// cancels it and a second one ends the process. Dropping the last one brings back
/// ending on the first signal. On Windows it is never cancelled.
#[derive(Debug)]
pub struct Shutdown(());

impl Shutdown {
    pub(crate) fn new() -> Self {
        #[cfg(unix)]
        arm();
        return Self(());
    }

    /// Returns the signal that arrived first, if any.
    #[must_use]
    pub fn signal(&self) -> Option<Signal> {
        #[cfg(unix)]
        return received();
        #[cfg(not(unix))]
        return None;
    }

    /// Returns `true` once a shutdown signal arrived.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        return self.signal().is_some();
    }

    /// Blocks until a shutdown signal arrives.
    pub fn wait(&self) {
        #[cfg(unix)]
        wait_for_signal(None);
        #[cfg(not(unix))]
        loop {
            thread::park();
        }
    }

    /// Blocks until a shutdown signal arrives or `timeout` passes, and returns `true`
    /// for a signal.
    #[must_use]
    pub fn wait_timeout(&self, timeout: Duration) -> bool {
        #[cfg(unix)]
        wait_for_signal(Instant::now().checked_add(timeout));
        #[cfg(not(unix))]
        thread::sleep(timeout);
        return self.is_cancelled();
    }
}

impl Clone for Shutdown {
    fn clone(&self) -> Self {
        return Self::new();
    }
}

#[cfg(unix)]
impl Drop for Shutdown {
    fn drop(&mut self) {
        disarm();
    }
}

#[cfg(unix)]
mod unix {
    use std::mem;
    use std::os::fd::IntoRawFd;
    use std::os::unix::net::UnixStream;
    use std::ptr;
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU8, AtomicUsize, Ordering};
    use std::thread;
    use std::time::{Duration, Instant};

    use libc::c_int;
    use signal_hook::low_level;

    use super::{BrokenPipePolicy, Signal};
    use crate::term;

    // The low byte holds the first shutdown signal and the rest counts live tokens, so
    // that a handler decides and records in one atomic step.
    static STATE: AtomicUsize = AtomicUsize::new(0);
    const SIGNAL_MASK: usize = 0xff;
    const TOKEN: usize = 0x100;

    static WAKE_READ: AtomicI32 = AtomicI32::new(-1);
    static WAKE_WRITE: AtomicI32 = AtomicI32::new(-1);
    static PIPE_POLICY: AtomicU8 = AtomicU8::new(0);

    pub(crate) fn install_terminating() {
        for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            // A signal the parent ignores stays ignored, and a handler that is already
            // there owns the signal.
            if disposition(signal) == Some(libc::SIG_DFL) {
                install(signal, terminate_address());
            }
        }
    }

    pub(crate) fn install_pipe(policy: BrokenPipePolicy) {
        set_pipe_policy(policy);

        // The Rust runtime ignores SIGPIPE before `main`, so `SIG_IGN` says nothing
        // about the parent here.
        let current = disposition(libc::SIGPIPE);
        if current == Some(libc::SIG_DFL) || current == Some(libc::SIG_IGN) {
            install(libc::SIGPIPE, pipe_address());
        }
    }

    pub(crate) fn set_pipe_policy(policy: BrokenPipePolicy) {
        let value = match policy {
            BrokenPipePolicy::Terminate => 0,
            BrokenPipePolicy::ExitZero => 1,
            BrokenPipePolicy::Ignore => 2,
        };
        PIPE_POLICY.store(value, Ordering::SeqCst);
    }

    pub(crate) fn pipe_policy() -> BrokenPipePolicy {
        return match PIPE_POLICY.load(Ordering::SeqCst) {
            0 => BrokenPipePolicy::Terminate,
            1 => BrokenPipePolicy::ExitZero,
            _ => BrokenPipePolicy::Ignore,
        };
    }

    pub(crate) fn received() -> Option<Signal> {
        let signal = STATE.load(Ordering::SeqCst) & SIGNAL_MASK;
        return match c_int::try_from(signal) {
            Ok(libc::SIGINT) => Some(Signal::Interrupt),
            Ok(libc::SIGTERM) => Some(Signal::Terminate),
            _ => None,
        };
    }

    pub(crate) fn reset_received() {
        STATE.fetch_and(!SIGNAL_MASK, Ordering::SeqCst);

        let fd = WAKE_READ.load(Ordering::SeqCst);
        if fd < 0 {
            return;
        }
        let mut buffer = [0_u8; 16];
        // SAFETY: `fd` is the non-blocking read end that is never closed, and `buffer`
        // is writable for the length passed.
        while unsafe { libc::read(fd, buffer.as_mut_ptr().cast(), buffer.len()) } > 0 {}
    }

    pub(super) fn arm() {
        create_wake_pipe();

        observe_foreign_handlers();

        STATE.fetch_add(TOKEN, Ordering::SeqCst);
    }

    pub(super) fn disarm() {
        STATE.fetch_sub(TOKEN, Ordering::SeqCst);
    }

    pub(super) fn wait_for_signal(deadline: Option<Instant>) {
        while received().is_none() {
            let timeout_ms = match deadline {
                None => -1,
                Some(deadline) => {
                    let left = deadline.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        return;
                    }
                    c_int::try_from(left.as_micros().div_ceil(1000)).unwrap_or(c_int::MAX)
                }
            };

            let fd = WAKE_READ.load(Ordering::SeqCst);
            if fd < 0 {
                // No pipe could be created, so look again shortly.
                thread::sleep(Duration::from_millis(20));
                continue;
            }
            let mut poll = libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: `poll` points to one initialized `pollfd`. The byte is never read
            // during a run, so every waiter sees it.
            let _ = unsafe { libc::poll(&raw mut poll, 1, timeout_ms) };
        }
    }

    fn create_wake_pipe() {
        static PIPE: OnceLock<()> = OnceLock::new();
        PIPE.get_or_init(|| {
            let Ok((read, write)) = UnixStream::pair() else {
                return;
            };
            if read.set_nonblocking(true).is_err() || write.set_nonblocking(true).is_err() {
                return;
            }
            // Both ends live as long as the process, because a handler may use them.
            WAKE_READ.store(read.into_raw_fd(), Ordering::SeqCst);

            WAKE_WRITE.store(write.into_raw_fd(), Ordering::SeqCst);
        });
    }

    // Another library installed its handler before ours could be, so listen next to it.
    fn observe_foreign_handlers() {
        static INTERRUPT: AtomicBool = AtomicBool::new(false);
        static TERMINATE: AtomicBool = AtomicBool::new(false);

        for (signal, registered) in [(libc::SIGINT, &INTERRUPT), (libc::SIGTERM, &TERMINATE)] {
            let foreign = disposition(signal).is_some_and(|current| {
                return current != libc::SIG_DFL
                    && current != libc::SIG_IGN
                    && current != terminate_address();
            });
            if !foreign || registered.swap(true, Ordering::SeqCst) {
                continue;
            }
            // SAFETY: `record` only uses atomics and `write`, and cannot panic.
            let result = unsafe {
                low_level::register(signal, move || {
                    let _ = record(signal);
                })
            };
            if result.is_err() {
                registered.store(false, Ordering::SeqCst);
            }
        }
    }

    // Cancels the live tokens if this is the first shutdown signal they see.
    fn record(signal: c_int) -> bool {
        let Ok(number) = usize::try_from(signal) else {
            return false;
        };

        let mut state = STATE.load(Ordering::SeqCst);

        loop {
            if state < TOKEN || state & SIGNAL_MASK != 0 {
                return false;
            }
            match STATE.compare_exchange(state, state | number, Ordering::SeqCst, Ordering::SeqCst)
            {
                Ok(_) => break,
                Err(current) => state = current,
            }
        }

        let fd = WAKE_WRITE.load(Ordering::SeqCst);
        if fd >= 0 {
            // SAFETY: `write` is async-signal-safe, `fd` is never closed, and the buffer
            // holds the one byte passed.
            let _ = unsafe { libc::write(fd, [1_u8].as_ptr().cast(), 1) };
        }
        return true;
    }

    extern "C" fn on_terminate(signal: c_int) {
        let _errno = ErrnoGuard::new();

        if signal != libc::SIGHUP && record(signal) {
            return;
        }
        // Someone who installed a handler over this one and chains to it, such as
        // signal-hook or tokio, decides what the signal does.
        if disposition(signal) == Some(terminate_address()) {
            end_by(signal);
        }
    }

    extern "C" fn on_pipe(signal: c_int) {
        let _errno = ErrnoGuard::new();

        let policy = pipe_policy();

        if policy == BrokenPipePolicy::Ignore
            || disposition(signal) != Some(pipe_address())
            || !stdout_is_broken()
        {
            // The write that raised the signal fails with `EPIPE`.
            return;
        }
        if policy == BrokenPipePolicy::ExitZero {
            term::restore_terminal(true);
            // SAFETY: `_exit` is async-signal-safe and takes any status.
            unsafe { libc::_exit(0) };
        }

        end_by(signal);
    }

    fn stdout_is_broken() -> bool {
        let mut poll = libc::pollfd {
            fd: libc::STDOUT_FILENO,
            events: libc::POLLOUT,
            revents: 0,
        };
        // SAFETY: `poll` is async-signal-safe and `poll` points to one initialized
        // `pollfd`; the zero timeout returns at once.
        let ready = unsafe { libc::poll(&raw mut poll, 1, 0) };
        return ready > 0 && poll.revents & (libc::POLLERR | libc::POLLHUP) != 0;
    }

    fn end_by(signal: c_int) {
        term::restore_terminal(true);

        // SAFETY: `sigaction`, `sigemptyset`, `sigaddset`, `sigprocmask`, `raise` and
        // `_exit` are async-signal-safe, and every pointer refers to an initialized
        // local. A zeroed `sigaction` with `SIG_DFL` is a valid default action.
        unsafe {
            let mut action: libc::sigaction = mem::zeroed();
            action.sa_sigaction = libc::SIG_DFL;
            let _ = libc::sigaction(signal, &raw const action, ptr::null_mut());

            let mut set: libc::sigset_t = mem::zeroed();
            let _ = libc::sigemptyset(&raw mut set);
            let _ = libc::sigaddset(&raw mut set, signal);
            let _ = libc::sigprocmask(libc::SIG_UNBLOCK, &raw const set, ptr::null_mut());
            let _ = libc::raise(signal);
            // Reached by PID 1 of a container, which ignores default actions.
            libc::_exit(128 + signal);
        }
    }

    fn terminate_address() -> libc::sighandler_t {
        let handler: extern "C" fn(c_int) = on_terminate;
        return handler as *const () as libc::sighandler_t;
    }

    fn pipe_address() -> libc::sighandler_t {
        let handler: extern "C" fn(c_int) = on_pipe;
        return handler as *const () as libc::sighandler_t;
    }

    fn disposition(signal: c_int) -> Option<libc::sighandler_t> {
        // SAFETY: A zeroed `sigaction` is a valid output buffer, and a null new action
        // only reads the current one. `sigaction` is async-signal-safe.
        unsafe {
            let mut current: libc::sigaction = mem::zeroed();

            if libc::sigaction(signal, ptr::null(), &raw mut current) != 0 {
                return None;
            }
            return Some(current.sa_sigaction);
        }
    }

    fn install(signal: c_int, handler: libc::sighandler_t) {
        // SAFETY: `handler` is the address of an `extern "C" fn(c_int)` in this module,
        // which matches a `sigaction` without `SA_SIGINFO`, and only does
        // async-signal-safe work. The structure is zeroed before its fields are set.
        unsafe {
            let mut action: libc::sigaction = mem::zeroed();
            action.sa_sigaction = handler;
            action.sa_flags = libc::SA_RESTART;
            let _ = libc::sigemptyset(&raw mut action.sa_mask);

            // A second signal waits for the first handler on this thread, and restoring
            // the terminal cannot stop the process with `SIGTTOU`.
            for blocked in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP, libc::SIGTTOU] {
                let _ = libc::sigaddset(&raw mut action.sa_mask, blocked);
            }
            let _ = libc::sigaction(signal, &raw const action, ptr::null_mut());
        }
    }

    struct ErrnoGuard(c_int);

    impl ErrnoGuard {
        fn new() -> Self {
            // SAFETY: The location is this thread's `errno`, valid while it runs.
            return Self(unsafe { *errno_location() });
        }
    }

    impl Drop for ErrnoGuard {
        fn drop(&mut self) {
            // SAFETY: The location is this thread's `errno`, valid while it runs.
            unsafe { *errno_location() = self.0 };
        }
    }

    #[cfg(any(target_os = "linux", target_os = "emscripten", target_os = "hurd"))]
    unsafe fn errno_location() -> *mut c_int {
        // SAFETY: Takes no arguments and is async-signal-safe.
        return unsafe { libc::__errno_location() };
    }

    #[cfg(any(target_os = "android", target_os = "netbsd", target_os = "openbsd"))]
    unsafe fn errno_location() -> *mut c_int {
        // SAFETY: Takes no arguments and is async-signal-safe.
        return unsafe { libc::__errno() };
    }

    #[cfg(any(target_vendor = "apple", target_os = "freebsd"))]
    unsafe fn errno_location() -> *mut c_int {
        // SAFETY: Takes no arguments and is async-signal-safe.
        return unsafe { libc::__error() };
    }

    #[cfg(any(target_os = "illumos", target_os = "solaris"))]
    unsafe fn errno_location() -> *mut c_int {
        // SAFETY: Takes no arguments and is async-signal-safe.
        return unsafe { libc::___errno() };
    }
}
