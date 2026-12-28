//! `doctor`, driven through the testbed binary.

#![cfg(unix)]
#![expect(
    clippy::expect_used,
    reason = "helpers outside test functions fail the test"
)]

#[allow(dead_code, reason = "each test file uses part of these helpers")]
mod support;

use std::fs;
use std::net::TcpListener;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;
use support::{Output, Terminal, run, testbed};
use tempfile::TempDir;

/// The folders of one installation of the testbed.
struct Home(TempDir);

impl Home {
    // A broken config, a read-only cache, a stale lock and a failing tool.
    fn broken() -> Self {
        let home = Self(tempfile::tempdir().expect("tempdir"));
        for dir in ["bin", "config/testbed", "data/testbed", "cache/testbed"] {
            fs::create_dir_all(home.path(dir)).expect("mkdir");
        }
        home.write("config/testbed/config.toml", "colour blue\n");
        home.write("data/testbed/stale.lock", "");
        home.tool("echo 'testbed-tool 2.4.1'; exit 3");

        fs::set_permissions(
            home.path("cache/testbed"),
            fs::Permissions::from_mode(0o500),
        )
        .expect("chmod");

        return home;
    }

    // Nothing fails, and only the stale lock is left to warn about.
    fn healthy() -> Self {
        let home = Self::broken();
        home.write("config/testbed/config.toml", "colour = blue\n");
        home.tool("echo 'testbed-tool 2.4.1'");
        fs::set_permissions(
            home.path("cache/testbed"),
            fs::Permissions::from_mode(0o700),
        )
        .expect("chmod");

        return home;
    }

    fn path(&self, relative: &str) -> PathBuf {
        return self.0.path().join(relative);
    }

    fn write(&self, relative: &str, text: &str) {
        fs::write(self.path(relative), text).expect("write");
    }

    // Written by a child, so that no other test's fork holds it open for writing.
    fn tool(&self, script: &str) {
        let status = Command::new("sh")
            .args([
                "-c",
                "printf '#!/bin/sh\\n%s\\n' \"$1\" > \"$0\" && chmod 755 \"$0\"",
            ])
            .arg(self.path("bin/testbed-tool"))
            .arg(script)
            .status()
            .expect("write the tool");
        assert!(status.success());
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = testbed(args);
        for name in [
            "TESTBED_CONFIG",
            "TESTBED_DRY_RUN",
            "TESTBED_FIX_COMMAND",
            "TESTBED_REPAIR",
            "TESTBED_NO_CONFIG",
            "TESTBED_REGISTRY",
            "TESTBED_SOCKET",
            "TESTBED_TOKEN",
        ] {
            command.env_remove(name);
        }

        command
            .env("HOME", self.0.path())
            .env("XDG_CONFIG_HOME", self.path("config"))
            .env("XDG_DATA_HOME", self.path("data"))
            .env("XDG_CACHE_HOME", self.path("cache"))
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", self.path("bin").display()),
            );
        return command;
    }

    fn run(&self, args: &[&str]) -> Output {
        return run(&mut self.command(args));
    }

    // Names, modes, sizes and modification times of everything below the folders.
    fn snapshot(&self) -> Vec<(PathBuf, u32, u64, i64, i64)> {
        let mut entries = Vec::new();
        let mut pending = vec![self.0.path().to_path_buf()];
        while let Some(path) = pending.pop() {
            let metadata = fs::symlink_metadata(&path).expect("metadata");
            if metadata.is_dir() {
                for entry in fs::read_dir(&path).expect("read dir") {
                    pending.push(entry.expect("entry").path());
                }
            }
            entries.push((
                path,
                metadata.mode(),
                metadata.size(),
                metadata.mtime(),
                metadata.mtime_nsec(),
            ));
        }
        entries.sort();
        return entries;
    }
}

fn wait_for_file(path: &Path) -> String {
    let started = Instant::now();
    loop {
        if let Ok(text) = fs::read_to_string(path)
            && text.ends_with('\n')
        {
            return text.trim().to_owned();
        }
        assert!(started.elapsed() < Duration::from_secs(10), "no {path:?}");
        thread::sleep(Duration::from_millis(5));
    }
}

#[cfg(target_os = "linux")]
fn is_running(pid: &str) -> bool {
    // A zombie has ended and only waits for its new parent to reap it.
    return fs::read_to_string(format!("/proc/{pid}/stat"))
        .is_ok_and(|stat| return !stat.contains(") Z "));
}

fn is_root() -> bool {
    // SAFETY: `geteuid` has no arguments and cannot fail.
    return unsafe { libc::geteuid() } == 0;
}

#[test]
fn a_run_without_fix_changes_nothing_in_the_folders() {
    let home = Home::broken();
    let before = home.snapshot();

    for args in [&["doctor"][..], &["doctor", "--json"]] {
        let output = home.run(args);
        assert_eq!(output.code(), 1, "{}", output.stderr);
    }

    assert_eq!(home.snapshot(), before);
}

