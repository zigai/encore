use std::env;
use std::error::Error;
use std::hint;
use std::io::{self, BufRead, Read, Write};
use std::mem;
use std::os::unix::net::UnixStream;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{self, ExitCode, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use clap::{ArgMatches, CommandFactory, FromArgMatches, Parser, Subcommand, ValueEnum};
use encore_cli::doctor::DoctorArgs;
use encore_cli::logs::Args as LogsArgs;
use encore_cli::pager::{self, PagerOptions};
use encore_cli::run::{App, BrokenPipePolicy, Context, Failure};
use encore_cli::term::{self, CursorGuard};
use encore_cli::version::VersionInfo;
use signal_hook::flag;

use crate::signals::{self, ChildrenArgs};
use crate::{completion, config, doctor, logs};

#[derive(Debug, Parser)]
#[command(name = "testbed", about = "Exercises the encore runner")]
struct Cli {
    #[arg(long, global = true, help = "Emit JSON output")]
    json: bool,

    #[command(subcommand)]
    command: Task,
}

#[derive(Debug, Subcommand)]
enum Task {
    #[command(about = "Change the terminal and then do something")]
    Guard {
        #[arg(long, value_enum, default_value_t = Then::Read)]
        then: Then,
    },
    #[command(about = "Wait for a graceful shutdown")]
    Wait {
        #[arg(long, help = "Keep running after the first signal")]
        linger: bool,
        #[arg(long, help = "Fail after the signal")]
        fail: bool,
        #[arg(long, help = "Drop the token before waiting")]
        drop_token: bool,
    },
    #[command(about = "Echo one line")]
    Echo,
    #[command(about = "Write lines until that fails")]
    Stream {
        #[arg(long, value_enum)]
        policy: Option<Policy>,
    },
    #[command(about = "Write to closed pipes that are not standard output")]
    Pipes,
    #[command(about = "Page more text than a screen holds")]
    Page,
    #[command(about = "Leave output in the buffer")]
    Fill,
    #[command(about = "Fail in a chosen way")]
    Fail(FailArgs),
    #[command(about = "Handle SIGINT through signal-hook")]
    Foreign {
        #[arg(long, help = "Also opt into graceful shutdown")]
        graceful: bool,
    },
    #[command(about = "Run this program in a background process group")]
    Background,
    #[command(about = "Leave child process groups running")]
    Children(ChildrenArgs),
    Doctor(DoctorArgs<true, true>),
    Logs(LogsArgs<logs::Testbed>),
    #[command(about = "Write as many log records as each input line says")]
    LogWrite,
    #[command(about = "Show settings from every layer")]
    Layered(config::Args),
    #[command(about = "Show and change the configuration")]
    Config(config::ConfigCommand),
}

#[derive(Debug, clap::Args)]
struct FailArgs {
    #[arg(long, default_value = "it broke")]
    message: String,
    #[arg(long)]
    hint: Option<String>,
    #[arg(long)]
    code: Option<String>,
    #[arg(long)]
    exit_code: Option<i32>,
    #[arg(long, value_enum, default_value_t = Kind::Plain)]
    kind: Kind,
    #[arg(long, help = "Ask for a JSON report from inside the handler")]
    report_json: bool,
    #[arg(long, help = "Put text before the message")]
    context: Option<String>,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum Then {
    Read,
    Busy,
    Panic,
    Return,
    Exit,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum Policy {
    ExitZero,
    Ignore,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum Kind {
    Plain,
    Usage,
    Silent,
    Pretty,
    Cause,
    BrokenPipe,
    Confirm,
    Panic,
}

// Stands for `anyhow::Error` and friends, which cannot convert into `Failure`.
enum AppError {
    Failure(Box<Failure>),
    Other(Box<dyn Error + Send + Sync>),
}

impl<E: Error + Send + Sync + 'static> From<E> for AppError {
    fn from(error: E) -> Self {
        return Self::Other(Box::new(error));
    }
}

fn into_failure(error: AppError) -> Failure {
    return match error {
        AppError::Failure(failure) => *failure,
        AppError::Other(error) => Failure::from_error(error),
    };
}

fn version() -> VersionInfo {
    return VersionInfo::new("1.2.3");
}

// `TESTBED_RUNTIME` builds the same CLI as a `Command` with one more subcommand.
pub(super) fn run() -> ExitCode {
    if let Some(code) = completion::run().or_else(logs::run) {
        return code;
    }

    let version = version();

    // Guards restore the terminal without the runner too.
    if env::var_os("TESTBED_BARE").is_some() {
        return match guard(Then::Read) {
            Ok(()) => ExitCode::SUCCESS,
            Err(_) => ExitCode::FAILURE,
        };
    }

    if env::var_os("TESTBED_RUNTIME").is_none() {
        return App::<Cli>::new()
            .version(version)
            .map_error(into_failure)
            .run(|cli, ctx| -> Result<(), AppError> {
                return execute(&cli, ctx);
            });
    }

    let Ok(diagnostics) = doctor::diagnostics(version.clone()) else {
        return ExitCode::FAILURE;
    };
    let command = Cli::command()
        .subcommand(clap::Command::new("plugin").about("Added at runtime"))
        .mut_subcommand("layered", |derived| {
            return config::command().display_order(derived.get_display_order());
        })
        .mut_subcommand("config", |derived| {
            return config::config_command().display_order(derived.get_display_order());
        })
        .mut_subcommand("doctor", |_| return diagnostics.command());

    return App::command(command)
        .version(version)
        .map_error(into_failure)
        .run(|matches, ctx| -> Result<(), AppError> {
            return execute_matches(&matches, ctx);
        });
}

fn execute_matches(matches: &ArgMatches, ctx: &Context) -> Result<(), AppError> {
    if matches.subcommand_name() == Some("plugin") {
        writeln!(io::stdout(), "plugin ran")?;
        return Ok(());
    }
    if let Some(("doctor", flags)) = matches.subcommand() {
        return doctor::diagnostics(version())?
            .run_matches(flags)
            .map_err(|failure| return AppError::Failure(Box::new(failure)));
    }
    if let Some(("layered", flags)) = matches.subcommand() {
        return config::run_matches(flags)
            .map_err(|failure| return AppError::Failure(Box::new(failure)));
    }
    if let Some(("config", flags)) = matches.subcommand() {
        return config::configure_matches(flags, ctx)
            .map_err(|failure| return AppError::Failure(Box::new(failure)));
    }
    return execute(&Cli::from_arg_matches(matches)?, ctx);
}

fn execute(cli: &Cli, ctx: &Context) -> Result<(), AppError> {
    if let Task::Doctor(args) = &cli.command {
        return doctor::diagnostics(version())?
            .run_with(&doctor::options(args.options))
            .map_err(|failure| return AppError::Failure(Box::new(failure)));
    }
    if let Task::Layered(args) = &cli.command {
        return config::run(args).map_err(|failure| return AppError::Failure(Box::new(failure)));
    }
    if let Task::Config(args) = &cli.command {
        return config::configure(args, ctx)
            .map_err(|failure| return AppError::Failure(Box::new(failure)));
    }
    doctor::load_config().map_err(AppError::Other)?;

    match &cli.command {
        Task::Guard { then } => guard(*then)?,
        Task::Wait {
            linger,
            fail,
            drop_token,
        } => wait(ctx, *linger, *fail, *drop_token)?,
        Task::Echo => {
            say("ready")?;

            let mut line = String::new();
            io::stdin().lock().read_line(&mut line)?;
            say(&format!("got {}", line.trim()))?;
        }
        Task::Stream { policy } => {
            if let Some(policy) = policy {
                ctx.set_broken_pipe(match policy {
                    Policy::ExitZero => BrokenPipePolicy::ExitZero,
                    Policy::Ignore => BrokenPipePolicy::Ignore,
                });
            }

            let mut stdout = io::stdout().lock();
            loop {
                writeln!(stdout, "line")?;
            }
        }
        Task::Pipes => pipes()?,
        Task::Page => {
            let content = "page line\n".repeat(100_000);
            pager::page_if_needed(&content, PagerOptions::new())?;

            say("after pager")?;
        }
        Task::Fill => write!(io::stdout(), "buffered")?,
        Task::Fail(args) => {
            if args.report_json {
                ctx.report_as_json();
                say(&format!("json={}", ctx.json()))?;
            }
            return Err(fail(args)?);
        }
        Task::Foreign { graceful } => foreign(ctx, *graceful)?,
        Task::Background => background()?,
        Task::Children(args) => signals::run(ctx, args)?,
        Task::Doctor(_) | Task::Layered(_) | Task::Config(_) => {}
        Task::Logs(args) => logs::show(args, ctx)
            .map_err(Box::new)
            .map_err(AppError::Failure)?,
        Task::LogWrite => logs::write().map_err(AppError::Other)?,
    }
    return Ok(());
}

fn say(line: &str) -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    writeln!(stdout, "{line}")?;
    return stdout.flush();
}

// Turns off echo and line buffering but leaves Ctrl-C raising `SIGINT`.
fn leave_cooked_mode() {
    // SAFETY: A zeroed `termios` is a valid output buffer, and both calls only use it
    // for the duration of the call.
    unsafe {
        let mut mode: libc::termios = mem::zeroed();
        if libc::tcgetattr(libc::STDIN_FILENO, &raw mut mode) == 0 {
            mode.c_lflag &= !(libc::ECHO | libc::ICANON);
            let _ = libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &raw const mode);
        }
    }
}

#[expect(
    clippy::panic_in_result_fn,
    reason = "the runner's panic handling is under test"
)]
fn guard(then: Then) -> io::Result<()> {
    let mut screen = CursorGuard::stdout();
    screen.enter_alt_screen()?;
    screen.hide_cursor()?;

    // Another guard that comes and goes must not take the first one's state with it.
    let mut second = CursorGuard::stderr();
    second.hide_cursor()?;

    let mut third = CursorGuard::stdout();
    third.hide_cursor()?;
    drop(third);

    leave_cooked_mode();

    say("ready")?;

    match then {
        Then::Read => {
            let mut byte = [0_u8];
            io::stdin().lock().read_exact(&mut byte)?;
        }
        Then::Busy => {
            let started = Instant::now();
            while started.elapsed() < Duration::from_secs(30) {
                hint::spin_loop();
            }
        }
        #[expect(clippy::panic, reason = "the runner's panic handling is under test")]
        Then::Panic => panic!("boom secret-text"),
        Then::Return => {}
        Then::Exit => {
            #[expect(clippy::exit, reason = "exiting without destructors is under test")]
            process::exit(3);
        }
    }
    return Ok(());
}

