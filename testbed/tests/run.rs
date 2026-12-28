//! The runner, driven through the testbed binary.

#![cfg(unix)]
#![expect(
    clippy::expect_used,
    reason = "helpers outside test functions fail the test"
)]

mod support;

#[expect(
    clippy::indexing_slicing,
    clippy::panic,
    reason = "a test helper fails the test by panicking"
)]
#[path = "../../tests/support/pty.rs"]
mod pty;

use std::env;
use std::fs::File;
use std::io::Read;
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};

use encore_cli::run::{App, Failure};
use pty::{Pty, Reaped};

use support::{LEAVE_ALT_SCREEN, Output, Process, SHOW_CURSOR, Terminal, run, testbed};

const CTRL_C: &[u8] = b"\x03";

fn ended_by(status: ExitStatus, signal: libc::c_int) {
    assert_eq!(status.signal(), Some(signal), "{status:?}");
}

#[test]
fn ctrl_c_in_a_blocking_call_restores_the_terminal_and_ends_by_sigint() {
    let mut terminal = Terminal::spawn(&mut testbed(&["guard"]));
    terminal.wait_for("ready");
    assert!(!terminal.mode_is_initial(), "the command changed the mode");

    terminal.type_bytes(CTRL_C);
    let (status, _) = terminal.finish();

    ended_by(status, libc::SIGINT);

    terminal.assert_restored();
}

#[test]
fn guards_restore_on_a_signal_without_the_runner() {
    let mut terminal = Terminal::spawn(testbed(&[]).env("TESTBED_BARE", "1"));
    terminal.wait_for("ready");

    terminal.type_bytes(CTRL_C);
    let (status, text) = terminal.finish();

    ended_by(status, libc::SIGINT);

    let after = text.split_once("ready").expect("ready").1;
    assert!(after.contains(SHOW_CURSOR), "{text:?}");
    assert!(after.contains(LEAVE_ALT_SCREEN), "{text:?}");
}

#[test]
fn every_terminating_signal_restores_when_blocked_or_busy() {
    for (signal, then) in [
        (libc::SIGTERM, "read"),
        (libc::SIGHUP, "read"),
        (libc::SIGTERM, "busy"),
        (libc::SIGINT, "busy"),
    ] {
        let mut terminal = Terminal::spawn(&mut testbed(&["guard", "--then", then]));
        terminal.wait_for("ready");

        terminal.process.signal(signal);
        let (status, _) = terminal.finish();

        ended_by(status, signal);

        terminal.assert_restored();
    }
}

#[test]
fn exiting_without_destructors_restores_the_terminal() {
    let mut terminal = Terminal::spawn(&mut testbed(&["guard", "--then", "exit"]));
    let (status, _) = terminal.finish();

    assert_eq!(status.code(), Some(3));
    terminal.assert_restored();
}

#[test]
fn a_graceful_command_survives_the_first_ctrl_c_and_not_the_second() {
    let mut terminal = Terminal::spawn(&mut testbed(&["wait", "--linger"]));
    terminal.wait_for("ready");
    terminal.type_bytes(CTRL_C);
    terminal.wait_for("cancelled Some(Interrupt)");

    terminal.type_bytes(CTRL_C);
    let (status, _) = terminal.finish();

    ended_by(status, libc::SIGINT);
}

#[test]
fn dropping_the_last_token_brings_back_ending_on_the_first_signal() {
    let mut terminal = Terminal::spawn(&mut testbed(&["wait", "--drop-token"]));
    terminal.wait_for("ready");

    terminal.type_bytes(CTRL_C);
    let (status, _) = terminal.finish();

    ended_by(status, libc::SIGINT);
}

#[test]
fn a_graceful_command_exits_by_the_signal_that_stopped_it() {
    for (signal, args, code, stderr) in [
        (libc::SIGINT, &["wait"][..], 130, ""),
        (libc::SIGTERM, &["wait"][..], 0, ""),
        (libc::SIGTERM, &["wait", "--fail"][..], 7, "stopped early"),
        (libc::SIGINT, &["wait", "--fail"][..], 7, "stopped early"),
    ] {
        let mut terminal = Terminal::spawn(&mut testbed(args));
        terminal.wait_for("ready");

        terminal.process.signal(signal);
        let (status, text) = terminal.finish();

        assert_eq!(status.code(), Some(code), "{signal} {args:?}: {text:?}");
        assert!(text.contains(stderr), "{text:?}");
    }
}

