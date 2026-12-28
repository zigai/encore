//! Integration tests for `encore_cli::logs`.

#![cfg(all(unix, feature = "logs"))]
#![expect(
    clippy::expect_used,
    reason = "helpers outside test functions fail the test"
)]

#[path = "logs/clear.rs"]
mod clear;
#[path = "logs/follow.rs"]
mod follow;
#[path = "logs/journal.rs"]
mod journal;
#[path = "support/pty.rs"]
mod pty;
#[path = "logs/time.rs"]
mod time;

use std::env;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::slice;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use clap::error::ErrorKind;
use clap::{Arg, ArgAction, Command, Parser, Subcommand, value_parser};
use encore_cli::cli::{ParseOutcome, parse_from};
use encore_cli::logs::{
    self, Console, Error, Layout, Level, LogFile, LogRecord, ParsedLine, Source, Spec,
};
use encore_cli::run::App;
use pty::{Reaped, scenario, scenario_command};
use tempfile::TempDir;

/// 2026-03-10T12:00:00Z
fn now() -> SystemTime {
    return UNIX_EPOCH + Duration::from_secs(1_773_144_000);
}

fn layout() -> Layout {
    return Layout::new().components().clear().now(now());
}

struct Run {
    result: Result<(), Error>,
    out: String,
    err: String,
}

impl Run {
    #[track_caller]
    fn lines(&self) -> Vec<&str> {
        assert!(self.result.is_ok(), "{:?}", self.result);
        return self.out.lines().collect();
    }

    /// The exit code and message of a failed run.
    #[track_caller]
    fn failure(&self) -> (i32, String) {
        let err = self.result.as_ref().expect_err("the run must fail");
        return (err.exit_code(), err.to_string());
    }
}

#[derive(Default)]
struct Terminal {
    input: &'static str,
    input_terminal: bool,
    output_terminal: bool,
    width: usize,
}

fn run_on(layout: &Layout, source: &Source, args: &[&str], terminal: &Terminal) -> Run {
    let mut out = Vec::new();
    let mut err = Vec::new();
    let mut input = terminal.input.as_bytes();

    let matches = layout
        .command()
        .try_get_matches_from([&["logs"], args].concat())
        .expect("arguments parse");
    let result = layout.request(&matches).and_then(|request| {
        let mut console = Console::new(&mut input, &mut out, &mut err)
            .input_terminal(terminal.input_terminal)
            .output_terminal(terminal.output_terminal);
        if terminal.width > 0 {
            console = console.width(terminal.width);
        }
        return request.run(source, &mut console);
    });

    return Run {
        result,
        out: String::from_utf8(out).expect("utf-8 output"),
        err: String::from_utf8(err).expect("utf-8 warnings"),
    };
}

fn run(source: &Source, args: &[&str]) -> Run {
    return run_on(&layout(), source, args, &Terminal::default());
}

fn entry(time: &str, level: &str, message: &str) -> String {
    return format!("{{\"time\":\"{time}\",\"level\":\"{level}\",\"msg\":\"{message}\"}}\n");
}

/// An entry at `second` past 2026-03-10T11:00.
fn at(second: u32, level: &str, message: &str) -> String {
    return entry(&format!("2026-03-10T11:00:{second:02}Z"), level, message);
}

fn log_in(directory: &TempDir, content: &str) -> (PathBuf, Source) {
    let path = directory.path().join("app.log");
    fs::write(&path, content).expect("write");
    let source = Source::file(LogFile::new(&path));
    return (path, source);
}

/// The messages of the printed records, which are the last word of each line.
#[track_caller]
fn messages(run: &Run) -> Vec<String> {
    return run
        .lines()
        .iter()
        .map(|line| return line.split(' ').next_back().unwrap_or_default().to_owned())
        .collect();
}

#[test]
fn filters_apply_before_the_last_records_are_taken() {
    let directory = tempfile::tempdir().expect("tempdir");
    let mut content = at(1, "error", "first") + &at(2, "error", "second");
    content += &at(3, "error", "third");

    for second in 4..30 {
        content += &at(second, "info", "noise");
    }
    let (_, source) = log_in(&directory, &content);

    for args in [
        ["-l", "error", "-n", "2"],
        ["--grep", "error", "--lines", "2"],
        ["--until", "2026-03-10T11:00:03Z", "-n", "2"],
    ] {
        assert_eq!(
            messages(&run(&source, &args)),
            ["second", "third"],
            "{args:?}"
        );
    }
}

#[test]
fn every_filter_selects_the_records_it_names() {
    let directory = tempfile::tempdir().expect("tempdir");
    let content = concat!(
        "{\"level\":\"info\",\"component\":\"Sync\",\"msg\":\"pull\",\"code\":7}\n",
        "{\"level\":\"warning\",\"subsystem\":\"api\",\"msg\":\"Slow\",\"user\":\"ada\"}\n",
        "{\"severity\":50,\"component\":\"store\",\"msg\":\"disk\",\"user\":\"bob\"}\n",
        "{\"msg\":\"bare\"}\n",
    );
    let (_, source) = log_in(&directory, content);
    let selected = |args: &[&str]| {
        let run = run(&source, &[args, &["--json"]].concat());
        return run
            .lines()
            .iter()
            .map(|line| {
                let record: serde_json::Value = serde_json::from_str(line).expect("json");
                return record["msg"].as_str().expect("msg").to_owned();
            })
            .collect::<Vec<_>>();
    };

    assert_eq!(selected(&["-l", "WARNING"]), ["Slow", "disk"]);
    assert_eq!(selected(&["-c", "sync,API"]), ["pull", "Slow"]);
    assert_eq!(
        selected(&[
            "-c",
            "sync",
            "-c",
            "api",
            "--exclude-component",
            "SYNC,store"
        ]),
        ["Slow"]
    );
    assert_eq!(selected(&["--field", "code=7"]), ["pull"]);
    assert_eq!(selected(&["--field", "level=ERROR"]), ["disk"]);
    assert_eq!(selected(&["--field", "level=warn"]), ["Slow"]);
    assert_eq!(selected(&["--field", "level=err"]), ["disk"]);
    assert_eq!(
        selected(&["--field", "level!=Warning"]),
        ["pull", "disk", "bare"]
    );
    for level in ["WARN", "warning", " Warn "] {
        assert_eq!(selected(&["--level", level]), ["Slow", "disk"], "{level:?}");
    }

    assert_eq!(
        selected(&["--field", "user!=ada"]),
        ["pull", "disk", "bare"]
    );
    assert_eq!(
        selected(&["--field", "user!=ada", "--field", "level=error"]),
        ["disk"]
    );
    assert_eq!(selected(&["-g", "slow"]), Vec::<String>::new());
    assert_eq!(selected(&["-g", "slow", "-i"]), ["Slow"]);
    assert_eq!(selected(&["-g", "user=(ada|bob)"]), ["Slow", "disk"]);
    assert_eq!(
        selected(&["-g", "^(pull|bare)$|store", "--invert-match"]),
        ["Slow"]
    );
}