#[test]
fn a_run_without_folders_creates_none() {
    let home = Home(tempfile::tempdir().expect("tempdir"));
    let before = home.snapshot();

    let output = home.run(&["doctor"]);

    assert!(
        output.stdout.contains("does not exist yet"),
        "{}",
        output.stdout
    );
    assert_eq!(home.snapshot(), before);
}

#[test]
fn doctor_reports_a_broken_config_that_stops_other_commands() {
    let home = Home::broken();

    let other = home.run(&["pipes"]);
    let doctor = home.run(&["doctor"]);

    assert_eq!(other.code(), 1);
    assert!(
        other.stderr.contains("expected key = value"),
        "{}",
        other.stderr
    );
    assert!(
        doctor.stdout.contains("config.toml is invalid"),
        "{}",
        doctor.stdout
    );
    // The checks after the broken one still ran.
    assert!(doctor.stdout.contains("stale lock at"), "{}", doctor.stdout);
}

#[test]
fn text_json_counts_and_exit_code_agree() {
    let home = Home::broken();

    for runtime in [false, true] {
        let outputs = [
            &["doctor"][..],
            &["doctor", "--json"],
            &["--json", "doctor"],
        ]
        .map(|args| {
            let mut command = home.command(args);

            if runtime {
                command.env("TESTBED_RUNTIME", "1");
            }
            return run(&mut command);
        });
        let [text, json, global] = outputs;
        assert_eq!(
            global.stdout, json.stdout,
            "the app's global --json is shared"
        );
        assert_eq!([text.code(), json.code()], [1, 1]);
        // A failed check is not reported a second time as an error.
        assert_eq!(json.stderr, "");
        assert_eq!(text.stderr.lines().count(), 1, "{}", text.stderr);
        assert!(text.stderr.contains("doctor --fix"), "{}", text.stderr);

        let report: Value = serde_json::from_str(&json.stdout).expect("json");
        let checks = report["checks"].as_array().expect("checks");
        let mut counts = [0_u64; 5];

        for check in checks {
            let status = check["status"].as_str().expect("status");
            let index = ["ok", "info", "warn", "fail", "skip"]
                .iter()
                .position(|word| return *word == status)
                .expect("known status");
            counts[index] += 1;

            let message = check["message"].as_str().expect("message");
            let row = text.stdout.lines().find(|line| {
                return line.starts_with(&format!("  {status} ")) && line.ends_with(message);
            });
            assert!(
                row.is_some(),
                "no {status} row for {message}: {}",
                text.stdout
            );
        }

        let [ok, info, warn, fail, skip] = counts;
        assert_eq!(report["summary"]["fail"], fail);
        assert!(fail > 0 && warn > 0 && skip > 0);
        assert!(
            text.stdout.contains(&format!(
                "{ok} ok, {info} info, {warn} warn, {fail} fail, {skip} skip"
            )),
            "{}",
            text.stdout
        );
        let verdict = report["verdict"].as_str().expect("verdict");
        assert!(text.stdout.contains(verdict));
    }
}

#[test]
fn a_warning_alone_exits_zero() {
    let home = Home::broken();
    home.write("config/testbed/config.toml", "colour = blue\n");
    home.tool("echo 'testbed-tool 2.4.1'");
    fs::set_permissions(
        home.path("cache/testbed"),
        fs::Permissions::from_mode(0o700),
    )
    .expect("chmod");

    let output = home.run(&["doctor", "--quiet"]);

    assert_eq!(output.code(), 0, "{}", output.stdout);
    assert!(output.stdout.contains("stale lock"), "{}", output.stdout);
    assert!(!output.stdout.contains("\n  ok "), "{}", output.stdout);
    assert_eq!(output.stderr, "");
}

#[test]
fn offline_opens_no_connection() {
    let home = Home::broken();
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    listener.set_nonblocking(true).expect("nonblocking");
    let address = listener.local_addr().expect("address").to_string();
    let doctor = |args: &[&str]| {
        return run(home.command(args).env("TESTBED_REGISTRY", &address));
    };

    let offline = doctor(&["doctor", "--offline"]);

    assert!(
        offline.stdout.contains("skip  registry  --offline"),
        "{}",
        offline.stdout
    );
    assert!(listener.accept().is_err(), "a connection was made");

    let online = doctor(&["doctor"]);
    assert!(online.stdout.contains("answers"), "{}", online.stdout);
    assert!(listener.accept().is_ok());
}