#[test]
fn signals_ignored_by_the_parent_stay_ignored() {
    let mut terminal =
        Terminal::spawn_ignoring(&mut testbed(&["echo"]), &[libc::SIGINT, libc::SIGHUP]);
    terminal.wait_for("ready");

    // Delivered before the read returns, so a handler would end the process first.
    terminal.process.signal(libc::SIGINT);
    terminal.process.signal(libc::SIGHUP);
    terminal.type_bytes(b"go\n");
    let (status, text) = terminal.finish();

    assert_eq!(status.code(), Some(0), "{status:?}");
    assert!(text.contains("got go"), "{text:?}");
}

#[test]
fn a_handler_from_another_library_keeps_receiving_sigint() {
    for args in [&["foreign"][..], &["foreign", "--graceful"][..]] {
        let mut terminal = Terminal::spawn(&mut testbed(args));
        terminal.wait_for("ready");

        terminal.process.signal(libc::SIGINT);
        terminal.wait_for("handled");

        if args.len() > 1 {
            terminal.wait_for("token true");
        }
        terminal.process.signal(libc::SIGINT);
        terminal.type_bytes(b"\n");
        let (status, text) = terminal.finish();

        assert!(text.contains("still here"), "{text:?}");
        assert!(status.signal().is_none(), "{status:?}");
    }
}

// Standard output is a pipe whose reader is already gone.
fn run_with_closed_stdout(args: &[&str]) -> Output {
    let mut fds = [-1; 2];
    // SAFETY: `fds` has room for the two descriptors.
    assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
    // SAFETY: `pipe` returned both descriptors and nothing else owns them.
    let (reader, writer) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
    drop(reader);

    return run_with_stdout(args, Stdio::from(writer));
}

fn run_with_stdout(args: &[&str], stdout: Stdio) -> Output {
    let mut command = testbed(args);
    command
        .stdin(Stdio::null())
        .stdout(stdout)
        .stderr(Stdio::piped());
    let mut process = Process::spawn(&mut command, &[]);
    let status = process.wait();
    let mut stderr = String::new();
    Read::read_to_string(
        &mut process.child().stderr.take().expect("stderr"),
        &mut stderr,
    )
    .expect("read stderr");
    return Output {
        status,
        stdout: String::new(),
        stderr,
    };
}

#[test]
fn closed_stdout_follows_the_broken_pipe_policy() {
    for args in [&["stream"][..], &["--help"][..], &["fill"][..]] {
        let output = run_with_closed_stdout(args);
        ended_by(output.status, libc::SIGPIPE);
        assert_eq!(output.stderr, "", "{args:?}");
    }

    let output = run_with_closed_stdout(&["stream", "--policy", "exit-zero"]);
    assert_eq!(output.code(), 0);
    assert_eq!(output.stderr, "");

    let output = run_with_closed_stdout(&["stream", "--policy", "ignore"]);
    assert_eq!(output.code(), 1);
    assert!(
        output.stderr.starts_with("testbed: Broken pipe"),
        "{}",
        output.stderr
    );

    // An error the handler returns follows the policy without a signal.
    let output = run(&mut testbed(&["fail", "--kind", "broken-pipe"]));
    assert_eq!(output.code(), 141);
    assert_eq!(output.stderr, "");
}

#[test]
fn closed_pipes_other_than_stdout_return_errors() {
    let output = run(&mut testbed(&["pipes"]));

    assert_eq!(output.code(), 0, "{}", output.stderr);
    assert_eq!(
        output.stdout,
        "child=Some(BrokenPipe) socket=Some(BrokenPipe) signal=Some(13)\n"
    );
}

