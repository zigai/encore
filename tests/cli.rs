//! Integration tests for `encore::cli`.

use std::ffi::OsString;
use std::io::{self, Write};
#[cfg(unix)]
use std::os::unix::ffi::OsStringExt;

use clap::{CommandFactory, Parser, Subcommand};
use encore::cli::{
    CommandTreeError, EXIT_ERROR, EXIT_OK, EXIT_SIGPIPE, EXIT_USAGE, JsonError, ParseOutcome,
    PrepareOptions, assert_command_tree, exit_code_for_io, is_broken_pipe, parse_from,
    parse_from_with, prepare, validate_command_tree, write_json, write_json_line,
};

#[derive(Debug, Parser)]
#[command(name = "demo", version = "1.2.3", about = "Demo CLI tool")]
struct DemoCli {
    #[arg(long, global = true, help = "Emit JSON output")]
    json: bool,

    #[command(subcommand)]
    command: DemoCommand,
}

#[derive(Debug, Subcommand)]
enum DemoCommand {
    #[command(about = "Inspect a file")]
    Inspect {
        #[arg(help = "Target file path")]
        file: String,
    },
    #[command(about = "Connect to a remote host")]
    Connect {
        #[arg(short = 'h', long = "host", help = "Remote host address")]
        host: String,
    },
    #[command(about = "Manage configuration")]
    Config {
        #[command(subcommand)]
        action: ConfigAction,
    },
}

#[derive(Debug, Subcommand)]
enum ConfigAction {
    #[command(about = "Show active configuration")]
    Show,
}

#[derive(Debug, Parser)]
#[command(name = "note", about = "Default action root CLI")]
struct DefaultRootCli {
    #[arg(help = "Optional note title")]
    title: Option<String>,

    #[command(subcommand)]
    command: Option<DefaultRootSub>,
}

#[derive(Debug, Subcommand)]
enum DefaultRootSub {
    #[command(about = "Manage tags")]
    Tag {
        #[command(subcommand)]
        action: TagAction,
    },
}

#[derive(Debug, Subcommand)]
enum TagAction {
    #[command(about = "List tags")]
    List,
}

#[derive(Debug, Parser)]
#[command(name = "drift")]
struct DriftCli {
    #[command(subcommand)]
    command: DriftCommand,
}

#[derive(Debug, Subcommand)]
enum DriftCommand {
    First {
        #[arg(short = 's', long = "session")]
        session: Option<String>,
    },
    Second {
        #[arg(short = 's', long = "screen")]
        screen: Option<String>,
    },
}

struct FailingWriter {
    kind: io::ErrorKind,
    flushed: bool,
}

impl Write for FailingWriter {
    fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
        return Err(io::Error::new(self.kind, "simulated write failure"));
    }

    fn flush(&mut self) -> io::Result<()> {
        self.flushed = true;
        return Err(io::Error::new(self.kind, "simulated flush failure"));
    }
}

#[test]
fn bare_group_prints_full_help_on_stdout_with_exit_2() {
    let outcome = parse_from::<DemoCli, _, _>(["demo"]);
    let ParseOutcome::Exit(output) = outcome else {
        panic!("expected exit outcome for bare root group");
    };

    assert_eq!(output.exit_code, EXIT_USAGE);
    assert!(
        output.stderr.is_empty(),
        "expected empty stderr, got: {}",
        output.stderr
    );
    assert!(output.stdout.contains("Usage: demo"));
    assert!(output.stdout.contains("inspect"));
    assert!(output.stdout.contains("--help"));
    assert!(!output.stdout.contains("-h, --help"));

    let nested = parse_from::<DemoCli, _, _>(["demo", "config"]);
    let ParseOutcome::Exit(nested_out) = nested else {
        panic!("expected exit outcome for bare nested group");
    };

    assert_eq!(nested_out.exit_code, EXIT_USAGE);
    assert!(nested_out.stderr.is_empty());
    assert!(nested_out.stdout.contains("Usage: demo config"));
    assert!(nested_out.stdout.contains("show"));
}

