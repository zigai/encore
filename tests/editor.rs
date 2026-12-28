//! Integration tests for `encore_cli::editor`.

#![cfg(unix)]
#![expect(
    clippy::expect_used,
    reason = "helpers outside test functions fail the test"
)]

#[path = "support/pty.rs"]
mod pty;

use std::env;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use encore_cli::editor::{EditError, EditOptions, edit_with};
use pty::{LIMIT, Pty, Reaped, new_session, scenario, scenario_command};
use tempfile::TempDir;

/// Records its arguments and the file it was given, then runs `$ACTION` on the file.
const EDITOR: &str = r#"#!/bin/sh
for file; do :; done
printf '%s\n' "$*" > "$RECORD/arguments"
ls -l "$file" | cut -c 1-10 > "$RECORD/mode"
printf '%s' "$file" > "$RECORD/path"
eval "$ACTION"
"#;

/// Body of the child that runs the editor; does nothing in a normal run.
#[test]
fn edit_scenario() {
    let Some(scenario) = scenario() else {
        return;
    };
    let options = EditOptions::new()
        .extension(".toml")
        .allow_empty(scenario == "allow-empty");

    let outcome = match edit_with("before\n", &options) {
        Ok(text) => format!("ok {text:?}"),
        Err(EditError::NoTerminal) => "no terminal".to_owned(),
        Err(EditError::Launch { program, .. }) => format!("launch {program}"),
        Err(EditError::Failed { status }) => format!("failed {:?}", status.code()),
        Err(EditError::Unchanged) => "unchanged".to_owned(),
        Err(err) => format!("other {err}"),
    };
    fs::write("outcome", outcome).expect("write outcome");
}

struct Editing {
    directory: TempDir,
    script: PathBuf,
}

impl Editing {
    fn new(script_name: &str) -> Self {
        let directory = tempfile::tempdir().expect("tempdir");
        let script = directory.path().join(script_name);
        fs::write(&script, EDITOR).expect("write editor");
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).expect("chmod");

        return Self { directory, script };
    }

    fn command(&self, scenario: &str, action: &str) -> Command {
        let mut command = scenario_command("edit_scenario", scenario);
        command
            .current_dir(self.directory.path())
            .env_remove("VISUAL")
            .env_remove("EDITOR")
            .env("RECORD", self.directory.path())
            .env("ACTION", action);
        return command;
    }

    fn run_on_terminal(&self, mut command: Command) -> String {
        let terminal = Pty::open(80);
        command
            .stdin(terminal.stdio())
            .stdout(terminal.stdio())
            .stderr(terminal.stdio());
        new_session(&mut command, true);

        let mut child = Reaped(command.spawn().expect("spawn scenario"));
        drop(command);

        let status = child.wait();
        let output = terminal.finish();
        assert!(status.success(), "{status}\n{output}");

        return self.read("outcome");
    }

    /// Runs with `$EDITOR` set to the script.
    fn run(&self, scenario: &str, action: &str) -> String {
        let mut command = self.command(scenario, action);
        command.env("EDITOR", &self.script);
        return self.run_on_terminal(command);
    }

    fn read(&self, name: &str) -> String {
        return fs::read_to_string(self.directory.path().join(name)).expect(name);
    }

    fn assert_temporary_file_removed(&self) {
        let path = self.read("path");
        assert!(!Path::new(&path).exists(), "{path} left behind");
    }
}

#[test]
fn quoted_editor_with_arguments_edits_a_private_file_and_removes_it() {
    let editing = Editing::new("my editor.sh");
    let mut command = editing.command("edit", "printf 'after\\n' > \"$file\"");
    command
        .env("VISUAL", format!("'{}' --wait", editing.script.display()))
        .env("EDITOR", "false");

    assert_eq!(editing.run_on_terminal(command), "ok \"after\\n\"");

    let path = editing.read("path");
    assert_eq!(editing.read("arguments"), format!("--wait {path}\n"));
    assert_eq!(editing.read("mode"), "-rw-------\n");
    assert!(path.ends_with(".toml"), "{path}");
    editing.assert_temporary_file_removed();
}

#[test]
fn blank_variables_fall_back_to_vi() {
    let editing = Editing::new("vi");
    let mut command = editing.command("edit", "printf 'from vi' > \"$file\"");
    let path = env::var("PATH").expect("PATH");
    command.env("VISUAL", " ").env(
        "PATH",
        format!("{}:{path}", editing.directory.path().display()),
    );

    assert_eq!(editing.run_on_terminal(command), "ok \"from vi\"");
}

#[test]
fn empty_quoted_visual_falls_through_to_editor() {
    let editing = Editing::new("editor.sh");
    for blank in ["''", "\"\"", "'' --wait"] {
        let mut command = editing.command("edit", "printf 'from editor' > \"$file\"");
        command.env("VISUAL", blank).env("EDITOR", &editing.script);

        assert_eq!(
            editing.run_on_terminal(command),
            "ok \"from editor\"",
            "{blank}"
        );
    }
}