#[test]
fn a_secret_value_appears_in_neither_format() {
    let home = Home::broken();

    for args in [&["doctor"][..], &["doctor", "--json"], &["doctor", "--fix"]] {
        let output = run(home.command(args).env("TESTBED_TOKEN", "hunter2"));

        assert!(output.stdout.contains("TESTBED_TOKEN"), "{}", output.stdout);
        assert!(!output.stdout.contains("hunter2"), "{}", output.stdout);
        assert!(!output.stderr.contains("hunter2"), "{}", output.stderr);
    }
}

#[test]
fn without_a_terminal_fix_refuses_destructive_repairs_only() {
    if is_root() {
        return;
    }
    let home = Home::broken();
    home.write("config/testbed/config.toml", "");

    let output = home.run(&["doctor", "--fix"]);

    assert!(home.path("data/testbed/stale.lock").exists());
    assert!(
        output.stderr.contains("Fixing cache.dir"),
        "{}",
        output.stderr
    );
    assert!(output.stdout.contains("ok    dir"), "{}", output.stdout);
    assert!(output.stdout.contains("info  index"), "{}", output.stdout);
    // The refused repair failed, although no check does.
    assert_eq!(output.code(), 1, "{}", output.stdout);

    let output = home.run(&["doctor", "--fix", "--json"]);
    let report: Value = serde_json::from_str(&output.stdout).expect("json");
    let result = report["fixes"][0]["result"].as_str().expect("result");
    assert!(result.contains("--yes"), "{result}");

    home.run(&["doctor", "--fix", "--yes"]);
    assert!(!home.path("data/testbed/stale.lock").exists());
}

#[test]
fn on_a_terminal_fix_asks_before_a_destructive_repair() {
    let home = Home::broken();
    let lock = home.path("data/testbed/stale.lock");

    for (answer, kept) in [("\n", true), ("y\n", false)] {
        let mut terminal = Terminal::spawn(&mut home.command(&["doctor", "--fix"]));
        terminal.wait_for("Apply repair for state.lock (delete the stale lock)? [y/N]");
        assert!(lock.exists(), "deleted before the answer");

        terminal.type_bytes(answer.as_bytes());
        terminal.finish();

        assert_eq!(lock.exists(), kept, "{answer:?}");
    }
}

#[test]
fn derived_and_runtime_built_commands_offer_the_same_doctor() {
    let home = Home::broken();

    let derived = home.run(&["doctor", "--help"]);
    let built = run(home
        .command(&["doctor", "--help"])
        .env("TESTBED_RUNTIME", "1"));

    assert_eq!(built.stdout, derived.stdout);

    for flag in ["--fix", "--yes", "--offline", "--quiet", "--json"] {
        assert!(derived.stdout.contains(flag), "{}", derived.stdout);
    }
}

#[test]
fn yes_without_fix_is_a_usage_error() {
    let home = Home::broken();

    let output = home.run(&["doctor", "--yes"]);

    assert_eq!(output.code(), 2);
    assert_eq!(output.stdout, "");
    assert!(home.path("data/testbed/stale.lock").exists());
}

#[cfg(target_os = "linux")]
#[test]
fn a_hung_tool_ends_with_the_run_and_takes_its_children_along() {
    let home = Home::broken();
    let pid = home.path("pid");
    home.tool(&format!("sleep 30 & echo $! > {}; sleep 30", pid.display()));

    let started = Instant::now();
    let output = home.run(&["doctor"]);

    assert!(started.elapsed() < Duration::from_secs(10));
    assert!(
        output.stdout.contains("did not answer within 2s"),
        "{}",
        output.stdout
    );
    assert!(!is_running(&wait_for_file(&pid)));
}

#[cfg(target_os = "linux")]
#[test]
fn a_signal_during_a_probe_leaves_no_process() {
    let home = Home::broken();
    let pid = home.path("pid");
    home.tool(&format!("sleep 30 & echo $! > {}; sleep 30", pid.display()));

    for signal in [libc::SIGINT, libc::SIGTERM] {
        let mut terminal = Terminal::spawn(&mut home.command(&["doctor"]));
        let child = wait_for_file(&pid);

        terminal.process.signal(signal);
        let (status, _) = terminal.finish();

        assert_eq!(status.signal(), Some(signal), "{status:?}");
        assert!(!is_running(&child), "{child} still runs");
        fs::remove_file(&pid).expect("remove");
    }
}

fn repair_lines(stderr: &str) -> Vec<&str> {
    return stderr
        .lines()
        .filter(|line| return !line.starts_with("Fixing "))
        .collect();
}

fn results(output: &Output) -> Vec<String> {
    let report: Value = serde_json::from_str(&output.stdout).expect("json");
    return report
        .get("fixes")
        .and_then(Value::as_array)
        .expect("fixes")
        .iter()
        .map(|fix| return fix["result"].as_str().expect("result").to_owned())
        .collect();
}