#[test]
fn quitting_the_pager_early_succeeds() {
    let mut terminal = Terminal::spawn(testbed(&["page"]).env("PAGER", "head -n 1"));
    let (status, text) = terminal.finish();

    assert_eq!(status.code(), Some(0), "{status:?}: {text:?}");
    assert_eq!(text.matches("page line").count(), 1, "{text:?}");
    assert!(text.contains("after pager"), "{text:?}");
}

#[test]
fn a_panic_restores_the_terminal_before_its_message() {
    let mut terminal = Terminal::spawn(&mut testbed(&["guard", "--then", "panic"]));
    let (status, text) = terminal.finish();

    assert_eq!(status.code(), Some(1));
    terminal.assert_restored();

    let message = text.find("boom secret-text").expect("panic message");
    let restored = text.find(LEAVE_ALT_SCREEN).expect("restore");
    assert!(restored < message, "{text:?}");
    assert!(
        text.find(SHOW_CURSOR).expect("cursor") < message,
        "{text:?}"
    );
    // Leaving again would move the cursor back over the message.
    assert_eq!(text.matches(LEAVE_ALT_SCREEN).count(), 1, "{text:?}");
}

#[test]
fn a_panic_in_json_mode_prints_only_the_envelope() {
    let mut terminal = Terminal::spawn(&mut testbed(&["guard", "--then", "panic", "--json"]));
    let (status, text) = terminal.finish();

    assert_eq!(status.code(), Some(1));
    terminal.assert_restored();
    assert!(!text.contains("secret-text"), "{text:?}");
    assert!(!text.contains("panicked"), "{text:?}");
    let envelope = text.split_once('{').expect("envelope").1;
    let envelope = format!("{{{envelope}");
    let value: serde_json::Value =
        serde_json::from_str(envelope.trim()).expect("JSON after cleanup");
    assert_eq!(value["error"]["code"], "internal_error");
}

#[test]
fn losing_output_to_a_full_device_fails() {
    for args in [&["fill"][..], &["--help"][..], &["stream"][..]] {
        let full = File::options()
            .write(true)
            .open("/dev/full")
            .expect("/dev/full");
        let output = run_with_stdout(args, Stdio::from(full));

        assert_eq!(output.code(), 1, "{args:?}");
        assert!(
            output.stderr.contains("No space left on device"),
            "{args:?}: {}",
            output.stderr
        );
        assert!(output.stderr.starts_with("testbed: "), "{}", output.stderr);
    }
}

fn failing(args: &[&str]) -> Output {
    let mut all = vec!["fail"];
    all.extend_from_slice(args);
    return run(&mut testbed(&all));
}

#[test]
fn a_failure_is_reported_on_stderr_with_its_code() {
    for (args, code, stderr) in [
        (&[][..], 1, "testbed: it broke\n"),
        (
            &["--hint", "Try again.", "--exit-code", "3"][..],
            3,
            "testbed: it broke\n\nTry again.\n",
        ),
        (
            &["--kind", "cause"][..],
            1,
            "testbed: it broke: disk on fire\n",
        ),
        (
            &["--kind", "usage", "--message", "pick one"][..],
            2,
            "testbed: pick one\n\nUsage: testbed fail [flags]\n\nRun 'testbed fail --help' for details.\n",
        ),
        (&["--kind", "pretty"][..], 1, "x the report\n  | detail\n"),
        (
            &["--message", "a\x1b[31mb\u{202e}c\nsecond\tline"][..],
            1,
            "testbed: a\\x1b[31mb\\u202ec\nsecond\\tline\n",
        ),
    ] {
        let output = failing(args);
        assert_eq!(output.code(), code, "{args:?}");
        assert_eq!(output.stderr, stderr, "{args:?}");
        assert_eq!(output.stdout, "", "{args:?}");
    }

    let silent = failing(&["--kind", "silent"]);
    assert_eq!(silent.code(), 1);
    assert_eq!(silent.stdout, "findings\n");
    assert_eq!(silent.stderr, "");

    let confirm = failing(&["--kind", "confirm"]);
    assert_eq!(confirm.code(), 2);
    assert!(confirm.stderr.contains("pass --yes"), "{}", confirm.stderr);
    assert!(confirm.stderr.contains("--help"), "{}", confirm.stderr);
}