#[test]
fn bare_group_in_json_mode_emits_structured_stderr_only() {
    let outcome = parse_from::<DemoCli, _, _>(["demo", "--json"]);
    let ParseOutcome::Exit(output) = outcome else {
        panic!("expected exit outcome");
    };

    assert_eq!(output.exit_code, EXIT_USAGE);
    assert!(
        output.stdout.is_empty(),
        "stdout must stay empty in json error mode"
    );

    let parsed: JsonError = serde_json::from_str(&output.stderr).expect("valid json error");
    assert_eq!(parsed.error.code, "usage");
    assert!(
        parsed
            .error
            .hint
            .as_deref()
            .unwrap_or("")
            .contains("demo --help")
    );
}

#[test]
fn explicit_help_and_help_subcommand_help_exit_0_on_stdout() {
    let root_help = parse_from::<DemoCli, _, _>(["demo", "--help"]);
    let ParseOutcome::Exit(out) = root_help else {
        panic!("expected help exit");
    };
    assert_eq!(out.exit_code, EXIT_OK);
    assert!(out.stderr.is_empty());
    assert!(out.stdout.contains("Show help"));

    let json_help = parse_from::<DemoCli, _, _>(["demo", "--json", "--help"]);
    let ParseOutcome::Exit(out) = json_help else {
        panic!("expected help exit even with --json");
    };
    assert_eq!(out.exit_code, EXIT_OK);
    assert!(out.stderr.is_empty());
    assert!(out.stdout.contains("Usage: demo"));

    let help_sub_help = parse_from::<DemoCli, _, _>(["demo", "help", "--help"]);
    let ParseOutcome::Exit(out) = help_sub_help else {
        panic!("expected help exit for `help --help`");
    };
    assert_eq!(out.exit_code, EXIT_OK);
    assert!(out.stderr.is_empty());
    assert!(out.stdout.contains("help"));

    let version_short = parse_from::<DemoCli, _, _>(["demo", "-V"]);
    let ParseOutcome::Exit(ver_out) = version_short else {
        panic!("expected version exit for `-V`");
    };
    assert_eq!(ver_out.exit_code, EXIT_OK);
    assert!(ver_out.stderr.is_empty());
    assert!(ver_out.stdout.contains("1.2.3"));
}

#[test]
fn short_h_remains_free_for_application_flags() {
    let parsed = parse_from::<DemoCli, _, _>(["demo", "connect", "-h", "db.internal"]);
    let ParseOutcome::Parsed(cli) = parsed else {
        panic!("expected `-h` to bind `--host`");
    };

    match cli.command {
        DemoCommand::Connect { host } => assert_eq!(host, "db.internal"),
        other => panic!("unexpected command: {other:?}"),
    }

    let root_short_h = parse_from::<DemoCli, _, _>(["demo", "-h"]);
    let ParseOutcome::Exit(out) = root_short_h else {
        panic!("expected usage error when `-h` is unbound at root");
    };
    assert_eq!(out.exit_code, EXIT_USAGE);
    assert!(out.stdout.is_empty());
    assert!(out.stderr.contains("-h"));
    assert!(out.stderr.contains("Run 'demo --help' for details."));
}

#[test]
fn leaf_missing_argument_emits_concise_stderr_error_not_full_help() {
    let outcome = parse_from::<DemoCli, _, _>(["demo", "inspect"]);
    let ParseOutcome::Exit(output) = outcome else {
        panic!("expected usage error for missing leaf argument");
    };

    assert_eq!(output.exit_code, EXIT_USAGE);
    assert!(output.stdout.is_empty());
    assert!(output.stderr.starts_with("demo: "));
    assert!(output.stderr.contains("\n\nUsage: demo inspect"));
    assert!(
        output
            .stderr
            .ends_with("\n\nRun 'demo inspect --help' for details.\n")
    );
    assert!(!output.stderr.contains("For more information"));
    assert!(!output.stderr.contains("Show help"));
}

#[test]
fn leaf_error_with_json_flag_after_double_dash_stays_human_mode() {
    let outcome = parse_from::<DemoCli, _, _>(["demo", "inspect", "--bogus", "--", "--json"]);
    let ParseOutcome::Exit(output) = outcome else {
        panic!("expected usage error");
    };

    assert_eq!(output.exit_code, EXIT_USAGE);
    assert!(output.stdout.is_empty());
    assert!(output.stderr.starts_with("demo: "));
    assert!(serde_json::from_str::<JsonError>(&output.stderr).is_err());
}