#[test]
fn rotated_files_come_first_and_components_merge_by_time() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path();
    fs::write(path.join("sync.log.10"), at(1, "info", "oldest")).expect("write");
    fs::write(path.join("sync.log.2"), at(3, "info", "older")).expect("write");
    // The last line of a rotated file counts although nothing ends it.
    fs::write(path.join("sync.log.1"), at(5, "info", "old").trim_end()).expect("write");
    fs::write(
        path.join("sync.log"),
        at(7, "info", "new") + "{\"msg\":\"untimed\"}\n",
    )
    .expect("write");
    fs::write(
        path.join("api.log"),
        at(2, "info", "a2") + &at(6, "info", "a6") + &at(8, "info", "a8"),
    )
    .expect("write");
    let source = Source::files([
        LogFile::new(path.join("sync.log")).component("sync"),
        LogFile::new(path.join("api.log")).component("api"),
    ]);

    assert_eq!(
        messages(&run(&source, &["-a"])),
        ["oldest", "a2", "older", "old", "a6", "new", "untimed", "a8"]
    );
    assert_eq!(
        messages(&run(&source, &["-n", "4"])),
        ["a6", "new", "untimed", "a8"]
    );
    assert_eq!(
        messages(&run(&source, &["-c", "api", "-n", "2"])),
        ["a6", "a8"]
    );
}

#[test]
fn a_half_written_line_is_not_shown() {
    let directory = tempfile::tempdir().expect("tempdir");
    let (path, source) = log_in(&directory, &(at(1, "info", "whole") + "{\"msg\":\"ha"));
    let shown = run(&source, &[]);
    assert_eq!(messages(&shown), ["whole"]);
    assert_eq!(shown.err, "");

    fs::write(&path, "complete line\nhalf a li").expect("write");

    let plain = source.plain_text();
    assert_eq!(run(&plain, &[]).lines(), ["complete line"]);

    // A whole record whose writer left out the newline is not half a line.
    fs::write(&path, at(1, "info", "unended").trim_end()).expect("write");
    assert_eq!(messages(&run(&plain, &[])), ["unended"]);
}

#[test]
fn bad_lines_are_reported_and_skipped_without_stopping() {
    const CAP: usize = 4 * 1024 * 1024;
    let directory = tempfile::tempdir().expect("tempdir");
    let sized = |length: usize, message: &str| {
        let frame = format!("{{\"msg\":\"{message}\",\"pad\":\"\"}}");
        let pad = "x".repeat(length - frame.len());
        return format!("{{\"msg\":\"{message}\",\"pad\":\"{pad}\"}}\n").into_bytes();
    };

    let mut content = sized(CAP, "at-cap");
    content.extend(sized(CAP + 1, "over-cap"));
    content.extend(b"{\"msg\":\"\xff\"}\n");
    content.extend(b"not json\n");
    content.extend(b"{\"msg\":\"a\"} trailing\n");
    content.extend(b"[1]\n");
    content.extend(at(1, "info", "after").into_bytes());

    let path = directory.path().join("app.log");
    fs::write(&path, content).expect("write");

    let shown = run(&Source::file(LogFile::new(&path)), &["--json"]);

    let lengths: Vec<usize> = shown.lines().iter().map(|line| return line.len()).collect();
    assert_eq!(lengths, [CAP, at(1, "info", "after").len() - 1]);
    let warnings: Vec<&str> = shown.err.lines().collect();
    assert_eq!(warnings.len(), 5, "{warnings:?}");
    assert_eq!(
        warnings[0],
        format!(
            "warning: skipped {}:2 (exceeds 4194304-byte record cap)",
            path.display()
        )
    );
    assert!(
        warnings[1].ends_with(":3 (malformed JSON record)"),
        "{warnings:?}"
    );
}

#[test]
fn viewing_and_path_create_nothing_and_succeed_without_a_log() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("state/demo/app.log");
    let source = Source::file(LogFile::new(&path));

    for args in [&["-a"][..], &[], &["--json"]] {
        let shown = run(&source, args);
        assert!(shown.lines().is_empty(), "{args:?}");
        assert_eq!(shown.err, "", "{args:?}");
    }

    let text = run(&source, &["path"]);
    assert_eq!(text.lines(), [path.display().to_string()]);
    let json = run(&source, &["path", "--json"]);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&json.out).expect("json"),
        serde_json::json!({ "path": path })
    );
    // `--json` before the subcommand means the same.
    assert_eq!(run(&source, &["--json", "path"]).out, json.out);
    assert!(!directory.path().join("state").exists());

    let several = Source::files([
        LogFile::new("/logs/sync.log").component("sync"),
        LogFile::new("/logs/api.log"),
    ]);
    assert_eq!(
        run(&several, &["path"]).lines(),
        ["sync: /logs/sync.log", "api: /logs/api.log"]
    );
    let json = run(&several, &["path", "--json"]);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&json.out).expect("json"),
        serde_json::json!({ "sync": "/logs/sync.log", "api": "/logs/api.log" })
    );
}

