//! The entry point: parsing, failure reports, exit codes, signals and terminal cleanup.
//!
//! [`App`] takes a CLI's Clap type or [`Command`] and a handler. On Unix, `SIGINT`,
//! `SIGTERM` and `SIGHUP` restore the terminal and end the process by that signal,
//! unless the parent ignores them or other code handles them. See [`Context::shutdown`]
//! and [`BrokenPipePolicy`].

use std::any::Any;
use std::env;
use std::error::Error;
use std::ffi::OsString;
use std::io::{self, IsTerminal, Write};
use std::iter;
#[cfg(unix)]
use std::mem;
use std::panic::{self, AssertUnwindSafe};
use std::process::ExitCode;
use std::sync::OnceLock;

use clap::{ArgMatches, Command, Parser};

use crate::cli::{
    self, CODE_INTERNAL_ERROR, CODE_INVALID_ARGUMENT, EXIT_ERROR, EXIT_OK, EXIT_SIGPIPE,
    EXIT_USAGE, Invocation, JsonError, ParseOutcome, PrepareOptions,
};
#[cfg(feature = "completion")]
use crate::completion::{Completion, Shell};
#[cfg(feature = "logs")]
use crate::logs;
pub use crate::signal::{BrokenPipePolicy, Shutdown, Signal};
use crate::term::{self, ConfirmError, QuietPanics, SavedMode};
#[cfg(feature = "testing")]
use crate::testing::Contract;
use crate::version::VersionInfo;
#[cfg(unix)]
use crate::{cli::EXIT_SIGINT, signal};

type BoxError = Box<dyn Error + Send + Sync + 'static>;

/// Why a handler failed, and how to report it.
///
/// Every `std` error converts into one, so `?` works in a handler. Error types that do
/// not implement [`Error`], such as `anyhow::Error` or `miette::Report`, convert through
/// [`App::map_error`].
#[derive(Debug)]
pub struct Failure {
    message: String,
    code: String,
    hint: Option<String>,
    exit_code: i32,
    pretty: Option<String>,
    silent: bool,
    usage: bool,
    broken_pipe: bool,
    source: Option<BoxError>,
}

impl Failure {
    /// Creates a failure with exit code `1` and JSON code `internal_error`.
    #[must_use]
    pub fn new(message: impl Into<String>) -> Self {
        return Self {
            message: message.into(),
            code: CODE_INTERNAL_ERROR.to_owned(),
            hint: None,
            exit_code: EXIT_ERROR,
            pretty: None,
            silent: false,
            usage: false,
            broken_pipe: false,
            source: None,
        };
    }

    /// Creates a usage failure, with exit code `2`, JSON code `invalid_argument`, the
    /// command's usage line and a hint to its `--help`.
    #[must_use]
    pub fn usage(message: impl Into<String>) -> Self {
        let mut failure = Self::new(message)
            .code(CODE_INVALID_ARGUMENT)
            .exit_code(EXIT_USAGE);
        failure.usage = true;
        return failure;
    }

    /// Creates a failure that prints nothing, for when the output already says it.
    #[must_use]
    pub fn silent(exit_code: i32) -> Self {
        let mut failure = Self::new(String::new()).exit_code(exit_code);
        failure.silent = true;
        return failure;
    }

    /// Creates a failure from an error, whose message and causes become the message.
    ///
    /// A [`ConfirmError::NonInteractive`] or a usage error of `logs` among the causes
    /// makes it a usage failure.
    #[must_use]
    pub fn from_error<E: Into<BoxError>>(error: E) -> Self {
        let error = error.into();
        return Self::from_chain(error.as_ref()).source(error);
    }