#[test]
fn a_failure_in_json_mode_is_an_envelope() {
    for (args, code, error) in [
        (
            &["--json"][..],
            1,
            serde_json::json!({"code": "internal_error", "message": "it broke"}),
        ),
        (
            &["--json", "--code", "not_found", "--hint", "Look."][..],
            1,
            serde_json::json!({"code": "not_found", "message": "it broke", "hint": "Look."}),
        ),
        (
            &["--json", "--kind", "usage"][..],
            2,
            serde_json::json!({
                "code": "invalid_argument",
                "message": "it broke",
                "hint": "Run 'testbed fail --help' for details."
            }),
        ),
        (
            &["--json", "--kind", "pretty"][..],
            1,
            serde_json::json!({"code": "internal_error", "message": "it broke"}),
        ),
    ] {
        let output = failing(args);
        assert_eq!(output.code(), code, "{args:?}");
        assert_eq!(output.stdout, "", "{args:?}");
        let value: serde_json::Value = serde_json::from_str(&output.stderr).expect("JSON");
        assert_eq!(value["error"], error, "{args:?}");
    }
}

#[test]
fn failure_color_follows_the_terminal() {
    let mut terminal = Terminal::spawn(&mut testbed(&["fail"]));
    let (_, text) = terminal.finish();
    assert!(
        text.contains("\x1b[1;31mtestbed:\x1b[0m it broke"),
        "{text:?}"
    );

    let mut terminal = Terminal::spawn(testbed(&["fail"]).env("NO_COLOR", "1"));
    let (_, text) = terminal.finish();
    assert!(!text.contains('\x1b'), "{text:?}");
}

#[test]
fn piped_output_gets_no_terminal_cleanup_bytes() {
    for then in ["return", "panic", "exit"] {
        let output = run(&mut testbed(&["guard", "--then", then]));
        assert_eq!(output.stdout, "ready\n", "{then}");
        assert!(
            !output.stderr.contains('\x1b'),
            "{then}: {:?}",
            output.stderr
        );
    }

    let mut command = testbed(&["guard", "--then", "busy"]);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut process = Process::spawn(&mut command, &[]);
    let mut stdout = process.child().stdout.take().expect("stdout");
    let mut ready = [0_u8; 6];
    Read::read_exact(&mut stdout, &mut ready).expect("ready");

    process.signal(libc::SIGTERM);
    ended_by(process.wait(), libc::SIGTERM);
    let mut rest = Vec::new();
    Read::read_to_end(&mut stdout, &mut rest).expect("stdout");
    Read::read_to_end(
        &mut process.child().stderr.take().expect("stderr"),
        &mut rest,
    )
    .expect("stderr");
    assert_eq!(rest, b"");
}

#[test]
fn a_finished_run_in_a_pipeline_leaves_the_mode_to_the_next_program() {
    let mut command = testbed(&["guard", "--then", "return"]);
    let mut terminal = Terminal::spawn_with_piped_stdout(&mut command);
    let (status, _) = terminal.finish();

    assert_eq!(status.code(), Some(0));
    assert!(!terminal.mode_is_initial(), "the mode was put back");
}

#[test]
fn a_background_run_does_not_get_stopped_by_the_terminal() {
    let mut terminal = Terminal::spawn(&mut testbed(&["background"]));
    let (status, text) = terminal.finish();

    assert_eq!(status.code(), Some(0));
    assert!(text.contains("background exited Some(0)"), "{text:?}");
}

#[test]
fn a_command_built_at_runtime_behaves_like_a_derived_one() {
    for args in [
        &["--help"][..],
        &["fail", "--help"][..],
        &[][..],
        &["--version"][..],
        &["--version", "--json"][..],
        &["fail", "--hint", "Look."][..],
        &["fail", "--kind", "usage"][..],
        &["fail", "--nope"][..],
        &["fail", "--kind", "nope", "--json"][..],
    ] {
        let derived = run(&mut testbed(args));
        let built = run(testbed(args).env("TESTBED_RUNTIME", "1"));

        assert_eq!(built.code(), derived.code(), "{args:?}");
        assert_eq!(built.stderr, derived.stderr, "{args:?}");
        // The group help also lists the subcommand added at runtime.
        let listed: String = built
            .stdout
            .lines()
            .filter(|line| return !line.trim_start().starts_with("plugin "))
            .map(|line| return format!("{line}\n"))
            .collect();
        assert_eq!(listed, derived.stdout, "{args:?}");
    }

    let plugin = run(testbed(&["plugin"]).env("TESTBED_RUNTIME", "1"));
    assert_eq!(plugin.stdout, "plugin ran\n");
}

