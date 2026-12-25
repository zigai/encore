//! Integration tests for `encore::editor`.

#![cfg(unix)]

#[path = "support/pty.rs"]
mod pty;

use std::env;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use encore::editor::{EditError, EditOptions, edit_with};
use pty::{Pty, Reaped, new_session, scenario, scenario_command};
use tempfile::TempDir;

/// Records its arguments and the file it was given, then runs `$ACTION` on the file.
const EDITOR: &str = r#"#!/bin/sh
for file; do :; done
printf '%s\n' "$*" > "$RECORD/arguments"
stat -c %a "$file" > "$RECORD/mode"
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
    assert_eq!(editing.read("mode"), "600\n");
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
