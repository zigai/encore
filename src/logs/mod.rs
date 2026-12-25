//! The `logs` command, which shows, follows, locates and clears the log files or the
//! journald unit of an application.
//!
//! A [`Source`] says where the records are and a [`Layout`] what the command offers.
//! Derive CLIs embed [`Args`], runtime-built ones add [`Layout::command`]. Both give a
//! validated [`Request`]. A handler of [`crate::run::App`] calls [`Request::run_in`],
//! other programs [`Request::run`] with a [`Console`].

mod clear;
mod command;
mod console;
mod filter;
mod follow;
mod fs;
mod history;
mod journal;
mod level;
mod lines;
mod output;
mod record;
mod render;
mod request;
mod runner;
mod source;
mod time;

use std::io;
use std::path::PathBuf;

use thiserror::Error;

pub use command::{Args, Layout, Spec, Standard};
pub use console::Console;
pub use level::Level;
pub use record::{LogRecord, ParsedLine};
pub use request::Request;
pub use source::{Journal, LogFile, Source};

use crate::cli::{EXIT_ERROR, EXIT_USAGE, exit_code_for_io};
use crate::term::{ConfirmError, escape_controls};

/// Why a `logs` invocation failed. Nothing has been printed about it.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum Error {
    /// The flags or their values are invalid. No file was opened.
    #[error("{0}")]
    Usage(String),
    /// The confirmation prompt of `clear` failed.
    #[error(transparent)]
    Confirm(#[from] ConfirmError),
    /// A log file or its directory could not be used.
    #[error("cannot {action} {}: {source}", escape_controls(&path.to_string_lossy()))]
    File {
        /// What was attempted, such as `read`.
        action: &'static str,
        /// The file at fault.
        path: PathBuf,
        /// The underlying failure.
        source: io::Error,
    },
    /// Writing the output failed.
    #[error("cannot write output: {0}")]
    Write(#[source] io::Error),
    /// Running `journalctl` failed.
    #[error("{0}")]
    Journal(String),
    /// The source has nothing that `clear` may remove.
    #[error("journald logs cannot be cleared")]
    NotClearable,
}

impl Error {
    /// Returns the process exit code.
    #[must_use]
    pub fn exit_code(&self) -> i32 {
        return match self {
            Self::Usage(_) => EXIT_USAGE,
            Self::Confirm(err) => err.exit_code(),
            Self::Write(err) => exit_code_for_io(err),
            Self::File { .. } | Self::Journal(_) | Self::NotClearable => EXIT_ERROR,
        };
    }

    fn usage(message: impl Into<String>) -> Self {
        return Self::Usage(message.into());
    }
}
