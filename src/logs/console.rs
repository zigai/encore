use std::fmt;
use std::io::{BufRead, Write};

/// The streams and terminal facts a [`Request`](super::Request) runs against.
///
/// Without further settings no stream is a terminal and nothing asks to stop.
pub struct Console<'io> {
    pub(super) input: &'io mut dyn BufRead,
    pub(super) out: &'io mut dyn Write,
    pub(super) err: &'io mut dyn Write,
    pub(super) input_terminal: bool,
    pub(super) output_terminal: bool,
    pub(super) width: Option<usize>,
    pub(super) stop: &'io dyn Fn() -> bool,
}

impl<'io> Console<'io> {
    /// Takes the standard input, output and error streams, or stand-ins for them.
    #[must_use]
    pub fn new(
        input: &'io mut dyn BufRead,
        out: &'io mut dyn Write,
        err: &'io mut dyn Write,
    ) -> Self {
        return Self {
            input,
            out,
            err,
            input_terminal: false,
            output_terminal: false,
            width: None,
            stop: &|| return false,
        };
    }

    /// Says whether the input is a terminal, where `clear` may ask for consent.
    #[must_use]
    pub const fn input_terminal(mut self, is_terminal: bool) -> Self {
        self.input_terminal = is_terminal;
        return self;
    }

    /// Says whether the output is a terminal, which enables color and wrapping.
    #[must_use]
    pub const fn output_terminal(mut self, is_terminal: bool) -> Self {
        self.output_terminal = is_terminal;
        return self;
    }

    /// Sets the columns to wrap at instead of those of the terminal.
    #[must_use]
    pub const fn width(mut self, columns: usize) -> Self {
        self.width = Some(columns);
        return self;
    }

    /// Ends the run successfully once `stop` returns `true`, such as after `Ctrl-C`.
    ///
    /// It is checked at least every 50 ms while following.
    #[must_use]
    pub const fn stop_when(mut self, stop: &'io dyn Fn() -> bool) -> Self {
        self.stop = stop;
        return self;
    }
}

impl fmt::Debug for Console<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        return f
            .debug_struct("Console")
            .field("input_terminal", &self.input_terminal)
            .field("output_terminal", &self.output_terminal)
            .field("width", &self.width)
            .finish_non_exhaustive();
    }
}