#[test]
fn records_cannot_forge_lines_or_send_escapes() {
    let directory = tempfile::tempdir().expect("tempdir");
    let hostile = "\\n\\u001b[2J\\u0007\\r\\t\\u009b\\u202e";
    let content = format!(
        "{{\"time\":\"{hostile}\",\"level\":\"{hostile}\",\"component\":\"c{hostile}\",\
         \"msg\":\"m{hostile}\",\"k{hostile}\":\"v{hostile}\",\"list\":[\"{hostile}\"]}}\n"
    );
    let (path, source) = log_in(&directory, &content);
    let checked = |source: &Source| {
        let shown = run(source, &["-v"]);
        let lines = shown.lines();
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(
            !lines[0]
                .chars()
                .any(|ch| return ch.is_control() || ch == '\u{202e}'),
            "{lines:?}"
        );

        return lines[0].to_owned();
    };

    let line = checked(&source);
    assert!(line.contains("m\\n\\x1b[2J"), "{line:?}");

    fs::write(&path, "text\x1b]0;title\x07\u{202e}\n").expect("write");

    checked(&source.plain_text());
}

#[test]
fn json_output_is_the_stored_record_without_color_or_text() {
    let directory = tempfile::tempdir().expect("tempdir");
    let stored = [
        r#"{"z":1,"msg":"b\u0041","a":123456789012345678901234567890,"level":"info"}"#,
        r#"{"msg":"spaced" , "list":[ 1.50, {}, [] ], "s":"{\"},:"}"#,
    ];
    let path = directory.path().join("sync.log");
    fs::write(&path, format!("{}\r\n{}\n", stored[0], stored[1])).expect("write");
    let other = directory.path().join("api.log");
    fs::write(&other, "").expect("write");
    let source = Source::files([
        LogFile::new(&path).component("sync"),
        LogFile::new(&other).component("api"),
    ]);
    let terminal = Terminal {
        output_terminal: true,
        width: 20,
        ..Terminal::default()
    };

    let compact = run_on(&layout(), &source, &["--json"], &terminal);
    assert_eq!(
        compact.out,
        stored
            .map(|line| return line.replacen('{', "{\"component\":\"sync\",", 1) + "\n")
            .concat()
    );

    // A file without a component leaves nothing to add.
    let source = Source::files([LogFile::new(&path), LogFile::new(&other)]);
    let compact = run_on(&layout(), &source, &["--json"], &terminal);
    assert_eq!(compact.out, format!("{}\n{}\n", stored[0], stored[1]));

    let pretty = run_on(&layout(), &source, &["--json", "--pretty"], &terminal);
    let expected = r#"{
  "z": 1,
  "msg": "b\u0041",
  "a": 123456789012345678901234567890,
  "level": "info"
}
{
  "msg": "spaced",
  "list": [
    1.50,
    {},
    []
  ],
  "s": "{\"},:"
}
"#;
    assert_eq!(pretty.out, expected);

    fs::write(&path, "plain words\n").expect("write");
    let source = Source::file(LogFile::new(&path).component("sync"));

    let normalized = run_on(&layout(), &source.plain_text(), &["--json"], &terminal);
    assert_eq!(
        normalized.out,
        "{\"component\":\"sync\",\"message\":\"plain words\"}\n"
    );
}

#[test]
fn text_lines_follow_the_standard_layout() {
    let directory = tempfile::tempdir().expect("tempdir");
    let content = concat!(
        "{\"time\":\"2026-03-10T11:59:58Z\",\"level\":\"info\",\"component\":\"daemon\",",
        "\"msg\":\"started\",\"worker\":\"sync\",\"pid\":4120,\"empty\":\"\",\"none\":null}\n",
        "{\"ts\":1773143880,\"lvl\":\"warn\",\"message\":\"falling back\",\"a\":\"x y\",",
        "\"duration_ms\":1400,\"code\":\"disk=full\",\"error\":\"say \\\"no\\\"\"}\n",
        "{\"@timestamp\":1773057600000,\"event\":\"old\",\"duration_us\":12000}\n",
    );
    let (_, source) = log_in(&directory, content);

    assert_eq!(
        run(&source, &["--utc"]).lines(),
        [
            "2026-03-10 11:59:58 INFO  daemon: started worker=sync",
            "2026-03-10 11:58:00 WARN  falling back error=\"say \\\"no\\\"\" code=\"disk=full\" duration_ms=1.4s a=\"x y\"",
            "2026-03-09 12:00:00 INFO  old duration_us=12ms",
        ]
    );
    let verbose = run(&source, &["--utc", "-v", "-g", "started"]);
    assert_eq!(
        verbose.lines(),
        ["11:59:58 INFO  daemon: started empty=\"\" none=null pid=4120 worker=sync"]
    );

    // Only a finite run over today's records leaves the date out.
    let today = run(&source, &["--utc", "-n", "3", "--since", "1h"]);
    assert!(today.lines()[0].starts_with("11:59:58 "), "{}", today.out);
    let all = run(&source, &["--utc", "-a", "--since", "1h"]);
    assert!(all.lines()[0].starts_with("2026-03-10 "), "{}", all.out);

    let relative = run(&source, &["--relative"]);
    let ages: Vec<&str> = relative
        .lines()
        .iter()
        .map(|line| return line.get(..10).expect("age"))
        .collect();
    assert_eq!(ages, ["  just now", "    2m ago", "    1d ago"]);
}