    /// Does what [`Failure::from_error`] does with a borrowed error, without keeping it,
    /// so [`Failure::source_error`] returns `None`.
    ///
    /// For wrappers such as `anyhow::Error` and `miette::Report`, which hide the type of
    /// their error once boxed: pass `error.as_ref()`.
    #[must_use]
    pub fn from_chain(error: &(dyn Error + 'static)) -> Self {
        let mut message = String::new();
        let mut usage = false;
        let mut broken_pipe = false;

        for cause in iter::successors(Some(error), |&cause| return cause.source()) {
            broken_pipe |= is_broken_pipe(cause);
            usage |= matches!(
                cause.downcast_ref::<ConfirmError>(),
                Some(ConfirmError::NonInteractive)
            );
            #[cfg(feature = "logs")]
            {
                usage |= matches!(
                    cause.downcast_ref::<logs::Error>(),
                    Some(logs::Error::Usage(_))
                );
            }

            let text = cause.to_string();

            if message.is_empty() {
                message = text;
            } else if !message.contains(&text) {
                message.push_str(": ");
                message.push_str(&text);
            }
        }

        let mut failure = if usage {
            Self::usage(message)
        } else {
            Self::new(message)
        };
        failure.broken_pipe = broken_pipe;
        return failure;
    }

    /// Sets the JSON error code.
    #[must_use]
    pub fn code(mut self, code: impl Into<String>) -> Self {
        self.code = code.into();
        return self;
    }

    /// Puts `text: ` before the message and keeps everything else, including a
    /// [`pretty`](Failure::pretty) report.
    #[must_use]
    pub fn context(mut self, text: impl Into<String>) -> Self {
        let mut message = text.into();
        message.push_str(": ");
        message.push_str(&self.message);
        self.message = message;
        return self;
    }

    /// Sets a hint printed after the message.
    #[must_use]
    pub fn hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        return self;
    }

    /// Sets the exit code. A value outside `0..=255` becomes `1`.
    #[must_use]
    pub const fn exit_code(mut self, exit_code: i32) -> Self {
        self.exit_code = exit_code;
        return self;
    }

    /// Sets a rendered report that replaces the message and hint in text output.
    ///
    /// It is printed as it is, so it must not hold untrusted control characters.
    #[must_use]
    pub fn pretty(mut self, report: impl Into<String>) -> Self {
        self.pretty = Some(report.into());
        return self;
    }

    /// Attaches the error behind this failure.
    ///
    /// A broken pipe among its causes follows the app's [`BrokenPipePolicy`].
    #[must_use]
    pub fn source(mut self, error: impl Into<BoxError>) -> Self {
        self.source = Some(error.into());
        return self;
    }

    /// Returns the message.
    #[must_use]
    pub fn message(&self) -> &str {
        return &self.message;
    }

    /// Returns the error behind this failure, if one was attached.
    #[must_use]
    pub fn source_error(&self) -> Option<&(dyn Error + Send + Sync + 'static)> {
        return self.source.as_deref();
    }

