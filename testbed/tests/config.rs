//! Layered configuration, driven through the testbed binary.

#![cfg(unix)]
#![expect(
    clippy::expect_used,
    reason = "helpers outside test functions fail the test"
)]

#[allow(dead_code, reason = "each test file uses part of these helpers")]
mod support;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use support::{Output, run, testbed};
use tempfile::TempDir;

const CANARY: &str = "hunter2canary";

/// An empty home directory, which is also the current directory.
struct Home(TempDir);

impl Home {
    fn new() -> Self {
        return Self(tempfile::tempdir().expect("tempdir"));
    }

    fn path(&self, relative: &str) -> PathBuf {
        return self.0.path().join(relative);
    }

    fn write(&self, relative: &str, text: &str) {
        let path = self.path(relative);
        fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        fs::write(path, text).expect("write");
    }

    fn user(&self, text: &str) {
        self.write(".config/testbed/config.toml", text);
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = testbed(args);
        command
            .current_dir(self.0.path())
            .env("HOME", self.0.path())
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("TESTBED_CONFIG")
            .env_remove("TESTBED_PORT")
            .env_remove("TESTBED_TOKEN")
            .env_remove("TESTBED_TELEMETRY");
        return command;
    }

    fn run(&self, args: &[&str]) -> Output {
        return run(&mut self.command(args));
    }
}

fn entries(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in fs::read_dir(dir).expect("read dir") {
        let path = entry.expect("entry").path();
        if path.is_dir() {
            found.extend(entries(&path));
        }
        found.push(path);
    }
    return found;
}

#[test]
fn a_normal_run_creates_nothing() {
    let home = Home::new();

    for args in [&["layered"][..], &["layered", "--health"]] {
        let output = home.run(args);
        assert_eq!(output.code(), 0, "{}", output.stderr);
    }

    assert_eq!(entries(home.0.path()), Vec::<PathBuf>::new());
}

#[test]
fn a_run_reads_the_layers_and_warns_about_unknown_keys_on_stderr() {
    let home = Home::new();
    home.user("port = 1\nprot = 2\ntelemetry = true\n");
    home.write(".testbed.toml", "port = 3\n");
    let mut command = home.command(&["layered", "--telemetry=false"]);
    command.env("TESTBED_TOKEN", CANARY);

    let output = run(&mut command);

    assert_eq!(output.code(), 0, "{}", output.stderr);
    let lines: Vec<&str> = output.stdout.lines().collect();
    let project = home.path(".testbed.toml");
    assert_eq!(lines[0], format!("port=3 ({}:1)", project.display()));
    assert_eq!(
        lines[1],
        "token=\"[redacted]\" (environment variable TESTBED_TOKEN)"
    );
    assert_eq!(lines[2], "telemetry=false (flag --telemetry)");
    let user = home.path(".config/testbed/config.toml");
    assert_eq!(
        output.stderr,
        format!(
            "warning: {}:2: unknown key `prot` (did you mean `port`?)\n",
            user.display()
        )
    );
}

#[test]
fn a_bad_value_fails_the_run_without_repeating_it() {
    let home = Home::new();
    home.user(&format!("\nport = \"{CANARY}\"\n"));

    for args in [&["layered"][..], &["--json", "layered"]] {
        let output = home.run(args);

        assert_eq!(output.code(), 1);
        assert_eq!(output.stdout, "");
        assert!(
            output.stderr.contains("config.toml:2: `port`"),
            "{}",
            output.stderr
        );
        assert!(!output.stderr.contains(CANARY), "{}", output.stderr);
    }
}

#[test]
fn config_flags_and_the_variable_choose_the_file() {
    let home = Home::new();
    home.user("port = 1\n");
    home.write("other.toml", "port = 2\n");
    let with_variable = |args: &[&str], value: &str| {
        let mut command = home.command(args);
        command.env("TESTBED_CONFIG", value);
        return run(&mut command);
    };

    let output = home.run(&["layered", "--config", "other.toml"]);
    assert!(output.stdout.starts_with("port=2 "), "{}", output.stdout);
    let output = with_variable(&["layered"], "other.toml");
    assert!(output.stdout.starts_with("port=2 "), "{}", output.stdout);
    let output = home.run(&["layered", "--config", "missing.toml"]);
    assert_eq!(output.code(), 1);
    assert!(output.stderr.contains("missing.toml"), "{}", output.stderr);
    let output = with_variable(&["layered", "--no-config"], "other.toml");
    assert!(
        output.stdout.starts_with("port=0 (default)"),
        "{}",
        output.stdout
    );
    let output = home.run(&["layered", "--no-config", "--config", "other.toml"]);
    assert_eq!(output.code(), 2);
}

#[test]
fn a_runtime_built_command_takes_the_same_flags() {
    let home = Home::new();
    home.user("port = 1\n");
    home.write("other.toml", "port = 2\ntelemetry = true\n");
    let runtime = |args: &[&str]| {
        let mut command = home.command(args);
        command.env("TESTBED_RUNTIME", "1");
        return run(&mut command);
    };

    let output = runtime(&["layered", "--config", "other.toml", "--telemetry", "false"]);
    assert_eq!(output.code(), 0, "{}", output.stderr);
    assert!(output.stdout.starts_with("port=2 "), "{}", output.stdout);
    assert!(output.stdout.contains("telemetry=false (flag --telemetry)"));

    let output = runtime(&["layered", "--no-config", "--port", "9"]);
    assert!(
        output.stdout.starts_with("port=9 (flag --port)"),
        "{}",
        output.stdout
    );

    let output = runtime(&["layered", "--help"]);
    assert!(
        output.stdout.contains("TESTBED_CONFIG"),
        "{}",
        output.stdout
    );
}

#[test]
fn doctor_shows_a_variable_value_only_while_the_configuration_loads() {
    let home = Home::new();
    let check = |port: &str| {
        let mut command = home.command(&["layered", "--health"]);
        command
            .env("TESTBED_PORT", port)
            .env("TESTBED_TOKEN", CANARY);
        return run(&mut command);
    };

    let output = check("8123");
    assert_eq!(output.code(), 0, "{}", output.stderr);
    assert!(output.stdout.contains("8123"), "{}", output.stdout);
    assert!(!output.stdout.contains(CANARY), "{}", output.stdout);

    let output = check(CANARY);
    assert_eq!(output.code(), 1);
    assert!(output.stdout.contains("TESTBED_PORT"), "{}", output.stdout);
    assert!(!output.stdout.contains(CANARY), "{}", output.stdout);
}