#[test]
fn terminals_get_wrapping_and_pipes_do_not() {
    let directory = tempfile::tempdir().expect("tempdir");
    let content = at(1, "info", "alpha beta gamma delta epsilon zeta");
    let (_, source) = log_in(&directory, &content);
    let terminal = Terminal {
        output_terminal: true,
        width: 34,
        ..Terminal::default()
    };
    let plain = "2026-03-10 11:00:01 INFO  alpha beta gamma delta epsilon zeta";

    let wrapped = run_on(&layout(), &source, &["--utc", "-a", "--no-wrap"], &terminal);
    assert_eq!(strip_color(&wrapped.out), format!("{plain}\n"));
    assert_eq!(run(&source, &["--utc", "-a"]).out, format!("{plain}\n"));

    let wrapped = run_on(&layout(), &source, &["--utc", "-a"], &terminal);
    // The body keeps at least 16 columns, right of the time and level.
    let indent = " ".repeat(26);
    assert_eq!(
        strip_color(&wrapped.out),
        format!(
            "2026-03-10 11:00:01 INFO  alpha beta gamma\n{indent}delta epsilon\n{indent}zeta\n"
        )
    );
}

fn strip_color(text: &str) -> String {
    let mut parts = text.split('\x1b');
    let mut plain = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        plain += part.split_once('m').map_or(part, |(_, rest)| return rest);
    }

    return plain;
}

#[test]
fn invalid_flags_fail_with_the_standard_message_before_any_file_is_opened() {
    // Reading a directory as a log fails, so a usage error shows nothing was opened.
    let directory = tempfile::tempdir().expect("tempdir");
    let source = Source::file(LogFile::new(directory.path()));
    assert_eq!(run(&source, &[]).failure().0, 1);

    let count = "invalid line count: expected an integer from 0 to 100000";
    let component = "invalid component filter: component name cannot be empty";
    let field = "invalid field filter: expected key=value or key!=value";
    let human = "--verbose, --relative, and --no-wrap cannot be used with --json";
    let cases: &[(&[&str], &str)] = &[
        (
            &["--all", "--lines", "5"],
            "--all and --lines cannot be used together",
        ),
        (
            &["-a", "-n", "50"],
            "--all and --lines cannot be used together",
        ),
        (
            &["--watch", "--until", "1h"],
            "--watch and --until cannot be used together",
        ),
        (
            &["--relative", "--utc"],
            "--relative and --utc cannot be used together",
        ),
        (&["--pretty"], "--pretty requires --json"),
        (&["--json", "--verbose"], human),
        (&["--json", "--relative"], human),
        (&["--json", "--no-wrap"], human),
        (&["--ignore-case"], "--ignore-case requires --grep"),
        (&["--invert-match"], "--invert-match requires --grep"),
        (&["--lines", "-1"], count),
        (&["--lines", "1.5"], count),
        (&["--lines", "many"], count),
        (&["--lines", ""], count),
        (&["--lines", "100001"], count),
        (
            &["--since", "1h", "--until", "2h"],
            "invalid time filter: --since must not be after --until",
        ),
        (&["--component", ""], component),
        (&["--component", "a,,b"], component),
        (&["--exclude-component", " "], component),
        (&["--field", "key"], field),
        (&["--field", "=value"], field),
        (&["--field", "!=value"], field),
        (&["--grep", "("], "invalid grep pattern: unclosed group"),
        (
            &["--grep", ""],
            "invalid grep pattern: pattern cannot be empty",
        ),
        (
            &["-n", "1", "path"],
            "flags before 'path' are not accepted; pass them after it",
        ),
    ];

    for (args, message) in cases {
        let shown = run(&source, args);
        assert_eq!(shown.failure(), (2, (*message).to_owned()), "{args:?}");
        assert_eq!((shown.out.as_str(), shown.err.as_str()), ("", ""));
    }

    for level in ["loud", "fatal", ""] {
        let error = layout()
            .command()
            .try_get_matches_from(["logs", "--level", level])
            .expect_err(level);
        assert_eq!(error.kind(), ErrorKind::InvalidValue, "{level:?}");
        let message = error.to_string();
        if !level.is_empty() {
            assert!(
                message.contains("[possible values: trace, debug, info, warn, error]"),
                "{message}"
            );
        }
    }

    for args in [&["-n", "100000"][..], &["-n", "0"], &["-l", "Warning"]] {
        let shown = run(&Source::files([]), args);
        assert!(shown.result.is_ok(), "{args:?}: {:?}", shown.result);
    }
}

struct ClosedPipe;

impl Write for ClosedPipe {
    fn write(&mut self, _bytes: &[u8]) -> io::Result<usize> {
        return Err(io::ErrorKind::BrokenPipe.into());
    }

    fn flush(&mut self) -> io::Result<()> {
        return Err(io::ErrorKind::BrokenPipe.into());
    }
}

#[test]
fn a_closed_pipe_ends_every_output_quietly() {
    let directory = tempfile::tempdir().expect("tempdir");
    let (_, source) = log_in(&directory, &at(1, "info", "one"));
    let layout = layout();

    // Following would go on forever if the closed pipe did not end it.
    for args in [
        &["-a"][..],
        &["-w"],
        &["--json"],
        &["path"],
        &["path", "--json"],
    ] {
        let matches = layout
            .command()
            .try_get_matches_from([&["logs"], args].concat())
            .expect("arguments parse");
        let request = layout.request(&matches).expect("request");
        let mut input = io::empty();
        let mut err = Vec::new();
        let mut out = ClosedPipe;
        let mut console = Console::new(&mut input, &mut out, &mut err);

        let result = request.run(&source, &mut console);

        assert!(result.is_ok(), "{args:?}: {result:?}");
        assert!(err.is_empty(), "{args:?}");
    }
}

#[derive(Debug, Clone)]
struct Demo;

impl Spec for Demo {
    fn layout() -> Layout {
        return Layout::new()
            .component_files()
            .clear()
            .inherited_json()
            .without_short('c');
    }
}

#[derive(Debug, Parser)]
#[command(name = "demo", about = "Demo tool")]
struct DemoCli {
    /// Emit JSON
    #[arg(long, global = true)]
    json: bool,
    /// Config file
    #[arg(short, long, global = true)]
    config: Option<String>,
    #[command(subcommand)]
    command: DemoCommand,
}