    fn is_broken_pipe(&self) -> bool {
        let mut causes = iter::successors(
            self.source
                .as_deref()
                .map(|source| return source as &(dyn Error + 'static)),
            |&cause| return cause.source(),
        );
        return self.broken_pipe || causes.any(is_broken_pipe);
    }
}

fn is_broken_pipe(cause: &(dyn Error + 'static)) -> bool {
    let kind = cause
        .downcast_ref::<io::Error>()
        .map(io::Error::kind)
        .or_else(|| {
            return cause
                .downcast_ref::<serde_json::Error>()
                .and_then(serde_json::Error::io_error_kind);
        });
    return kind == Some(io::ErrorKind::BrokenPipe);
}

impl<E: Error + Send + Sync + 'static> From<E> for Failure {
    fn from(error: E) -> Self {
        return Self::from_error(error);
    }
}

/// What a handler can ask of the runner.
#[derive(Debug)]
pub struct Context {
    // Set in JSON mode, and hides panic messages until the run is over.
    json: OnceLock<QuietPanics>,
}

impl Context {
    /// Returns `true` when the command line, environment or defaults select JSON output,
    /// or after [`Context::report_as_json`].
    #[must_use]
    pub fn json(&self) -> bool {
        return self.json.get().is_some();
    }

    /// Reports a failure or panic of this run as the JSON envelope from now on, for a
    /// handler that learns only now that its caller wants JSON.
    pub fn report_as_json(&self) {
        self.json.get_or_init(QuietPanics::new);
    }

    /// Opts into graceful shutdown for as long as the returned token or a clone of it
    /// is alive.
    ///
    /// The first `SIGINT` or `SIGTERM` then only cancels the token, and a second one
    /// ends the process. A handler that succeeds after `SIGINT` exits with `130`.
    #[must_use]
    pub fn shutdown(&self) -> Shutdown {
        return Shutdown::new();
    }

    /// Changes what a closed standard output does, from now on.
    pub fn set_broken_pipe(&self, policy: BrokenPipePolicy) {
        #[cfg(unix)]
        signal::set_pipe_policy(policy);
        #[cfg(not(unix))]
        let _ = policy;
    }
}

/// A CLI to run: its command, settings and error conversion.
///
/// `T` is what the handler receives and `E` is the error type it converts to before
/// reporting.
#[derive(Debug)]
pub struct App<T, E = Failure> {
    command: Command,
    extract: fn(ArgMatches) -> Result<T, clap::Error>,
    options: PrepareOptions,
    broken_pipe: BrokenPipePolicy,
    convert: fn(E) -> Failure,
}

impl<T: Parser> App<T> {
    /// Creates an app whose handler receives the parsed `T`.
    #[must_use]
    pub fn new() -> Self {
        return Self::with(T::command(), |matches| {
            return T::from_arg_matches(&matches);
        });
    }
}

impl<T: Parser> Default for App<T> {
    fn default() -> Self {
        return Self::new();
    }
}

impl App<ArgMatches> {
    /// Creates an app from a [`Command`] built at runtime, whose handler receives the
    /// matches.
    #[must_use]
    pub fn command(command: Command) -> Self {
        return Self::with(command, Ok);
    }
}

impl<T> App<T> {
    fn with(command: Command, extract: fn(ArgMatches) -> Result<T, clap::Error>) -> Self {
        return Self {
            command,
            extract,
            options: PrepareOptions::new(),
            broken_pipe: BrokenPipePolicy::Terminate,
            convert: |failure| return failure,
        };
    }
}

impl<T, E> App<T, E> {
    /// Adds `-V` and `--version` to the root command.
    #[must_use]
    pub fn version(mut self, info: VersionInfo) -> Self {
        self.options.version = Some(info);
        return self;
    }

    /// Lets the root command run without a subcommand.
    #[must_use]
    pub const fn default_action_root(mut self) -> Self {
        self.options.default_action_root = true;
        return self;
    }

    /// Lets the root command run with flags alone, while a root without any argument
    /// prints its help and exits `2`.
    #[must_use]
    pub const fn flag_action_root(mut self) -> Self {
        self.options.flag_action_root = true;
        return self;
    }

    /// Sets whether `--json`, `--format json`, `--output json`, or their environment
    /// variables and defaults, make errors JSON. It is on by default.
    #[must_use]
    pub const fn json_errors(mut self, enabled: bool) -> Self {
        self.options.json_errors = enabled;
        return self;
    }

    /// Lists the named root commands under `title` in help. Call it once per heading.
    #[must_use]
    pub fn command_heading<I, S>(mut self, title: impl Into<String>, names: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.options = self.options.command_heading(title, names);
        return self;
    }

    /// Sets the shells that [`App::completion`] offers, instead of Bash, Zsh and Fish.
    #[cfg(feature = "completion")]
    #[must_use]
    pub fn completion_shells(mut self, shells: &[Shell]) -> Self {
        self.options = self.options.completion_shells(shells);
        return self;
    }

    /// Offers shell completion scripts as a command or a flag.
    #[cfg(feature = "completion")]
    #[must_use]
    pub const fn completion(mut self, style: Completion) -> Self {
        self.options.completion = Some(style);
        return self;
    }

    /// Sets what a closed standard output does. The default ends the process by
    /// `SIGPIPE`.
    #[must_use]
    pub const fn broken_pipe(mut self, policy: BrokenPipePolicy) -> Self {
        self.broken_pipe = policy;
        return self;
    }

    /// Converts the handler's errors with `convert`, for error types such as
    /// `anyhow::Error` that cannot convert into [`Failure`] themselves.
    ///
    /// Such a wrapper boxed by [`Failure::from_error`] hides the type of its error, so
    /// a refused prompt or a broken pipe is missed. Use
    /// `Failure::from_chain(error.as_ref())`.
    #[must_use]
    pub fn map_error<N>(self, convert: fn(N) -> Failure) -> App<T, N> {
        return App {
            command: self.command,
            extract: self.extract,
            options: self.options,
            broken_pipe: self.broken_pipe,
            convert,
        };
    }

    /// Returns the contract test of this app, with its command, version and settings.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn contract(&self) -> Contract<impl Fn() -> Command + use<T, E>> {
        let command = self.command.clone();
        return Contract::new(move || return command.clone()).prepare_options(self.options.clone());
    }

    /// Parses the process arguments, runs `handler` and reports its failure.
    ///
    /// Call it from `main` and return the result. A panic in `handler` exits `1`, but
    /// under `panic = "abort"` text mode aborts after the message.
    pub fn run<F, R>(self, handler: F) -> ExitCode
    where
        F: FnOnce(T, &Context) -> Result<(), R>,
        R: Into<E>,
    {
        let code = self.run_from(env::args_os(), handler);
        return ExitCode::from(u8::try_from(code).unwrap_or(1));
    }

    /// Does what [`App::run`] does with `args`, the first being the program name, and
    /// returns the exit code.
    ///
    /// Signals can still end the process, as under [`App::run`].
    pub fn run_from<I, S, F, R>(self, args: I, handler: F) -> i32
    where
        I: IntoIterator<Item = S>,
        S: Into<OsString>,
        F: FnOnce(T, &Context) -> Result<(), R>,
        R: Into<E>,
    {
        #[cfg(unix)]
        {
            signal::reset_received();

            signal::install_terminating();

            signal::install_pipe(self.broken_pipe);
        }

        term::install_panic_hook();

        let saved_mode = SavedMode::save();

        let args: Vec<OsString> = args.into_iter().map(Into::into).collect();
        let (mut invocation, outcome) =
            cli::parse_invocation(self.command, &args, self.options, self.extract, true);
        let value = match outcome {
            ParseOutcome::Parsed(value) => value,
            ParseOutcome::Exit(output) => {
                return emit(&invocation, &output, self.broken_pipe);
            }
        };

        let context = Context {
            json: OnceLock::new(),
        };
        if invocation.json {
            context.report_as_json();
        }

        let convert = self.convert;
        let result = panic::catch_unwind(AssertUnwindSafe(|| {
            return handler(value, &context).map_err(|error| return convert(error.into()));
        }));
        invocation.json = context.json();
        drop(context);

        #[cfg(unix)]
        let policy = signal::pipe_policy();
        #[cfg(not(unix))]
        let policy = self.broken_pipe;

        let flushed = io::stdout().flush();

        // A later program in a pipeline, such as a pager, may own the terminal mode by
        // now, so a finished run leaves it alone there.
        term::restore_and_release(!stdout_is_pipe());

        saved_mode.release();

        let code = match result {
            Ok(Ok(())) => finish_output(&invocation, flushed, policy),
            Ok(Err(failure)) => {
                if failure.silent {
                    // The silent code stands unless the output it relies on was lost.
                    let code = finish_output(&invocation, flushed, policy);
                    if code == EXIT_OK {
                        failure.exit_code
                    } else {
                        code
                    }
                } else {
                    report_failure(&invocation, &failure, policy)
                }
            }
            Err(payload) => return report_panic(&invocation, payload),
        };

        #[cfg(unix)]
        if code == EXIT_OK && signal::received() == Some(Signal::Interrupt) {
            return EXIT_SIGINT;
        }
        return code;
    }
}

fn stdout_is_pipe() -> bool {
    if io::stdout().is_terminal() {
        return false;
    }
    #[cfg(unix)]
    {
        // SAFETY: A zeroed `stat` is a valid output buffer for `fstat`.
        let mut status: libc::stat = unsafe { mem::zeroed() };
        // SAFETY: `status` is writable for the duration of the call.
        let found = unsafe { libc::fstat(libc::STDOUT_FILENO, &raw mut status) } == 0;
        return found && status.st_mode & libc::S_IFMT == libc::S_IFIFO;
    }
    #[cfg(not(unix))]
    return false;
}

fn emit(invocation: &Invocation, output: &cli::ExitOutput, policy: BrokenPipePolicy) -> i32 {
    let mut stdout = io::stdout().lock();
    let written = stdout
        .write_all(output.stdout.as_bytes())
        .and_then(|()| return stdout.flush());
    write_stderr(&output.stderr);

    let code = finish_output(invocation, written, policy);
    if code == EXIT_OK {
        return output.exit_code;
    }
    return code;
}

fn finish_output(
    invocation: &Invocation,
    written: io::Result<()>,
    policy: BrokenPipePolicy,
) -> i32 {
    let Err(error) = written else {
        return EXIT_OK;
    };
    if error.kind() == io::ErrorKind::BrokenPipe {
        return match policy {
            BrokenPipePolicy::Terminate => EXIT_SIGPIPE,
            BrokenPipePolicy::ExitZero | BrokenPipePolicy::Ignore => EXIT_OK,
        };
    }
    let failure = Failure::new(format!("failed to write to standard output: {error}"));
    return report_failure(invocation, &failure, policy);
}

fn report_failure(invocation: &Invocation, failure: &Failure, policy: BrokenPipePolicy) -> i32 {
    if failure.is_broken_pipe() {
        match policy {
            BrokenPipePolicy::Terminate => return EXIT_SIGPIPE,
            BrokenPipePolicy::ExitZero => return EXIT_OK,
            BrokenPipePolicy::Ignore => {}
        }
    }

    let hint = failure.hint.clone().or_else(|| {
        return failure.usage.then(|| {
            return format!("Run '{} --help' for details.", invocation.command_path);
        });
    });

    if invocation.json {
        let mut envelope = JsonError::new(failure.code.as_str(), failure.message.as_str());
        envelope.error.hint = hint;
        write_stderr(&envelope.to_json_pretty_line());
    } else if let Some(pretty) = &failure.pretty {
        write_stderr(pretty);

        if !pretty.ends_with('\n') {
            write_stderr("\n");
        }
    } else {
        let usage = failure.usage.then(|| return invocation.usage());
        write_stderr(&cli::render_error(
            invocation.color,
            &invocation.app_name,
            &failure.message,
            usage.as_deref(),
            hint.as_deref(),
        ));
    }

    return failure.exit_code;
}

fn report_panic(invocation: &Invocation, payload: Box<dyn Any + Send>) -> i32 {
    if invocation.json {
        term::report_panic_as_json();
    }

    // Dropping a payload can panic again, which must not escape the runner.
    drop(panic::catch_unwind(AssertUnwindSafe(|| drop(payload))));
    return EXIT_ERROR;
}

#[expect(
    clippy::let_underscore_must_use,
    reason = "nothing is left to do when standard error itself fails"
)]
fn write_stderr(text: &str) {
    if !text.is_empty() {
        let _ = io::stderr().write_all(text.as_bytes());
    }
}
