//! Opinionated Clap CLI companion library with an entry point that handles errors, exit
//! codes and signals, help and error boundaries, version output, terminal mechanics,
//! job-control paging, thin-rule console tables, XDG paths, and `doctor` diagnostics.
//! The `testing` feature adds contract tests for a CLI.

pub mod cli;
pub mod doctor;
pub mod editor;
pub mod files;
#[cfg(feature = "log-writer")]
pub mod log_writer;
pub mod pager;
pub mod process;
#[cfg(feature = "progress")]
pub mod progress;
pub mod run;
mod signal;
pub mod table;
pub mod term;
#[cfg(feature = "testing")]
pub mod testing;
#[cfg(unix)]
pub mod tty;
pub mod version;
mod width;
pub mod xdg;
