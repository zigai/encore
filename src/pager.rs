//! Job-control-safe terminal paging that respects TTY state, screen height, and `$PAGER`.

use std::env;
use std::io::{self, IsTerminal, Write};
use std::mem;
use std::process::{Command, Stdio};

use crate::cli::{is_broken_pipe, write_broken_pipe_safe};
use crate::term;

/// Options controlling [`page_if_needed`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PagerOptions {
    /// When `true`, bypasses paging and writes directly to standard output.
    pub disabled: bool,
    /// Optional explicit pager command overriding `$PAGER`.
    pub pager: Option<String>,
}

impl PagerOptions {
    /// Creates default paging options.
    #[must_use]
    pub fn new() -> Self {
        return Self::default();
    }

    /// Disables paging when `disabled` is `true`.
    #[must_use]
    pub const fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        return self;
    }

    /// Overrides the `$PAGER` environment variable with an explicit command string.
    #[must_use]
    pub fn pager(mut self, command: impl Into<String>) -> Self {
        self.pager = Some(command.into());
        return self;
    }
}

/// Parsed pager executable and argument vector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PagerCommand {
    /// Executable name or path.
    pub program: String,
    /// Argument list passed to the executable.
    pub args: Vec<String>,
}

/// Resolves the pager command from `$PAGER`.
///
/// Honors a non-empty `$PAGER` string as-is without appending `less`-specific flags.
/// Falls back to `less -FIRX` only when `pager_env` is `None` or blank.
#[must_use]
pub fn resolve_pager_command(pager_env: Option<&str>) -> PagerCommand {
    if let Some(command) = pager_env.and_then(parse_command) {
        return command;
    }

    return PagerCommand {
        program: "less".to_owned(),
        args: vec!["-FIRX".to_owned()],
    };
}

pub(crate) fn parse_command(raw: &str) -> Option<PagerCommand> {
    let tokens = split_command(raw);
    let (program, rest) = tokens.split_first()?;
    if program.is_empty() {
        return None;
    }
    return Some(PagerCommand {
        program: program.clone(),
        args: rest.to_vec(),
    });
}

/// Returns `true` when `content` should be routed through a pager.
#[must_use]
pub fn should_page(
    content: &str,
    is_tty: bool,
    terminal_height: Option<u16>,
    disabled: bool,
) -> bool {
    if disabled || !is_tty || content.is_empty() {
        return false;
    }

    let Some(height) = terminal_height else {
        return false;
    };
    if height == 0 {
        return false;
    }

    let line_count = content.lines().count();
    return line_count > usize::from(height);
}

/// Writes `content` to standard output, paging interactively only when stdout is a TTY
/// and the content exceeds the terminal height.
///
/// Honors `$PAGER` as-is (falling back to `less -FIRX` only when unset or empty), keeps
/// the pager in the terminal's foreground process group on Unix, and handles `EPIPE`
/// silently if the user quits the pager early.
///
/// # Errors
///
/// Returns an [`io::Error`] if writing directly to standard output fails with a
/// non-`BrokenPipe` error, or if spawning or waiting on the pager fails unexpectedly.
pub fn page_if_needed(content: &str, opts: PagerOptions) -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    let is_tty = stdout.is_terminal();
    let height = term::terminal_height();

    if !should_page(content, is_tty, height, opts.disabled) {
        let _ = write_broken_pipe_safe(&mut stdout, content.as_bytes())?;
        return Ok(());
    }

    drop(stdout);

    let env_pager = opts.pager.or_else(|| return env::var("PAGER").ok());
    let pager_cmd = resolve_pager_command(env_pager.as_deref());

    match run_pager(&pager_cmd, content) {
        Ok(()) => {
            return Ok(());
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            let mut fallback = io::stdout().lock();
            let _ = write_broken_pipe_safe(&mut fallback, content.as_bytes())?;
            return Ok(());
        }
        Err(err) => {
            return Err(err);
        }
    }
}

/// Spawns `pager_cmd`, feeds `content` into its stdin, and waits for it to exit.
///
/// Handles `BrokenPipe` silently when the pager exits before consuming all input.
///
/// # Errors
///
/// Returns an [`io::Error`] if the pager cannot be spawned, waited on, or written to
/// with a non-`BrokenPipe` error.
pub fn run_pager(pager_cmd: &PagerCommand, content: &str) -> io::Result<()> {
    let mut cmd = Command::new(&pager_cmd.program);
    cmd.args(&pager_cmd.args)
        .stdin(Stdio::piped())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());

    #[cfg(unix)]
    let fg_guard = unix_job_control::prepare_foreground(&mut cmd);

    let mut child = cmd.spawn()?;

    #[cfg(unix)]
    if let Some(guard) = &fg_guard {
        guard.hand_off_to_child(child.id());
    }

    if let Some(mut stdin) = child.stdin.take() {
        if let Err(err) = stdin.write_all(content.as_bytes()) {
            if !is_broken_pipe(&err) {
                // The write error is the one to report.
                drop(child.wait());
                return Err(err);
            }
        } else if let Err(err) = stdin.flush()
            && !is_broken_pipe(&err)
        {
            drop(child.wait());
            return Err(err);
        }
    }

    let _ = child.wait()?;

    #[cfg(unix)]
    drop(fg_guard);
    return Ok(());
}