fn wait(ctx: &Context, linger: bool, fail: bool, drop_token: bool) -> Result<(), AppError> {
    let token = ctx.shutdown();

    if drop_token {
        drop(token.clone());
        drop(token);

        say("ready")?;

        thread::sleep(Duration::from_secs(30));
        return Ok(());
    }

    say("ready")?;

    if !token.wait_timeout(Duration::from_secs(30)) {
        return Err(AppError::Failure(Box::new(Failure::new("no signal"))));
    }
    token.wait();
    say(&format!("cancelled {:?}", token.signal()))?;
    if linger {
        thread::sleep(Duration::from_secs(30));
    }

    if fail {
        return Err(AppError::Failure(Box::new(
            Failure::new("stopped early").exit_code(7),
        )));
    }
    return Ok(());
}

fn pipes() -> Result<(), AppError> {
    let mut child = process::Command::new("true")
        .stdin(Stdio::piped())
        .spawn()?;
    let stdin = child.stdin.take();
    child.wait()?;
    let child_error = stdin
        .map(|mut stdin| return stdin.write_all(b"data"))
        .and_then(Result::err)
        .map(|error| return error.kind());

    let (mut socket, peer) = UnixStream::pair()?;
    drop(peer);
    let socket_error = socket
        .write_all(b"data")
        .err()
        .map(|error| return error.kind());

    let status = process::Command::new("sh")
        .args(["-c", "kill -PIPE $$; exit 0"])
        .status()?;

    say(&format!(
        "child={child_error:?} socket={socket_error:?} signal={:?}",
        status.signal()
    ))?;
    return Ok(());
}

