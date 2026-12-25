//! Signal handlers: end by signal with the terminal restored, graceful shutdown, and
//! broken pipes. Everything a handler reaches is async-signal-safe.

#[cfg(unix)]
use std::ffi::c_char;
use std::path::Path;
#[cfg(unix)]
use std::ptr;
#[cfg(unix)]
use std::sync::atomic::{AtomicPtr, Ordering};
#[cfg(not(unix))]
use std::thread;
use std::time::Duration;
#[cfg(unix)]
use std::time::Instant;

#[cfg(unix)]
pub(crate) use self::unix::{
    GroupSlot, Spawning, end_leftovers, install_pipe, install_terminating, pipe_policy, received,
    reset_received, set_pipe_policy,
};
#[cfg(unix)]
use self::unix::{arm, disarm, wait_for_signal};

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

/// Removes a file when a signal or `process::exit` ends the program while this lives.
///
/// Does nothing on non-Unix targets, or when more files are registered than there are
/// slots for.
pub(crate) struct UnlinkOnExit {
    #[cfg(unix)]
    slot: Option<&'static AtomicPtr<c_char>>,
}

impl UnlinkOnExit {
    /// `path` may be registered before the file exists, but must be absolute or stay
    /// valid from the current directory.
    pub(crate) fn new(path: &Path) -> Self {
        #[cfg(unix)]
        return Self {
            slot: unix::register_file(path),
        };
        #[cfg(not(unix))]
        {
            let _ = path;
            return Self {};
        }
    }
}

#[cfg(unix)]
impl Drop for UnlinkOnExit {
    fn drop(&mut self) {
        if let Some(slot) = self.slot {
            // The path is not freed, because a handler may still be reading it.
            slot.store(ptr::null_mut(), Ordering::SeqCst);
        }
    }
}