#[test]
fn text_mode_says_what_became_of_each_repair_and_quiet_only_what_failed() {
    if is_root() {
        return;
    }
    let refused = "Failed: delete the stale lock: ";

    for (args, applied) in [
        (&["doctor", "--fix"][..], true),
        (&["doctor", "--fix", "--quiet"], false),
    ] {
        let output = Home::broken().run(args);
        let lines = repair_lines(&output.stderr);

        assert_eq!(
            lines.contains(&"Applied: make the cache directory writable"),
            applied,
            "{lines:?}"
        );
        assert!(
            lines.last().is_some_and(|line| {
                return line.starts_with(refused) && line.contains("--yes");
            }),
            "{lines:?}"
        );
        assert_eq!(lines.len(), 1 + usize::from(applied), "{lines:?}");
    }

    let json = Home::broken().run(&["doctor", "--fix", "--json"]);
    assert_eq!(json.stderr, "");
}

#[test]
fn a_failed_repair_exits_one_although_no_check_fails() {
    let home = Home::healthy();
    let doctor = |args: &[&str]| {
        return run(home.command(args).env("TESTBED_REPAIR", "error"));
    };

    let text = doctor(&["doctor", "--fix", "--yes"]);
    assert_eq!(text.code(), 1, "{}", text.stdout);
    assert!(text.stdout.contains("No failures"), "{}", text.stdout);
    // One line, with the home folder shortened and nothing raw.
    assert!(
        repair_lines(&text.stderr).contains(&"Failed: rebuild ~/index: disk\\nfull\\x1b[2J"),
        "{:?}",
        text.stderr
    );

    let json = doctor(&["doctor", "--fix", "--yes", "--json"]);
    assert_eq!(json.code(), 1, "{}", json.stdout);
}

#[test]
fn a_repair_that_leaves_its_check_failing_exits_one() {
    let home = Home::healthy();
    let doctor = |args: &[&str]| {
        return run(home.command(args).env("TESTBED_REPAIR", "useless"));
    };

    let text = doctor(&["doctor", "--fix", "--yes"]);
    assert_eq!(text.code(), 1, "{}", text.stdout);
    assert!(
        text.stderr.contains("Applied: rebuild ~/index"),
        "{}",
        text.stderr
    );
    assert!(text.stdout.contains("fail  index"), "{}", text.stdout);

    let json = doctor(&["doctor", "--fix", "--yes", "--json"]);
    assert_eq!(json.code(), 1, "{}", json.stdout);
    assert!(
        results(&json)
            .iter()
            .all(|result| return result == "applied")
    );
}

#[test]
fn a_declined_repair_is_skipped_and_does_not_fail_the_run() {
    let home = Home::healthy();

    let mut terminal = Terminal::spawn(&mut home.command(&["doctor", "--fix"]));
    terminal.wait_for("[y/N]");
    terminal.type_bytes(b"n\n");
    terminal.wait_for("Skipped: delete the stale lock");
    let (status, _) = terminal.finish();
    assert_eq!(status.code(), Some(0), "{status:?}");
    assert!(home.path("data/testbed/stale.lock").exists());

    // Nobody can be asked in JSON mode, so the repair fails there.
    let json = home.run(&["doctor", "--fix", "--json"]);
    assert_eq!(json.code(), 1, "{}", json.stdout);
}

#[test]
fn a_dry_run_changes_and_asks_nothing() {
    if is_root() {
        return;
    }
    let planned = [
        "Would apply: make the cache directory writable",
        "Would apply: delete the stale lock",
    ];

    for (home, code) in [(Home::broken(), 1), (Home::healthy(), 0)] {
        let dry = |args: &[&str]| {
            return run(home.command(args).env("TESTBED_DRY_RUN", "1"));
        };
        let before = home.snapshot();

        let text = dry(&["doctor", "--fix"]);
        let json = dry(&["doctor", "--fix", "--json"]);

        assert_eq!(home.snapshot(), before);
        assert_eq!(text.code(), code, "{}", text.stdout);
        assert_eq!(json.code(), code, "{}", json.stdout);
        let lines: Vec<&str> = text.stderr.lines().collect();
        assert_eq!(lines, planned[planned.len() - lines.len()..], "{lines:?}");
        assert!(
            results(&json)
                .iter()
                .all(|result| return result == "planned")
        );
        assert_eq!(results(&json).len(), lines.len());
        assert_eq!(json.stderr, "");
    }
}

#[test]
fn the_fix_hint_names_the_command_of_the_application() {
    let home = Home::healthy();

    let output = run(home
        .command(&["doctor"])
        .env("TESTBED_FIX_COMMAND", "testbed host repair"));

    assert_eq!(output.stderr, "Run 'testbed host repair' to apply 1 fix.\n");
    assert!(
        output.stdout.contains("(or: testbed host repair)"),
        "{}",
        output.stdout
    );
}
