//! A CLI built on encore whose commands put the runner into the states its tests check.

#[cfg(unix)]
mod app;
#[cfg(unix)]
mod commands;
#[cfg(unix)]
mod completion;
#[cfg(unix)]
mod config;
#[cfg(unix)]
mod doctor;
#[cfg(unix)]
mod help;
#[cfg(unix)]
mod logs;
#[cfg(unix)]
mod signals;

#[cfg(unix)]
use std::env;
use std::process::ExitCode;

#[cfg(unix)]
fn main() -> ExitCode {
    if env::var_os("TESTBED_HELP").is_some() {
        return help::run();
    }
    if env::var_os("TESTBED_APP").is_some() {
        return app::run();
    }
    return commands::run();
}

#[cfg(not(unix))]
fn main() -> ExitCode {
    return ExitCode::SUCCESS;
}