#[test]
fn leaf_error_in_json_mode_emits_structured_stderr_json() {
    let outcome = parse_from::<DemoCli, _, _>(["demo", "inspect", "--json"]);
    let ParseOutcome::Exit(output) = outcome else {
        panic!("expected json usage error");
    };

    assert_eq!(output.exit_code, EXIT_USAGE);
    assert!(output.stdout.is_empty());
    assert!(output.stderr.contains("\n  \"error\": {\n"));

    let parsed: JsonError = serde_json::from_str(&output.stderr).expect("valid json error");
    assert_eq!(parsed.error.code, "usage");
    assert!(!parsed.error.message.is_empty());
    assert_eq!(
        parsed.error.hint.as_deref(),
        Some("Run 'demo inspect --help' for details.")
    );
}

#[test]
fn default_action_root_allows_bare_invocation_while_nested_group_requires_subcommand() {
    let opts = PrepareOptions::new().default_action_root(true);

    let root = parse_from_with::<DefaultRootCli, _, _>(["note"], opts);
    let ParseOutcome::Parsed(parsed) = root else {
        panic!("expected bare root to parse with default_action_root");
    };
    assert!(parsed.title.is_none());
    assert!(parsed.command.is_none());

    let nested = parse_from_with::<DefaultRootCli, _, _>(["note", "tag"], opts);
    let ParseOutcome::Exit(output) = nested else {
        panic!("expected bare nested group to print help and exit 2");
    };
    assert_eq!(output.exit_code, EXIT_USAGE);
    assert!(output.stdout.contains("Usage: note tag"));
    assert!(output.stderr.is_empty());
}

#[test]
fn assert_command_tree_accepts_prepared_tree_and_catches_regressions() {
    let prepared = prepare(DemoCli::command());
    assert_command_tree(&prepared);

    let raw = DemoCli::command();
    let raw_errors = validate_command_tree(&raw).expect_err("unprepared command binds -h to help");
    assert!(raw_errors.iter().any(|err| {
        return matches!(err, CommandTreeError::ShortHelpBound { .. });
    }));

    let drift = prepare(DriftCli::command());
    let drift_errors = validate_command_tree(&drift).expect_err("short flag -s drifts");
    assert!(drift_errors.iter().any(|err| {
        return matches!(err, CommandTreeError::ShortFlagDrift { short: 's', .. });
    }));
}

#[test]
fn json_writers_format_correctly_and_survive_broken_pipe_without_flushing() {
    let mut buf = Vec::new();
    let err_payload = JsonError::with_hint("not_found", "Resource missing", "Check the ID");
    write_json(&mut buf, &err_payload).expect("write pretty json");
    let text = String::from_utf8(buf).expect("utf8");
    assert!(text.contains("{\n  \"error\": {\n"));
    assert!(text.ends_with('\n'));

    let mut ndjson = Vec::new();
    let ok = write_json_line(&mut ndjson, &err_payload).expect("write ndjson line");
    assert!(ok);
    let line = String::from_utf8(ndjson).expect("utf8");
    assert_eq!(line.lines().count(), 1);
    assert!(line.ends_with('\n'));

    let mut broken = FailingWriter {
        kind: io::ErrorKind::BrokenPipe,
        flushed: false,
    };
    write_json(&mut broken, &err_payload).expect("broken pipe is handled safely");
    assert!(!broken.flushed, "must not flush after broken pipe");

    let mut broken_stream = FailingWriter {
        kind: io::ErrorKind::BrokenPipe,
        flushed: false,
    };
    let wrote =
        write_json_line(&mut broken_stream, &err_payload).expect("broken pipe returns Ok(false)");
    assert!(!wrote);
    assert!(!broken_stream.flushed);

    let broken_err = io::Error::new(io::ErrorKind::BrokenPipe, "pipe closed");
    let other_err = io::Error::new(io::ErrorKind::PermissionDenied, "denied");
    assert!(is_broken_pipe(&broken_err));
    assert!(!is_broken_pipe(&other_err));
    assert_eq!(exit_code_for_io(&broken_err), EXIT_SIGPIPE);
    assert_eq!(exit_code_for_io(&other_err), EXIT_ERROR);
}