#[cfg(unix)]
mod unix {
    use std::ffi::{CString, c_char};
    use std::mem;
    use std::os::fd::IntoRawFd;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::net::UnixStream;
    use std::os::unix::process::CommandExt;
    use std::path::Path;
    use std::process::Command;
    use std::ptr;
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicBool, AtomicI32, AtomicPtr, AtomicU8, AtomicUsize, Ordering};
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
    const TERMINATING: [c_int; 3] = [libc::SIGINT, libc::SIGTERM, libc::SIGHUP];

    // Group slots hold `FREE`, `SPAWNING` or a group ID; file paths are never freed.
    // `ENDING` is set before the slots are read and checked after each change, all
    // `SeqCst`, so no missed child starts and no ID the handler holds is reaped.
    static GROUPS: [AtomicI32; 64] = [const { AtomicI32::new(FREE) }; 64];
    static FILES: [AtomicPtr<c_char>; 8] = [const { AtomicPtr::new(ptr::null_mut()) }; 8];
    static ENDING: AtomicBool = AtomicBool::new(false);
    const FREE: libc::pid_t = 0;
    const SPAWNING: libc::pid_t = -1;
    // A spawn takes milliseconds. The limit only keeps a hung one, or one that waits for
    // a lock the interrupted thread holds, from keeping the program alive.
    const SPAWN_WAIT_MS: u32 = 500;

    pub(crate) fn install_terminating() {
        for signal in TERMINATING {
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

    /// A place in the list of process groups that end with the program.
    #[derive(Debug)]
    pub(crate) struct GroupSlot(&'static AtomicI32);

    impl GroupSlot {
        // Returns `None` when all slots are taken.
        fn reserve() -> Option<Self> {
            let slot = GROUPS.iter().find(|slot| {
                return slot
                    .compare_exchange(FREE, SPAWNING, Ordering::SeqCst, Ordering::SeqCst)
                    .is_ok();
            })?;
            let slot = Self(slot);

            if ENDING.load(Ordering::SeqCst) {
                // Dropping frees the slot and does not return.
                drop(slot);
                return None;
            }
            return Some(slot);
        }
    }

    /// Deregisters the group. Call it before the child is reaped, because this does not
    /// return once the program is ending, which keeps the group's ID from being reused
    /// while a handler may still signal it.
    impl Drop for GroupSlot {
        fn drop(&mut self) {
            self.0.store(FREE, Ordering::SeqCst);

            park_if_ending();
        }
    }

    // Signals wait while a value of this type lives on the thread.
    struct BlockedSignals(libc::sigset_t);

    impl BlockedSignals {
        fn block() -> Self {
            // SAFETY: Both sets are zeroed locals, `blocked` is initialized by
            // `sigemptyset` before use, and `pthread_sigmask` only fails for an invalid
            // `how`.
            unsafe {
                let mut blocked: libc::sigset_t = mem::zeroed();
                let mut previous: libc::sigset_t = mem::zeroed();
                let _ = libc::sigemptyset(&raw mut blocked);

                for signal in TERMINATING {
                    let _ = libc::sigaddset(&raw mut blocked, signal);
                }
                let _ =
                    libc::pthread_sigmask(libc::SIG_BLOCK, &raw const blocked, &raw mut previous);
                return Self(previous);
            }
        }
    }

    impl Drop for BlockedSignals {
        fn drop(&mut self) {
            set_mask(&self.0);
        }
    }

    /// A child process group on its way into the list of groups.
    ///
    /// A signal that ends the program meanwhile waits for [`Spawning::started`]: on this
    /// thread because it is blocked, and on others because the handler sees the
    /// reserved slot.
    pub(crate) struct Spawning {
        // Freed before the signals are unblocked when the spawn fails.
        slot: GroupSlot,
        blocked: BlockedSignals,
    }

    impl Spawning {
        /// Call right before spawning `command`, after every other `pre_exec`. Returns
        /// `None` when all slots are taken.
        pub(crate) fn begin(command: &mut Command) -> Option<Self> {
            let blocked = BlockedSignals::block();
            let slot = GroupSlot::reserve()?;
            let previous = blocked.0;

            // SAFETY: The closure runs between fork and exec. `unblock_in_child` only
            // calls `sigaction`, `sigemptyset` and `pthread_sigmask`, which are
            // async-signal-safe, on locals and a copied `sigset_t`, without allocating
            // or locking.
            unsafe {
                command.pre_exec(move || {
                    unblock_in_child(&previous);
                    return Ok(());
                });
            }

            return Some(Self { slot, blocked });
        }

        /// Registers the spawned child's group and unblocks the signals.
        pub(crate) fn started(self, group: libc::pid_t) -> GroupSlot {
            let Self { slot, blocked } = self;
            slot.0.store(group, Ordering::SeqCst);

            drop(blocked);
            return slot;
        }
    }

    // Does what `exec` would do to caught signals, so that one sent since the fork ends
    // the child instead of running a handler in it.
    fn unblock_in_child(previous: &libc::sigset_t) {
        for signal in TERMINATING {
            let caught = disposition(signal).is_some_and(|current| {
                return current != libc::SIG_DFL && current != libc::SIG_IGN;
            });
            if caught {
                set_default(signal);
            }
        }

        set_mask(previous);
    }

    fn set_mask(mask: &libc::sigset_t) {
        // SAFETY: `mask` is an initialized set, and a null old set is allowed.
        // `pthread_sigmask` is async-signal-safe.
        let _ = unsafe { libc::pthread_sigmask(libc::SIG_SETMASK, mask, ptr::null_mut()) };
    }

    fn set_default(signal: c_int) {
        // SAFETY: A zeroed `sigaction` with `SIG_DFL` is a valid default action, and
        // `sigaction` is async-signal-safe.
        unsafe {
            let mut action: libc::sigaction = mem::zeroed();
            action.sa_sigaction = libc::SIG_DFL;
            let _ = libc::sigaction(signal, &raw const action, ptr::null_mut());
        }
    }

    pub(super) fn register_file(path: &Path) -> Option<&'static AtomicPtr<c_char>> {
        term::install_restore_hooks();

        let path = CString::new(path.as_os_str().as_bytes()).ok()?.into_raw();
        let slot = FILES.iter().find(|slot| {
            return slot
                .compare_exchange(ptr::null_mut(), path, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok();
        });
        if slot.is_none() {
            // SAFETY: `path` came from `into_raw` above and no slot took it, so this is
            // the only pointer to it.
            drop(unsafe { CString::from_raw(path) });
        }

        park_if_ending();

        return slot;
    }

    // The thread that ends the program never waits for this one.
    fn park_if_ending() {
        while ENDING.load(Ordering::SeqCst) {
            thread::park();
        }
    }

    /// Sends `SIGTERM` to every registered process group and removes every registered
    /// file. Call it only when the program is certain to end.
    ///
    /// Async-signal-safe: it only uses atomics, `poll`, `kill` and `unlink`.
    pub(crate) fn end_leftovers() {
        ENDING.store(true, Ordering::SeqCst);

        let mut waited_ms = 0;
        for slot in &GROUPS {
            let mut group = slot.load(Ordering::SeqCst);

            while group == SPAWNING && waited_ms < SPAWN_WAIT_MS {
                // SAFETY: No descriptors are passed, so the null pointer is not read.
                let _ = unsafe { libc::poll(ptr::null_mut(), 0, 1) };
                waited_ms += 1;
                group = slot.load(Ordering::SeqCst);
            }
            // Never 0 or -1 when negated, which would address far more than a child.
            if group > 1 {
                // SAFETY: `kill` takes plain integers. The ID is that of a child group
                // that was not reaped when registered, and `ENDING` keeps it unreaped.
                unsafe {
                    let _ = libc::kill(-group, libc::SIGTERM);
                    // A stopped process acts on `SIGTERM` only once it continues.
                    let _ = libc::kill(-group, libc::SIGCONT);
                }
            }
        }

        for slot in &FILES {
            let path = slot.load(Ordering::SeqCst);
            if !path.is_null() {
                // SAFETY: A non-null slot points to a NUL-terminated string that is
                // never freed or written again.
                let _ = unsafe { libc::unlink(path) };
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
            end_leftovers();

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
        end_leftovers();

        term::restore_terminal(true);

        set_default(signal);

        // SAFETY: `sigemptyset`, `sigaddset`, `sigprocmask`, `raise` and `_exit` are
        // async-signal-safe, and every pointer refers to an initialized local.
        unsafe {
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