#[expect(
    clippy::panic_in_result_fn,
    reason = "the runner's panic handling is under test"
)]
fn fail(args: &FailArgs) -> io::Result<AppError> {
    let mut failure = match args.kind {
        Kind::Plain => Failure::new(&args.message),
        Kind::Usage => Failure::usage(&args.message),
        #[expect(clippy::panic, reason = "the runner's panic handling is under test")]
        Kind::Panic => panic!("boom secret-text"),
        Kind::Silent => {
            say("findings")?;
            Failure::silent(1)
        }
        Kind::Pretty => Failure::new(&args.message).pretty("x the report\n  | detail"),
        Kind::Cause => {
            let cause = io::Error::other("disk on fire");
            return Ok(AppError::Other(format!("{}: {cause}", args.message).into()));
        }
        Kind::BrokenPipe => {
            let error = io::Error::from(io::ErrorKind::BrokenPipe);

            if let Some(context) = &args.context {
                let failure = Failure::from_chain(&error).context(context);
                return Ok(AppError::Failure(Box::new(failure)));
            }
            return Ok(error.into());
        }
        Kind::Confirm => {
            return Ok(AppError::Other(Box::new(
                term::ConfirmError::NonInteractive,
            )));
        }
    };
    if let Some(hint) = &args.hint {
        failure = failure.hint(hint);
    }
    if let Some(code) = &args.code {
        failure = failure.code(code);
    }
    if let Some(exit_code) = args.exit_code {
        failure = failure.exit_code(exit_code);
    }
    if let Some(context) = &args.context {
        failure = failure.context(context);
    }
    return Ok(AppError::Failure(Box::new(failure)));
}

fn foreign(ctx: &Context, graceful: bool) -> io::Result<()> {
    let flag = Arc::new(AtomicBool::new(false));
    flag::register(libc::SIGINT, Arc::clone(&flag))?;

    let token = graceful.then(|| return ctx.shutdown());
    say("ready")?;

    let started = Instant::now();
    while !flag.load(Ordering::SeqCst) && started.elapsed() < Duration::from_secs(30) {
        thread::sleep(Duration::from_millis(5));
    }

    say("handled")?;
    if let Some(token) = token {
        say(&format!(
            "token {}",
            token.wait_timeout(Duration::from_secs(5))
        ))?;
    }

    // Stays for a second signal, which the other library still handles.
    let mut line = String::new();
    io::stdin().lock().read_line(&mut line)?;

    say("still here")?;
    return Ok(());
}

fn background() -> io::Result<()> {
    let mut child = process::Command::new(env::current_exe()?)
        .arg("fill")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()?;

    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(5) {
        if let Some(status) = child.try_wait()? {
            return say(&format!("background exited {:?}", status.code()));
        }
        thread::sleep(Duration::from_millis(5));
    }

    child.kill()?;
    child.wait()?;
    return say("background stuck");
}