#[derive(Debug, Parser)]
#[command(name = "optdemo", about = "Demo with global value option")]
struct OptDemoCli {
    #[arg(long, short = 'c', global = true, value_name = "PATH")]
    config: Option<String>,

    #[arg(long, global = true)]
    json: bool,

    #[command(subcommand)]
    command: DemoCommand,
}

fn exit_stdout<T: Parser + std::fmt::Debug>(args: &[&str]) -> String {
    match parse_from::<T, _, _>(args.iter().copied()) {
        ParseOutcome::Exit(out) => {
            assert_eq!(out.exit_code, EXIT_OK);
            return out.stdout;
        }
        ParseOutcome::Parsed(cli) => panic!("expected exit outcome, got {cli:?}"),
    }
}

#[test]
fn help_subcommand_with_trailing_help_shows_named_subcommand_help() {
    let inspect_help = exit_stdout::<DemoCli>(&["demo", "help", "inspect", "--help"]);
    assert!(
        inspect_help.contains("Usage: demo inspect"),
        "got: {inspect_help}"
    );

    let nested_help = exit_stdout::<DemoCli>(&["demo", "help", "config", "show", "--help"]);
    assert!(
        nested_help.contains("Usage: demo config show"),
        "got: {nested_help}"
    );

    let group_help = exit_stdout::<DemoCli>(&["demo", "config", "help", "show", "--help"]);
    assert!(
        group_help.contains("Usage: demo config show"),
        "got: {group_help}"
    );
}

#[test]
fn help_routing_ignores_option_values_named_help_or_subcommand() {
    let root_help = exit_stdout::<OptDemoCli>(&["optdemo", "--help"]);

    assert_eq!(
        exit_stdout::<OptDemoCli>(&["optdemo", "--config", "help", "--help"]),
        root_help
    );
    assert_eq!(
        exit_stdout::<OptDemoCli>(&["optdemo", "-c", "help", "--help"]),
        root_help
    );
    assert_eq!(
        exit_stdout::<OptDemoCli>(&["optdemo", "-chelp", "--help"]),
        root_help
    );
    assert_eq!(
        exit_stdout::<OptDemoCli>(&["optdemo", "--config=help", "--help"]),
        root_help
    );

    let ParseOutcome::Exit(err_out) =
        parse_from::<OptDemoCli, _, _>(["optdemo", "--config", "inspect", "--bogus"])
    else {
        panic!("expected usage error");
    };
    assert_eq!(err_out.exit_code, EXIT_USAGE);
    assert!(
        err_out.stderr.contains("Run 'optdemo --help' for details."),
        "got: {}",
        err_out.stderr
    );

    let ParseOutcome::Exit(sub_err_out) =
        parse_from::<OptDemoCli, _, _>(["optdemo", "--config", "help", "inspect", "--bogus"])
    else {
        panic!("expected usage error on inspect");
    };
    assert_eq!(sub_err_out.exit_code, EXIT_USAGE);
    assert!(
        sub_err_out
            .stderr
            .contains("Run 'optdemo inspect --help' for details."),
        "got: {}",
        sub_err_out.stderr
    );
}

#[cfg(unix)]
#[test]
fn non_utf8_positional_does_not_skip_to_later_help_subcommand() {
    let invalid = OsString::from_vec(vec![0xff]);
    let args = vec![
        OsString::from("optdemo"),
        invalid.clone(),
        OsString::from("help"),
        OsString::from("--help"),
    ];
    let ParseOutcome::Exit(out) = parse_from::<OptDemoCli, _, _>(args) else {
        panic!("expected usage error for invalid UTF-8 positional");
    };
    assert_eq!(out.exit_code, EXIT_USAGE);
    assert!(out.stdout.is_empty(), "got stdout: {}", out.stdout);

    let via_option_args = vec![
        OsString::from("optdemo"),
        OsString::from("--config"),
        invalid,
        OsString::from("help"),
        OsString::from("--help"),
    ];
    let ParseOutcome::Exit(help_out) = parse_from::<OptDemoCli, _, _>(via_option_args) else {
        panic!("expected help exit when invalid UTF-8 is consumed as option value");
    };
    assert_eq!(help_out.exit_code, EXIT_OK);
    assert!(help_out.stdout.contains("Usage: optdemo help"));
}
