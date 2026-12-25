//! A CLI built on encore whose commands put the runner into the states its tests check.

#[cfg(unix)]
mod commands;
#[cfg(unix)]
mod completion;
#[cfg(unix)]
mod doctor;
#[cfg(unix)]
mod signals;

use std::process::ExitCode;

#[cfg(unix)]
fn main() -> ExitCode {
    return commands::run();
}

#[cfg(not(unix))]
fn main() -> ExitCode {
    return ExitCode::SUCCESS;
}
