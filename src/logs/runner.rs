//! Running a request under [`crate::run::App`].

use std::io::{self, IsTerminal, Write};

use super::{Console, Error, Request, Source};
use crate::pager::{PagerOptions, page_if_needed};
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
    /// Returns the [`Failure`] the runner reports for an [`Error`](enum@super::Error).
    pub fn run_in(&self, source: &Source, context: &Context) -> Result<(), Failure> {
        let shutdown = self.follows().then(|| return context.shutdown());
        let stopped = || return shutdown.as_ref().is_some_and(Shutdown::is_cancelled);

        let (stdin, stdout) = (io::stdin(), io::stdout());
        let is_terminal = stdout.is_terminal();
        // The pager takes all of the text at once.
        let mut paged = (self.pages() && is_terminal).then(Vec::new);
        let (mut input, mut direct, mut err) = (stdin.lock(), stdout.lock(), io::stderr());
        let out: &mut dyn Write = match &mut paged {
            Some(text) => text,
            None => &mut direct,
        };
        let mut console = Console::new(&mut input, out, &mut err)
            .input_terminal(stdin.is_terminal())
            .output_terminal(is_terminal)
            .stop_when(&stopped);

        let result = self.run(source, &mut console);

        // What was read before a failure is still shown.
        if let Some(text) = paged {
            drop(direct);

            page_if_needed(&String::from_utf8_lossy(&text), PagerOptions::new())
                .map_err(Error::Write)?;
        }
        result?;
        return Ok(());
    }
}
