//! Running a request under [`crate::run::App`].

use std::io::{self, IsTerminal};

use super::{Console, Request, Source};
use crate::run::{Context, Failure, Shutdown};

impl Request {
    /// Carries out the request on the standard streams, from a handler of
    /// [`App`](crate::run::App).
    ///
    /// While following, `Ctrl-C` and `SIGTERM` end the run through
    /// [`Context::shutdown`], so the app exits `130` or `0`. Otherwise they end the
    /// process at once. A closed standard output follows the app's
    /// [`BrokenPipePolicy`](crate::run::BrokenPipePolicy).
    ///
    /// # Errors
    ///
    /// Returns the [`Failure`] the runner reports for an [`Error`](super::Error).
    pub fn run_in(&self, source: &Source, context: &Context) -> Result<(), Failure> {
        let shutdown = self.follows().then(|| return context.shutdown());
        let stopped = || return shutdown.as_ref().is_some_and(Shutdown::is_cancelled);

        let (stdin, stdout) = (io::stdin(), io::stdout());
        let (mut input, mut out, mut err) = (stdin.lock(), stdout.lock(), io::stderr());
        let mut console = Console::new(&mut input, &mut out, &mut err)
            .input_terminal(stdin.is_terminal())
            .output_terminal(stdout.is_terminal())
            .stop_when(&stopped);

        self.run(source, &mut console)?;
        return Ok(());
    }
}