#[derive(Debug, Subcommand)]
enum DemoCommand {
    Logs(logs::Args<Demo>),
}

fn demo(args: &[&str]) -> Result<logs::Request, String> {
    return match parse_from::<DemoCli, _, _>([&["demo"], args].concat()) {
        ParseOutcome::Parsed(cli) => {
            let DemoCommand::Logs(logs) = cli.command;
            logs.request().map_err(|err| return err.to_string())
        }
        ParseOutcome::Exit(output) => Err(format!(
            "{}\n{}{}",
            output.exit_code, output.stdout, output.stderr
        )),
    };
}

#[test]
fn derive_commands_run_bare_with_the_global_flags_of_the_app() {
    assert!(!demo(&["logs"]).expect("bare logs").is_json());
    assert!(demo(&["--json", "logs"]).expect("global json").is_json());
    assert!(demo(&["logs", "path", "--json"]).expect("path").is_json());
    assert!(demo(&["logs", "clear", "--component", "a", "-y"]).is_ok());
    demo(&["-c", "x.toml", "logs", "--component", "a"]).expect("the global flag keeps -c");
    assert_eq!(
        demo(&["logs", "--pretty"]).expect_err("validated"),
        "--pretty requires --json"
    );

    let help = demo(&["logs", "--help"]).expect_err("help");
    assert!(help.starts_with("0\n"), "{help}");
    let position = |text: &str| {
        return help
            .find(text)
            .unwrap_or_else(|| panic!("{text} in {help}"));
    };
    let headings = ["\nFlags:", "\nFilter Flags:", "\nOutput Flags:"];
    assert!(headings.map(position).is_sorted(), "{help}");
    assert!(!help.contains("-h,"), "{help}");
}

#[cfg(feature = "testing")]
#[test]
fn the_command_meets_the_cli_contract() {
    use clap::CommandFactory;
    use encore_cli::testing::{Contract, Rule};

    Contract::new(DemoCli::command)
        .allow(Rule::Version)
        .assert();
    Contract::new(|| {
        let layout = Layout::new().components().clear();
        return clap::Command::new("demo")
            .about("Demo tool")
            .subcommand(layout.command());
    })
    .allow(Rule::Version)
    .assert();
}

/// Body of the child processes, which need their own environment.
#[test]
fn logs_scenario() {
    let Some(scenario) = scenario() else {
        return;
    };
    match scenario.as_str() {
        "view" => view_from_environment(),
        other => panic!("unknown scenario {other}"),
    }
}

/// Runs `logs` with the arguments and source named by the environment.
fn view_from_environment() {
    // An underscore stands for a space inside one argument.
    let args = env::var("LOGS_ARGS")
        .expect("arguments")
        .replace('_', "\u{1f}");
    let args: Vec<String> = args
        .split_whitespace()
        .map(|arg| return arg.replace('\u{1f}', " "))
        .collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let source = env::var_os("LOGS_FILE").map_or_else(
        || return Source::journal(logs::Journal::unit("demo.service").user()),
        |path| return Source::file(LogFile::new(path)),
    );
    let terminal = Terminal {
        output_terminal: env::var_os("LOGS_TERMINAL").is_some(),
        width: 200,
        ..Terminal::default()
    };
    let layout = layout();
    let ran = if args.contains(&"-w") {
        journal::follow_until(&layout, &source, &args, "after-handoff")
    } else {
        run_on(&layout, &source, &args, &terminal)
    };

    let failure = ran.result.err().map(|err| {
        return format!("failed {}: {err}", err.exit_code());
    });
    // Markers keep the output apart from that of the test harness.
    println!(
        "\n<out>{}</out><err>{}{}</err>",
        ran.out,
        ran.err,
        failure.unwrap_or_default()
    );
}

/// Runs the scenario in a child with `variables` and returns its output and errors.
fn in_child(args: &str, variables: &[(&str, &Path)]) -> (String, String) {
    let mut command = scenario_command("logs_scenario", "view");
    command.env("LOGS_ARGS", args).env_remove("NO_COLOR");
    command.env_remove("CLICOLOR_FORCE").env("TERM", "xterm");

    for (name, value) in variables {
        command.env(name, value);
    }

    let directory = tempfile::tempdir().expect("tempdir");
    let output = directory.path().join("stdout");
    command.stdout(fs::File::create(&output).expect("create"));
    let mut child = Reaped(command.spawn().expect("spawn"));
    assert!(child.wait().success());

    let text = fs::read_to_string(output).expect("read");
    let part = |name: &str| {
        let (_, rest) = text.split_once(&format!("<{name}>")).expect("start");
        let (part, _) = rest.split_once(&format!("</{name}>")).expect("end");
        return part.to_owned();
    };

    return (part("out"), part("err"));
}

#[test]
fn color_follows_the_environment_before_the_terminal() {
    let directory = tempfile::tempdir().expect("tempdir");
    let (path, _) = log_in(&directory, &at(1, "error", "boom"));
    let colored = |args: &str, extra: &[(&str, &str)]| {
        let mut variables: Vec<(&str, &Path)> = vec![("LOGS_FILE", &path)];
        variables.extend(
            extra
                .iter()
                .map(|(name, value)| return (*name, Path::new(value))),
        );
        let (out, _) = in_child(args, &variables);
        assert!(out.contains("boom"), "{out:?}");

        return out.contains('\x1b');
    };
    let terminal = ("LOGS_TERMINAL", "1");
    let forced = ("CLICOLOR_FORCE", "1");

    assert!(!colored("-a", &[]));
    assert!(colored("-a", &[terminal]));
    assert!(colored("-a", &[forced]));
    assert!(!colored("-a", &[("CLICOLOR_FORCE", "0")]));
    assert!(!colored("-a", &[forced, ("NO_COLOR", "1")]));
    assert!(colored("-a", &[terminal, ("NO_COLOR", "")]));
    assert!(!colored("-a", &[terminal, forced, ("TERM", "dumb")]));
    assert!(!colored("-a --json", &[terminal, forced]));
}

