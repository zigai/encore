//! Help on a real terminal and through pipes, from the runner.

#![cfg(unix)]
#![expect(
    clippy::expect_used,
    reason = "helpers outside test functions fail the test"
)]

#[expect(dead_code, reason = "each test file uses part of these helpers")]
mod support;

#[expect(
    clippy::indexing_slicing,
    clippy::panic,
    reason = "a test helper fails the test by panicking"
)]
#[path = "../../tests/support/pty.rs"]
mod pty;

use std::process::Command;

use pty::{Pty, Reaped};
use support::{run, testbed};

const HOME: &str = "/home/someone";
const NO_COLOR: &[(&str, &str)] = &[("NO_COLOR", "1")];

fn gallery(args: &[&str]) -> Command {
    let mut command = testbed(args);
    command
        .env("TESTBED_HELP", "1")
        .env("HOME", HOME)
        .env("FLEET_CONFIG", "/etc/s3cret.toml")
        .env("FLEET_TIMEOUT", "s3cret")
        .env("FLEET_TOKEN", "s3cret");
    return command;
}

fn on_terminal(columns: u16, args: &[&str], environment: &[(&str, &str)]) -> String {
    let terminal = Pty::open(columns);
    let mut command = gallery(args);

    command.envs(environment.iter().copied());
    command
        .stdin(terminal.stdio())
        .stdout(terminal.stdio())
        .stderr(terminal.stdio());
    let status = Reaped(command.spawn().expect("spawn testbed")).wait();
    // Closes this process's copies of the terminal, so that reading it ends.
    drop(command);
    assert!(status.success(), "{status:?}");

    return terminal.finish().replace('\r', "");
}

#[test]
fn a_terminal_wraps_descriptions_in_one_column_inside_its_width() {
    for columns in [60_u16, 80, 120] {
        let help = on_terminal(columns, &["run", "--help"], NO_COLOR);
        let (flags, _) = help.split_once("Examples:").expect("examples");
        for line in flags
            .lines()
            .filter(|line| return !line.starts_with("Usage:"))
        {
            assert!(
                line.chars().count() < usize::from(columns),
                "{columns}: {line:?}\n{help}"
            );
        }

        let column = flags
            .lines()
            .find_map(|line| return line.find("Task to run"))
            .expect("first description");
        for description in ["Directory to run", "Number of tasks", "Print JSON"] {
            let found = flags.lines().find_map(|line| return line.find(description));
            assert_eq!(found, Some(column), "{columns}: {description}\n{help}");
        }

        // Wrapped lines and labels too long for the column hang at it.
        for line in flags
            .lines()
            .filter(|line| return line.starts_with("        "))
        {
            let indent = line.len() - line.trim_start().len();
            assert!(indent >= column, "{columns}: {line:?}\n{help}");
        }
    }
}

#[test]
fn color_adds_bold_without_moving_anything() {
    let colored = on_terminal(80, &["run", "--help"], &[]);
    let plain = on_terminal(80, &["run", "--help"], NO_COLOR);

    assert!(colored.contains("\x1b[1mStore:\x1b[0m"), "{colored:?}");
    assert_eq!(colored.replace("\x1b[1m", "").replace("\x1b[0m", ""), plain);
    assert!(!plain.contains('\x1b'), "{plain:?}");
}

#[test]
fn piped_help_has_no_escape_codes() {
    for args in [&["--help"][..], &["run", "--help"], &["help", "config"]] {
        let output = run(&mut gallery(args));

        assert_eq!(output.code(), 0, "{args:?}: {}", output.stderr);
        assert!(!output.stdout.contains('\x1b'), "{}", output.stdout);
    }
}

#[test]
fn environment_values_and_the_home_directory_are_never_shown() {
    let help = run(&mut gallery(&["run", "--help"])).stdout;

    for name in ["FLEET_CONFIG", "FLEET_TIMEOUT", "FLEET_TOKEN"] {
        assert!(help.contains(&format!("[env: {name}]")), "{help}");
    }

    assert!(!help.contains("s3cret"), "{help}");
    assert!(!help.contains(HOME), "{help}");
    assert!(help.contains("[default: ~/.local/state/fleet]"), "{help}");
}

#[test]
fn the_runner_prints_the_same_help_for_a_bare_group() {
    let flag = run(&mut gallery(&["config", "--help"]));
    let bare = run(&mut gallery(&["config"]));
    let named = run(&mut gallery(&["help", "config"]));

    assert_eq!((flag.code(), bare.code(), named.code()), (0, 2, 0));
    assert_eq!(bare.stdout, flag.stdout);
    assert_eq!(named.stdout, flag.stdout);
    assert!(bare.stderr.is_empty(), "{}", bare.stderr);
}
