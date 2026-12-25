//! The options of `App` and failures made from a borrowed chain, through the testbed
//! binary.

#![cfg(unix)]

#[expect(dead_code, reason = "each test file uses part of these helpers")]
mod support;

use std::os::unix::process::ExitStatusExt;

use support::{Output, run, testbed};

fn app(args: &[&str]) -> Output {
    let mut command = testbed(args);
    command.env("TESTBED_APP", "1");
    return run(&mut command);
}

#[test]
fn a_usage_error_is_recognized_at_every_depth_of_a_wrapped_chain() {
    for (kind, message) in [("confirm", "confirm"), ("logs", "no such level")] {
        for depth in ["0", "1", "3"] {
            let output = app(&["fail", kind, "--depth", depth]);

            assert_eq!(output.code(), 2, "{kind} {depth}: {}", output.stderr);
            assert!(output.stderr.contains(message), "{}", output.stderr);
            assert_eq!(
                output.stderr.contains("cannot finish the task: "),
                depth != "0",
                "{}",
                output.stderr
            );
        }
    }
}

#[test]
fn a_broken_pipe_is_recognized_at_every_depth_of_a_wrapped_chain() {
    for depth in ["0", "1", "3"] {
        let output = app(&["fail", "pipe", "--depth", depth]);

        assert_eq!(output.stderr, "", "{depth}");
        assert_eq!(
            output.status.code(),
            Some(141),
            "{depth}: {:?}",
            output.status.signal()
        );
    }
}

#[test]
fn the_app_passes_its_options_to_parsing_and_help() {
    let flag = app(&["--schema"]);
    assert_eq!((flag.code(), flag.stdout.as_str()), (0, "schema=true\n"));

    let bare = app(&[]);
    assert_eq!(bare.code(), 2, "{}", bare.stderr);
    assert!(
        bare.stdout.contains("\nDiagnostics:\n  fail"),
        "{}",
        bare.stdout
    );

    let error = app(&["report", "--json", "--bogus"]);
    assert!(error.stderr.starts_with("lets: "), "{}", error.stderr);

    let script = app(&["completion", "elvish"]);
    assert_eq!(script.code(), 0, "{}", script.stderr);
    assert_eq!(app(&["completion", "bash"]).code(), 2);
}