#[test]
fn runner_scenario() {
    let Some(args) = scenario().filter(|_| return env::var_os("LOGS_RUNNER").is_some()) else {
        return;
    };
    let layout = layout();
    let command = Command::new("demo").subcommand(layout.command());
    let code = App::command(command).run_from(args.split(' '), |matches, context| {
        let source = Source::file(LogFile::new("demo.log"));
        let Some((_, matches)) = matches.subcommand() else {
            return Ok(());
        };
        return layout.request(matches)?.run_in(&source, context);
    });
    println!("\n<code>{code}</code>");
}

#[test]
fn the_runner_reports_errors_as_json_for_the_json_flag_of_logs() {
    for args in [
        "demo logs --json --all --lines 5",
        "demo logs clear --json",
        "demo logs --all --lines 5 --json",
    ] {
        let mut command = scenario_command("runner_scenario", args);
        command.env("LOGS_RUNNER", "1").stdin(Stdio::null());
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = Reaped(command.spawn().expect("spawn"));
        let out = io::read_to_string(child.0.stdout.take().expect("stdout")).expect("read");
        let err = io::read_to_string(child.0.stderr.take().expect("stderr")).expect("read");
        assert!(child.wait().success());

        assert!(out.contains("<code>2</code>"), "{args}: {out}");
        let value: serde_json::Value = serde_json::from_str(&err).expect("JSON");
        assert_eq!(value["error"]["code"], "invalid_argument", "{args}: {err}");
    }
}

/// Reads `second|level|component|message|key=value`, where empty parts are left
/// out, and lines that start with a space as continuations.
fn piped(component: Option<&str>, line: &str) -> Option<ParsedLine> {
    if line.starts_with(' ') {
        return Some(ParsedLine::Continuation);
    }
    let mut parts = line.split('|');
    let second = parts.next()?;
    let level = parts.next()?;
    let named = parts.next()?;
    let mut record = LogRecord::new(parts.next()?);

    if !second.is_empty() {
        let second: u64 = second.parse().ok()?;
        // 2026-03-10T11:00:00Z
        record = record.time(UNIX_EPOCH + Duration::from_secs(1_773_140_400 + second));
    }
    if !level.is_empty() {
        record = record.level(level.parse::<Level>().ok()?);
    }
    if !named.is_empty() {
        record = record.component(named);
    }
    for part in parts {
        let (key, value) = part.split_once('=')?;
        record = record.field(key, value);
    }
    // The component of the file reaches the parser.
    if let Some(file) = component {
        record = record.field("file", file);
    }
    return Some(ParsedLine::Record(record));
}

fn parsed_log(directory: &TempDir, content: &str) -> (PathBuf, Source) {
    let (path, source) = log_in(directory, content);
    return (path, source.parser(piped));
}

fn json_lines(run: &Run) -> Vec<serde_json::Value> {
    return run
        .lines()
        .iter()
        .map(|line| return serde_json::from_str(line).expect("json"))
        .collect();
}

#[test]
fn parsed_records_are_filtered_and_printed_like_any_other() {
    let directory = tempfile::tempdir().expect("tempdir");
    let (_, source) = parsed_log(
        &directory,
        "1|info||started|user=ada\r\n2|warn|api|slow|level=7\nnoise\n",
    );

    let text = run(&source, &["--utc"]);
    assert_eq!(
        text.lines(),
        [
            "11:00:01 INFO  started user=ada",
            "11:00:02 WARN  api: slow level=7",
        ]
    );
    assert!(
        text.err.ends_with(":3 (unrecognized record)\n"),
        "{}",
        text.err
    );

    assert_eq!(
        json_lines(&run(&source, &["--json"])),
        [
            serde_json::json!({
                "time": "2026-03-10T11:00:01Z",
                "level": "info",
                "message": "started",
                "user": "ada",
            }),
            // The standard key wins over a field of the same name.
            serde_json::json!({
                "time": "2026-03-10T11:00:02Z",
                "level": "warn",
                "component": "api",
                "message": "slow",
            }),
        ]
    );
    for args in [
        &["-l", "warn"][..],
        &["-c", "api"],
        &["--since", "2026-03-10T11:00:02Z"],
    ] {
        assert_eq!(messages(&run(&source, args)), ["level=7"], "{args:?}");
    }

    assert_eq!(
        messages(&run(&source, &["--field", "user=ada"])),
        ["user=ada"]
    );

    let plain = source.plain_text();
    assert_eq!(run(&plain, &[]).lines()[2], "noise");
}

#[test]
fn records_without_time_or_level_fail_the_filters_that_need_them() {
    let directory = tempfile::tempdir().expect("tempdir");
    let (_, source) = parsed_log(&directory, "|info||untimed\n1|||unleveled\n2|info||whole\n");

    let shown = run(&source, &["--utc"]);
    assert_eq!(
        shown.lines(),
        [
            "INFO  untimed",
            "11:00:01 unleveled",
            "11:00:02 INFO  whole",
        ]
    );
    assert_eq!(
        messages(&run(&source, &["-l", "trace"])),
        ["untimed", "whole"]
    );
    assert_eq!(
        messages(&run(&source, &["--since", "2026-03-10T11:00:00Z"])),
        ["unleveled", "whole"]
    );
}

#[test]
fn parsed_files_and_their_backups_merge_by_time() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path();
    fs::write(path.join("a.log.1"), "1|info||a1\n").expect("write");
    fs::write(path.join("a.log"), "4|info||a4\n").expect("write");
    fs::write(path.join("b.log"), "2|info||b2\n3|info||b3\n").expect("write");
    let source = Source::files([
        LogFile::new(path.join("a.log")).component("a"),
        LogFile::new(path.join("b.log")).component("b"),
    ])
    .parser(piped);

    let records = json_lines(&run(&source, &["--json", "-n", "3"]));

    let shown: Vec<(&str, &str, &str)> = records
        .iter()
        .map(|record| {
            let text = |key: &str| return record[key].as_str().expect("text");
            return (text("message"), text("component"), text("file"));
        })
        .collect();
    assert_eq!(
        shown,
        [("b2", "b", "b"), ("b3", "b", "b"), ("a4", "a", "a")]
    );
}