#[test]
fn failed_editor_is_not_an_edit() {
    let editing = Editing::new("editor");

    let outcome = editing.run("edit", "echo changed > \"$file\"; exit 3");

    assert_eq!(outcome, "failed Some(3)");
    editing.assert_temporary_file_removed();
}

#[test]
fn missing_editor_is_a_launch_error() {
    let editing = Editing::new("editor");
    let mut command = editing.command("edit", "");
    command.env("EDITOR", "./no-such-editor");

    assert_eq!(editing.run_on_terminal(command), "launch ./no-such-editor");
}

#[test]
fn unchanged_and_blank_results_are_reported_unless_blank_is_allowed() {
    let editing = Editing::new("editor");

    assert_eq!(editing.run("edit", "true"), "unchanged");
    editing.assert_temporary_file_removed();

    let blank = "echo ' ' > \"$file\"";
    assert_eq!(editing.run("edit", blank), "unchanged");
    assert_eq!(editing.run("allow-empty", blank), "ok \" \\n\"");
}

#[test]
fn interrupt_ends_the_editor_and_still_removes_the_file() {
    let editing = Editing::new("editor");
    let mut terminal = Pty::open(80);
    let mut command = editing.command("edit", "echo editor-ready; exec sleep 30");
    command
        .env("EDITOR", &editing.script)
        .stdin(terminal.stdio())
        .stdout(terminal.stdio())
        .stderr(terminal.stdio());
    new_session(&mut command, true);
    let mut child = Reaped(command.spawn().expect("spawn scenario"));
    drop(command);

    terminal.wait_for("editor-ready");
    terminal.send(b"\x03");

    let status = child.wait();
    assert!(status.success(), "{status}\n{}", terminal.finish());
    assert_eq!(editing.read("outcome"), "failed None");
    editing.assert_temporary_file_removed();
}

// Running means neither gone nor a zombie.
#[cfg(target_os = "linux")]
fn is_running(pid: &str) -> bool {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
    return stat
        .rsplit_once(") ")
        .is_some_and(|(_, rest)| return !rest.starts_with(['Z', 'X']));
}

#[cfg(target_os = "linux")]
#[test]
fn a_signal_that_ends_the_caller_removes_the_file_and_ends_the_editor() {
    for signal in [libc::SIGTERM, libc::SIGHUP] {
        let editing = Editing::new("editor");
        let mut terminal = Pty::open(80);
        // Ignoring `SIGHUP` keeps the hangup of the dying session from ending the
        // editor.
        let action = "trap '' HUP; echo $$ > \"$RECORD/pid\"; echo editor-ready; exec sleep 30";
        let mut command = editing.command("edit", action);
        command
            .env("EDITOR", &editing.script)
            .env("TMPDIR", editing.directory.path())
            .stdin(terminal.stdio())
            .stdout(terminal.stdio())
            .stderr(terminal.stdio());
        new_session(&mut command, true);
        // SAFETY: `signal` is async-signal-safe.
        unsafe {
            command.pre_exec(|| {
                // The test runner's parent may ignore signals.
                for signal in [libc::SIGTERM, libc::SIGHUP] {
                    let _ = libc::signal(signal, libc::SIG_DFL);
                }
                return Ok(());
            });
        }
        let mut child = Reaped(command.spawn().expect("spawn scenario"));
        drop(command);

        terminal.wait_for("editor-ready");

        let editor = editing.read("pid").trim().to_owned();
        let path = editing.read("path");

        let pid = libc::pid_t::try_from(child.0.id()).expect("pid");
        // SAFETY: the ID is that of this test's child, which is not reaped yet.
        unsafe { libc::kill(pid, signal) };
        let status = child.wait();

        assert_eq!(status.signal(), Some(signal), "{status:?}");
        assert!(!Path::new(&path).exists(), "{path} left behind");
        let started = Instant::now();

        while is_running(&editor) {
            if started.elapsed() >= LIMIT {
                // SAFETY: the ID belongs to the editor this test started.
                unsafe { libc::kill(editor.parse().expect("pid"), libc::SIGKILL) };
                panic!("the editor kept running");
            }

            thread::sleep(Duration::from_millis(5));
        }
    }
}

#[test]
fn redirected_streams_are_refused_without_starting_the_editor() {
    let editing = Editing::new("editor");
    let mut command = editing.command("edit", "true");
    command
        .env("EDITOR", &editing.script)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = Reaped(command.spawn().expect("spawn scenario"));
    let status = child.wait();

    let errors = child.0.stderr.take().map(io::read_to_string);
    assert!(status.success(), "{status}: {errors:?}");
    assert_eq!(editing.read("outcome"), "no terminal");
    assert!(!editing.directory.path().join("arguments").exists());
}
