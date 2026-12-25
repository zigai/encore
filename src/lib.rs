//! Opinionated Clap CLI companion library with an entry point that handles errors, exit
//! codes and signals, help and error boundaries, version output, terminal mechanics,
//! job-control paging, thin-rule console tables, XDG paths, and `doctor` diagnostics.
//! The `completion` feature adds shell completion scripts.
//! The `config` feature adds layered TOML, environment and flag configuration.
//! The `testing` feature adds contract tests for a CLI.

pub mod cli;
#[cfg(feature = "completion")]
pub mod completion;
#[cfg(feature = "config")]
pub mod config;
pub mod doctor;
pub mod editor;
pub mod files;
mod help;
#[cfg(feature = "log-writer")]
pub mod log_writer;
#[cfg(feature = "logs")]
pub mod logs;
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