#[test]
fn continuation_lines_stay_with_their_record() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("app.log");
    // The rotation fell inside the record, and the oldest line lost its start.
    fs::write(
        directory.path().join("app.log.1"),
        " lost start\n1|error||crash\n at one\n",
    )
    .expect("write");

    fs::write(&path, "  at two\n2|info||after\n").expect("write");
    let source = Source::file(LogFile::new(&path)).parser(piped);

    let all = run(&source, &["--utc"]);
    assert_eq!(
        all.lines(),
        [
            " lost start",
            "11:00:01 ERROR crash",
            "                at one",
            "                 at two",
            "11:00:02 INFO  after",
        ]
    );
    assert_eq!(all.err, "");

    // Filtered, matched and counted as one record.
    for args in [&["--grep", "at two"][..], &["-l", "error"], &["-n", "2"]] {
        let records = json_lines(&run(&source, &[args, &["--json"]].concat()));
        assert_eq!(
            records[0]["continuation"],
            serde_json::json!([" at one", "  at two"]),
            "{args:?}"
        );
    }
}

#[test]
fn parsed_records_cannot_forge_lines_or_send_escapes() {
    const HOSTILE: &str = "\x1b[2J\x07\r\t\u{9b}\u{202e}";

    #[expect(clippy::unnecessary_wraps, reason = "the parser's signature")]
    fn hostile(_: Option<&str>, line: &str) -> Option<ParsedLine> {
        if line == "more" {
            return Some(ParsedLine::Continuation);
        }
        let text = |name: &str| return format!("{name}{HOSTILE}\n");
        return Some(ParsedLine::Record(
            LogRecord::new(text("message"))
                .component(text("component"))
                .field(text("key"), text("value"))
                .field("list", vec![text("item")]),
        ));
    }

    let directory = tempfile::tempdir().expect("tempdir");
    let (_, source) = log_in(&directory, "one\nmore\n");
    let source = source.parser(hostile);
    let is_raw = |ch: char| return ch.is_control() || ch == '\u{202e}';

    let text = run(&source, &["-v"]);
    let lines = text.lines();
    assert_eq!(lines.len(), 2, "{lines:?}");
    let json = run(&source, &["--json"]);
    assert_eq!(json.lines().len(), 1);
    for line in lines.iter().chain(&json.lines()) {
        assert!(!line.chars().any(is_raw), "{line:?}");
    }

    // A continuation line is as untrusted as the rest.
    let (_, source) = log_in(&directory, "one\n \x1b[2J\u{202e}\n");
    let shown = run(&source.parser(piped).plain_text(), &[]);
    assert!(
        !shown.out.replace('\n', "").chars().any(is_raw),
        "{:?}",
        shown.out
    );
}

#[test]
fn an_unended_line_that_parses_is_shown_when_nothing_will_follow() {
    let directory = tempfile::tempdir().expect("tempdir");
    let (path, source) = parsed_log(&directory, "1|info||whole\n2|info||unended");
    assert_eq!(messages(&run(&source, &[])), ["whole", "unended"]);

    fs::write(&path, "1|info||whole\n2|in").expect("write");

    let shown = run(&source, &[]);
    assert_eq!(messages(&shown), ["whole"]);
    assert_eq!(shown.err, "");
}

#[test]
fn a_record_stops_growing_at_the_size_cap() {
    let directory = tempfile::tempdir().expect("tempdir");
    let line = format!(" {}\n", "x".repeat(1024 * 1024 - 1));
    let content = "1|info||big\n".to_owned() + &line.repeat(5) + "2|info||after\n";
    let (_, source) = parsed_log(&directory, &content);

    let shown = run(&source, &["--json"]);

    let records = json_lines(&shown);
    assert_eq!(records[0]["continuation"].as_array().map(Vec::len), Some(3));
    assert_eq!(records[1]["message"], "after");
    assert_eq!(shown.err.lines().count(), 2, "{}", shown.err);
}

/// The output of `logs` under a root command with these global flags.
#[track_caller]
fn under_root(layout: &Layout, flags: &[Arg], source: &Source, args: &[&str]) -> Run {
    let root = flags
        .iter()
        .fold(Command::new("demo"), |root, flag| {
            return root.arg(flag.clone().global(true));
        })
        .subcommand(layout.command());
    let matches = root
        .try_get_matches_from([&["demo"], args].concat())
        .expect("arguments parse");
    let (_, matches) = matches.subcommand().expect("logs");
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut input = io::empty();
    let result = layout.request(matches).and_then(|request| {
        let mut console = Console::new(&mut input, &mut out, &mut err);
        return request.run(source, &mut console);
    });

    return Run {
        result,
        out: String::from_utf8(out).expect("utf-8 output"),
        err: String::from_utf8(err).expect("utf-8 warnings"),
    };
}

#[test]
fn a_global_format_flag_selects_json_unless_it_names_a_file() {
    let directory = tempfile::tempdir().expect("tempdir");
    let (_, source) = log_in(&directory, &at(1, "info", "one"));
    let is_json = |flag: Arg, args: &[&str]| {
        let run = under_root(&layout(), &[flag], &source, args);
        assert!(run.result.is_ok(), "{args:?}: {:?}", run.result);
        return run.out.starts_with('{');
    };

    let format = || return Arg::new("format").long("format");
    assert!(is_json(format(), &["--format", "JSON", "logs"]));
    assert!(is_json(format(), &["logs", "--format", "json", "path"]));
    assert!(!is_json(format(), &["logs", "--format", "table"]));
    assert!(is_json(format().default_value("json"), &["logs"]));

    let file = || {
        return Arg::new("output")
            .long("output")
            .value_parser(value_parser!(PathBuf));
    };
    assert!(!is_json(file(), &["--output", "json", "logs"]));
}