/// Runs the testbed with standard output and standard error each on a terminal or a
/// pipe, and returns what reached standard error.
fn standard_error(args: &[&str], stdout_terminal: bool, no_color: bool) -> (String, String) {
    let on_terminal = |stderr_terminal: bool| {
        let terminal = Pty::open(100);
        let mut command = testbed(args);

        if no_color {
            command.env("NO_COLOR", "1");
        }
        command.stdin(Stdio::null());
        command.stdout(if stdout_terminal {
            terminal.stdio()
        } else {
            Stdio::null()
        });
        command.stderr(if stderr_terminal {
            terminal.stdio()
        } else {
            Stdio::piped()
        });
        let mut child = Reaped(command.spawn().expect("spawn testbed"));
        child.wait();

        drop(command);

        let mut piped = String::new();

        if let Some(mut stderr) = child.0.stderr.take() {
            stderr.read_to_string(&mut piped).expect("stderr");
        }

        let shown = terminal.finish().replace('\r', "");
        return if stderr_terminal { shown } else { piped };
    };

    return (on_terminal(true), on_terminal(false));
}

#[test]
fn parse_errors_and_failures_are_colored_alike() {
    for args in [
        &["fail", "--nope"][..],
        &["fail", "--kind", "usage"][..],
        &["fail", "--kind", "nope"][..],
    ] {
        for stdout_terminal in [true, false] {
            let (terminal, piped) = standard_error(args, stdout_terminal, false);
            assert!(!piped.contains('\x1b'), "{args:?}: {piped:?}");
            assert!(
                terminal.starts_with("\x1b[1;31mtestbed:\x1b[0m "),
                "{args:?}: {terminal:?}"
            );
            assert!(
                terminal.ends_with("\n\x1b[2mRun 'testbed fail --help' for details.\x1b[0m\n"),
                "{args:?}: {terminal:?}"
            );
            let stripped = terminal
                .replace("\x1b[1;31m", "")
                .replace("\x1b[2m", "")
                .replace("\x1b[0m", "");
            assert_eq!(stripped, piped, "{args:?}");

            let (terminal, _) = standard_error(args, stdout_terminal, true);
            assert_eq!(terminal, piped, "{args:?}");
        }

        let mut json = args.to_vec();
        json.push("--json");
        let (terminal, _) = standard_error(&json, true, false);
        assert!(!terminal.contains('\x1b'), "{args:?}: {terminal:?}");
    }
}

#[test]
fn an_executable_with_another_file_name_is_still_called_by_its_command_name() {
    for args in [
        &["fail", "--nope"][..],
        &["fail", "--kind", "usage"],
        &["fail", "--help"],
    ] {
        let output = run(testbed(args).arg0("/opt/tools/testbed-v2"));
        let text = format!("{}{}", output.stdout, output.stderr);
        assert!(text.contains("Usage: testbed fail"), "{args:?}: {text}");
        assert!(!text.contains("testbed-v2"), "{args:?}: {text}");
    }
}

