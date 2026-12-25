//! Shell completion, driven through the testbed binary.

#![cfg(unix)]

#[expect(dead_code, reason = "the support module also serves the runner tests")]
mod support;

use std::io::Read;
use std::os::unix::process::ExitStatusExt;
use std::process::{Command, Stdio};

use support::{Process, run, testbed};

const REQUESTS: [(&str, &[&str]); 2] = [
    ("flag", &["--completion", "bash"]),
    ("command", &["completion", "bash"]),
];

fn completing(style: &str, args: &[&str]) -> Command {
    let mut command = testbed(args);
    command.env("TESTBED_COMPLETION", style);
    return command;
}

#[test]
fn the_script_is_the_only_output_although_a_required_argument_is_missing() {
    for (style, args) in REQUESTS {
        let output = run(&mut completing(style, args));

        assert_eq!(output.code(), 0, "{style}: {}", output.stderr);
        assert_eq!(output.stderr, "", "{style}");
        assert!(
            output.stdout.starts_with("_show_files()"),
            "{style}: {}",
            output.stdout
        );
        assert!(!output.stdout.contains("shown "), "{style}");
    }
}

#[test]
fn a_closed_pipe_ends_the_program_without_a_message() {
    for (style, args) in REQUESTS {
        let mut reader = Process::spawn(Command::new("true").stdin(Stdio::piped()), &[]);
        let closed = reader.child().stdin.take().expect("stdin");
        reader.wait();

        let mut command = completing(style, args);
        command
            .stdin(Stdio::null())
            .stdout(Stdio::from(closed))
            .stderr(Stdio::piped());
        let mut process = Process::spawn(&mut command, &[]);
        let mut stderr = process.child().stderr.take().expect("stderr");
        let status = process.wait();
        let mut message = String::new();
        stderr.read_to_string(&mut message).expect("read stderr");

        assert_eq!(message, "", "{style}");
        assert_eq!(status.signal(), Some(libc::SIGPIPE), "{style}: {status:?}");
    }
}