#[test]
fn an_inherited_verbose_switch_shows_every_field_and_json_ignores_it() {
    let directory = tempfile::tempdir().expect("tempdir");
    let (_, source) = log_in(&directory, "{\"msg\":\"one\",\"pid\":7}\n");
    let layout = Layout::new().clear().inherited_verbose();
    let verbose = Arg::new("verbose")
        .long("verbose")
        .action(ArgAction::SetTrue);
    let shown = |args: &[&str]| {
        let run = under_root(&layout, slice::from_ref(&verbose), &source, args);
        assert!(run.result.is_ok(), "{args:?}: {:?}", run.result);
        return run.out;
    };

    assert_eq!(shown(&["logs"]), "INFO  one\n");
    assert_eq!(shown(&["--verbose", "logs"]), "INFO  one pid=7\n");
    assert_eq!(shown(&["logs", "--verbose"]), "INFO  one pid=7\n");
    assert_eq!(
        shown(&["logs", "--verbose", "--json"]),
        "{\"msg\":\"one\",\"pid\":7}\n"
    );
    assert!(shown(&["--verbose", "logs", "path"]).ends_with("app.log\n"));
    assert!(shown(&["--verbose", "logs", "clear", "--yes"]).starts_with("Cleared"));

    let command = layout.command();
    let flags: Vec<&str> = command.get_arguments().filter_map(Arg::get_long).collect();
    assert!(flags.contains(&"field"), "{flags:?}");
    assert!(!flags.contains(&"verbose"), "{flags:?}");
}

#[test]
fn hidden_fields_are_left_out_of_compact_text_only() {
    let directory = tempfile::tempdir().expect("tempdir");
    let stored = "{\"msg\":\"one\",\"trace_id\":\"abc\",\"user\":\"ada\"}";
    let (_, source) = log_in(&directory, &format!("{stored}\n"));
    let layout = layout().hidden_fields(["trace_id"]);
    let shown = |args: &[&str]| {
        return run_on(&layout, &source, args, &Terminal::default()).out;
    };

    assert_eq!(shown(&[]), "INFO  one user=ada\n");
    assert_eq!(shown(&["-v"]), "INFO  one trace_id=abc user=ada\n");
    assert_eq!(shown(&["--field", "trace_id=abc"]), "INFO  one user=ada\n");
    assert_eq!(shown(&["--field", "trace_id!=abc"]), "");
    assert_eq!(shown(&["--json"]), format!("{stored}\n"));
}

#[test]
fn hidden_zero_fields_are_left_out_only_while_they_say_nothing() {
    let directory = tempfile::tempdir().expect("tempdir");
    let content = concat!(
        "{\"msg\":\"one\",\"failed\":0,\"partial\":false,\"code\":\"0\",\"kept\":0}\n",
        "{\"msg\":\"two\",\"failed\":2,\"partial\":true,\"code\":\"01\",\"kept\":false}\n",
    );
    let (_, source) = log_in(&directory, content);
    let layout = layout().hidden_zero_fields(["failed", "partial", "code"]);
    let shown = |args: &[&str]| {
        return run_on(&layout, &source, args, &Terminal::default()).out;
    };

    assert_eq!(
        shown(&[]),
        "INFO  one kept=0\nINFO  two code=01 failed=2 kept=false partial=true\n"
    );
    assert_eq!(
        shown(&["-v", "-g", "one"]),
        "INFO  one code=0 failed=0 kept=0 partial=false\n"
    );
}

#[test]
fn a_quoted_value_escapes_its_line_breaks_once() {
    let directory = tempfile::tempdir().expect("tempdir");
    let (_, source) = log_in(
        &directory,
        "{\"msg\":\"crash\",\"trace\":\"line one\\nline two\",\"path\":\"C:\\\\a b\"}\n",
    );

    assert_eq!(
        run(&source, &[]).out,
        "INFO  crash path=\"C:\\\\a b\" trace=\"line one\\nline two\"\n"
    );
}

#[test]
fn a_json_line_read_by_a_parser_is_printed_as_stored() {
    #[expect(clippy::unnecessary_wraps, reason = "the parser's signature")]
    fn parser(_: Option<&str>, line: &str) -> Option<ParsedLine> {
        let level = if line.contains("boom") {
            Level::Error
        } else {
            Level::Info
        };
        return Some(ParsedLine::Record(LogRecord::new("parsed").level(level)));
    }

    let directory = tempfile::tempdir().expect("tempdir");
    let stored = r#"{"z":1,"what":"boo\u006d","n":123456789012345678901234567890}"#;
    let content = format!("{stored}\n{{\"what\":\"calm\"}}\nboom as text\n");
    let (_, source) = log_in(&directory, &content);
    let source = source.parser(parser);

    let compact = run(&source, &["--json"]);
    assert_eq!(
        compact.lines(),
        [
            stored,
            r#"{"what":"calm"}"#,
            r#"{"level":"error","message":"parsed"}"#,
        ]
    );
    let pretty = run(&source, &["--json", "--pretty", "-n", "3"]);
    assert!(
        pretty.out.starts_with(
            "{\n  \"z\": 1,\n  \"what\": \"boo\\u006d\",\n  \"n\": 123456789012345678901234567890\n}\n"
        ),
        "{}",
        pretty.out
    );
    // The line says nothing of a level; the parser does.
    let filtered = run(&source, &["--json", "--level", "error"]);
    assert_eq!(
        filtered.lines(),
        [r#"{"level":"error","message":"parsed"}"#]
    );
    assert_eq!(
        run(&source, &["--level", "info", "-n", "1"]).lines(),
        ["ERROR parsed"]
    );
}
