//! Commands that leave child process groups for the runner to end.

use std::io::{self, BufRead, Write};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{self, Command};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use clap::ValueEnum;
use encore_cli::process::{ProcessGroup, ProcessOptions};
use encore_cli::run::{BrokenPipePolicy, Context};
use signal_hook::flag;

const LINGER: Duration = Duration::from_secs(30);

#[derive(Debug, clap::Args)]
pub(super) struct ChildrenArgs {
    #[arg(long, value_enum)]
    then: Then,
    #[arg(long = "script", help = "Start a group that runs this")]
    scripts: Vec<String>,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum Then {
    /// Wait for a signal.
    Block,
    /// Call `process::exit` after a line of input.
    Exit,
    /// Write to standard output after a line of input.
    Write,
    /// Like `write`, with the policy that exits with code 0.
    WriteExitZero,
    /// Wait for the first group, then block.
    Finish,
    /// Wait for the first group with a timeout, then block.
    FinishTimed,
    /// Block with a shutdown token.
    Token,
    /// Handle `SIGTERM` through signal-hook, installed before the first group.
    ForeignFirst,
    /// Handle `SIGTERM` through signal-hook, installed after the first group.
    ForeignLast,
    /// Get `SIGTERM` while the main thread spawns a group.
    Spawning,
    /// Get `SIGTERM` while another thread spawns a group.
    SpawningOnThread,
}

pub(super) fn run(ctx: &Context, args: &ChildrenArgs) -> io::Result<()> {
    let flag = Arc::new(AtomicBool::new(false));
    if matches!(args.then, Then::ForeignFirst) {
        flag::register(libc::SIGTERM, Arc::clone(&flag))?;
    }
    let token = matches!(args.then, Then::Token).then(|| return ctx.shutdown());

    let mut groups = Vec::new();

    for script in &args.scripts {
        let mut command = Command::new("sh");
        command.args(["-c", script]);
        groups.push(ProcessGroup::spawn(command)?);
    }

    match args.then {
        Then::Block => say("ready")?,
        Then::Exit => {
            wait_for_input()?;

            #[expect(clippy::exit, reason = "exiting without destructors is under test")]
            process::exit(3);
        }
        Then::Write | Then::WriteExitZero => {
            if matches!(args.then, Then::WriteExitZero) {
                ctx.set_broken_pipe(BrokenPipePolicy::ExitZero);
            }

            wait_for_input()?;

            say("written")?;
        }
        Then::Finish => {
            if let Some(group) = groups.first_mut() {
                group.wait()?;
            }
            say("ready")?;
        }
        Then::FinishTimed => {
            if let Some(group) = groups.first_mut() {
                group.wait_or_terminate(LINGER)?;
            }
            say("ready")?;
        }
        Then::Token => {
            say("ready")?;

            if let Some(token) = &token {
                token.wait();
            }

            say("cancelled")?;
        }
        Then::ForeignFirst | Then::ForeignLast => {
            if matches!(args.then, Then::ForeignLast) {
                flag::register(libc::SIGTERM, Arc::clone(&flag))?;
            }
            say("ready")?;

            let started = Instant::now();
            while !flag.load(Ordering::SeqCst) && started.elapsed() < LINGER {
                thread::sleep(Duration::from_millis(5));
            }

            say("handled")?;
        }
        Then::Spawning => groups.push(spawn_signalled()?),
        Then::SpawningOnThread => {
            let spawned = thread::spawn(spawn_signalled).join();
            groups.push(spawned.map_err(|_panic| return io::Error::other("spawn panicked"))??);
        }
    }

    thread::sleep(LINGER);
    return Ok(());
}

// The child reports its ID and signals this process before `spawn` can return.
fn spawn_signalled() -> io::Result<ProcessGroup> {
    let mut command = Command::new("sleep");
    command.arg("30").current_dir(Path::new("."));
    // SAFETY: The closure runs between fork and exec and calls only `getpid`,
    // `getppid`, `write`, `kill` and `nanosleep`, formatting into a buffer on the stack.
    unsafe {
        command.pre_exec(|| {
            let mut buffer = [0_u8; 32];
            let mut rest = &mut buffer[..];
            writeln!(rest, "pid {}", libc::getpid())?;
            let length = 32 - rest.len();
            let _ = libc::write(libc::STDOUT_FILENO, buffer.as_ptr().cast(), length);
            let _ = libc::kill(libc::getppid(), libc::SIGTERM);

            thread::sleep(Duration::from_millis(100));
            return Ok(());
        });
    }

    return ProcessGroup::spawn_with(command, ProcessOptions::new());
}

fn say(line: &str) -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    writeln!(stdout, "{line}")?;
    return stdout.flush();
}

fn wait_for_input() -> io::Result<()> {
    io::stdin().lock().read_line(&mut String::new())?;
    return Ok(());
}