fn split_command(input: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut double_escaped = false;
    let mut has_token = false;

    for ch in input.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
            has_token = true;
            continue;
        }

        if double_escaped {
            match ch {
                '"' | '\\' | '$' | '`' => current.push(ch),
                '\n' => {}
                _ => {
                    current.push('\\');
                    current.push(ch);
                }
            }

            double_escaped = false;
            continue;
        }

        if in_single {
            if ch == '\'' {
                in_single = false;
            } else {
                current.push(ch);
            }

            continue;
        }

        if in_double {
            match ch {
                '"' => {
                    in_double = false;
                }
                '\\' => {
                    double_escaped = true;
                }
                _ => {
                    current.push(ch);
                }
            }

            continue;
        }

        match ch {
            '\\' => {
                escaped = true;
                has_token = true;
            }
            '\'' => {
                in_single = true;
                has_token = true;
            }
            '"' => {
                in_double = true;
                has_token = true;
            }
            c if c.is_whitespace() => {
                if has_token {
                    tokens.push(mem::take(&mut current));
                    has_token = false;
                }
            }
            _ => {
                current.push(ch);
                has_token = true;
            }
        }
    }

    if escaped || double_escaped {
        current.push('\\');
    }

    if has_token {
        tokens.push(current);
    }

    return tokens;
}

#[cfg(unix)]
mod unix_job_control {
    use std::ffi::CString;
    use std::io;
    use std::mem;
    use std::os::unix::process::CommandExt;
    use std::process::Command;
    use std::ptr;

    pub(super) struct ForegroundGuard {
        tty_fd: libc::c_int,
        parent_pgrp: libc::pid_t,
    }

    impl ForegroundGuard {
        pub(super) fn hand_off_to_child(&self, child_pid: u32) {
            let Ok(pid) = libc::pid_t::try_from(child_pid) else {
                return;
            };
            // SAFETY: `setpgid` with a live child PID and `tcsetpgrp` with a valid tty fd
            // are standard POSIX job-control calls. Errors (such as `EACCES` after exec)
            // are intentionally ignored because the child's `pre_exec` performs the same setup.
            unsafe {
                let _ = libc::setpgid(pid, pid);
                set_foreground_masked(self.tty_fd, pid);
            }
        }
    }

    impl Drop for ForegroundGuard {
        fn drop(&mut self) {
            // SAFETY: `tty_fd` is owned by this guard and remains open until closed below.
            unsafe {
                set_foreground_masked(self.tty_fd, self.parent_pgrp);
                let _ = libc::close(self.tty_fd);
            }
        }
    }

    pub(super) fn prepare_foreground(cmd: &mut Command) -> Option<ForegroundGuard> {
        let path = CString::new("/dev/tty").ok()?;

        // SAFETY: `path` is a valid NUL-terminated C string; `O_CLOEXEC` ensures the fd
        // closes automatically across `exec`.
        let tty_fd = unsafe { libc::open(path.as_ptr(), libc::O_RDWR | libc::O_CLOEXEC) };
        if tty_fd < 0 {
            return None;
        }

        // SAFETY: `getpgrp` and `tcgetpgrp` take valid arguments with no memory aliasing.
        let (parent_pgrp, fg_pgrp) = unsafe { (libc::getpgrp(), libc::tcgetpgrp(tty_fd)) };

        if fg_pgrp < 0 || fg_pgrp != parent_pgrp {
            // SAFETY: `tty_fd` is a valid open descriptor not yet owned by a guard.
            unsafe {
                let _ = libc::close(tty_fd);
            }
            return None;
        }

        // SAFETY: The `pre_exec` closure runs only async-signal-safe POSIX functions
        // (`getpid`, `setpgid`, `sigemptyset`, `sigaddset`, `sigprocmask`, `tcsetpgrp`)
        // on the open `tty_fd` inherited before `O_CLOEXEC` closes it at `exec`.
        unsafe {
            cmd.pre_exec(move || {
                let pid = libc::getpid();
                let _ = libc::setpgid(0, 0);

                set_foreground_masked(tty_fd, pid);
                return Ok::<(), io::Error>(());
            });
        }

        return Some(ForegroundGuard {
            tty_fd,
            parent_pgrp,
        });
    }

    unsafe fn set_foreground_masked(tty_fd: libc::c_int, pgrp: libc::pid_t) {
        // SAFETY: Caller guarantees `tty_fd` is an open controlling terminal descriptor.
        // All libc calls below are async-signal-safe POSIX functions.
        unsafe {
            let mut set: libc::sigset_t = mem::zeroed();
            let mut old: libc::sigset_t = mem::zeroed();
            let _ = libc::sigemptyset(&raw mut set);
            let _ = libc::sigaddset(&raw mut set, libc::SIGTTOU);
            let masked = libc::sigprocmask(libc::SIG_BLOCK, &raw const set, &raw mut old) == 0;
            let _ = libc::tcsetpgrp(tty_fd, pgrp);

            if masked {
                let _ = libc::sigprocmask(libc::SIG_SETMASK, &raw const old, ptr::null_mut());
            }
        }
    }
}