#[test]
fn context_goes_before_the_message_and_keeps_the_rest_of_the_failure() {
    let usage = [
        "--kind",
        "usage",
        "--code",
        "bad_day",
        "--hint",
        "Look.",
        "--exit-code",
        "3",
        "--context",
        "while syncing",
    ];
    let text = failing(&usage);
    assert_eq!(text.code(), 3);
    let start = "testbed: while syncing: it broke\n\nUsage: testbed fail";
    assert!(text.stderr.starts_with(start), "{:?}", text.stderr);
    assert!(text.stderr.contains("Look."), "{:?}", text.stderr);

    let json = failing(&[&usage[..], &["--json"]].concat());
    let value: serde_json::Value = serde_json::from_str(&json.stderr).expect("JSON");
    assert_eq!(
        value["error"],
        serde_json::json!({"code": "bad_day", "message": "while syncing: it broke", "hint": "Look."})
    );

    let pretty = ["--kind", "pretty", "--context", "while syncing"];
    assert_eq!(failing(&pretty).stderr, "x the report\n  | detail\n");
    let json = failing(&[&pretty[..], &["--json"]].concat());
    let value: serde_json::Value = serde_json::from_str(&json.stderr).expect("JSON");
    assert_eq!(value["error"]["message"], "while syncing: it broke");

    let output = run_with_closed_stdout(&["fail", "--kind", "broken-pipe", "--context", "writing"]);
    assert_eq!(output.code(), 141, "{}", output.stderr);
    assert_eq!(output.stderr, "");
}

#[test]
fn a_handler_can_ask_for_its_failure_as_json() {
    for (args, code, error) in [
        (
            &["--code", "not_found", "--hint", "Look.", "--exit-code", "3"][..],
            3,
            serde_json::json!({"code": "not_found", "message": "it broke", "hint": "Look."}),
        ),
        (
            &["--kind", "usage"][..],
            2,
            serde_json::json!({
                "code": "invalid_argument",
                "message": "it broke",
                "hint": "Run 'testbed fail --help' for details."
            }),
        ),
        (
            &["--kind", "pretty"][..],
            1,
            serde_json::json!({"code": "internal_error", "message": "it broke"}),
        ),
        (
            &["--kind", "panic"][..],
            1,
            serde_json::json!({
                "code": "internal_error",
                "message": "the program failed unexpectedly"
            }),
        ),
    ] {
        let mut all = vec!["--report-json"];
        all.extend_from_slice(args);
        let output = failing(&all);

        assert_eq!(output.code(), code, "{args:?}: {}", output.stderr);
        assert_eq!(output.stdout, "json=true\n", "{args:?}");
        let value: serde_json::Value = serde_json::from_str(&output.stderr).expect("JSON");
        assert_eq!(value["error"], error, "{args:?}");
    }
}

#[test]
fn asking_for_json_hides_no_panic_after_the_run() {
    const NAME: &str = "asking_for_json_hides_no_panic_after_the_run";

    if pty::scenario().is_some() {
        let app = App::command(clap::Command::new("demo"));
        app.run_from(["demo"], |_, context| {
            context.report_as_json();
            return Ok::<(), Failure>(());
        });
        panic!("after the run");
    }

    let output = run(&mut pty::scenario_command(NAME, "quiet"));
    let text = format!("{}{}", output.stdout, output.stderr);
    assert!(text.contains("after the run"), "{text}");
}

/// The testbed built with `panic = "abort"`, in a target directory of its own.
fn aborting_testbed(args: &[&str]) -> Command {
    let target = Path::new(env!("CARGO_TARGET_TMPDIR")).join("panic-abort");
    let built = Command::new(env!("CARGO"))
        .args(["build", "--offline", "--quiet", "--package", "testbed"])
        .args(["--config", "profile.dev.panic='abort'", "--target-dir"])
        .arg(&target)
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .stdin(Stdio::null())
        .status()
        .expect("cargo");
    assert!(built.success(), "cargo build");

    let mut command = Command::new(target.join("debug/testbed"));
    command.args(args);
    return command;
}

#[test]
fn a_panic_with_abort_is_an_envelope_only_in_json_mode() {
    let panicking = ["fail", "--kind", "panic"];

    let text = run(&mut aborting_testbed(&panicking));
    assert_eq!(text.status.signal(), Some(libc::SIGABRT), "{}", text.stderr);
    assert!(text.stderr.contains("boom secret-text"), "{}", text.stderr);

    for flag in ["--report-json", "--json"] {
        let output = run(aborting_testbed(&panicking).arg(flag));
        assert_eq!(output.code(), 1, "{flag}: {}", output.stderr);
        let value: serde_json::Value = serde_json::from_str(&output.stderr).expect("JSON");
        assert_eq!(value["error"]["code"], "internal_error", "{flag}");
    }
}
