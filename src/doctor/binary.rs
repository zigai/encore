use std::env;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

use super::checks::is_executable_file;
use super::report::Fix;
use super::runner::Outcome;
use crate::process::{ProcessGroup, ProcessOptions};
use crate::run::Shutdown;
#[cfg(unix)]
use crate::run::Signal;

const OUTPUT_KEPT: usize = 4096;
const GRACE: Duration = Duration::from_millis(100);
const POLL: Duration = Duration::from_millis(5);
// Only a descendant that left the process group can hold a pipe open this long.
const DRAIN_WAIT: Duration = Duration::from_millis(200);

/// Checks that the program `name` is on `PATH` and, unless `version_args` is empty,
/// that running it with them succeeds within `timeout`. The first line it prints
/// becomes the message.
///
/// The program runs in its own process group, which is ended when it exits or the
/// time is up.
pub fn check_binary(name: &str, version_args: &[&str], timeout: Duration) -> Outcome {
    let Some(path) = find(name) else {
        return Outcome::fail(format!("{name} not found on PATH")).fix(Fix::manual(format!(
            "Install {name} and ensure it is on PATH"
        )));
    };
    let shown = path.display();

    if version_args.is_empty() {
        return Outcome::ok(shown.to_string());
    }

    let verify = Fix::manual(format!("Verify that {name} runs from {shown}"));
    let (status, line) = match probe(&path, version_args, timeout) {
        Ok(result) => result,
        Err(error) => {
            return Outcome::fail(format!("cannot run {name} at {shown}: {error}")).fix(verify);
        }
    };

    let outcome = match status {
        Some(status) if status.success() => {
            if line.is_empty() {
                return Outcome::ok(shown.to_string());
            }
            return Outcome::ok(format!("{line} at {shown}"));
        }
        Some(status) => Outcome::warn(format!("{name} at {shown} failed with {status}")),
        None => Outcome::warn(format!(
            "{name} at {shown} did not answer within {timeout:?}"
        )),
    };

    if line.is_empty() {
        return outcome.fix(verify);
    }
    return outcome.detail(line).fix(verify);
}

fn find(name: &str) -> Option<PathBuf> {
    if name.contains('/') {
        let path = PathBuf::from(name);
        return is_executable_file(&path).then_some(path);
    }

    let path = env::var_os("PATH")?;
    return env::split_paths(&path)
        .filter(|dir| return !dir.as_os_str().is_empty())
        .map(|dir| return dir.join(name))
        .find(|candidate| return is_executable_file(candidate));
}

// The status is `None` when the time ran out.
fn probe(
    path: &Path,
    args: &[&str],
    timeout: Duration,
) -> io::Result<(Option<ExitStatus>, String)> {
    let mut command = Command::new(path);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    // Held while the child runs, so that a signal cannot end this process first and
    // leave the child behind.
    let shutdown = Shutdown::new();
    let mut group = ProcessGroup::spawn_with(command, ProcessOptions::new().grace(GRACE))?;
    let stdout = group.take_stdout().map(first_line);
    let stderr = group.take_stderr().map(first_line);

    let started = Instant::now();
    let status = loop {
        if let Some(status) = group.try_wait()? {
            break Some(status);
        }
        if started.elapsed() >= timeout || shutdown.is_cancelled() {
            break None;
        }
        thread::sleep(POLL);
    };
    // Also ends what an exited child left in its group.
    group.terminate()?;

    #[cfg(unix)]
    if let Some(signal) = shutdown.signal() {
        drop(shutdown);

        raise(signal);
    }

    let mut line = String::new();

    for output in [stdout, stderr].into_iter().flatten() {
        let text = output.recv_timeout(DRAIN_WAIT).unwrap_or_default();

        if line.is_empty() {
            line = text;
        }
    }

    return Ok((status, line));
}

#[cfg(unix)]
fn raise(signal: Signal) {
    let number = match signal {
        Signal::Interrupt => libc::SIGINT,
        Signal::Terminate => libc::SIGTERM,
    };
    // SAFETY: `raise` takes a valid signal number and touches no memory of ours.
    let _ = unsafe { libc::raise(number) };
}

// Reads to the end so the child is never blocked, but keeps only the beginning.
fn first_line(mut source: impl Read + Send + 'static) -> Receiver<String> {
    let (sender, line) = mpsc::channel();
    thread::spawn(move || {
        let mut kept = Vec::new();
        let mut buffer = [0_u8; 1024];

        while let Ok(count @ 1..) = source.read(&mut buffer) {
            let room = OUTPUT_KEPT.saturating_sub(kept.len());
            kept.extend(buffer.iter().take(count.min(room)));
        }

        let text = String::from_utf8_lossy(&kept);
        let first = text
            .lines()
            .map(str::trim)
            .find(|line| return !line.is_empty())
            .unwrap_or_default();
        // The receiver is gone only when the wait for it already ended.
        drop(sender.send(first.to_owned()));
    });
    return line;
}
