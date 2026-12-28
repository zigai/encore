//! Integration tests for `encore_cli::cli`.

#![expect(
    clippy::expect_used,
    clippy::panic,
    reason = "helpers outside test functions fail the test"
)]

#[cfg(unix)]
#[path = "support/pty.rs"]
mod pty;

use std::collections::BTreeMap;
use std::env;
use std::ffi::OsStr;
#[cfg(unix)]
use std::ffi::OsString;
use std::fmt::Debug;
use std::io::{self, Write};
use std::net::SocketAddr;
#[cfg(unix)]
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;
use std::process::Command;
#[cfg(unix)]
use std::process::Stdio;

use clap::builder::TypedValueParser;
use clap::error::ErrorKind;
use clap::{Arg, ArgAction, ArgGroup, CommandFactory, Parser, Subcommand, ValueEnum};
use encore_cli::cli::{
    CommandTreeError, EXIT_ERROR, EXIT_OK, EXIT_SIGPIPE, EXIT_USAGE, ExitOutput, JsonError,
    ParseOutcome, PrepareOptions, assert_command_tree, exit_code_for_io, is_broken_pipe,
    parse_command_from, parse_from, parse_from_with, prepare, validate_command_tree, write_json,
    write_json_line,
};
use encore_cli::version::VersionInfo;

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
    assert_eq!(parsed.error.code, "missing_subcommand");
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
    assert_eq!(parsed.error.code, "invalid_argument");
    assert!(!parsed.error.message.is_empty());
    assert_eq!(
        parsed.error.hint.as_deref(),
        Some("Run 'demo inspect --help' for details.")
    );
}

#[test]
fn default_action_root_allows_bare_invocation_while_nested_group_requires_subcommand() {
    let opts = PrepareOptions::new().default_action_root(true);

    let root = parse_from_with::<DefaultRootCli, _, _>(["note"], opts.clone());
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

fn exit_stdout<T: Parser + Debug>(args: &[&str]) -> String {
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

fn exit_output<T: Parser + Debug>(args: &[&str]) -> ExitOutput {
    match parse_from::<T, _, _>(args.iter().copied()) {
        ParseOutcome::Exit(out) => return out,
        ParseOutcome::Parsed(cli) => panic!("expected exit outcome for {args:?}, got {cli:?}"),
    }
}

fn reports_json<T: Parser + Debug>(args: &[&str]) -> bool {
    let out = exit_output::<T>(args);
    assert_eq!(out.exit_code, EXIT_USAGE, "{args:?}");
    return serde_json::from_str::<JsonError>(&out.stderr).is_ok();
}

fn assert_hint<T: Parser + Debug>(args: &[&str], command: &str) {
    let out = exit_output::<T>(args);
    let hint = format!("Run '{command} --help' for details.");
    assert!(out.stderr.contains(&hint), "{args:?}: {}", out.stderr);
}

#[derive(Debug, Parser)]
#[command(name = "envdemo")]
struct EnvCli {
    #[arg(long, global = true, env = "CARGO_MANIFEST_DIR")]
    root_dir: Option<String>,

    #[command(subcommand)]
    command: EnvCommand,
}

#[derive(Debug, Subcommand)]
enum EnvCommand {
    Group {
        #[arg(long, env = "CARGO_MANIFEST_DIR")]
        group_dir: Option<String>,

        #[command(subcommand)]
        action: ConfigAction,
    },
}

#[test]
fn help_names_environment_variables_without_their_values() {
    let value = env::var("CARGO_MANIFEST_DIR").expect("set by the test runner");

    for args in [
        &["envdemo", "--help"][..],
        &["envdemo"],
        &["envdemo", "group", "--help"],
        &["envdemo", "group"],
        &["envdemo", "group", "show", "--help"],
        &["envdemo", "help", "group"],
    ] {
        let help = exit_output::<EnvCli>(args).stdout;
        assert!(
            help.contains("[env: CARGO_MANIFEST_DIR]"),
            "{args:?}: {help}"
        );
        assert!(!help.contains(&value), "{args:?}: {help}");
    }
}

#[derive(Debug, Parser)]
#[command(name = "wrap")]
struct WrapCli {
    #[arg(long, global = true)]
    retries: Option<u32>,

    #[command(subcommand)]
    command: WrapCommand,
}

#[derive(Debug, Subcommand)]
enum WrapCommand {
    Exec {
        #[arg(long)]
        json: bool,

        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        argv: Vec<String>,
    },
    Relay {
        #[arg(long)]
        json: bool,

        #[arg(allow_hyphen_values = true, num_args = 1..)]
        argv: Vec<String>,
    },
    #[command(allow_missing_positional = true)]
    Run {
        #[arg(long)]
        json: bool,

        target: Option<String>,

        #[arg(required = true, trailing_var_arg = true)]
        argv: Vec<String>,
    },
    #[expect(dead_code, reason = "only the parse outcome is checked")]
    #[command(external_subcommand)]
    External(Vec<String>),
}

#[derive(Debug, Parser)]
#[command(name = "plug")]
struct PluginCli {
    #[arg(long)]
    json: bool,

    #[arg(long)]
    retries: Option<u32>,

    #[command(subcommand)]
    command: PluginCommand,
}

#[derive(Debug, Subcommand)]
enum PluginCommand {
    #[expect(dead_code, reason = "only the parse outcome is checked")]
    #[command(external_subcommand)]
    External(Vec<String>),
}

#[test]
fn json_flag_of_a_wrapped_command_keeps_errors_human() {
    for args in [
        &["wrap", "exec", "--retries", "many", "tool", "--json"][..],
        &["wrap", "exec", "--retries", "many", "tool", "-v", "--json"],
        &["wrap", "relay", "--retries", "many", "tool", "--json"],
        &["wrap", "relay", "--retries", "many", "--quiet", "--json"],
        &["wrap", "run", "--retries", "many", "tool", "--json"],
    ] {
        assert!(!reports_json::<WrapCli>(args), "{args:?}");
    }

    assert!(!reports_json::<PluginCli>(&[
        "plug",
        "--retries",
        "many",
        "tool",
        "--json"
    ]));

    assert!(reports_json::<WrapCli>(&[
        "wrap",
        "exec",
        "--json",
        "--retries",
        "many",
        "tool"
    ]));
    assert!(reports_json::<PluginCli>(&[
        "plug",
        "--json",
        "--retries",
        "many",
        "tool"
    ]));
}

#[test]
fn json_flag_that_the_reached_command_does_not_define_is_ignored() {
    assert!(!reports_json::<DriftCli>(&["drift", "first", "--json"]));
    assert!(!reports_json::<WrapCli>(&["wrap", "--json", "exec"]));
}

#[test]
fn json_flag_with_an_attached_boolean_follows_that_value() {
    assert!(reports_json::<DemoCli>(&["demo", "inspect", "--json=true"]));
    assert!(!reports_json::<DemoCli>(&[
        "demo",
        "inspect",
        "--json",
        "--json=false"
    ]));
}

#[test]
fn json_flag_after_an_unknown_flag_still_counts() {
    assert!(reports_json::<DemoCli>(&[
        "demo", "inspect", "--bogus", "--json"
    ]));
    assert!(reports_json::<WrapCli>(&[
        "wrap", "--bogus", "exec", "--json"
    ]));
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum Format {
    Table,
    Json,
}

#[derive(Debug, Parser)]
#[command(name = "fmt")]
struct FormatCli {
    #[arg(
        short = 'o',
        long,
        global = true,
        value_enum,
        ignore_case = true,
        default_value = "table"
    )]
    format: Format,

    #[command(subcommand)]
    command: FormatCommand,
}

#[derive(Debug, Subcommand)]
enum FormatCommand {
    Show { id: String },
}

#[derive(Debug, Parser)]
#[command(name = "export")]
struct ExportCli {
    #[arg(long, default_value = "json")]
    format: String,
}

#[derive(Debug, Parser)]
#[command(name = "convert")]
struct ConvertCli {
    #[arg(long)]
    json: bool,

    #[arg(long, value_parser = ["yaml", "toml"])]
    format: Option<String>,
}

#[test]
fn format_flag_selects_json_errors_by_its_last_value() {
    for spelling in [
        &["--format", "json"][..],
        &["--format=json"],
        &["--format=JSON"],
        &["-o", "json"],
        &["-ojson"],
        &["-o=json"],
        &["--format", "table", "--format", "json"],
    ] {
        let args = [&["fmt", "show"][..], spelling].concat();
        assert!(reports_json::<FormatCli>(&args), "{args:?}");
    }

    for spelling in [
        &["--format", "table"][..],
        &["--format", "json", "--format", "table"],
    ] {
        let args = [&["fmt", "show"][..], spelling].concat();
        assert!(!reports_json::<FormatCli>(&args), "{args:?}");
    }

    assert!(reports_json::<ExportCli>(&["export", "--bogus"]));
    assert!(!reports_json::<ExportCli>(&[
        "export", "--format", "table", "--bogus"
    ]));
    assert!(reports_json::<ConvertCli>(&[
        "convert", "--json", "--format", "toml", "--bogus"
    ]));
}

#[derive(Debug, Parser)]
#[command(name = "envfmt")]
struct EnvFormatCli {
    #[command(subcommand)]
    command: EnvFormatCommand,
}

#[derive(Debug, Subcommand)]
enum EnvFormatCommand {
    Report {
        #[arg(long, env = "ENCORE_TEST_FORMAT", default_value = "table")]
        format: String,
    },
    Enabled {
        #[arg(long, env = "ENCORE_TEST_JSON_ON")]
        json: bool,
    },
    Disabled {
        #[arg(long, env = "ENCORE_TEST_JSON_OFF")]
        json: bool,
    },
}

#[test]
fn environment_selects_json_errors_when_the_command_line_does_not() {
    if env::var_os("ENCORE_TEST_FORMAT").is_some() {
        assert!(reports_json::<EnvFormatCli>(&[
            "envfmt", "report", "--bogus"
        ]));
        assert!(!reports_json::<EnvFormatCli>(&[
            "envfmt", "report", "--format", "table", "--bogus"
        ]));
        assert!(reports_json::<EnvFormatCli>(&[
            "envfmt", "enabled", "--bogus"
        ]));
        assert!(!reports_json::<EnvFormatCli>(&[
            "envfmt", "disabled", "--bogus"
        ]));

        return;
    }

    let child = Command::new(env::current_exe().expect("test binary path"))
        .args([
            "--exact",
            "environment_selects_json_errors_when_the_command_line_does_not",
        ])
        .env("ENCORE_TEST_FORMAT", "json")
        .env("ENCORE_TEST_JSON_ON", "true")
        .env("ENCORE_TEST_JSON_OFF", "false")
        .output()
        .expect("run test binary");
    let report = String::from_utf8_lossy(&child.stdout);
    assert!(child.status.success(), "{report}");
    assert!(report.contains("1 passed"), "{report}");
}

#[derive(Debug, Parser)]
#[command(name = "many")]
struct ManyValuesCli {
    #[arg(long, num_args = 2)]
    pair: Vec<String>,

    #[arg(long, num_args = 1..)]
    tags: Vec<String>,

    #[arg(long, num_args = 0..=1)]
    #[expect(clippy::option_option, reason = "clap's shape for an optional value")]
    color: Option<Option<String>>,

    #[arg(long, num_args = 0..=1, require_equals = true)]
    #[expect(clippy::option_option, reason = "clap's shape for an optional value")]
    pager: Option<Option<String>>,

    #[command(subcommand)]
    command: DemoCommand,
}

#[test]
fn option_values_named_like_subcommands_keep_the_reported_command() {
    for args in [
        &["many", "--pair", "first", "inspect", "--bogus"][..],
        &["many", "--tags", "first", "second", "inspect", "--bogus"],
        &["many", "--color", "inspect", "--bogus"],
    ] {
        assert_hint::<ManyValuesCli>(args, "many");
    }

    assert_hint::<ManyValuesCli>(&["many", "--pager", "inspect", "--bogus"], "many inspect");
    assert_hint::<ManyValuesCli>(
        &["many", "--pair", "a", "b", "inspect", "--bogus"],
        "many inspect",
    );
}

#[derive(Debug, Parser)]
#[command(name = "solo", args_conflicts_with_subcommands = true)]
struct ConflictCli {
    title: Option<String>,

    #[command(subcommand)]
    command: Option<DefaultRootSub>,
}

#[test]
fn subcommand_after_an_optional_positional_gets_its_own_help_hint() {
    assert_hint::<DefaultRootCli>(
        &["note", "draft", "tag", "list", "--bogus"],
        "note tag list",
    );
    assert_hint::<ConflictCli>(&["solo", "draft", "tag", "list", "--bogus"], "solo");
}

#[derive(Debug, Parser)]
#[command(name = "loud")]
struct VerboseCli {
    #[arg(long, global = true)]
    verbose: bool,

    #[arg(long, global = true)]
    json: bool,

    #[command(subcommand)]
    command: DemoCommand,
}

#[test]
fn group_invoked_with_only_a_flag_prints_its_help() {
    for (bare, flagged) in [
        (
            &["/opt/bin/renamed"][..],
            &["/opt/bin/renamed", "--verbose"][..],
        ),
        (&["loud", "config"], &["loud", "config", "--verbose"]),
    ] {
        let expected = exit_output::<VerboseCli>(bare);
        let out = exit_output::<VerboseCli>(flagged);
        assert_eq!(out, expected, "{flagged:?}");
    }

    let out = exit_output::<VerboseCli>(&["loud", "config", "--verbose", "--json"]);
    assert!(out.stdout.is_empty());
    let parsed: JsonError = serde_json::from_str(&out.stderr).expect("valid json error");
    assert_eq!(parsed.error.code, "missing_subcommand");
    assert_eq!(
        parsed.error.hint.as_deref(),
        Some("Run 'loud config --help' for details.")
    );
}

fn parse_port(value: &str) -> Result<u16, String> {
    return value
        .parse()
        .map_err(|error| return format!("'{value}' is not a port: {error}"));
}

#[derive(Clone)]
struct KeyParser;

impl TypedValueParser for KeyParser {
    type Value = String;

    // Reports without naming the argument, as a parser written by hand may.
    fn parse_ref(
        &self,
        cmd: &clap::Command,
        _arg: Option<&clap::Arg>,
        value: &OsStr,
    ) -> Result<Self::Value, clap::Error> {
        return Err(cmd.clone().error(
            ErrorKind::ValueValidation,
            format!("malformed key {}", value.to_string_lossy()),
        ));
    }
}

fn env_command() -> clap::Command {
    let level = Arg::new("level")
        .long("level")
        .env("ENCORE_TEST_LEVEL")
        .value_parser(["low", "high"]);
    return clap::Command::new("demo")
        .arg(Arg::new("json").long("json").action(ArgAction::SetTrue))
        .arg(level)
        .subcommand(
            clap::Command::new("serve")
                .arg(
                    Arg::new("port")
                        .long("port")
                        .env("ENCORE_TEST_PORT")
                        .value_parser(parse_port),
                )
                .arg(
                    Arg::new("color")
                        .long("color")
                        .env("ENCORE_TEST_COLOR")
                        .action(ArgAction::SetTrue),
                )
                .arg(
                    Arg::new("tags")
                        .long("tags")
                        .env("ENCORE_TEST_TAGS")
                        .value_delimiter(',')
                        .value_parser(["a", "b"]),
                ),
        )
        .subcommand(
            clap::Command::new("sign").arg(
                Arg::new("key")
                    .long("key")
                    .env("ENCORE_TEST_KEY")
                    .value_parser(KeyParser),
            ),
        )
        .subcommand(
            clap::Command::new("open").arg(
                Arg::new("target")
                    .env("ENCORE_TEST_TARGET")
                    .value_parser(parse_port),
            ),
        );
}

fn rejection(args: &[&str]) -> ExitOutput {
    return match parse_command_from(env_command(), args) {
        ParseOutcome::Exit(out) => out,
        ParseOutcome::Parsed(matches) => panic!("expected a rejection, got {matches:?}"),
    };
}

// Runs this test again in a child process that has `variables`, because changing the
// environment of a running test is unsound.
fn in_child_with(test: &str, variables: &[(&str, &str)]) -> bool {
    if env::var_os("ENCORE_TEST_CHILD").is_some() {
        return true;
    }
    let child = Command::new(env::current_exe().expect("test binary path"))
        .args(["--exact", test])
        .env("ENCORE_TEST_CHILD", "1")
        .envs(variables.iter().copied())
        .output()
        .expect("run test binary");
    let report = String::from_utf8_lossy(&child.stdout);
    assert!(child.status.success(), "{report}");
    assert!(report.contains("1 passed"), "{report}");
    return false;
}

#[test]
fn rejected_environment_values_are_not_repeated() {
    let inside = in_child_with(
        "rejected_environment_values_are_not_repeated",
        &[
            ("ENCORE_TEST_PORT", "hunter2-port"),
            ("ENCORE_TEST_TAGS", "a,hunter2-tag"),
            ("ENCORE_TEST_KEY", "hunter2-key"),
            ("ENCORE_TEST_TARGET", "hunter2-target"),
        ],
    );
    if !inside {
        return;
    }

    // Each command has one bad variable or the first one clap reads.
    for (args, variable, argument) in [
        (&["demo", "sign"][..], "ENCORE_TEST_KEY", "--key <value>"),
        (&["demo", "open"], "ENCORE_TEST_TARGET", "[target]"),
        (&["demo", "serve"], "ENCORE_TEST_PORT", "--port <int>"),
        (
            &["demo", "serve", "--port", "1"],
            "ENCORE_TEST_TAGS",
            "--tags <a|b>",
        ),
    ] {
        let message = format!("invalid value in environment variable {variable} for '{argument}'");
        let text = rejection(args);
        assert_eq!(text.exit_code, EXIT_USAGE);
        assert!(text.stderr.contains(&message), "{args:?}: {}", text.stderr);
        assert!(!text.stderr.contains("hunter2"), "{}", text.stderr);

        let mut with_json = args.to_vec();
        with_json.insert(1, "--json");
        let json = rejection(&with_json);
        let parsed: JsonError = serde_json::from_str(&json.stderr).expect("JSON error");
        assert_eq!(parsed.error.code, "invalid_argument");
        assert!(
            parsed.error.message.starts_with(&message),
            "{}",
            json.stderr
        );
        assert!(!json.stderr.contains("hunter2"), "{}", json.stderr);
    }

    let text = rejection(&["demo", "serve", "--port", "1"]);
    assert!(
        text.stderr.contains("[possible values: a, b]"),
        "{}",
        text.stderr
    );
}

#[test]
fn rejected_environment_values_of_parents_and_flags_are_not_repeated() {
    let inside = in_child_with(
        "rejected_environment_values_of_parents_and_flags_are_not_repeated",
        &[
            ("ENCORE_TEST_LEVEL", "hunter2-level"),
            ("ENCORE_TEST_COLOR", "hunter2-color"),
        ],
    );
    if !inside {
        return;
    }

    let parent = rejection(&["demo", "open"]);
    assert!(
        parent.stderr.contains("ENCORE_TEST_LEVEL"),
        "{}",
        parent.stderr
    );
    assert!(!parent.stderr.contains("hunter2"), "{}", parent.stderr);

    let flag = rejection(&["demo", "--level", "low", "serve"]);
    assert!(flag.stderr.contains("ENCORE_TEST_COLOR"), "{}", flag.stderr);
    assert!(!flag.stderr.contains("hunter2"), "{}", flag.stderr);
}

#[test]
fn a_conflict_with_an_environment_value_keeps_its_own_message() {
    let inside = in_child_with(
        "a_conflict_with_an_environment_value_keeps_its_own_message",
        &[("ENCORE_TEST_LEVEL", "low"), ("ENCORE_TEST_QUIET", "true")],
    );
    if !inside {
        return;
    }

    let quiet = Arg::new("quiet")
        .long("quiet")
        .env("ENCORE_TEST_QUIET")
        .action(ArgAction::SetTrue)
        .conflicts_with("level");
    let outcome = parse_command_from(env_command().arg(quiet), ["demo", "serve"]);
    let ParseOutcome::Exit(out) = outcome else {
        panic!("expected a conflict");
    };
    assert!(out.stderr.contains("cannot be used with"), "{}", out.stderr);
}

#[test]
fn rejected_command_line_values_are_still_shown() {
    let inside = in_child_with(
        "rejected_command_line_values_are_still_shown",
        &[
            ("ENCORE_TEST_LEVEL", "low"),
            ("ENCORE_TEST_PORT", "80"),
            ("ENCORE_TEST_TARGET", "80"),
        ],
    );
    if !inside {
        return;
    }

    for args in [
        &["demo", "--level", "typed-value", "serve"][..],
        &["demo", "--level=typed-value", "serve"],
        &["demo", "serve", "--port", "typed-value"],
        &["demo", "open", "typed-value"],
        &["demo", "open", "--", "typed-value"],
    ] {
        let out = rejection(args);
        assert!(
            out.stderr.contains("typed-value"),
            "{args:?}: {}",
            out.stderr
        );
        assert!(
            !out.stderr.contains("environment variable"),
            "{args:?}: {}",
            out.stderr
        );
    }
}

#[test]
fn json_output_escapes_bidirectional_controls_without_changing_the_value() {
    let hostile =
        "a\x7f\u{009b}2J\u{061c}\u{200e}\u{200f}\u{202a}\u{202e}\u{2066}\u{2069}z é \\u202e";
    let value = BTreeMap::from([(hostile.to_owned(), vec![hostile.to_owned()])]);

    let mut pretty = Vec::new();
    write_json(&mut pretty, &value).expect("write");

    let mut line = Vec::new();
    write_json_line(&mut line, &value).expect("write");

    let envelope = JsonError::with_hint("code", hostile, hostile)
        .to_json_pretty()
        .expect("serialize");

    for rendered in [
        String::from_utf8(pretty).expect("utf8"),
        String::from_utf8(line).expect("utf8"),
        envelope,
    ] {
        assert!(
            !rendered
                .chars()
                .any(|ch| return ch != '\n' && ch.is_control()
                    || matches!(
                        ch,
                        '\u{061c}'
                            | '\u{200e}'
                            | '\u{200f}'
                            | '\u{202a}'..='\u{202e}'
                            | '\u{2066}'..='\u{2069}'
                    )),
            "{rendered}"
        );
        let decoded: serde_json::Value = serde_json::from_str(&rendered).expect("valid JSON");
        let text = decoded.to_string();
        assert!(
            text.contains('\u{202e}')
                && text.contains('\u{009b}')
                && text.contains('\x7f')
                && text.contains("é \\\\u202e"),
            "{text}"
        );
    }
}

#[test]
fn a_json_flag_that_takes_a_file_is_not_the_json_switch() {
    let command = clap::Command::new("demo").arg(Arg::new("json").long("json"));

    for args in [
        &["demo", "--json", "out.json", "--bogus"][..],
        &["demo", "--json=1", "--bogus"],
    ] {
        let ParseOutcome::Exit(out) = parse_command_from(command.clone(), args) else {
            panic!("expected a usage error for {args:?}");
        };
        assert!(out.stderr.starts_with("demo: "), "{args:?}: {}", out.stderr);
    }

    let defaulted =
        clap::Command::new("demo").arg(Arg::new("json").long("json").default_value("report.json"));
    let ParseOutcome::Exit(out) = parse_command_from(defaulted, ["demo", "--bogus"]) else {
        panic!("expected a usage error");
    };
    assert!(out.stderr.starts_with("demo: "), "{}", out.stderr);
}

#[test]
fn a_long_flag_keeps_its_short_flag_outside_logs_and_hidden_commands() {
    let switch = |long: &'static str| {
        return Arg::new(long).long(long).action(ArgAction::SetTrue);
    };
    let command = |name: &'static str| return clap::Command::new(name);

    let consistent = prepare(
        command("app")
            .subcommand(command("one").arg(switch("lines").short('l')))
            .subcommand(command("logs").arg(switch("lines").short('n')))
            .subcommand(command("old").hide(true).arg(switch("lines")))
            .subcommand(command("two").arg(switch("lines").hide(true))),
    );
    assert_eq!(validate_command_tree(&consistent), Ok(()));

    let inconsistent = prepare(
        command("app")
            .subcommand(command("one").arg(switch("all")))
            .subcommand(command("two").arg(switch("all").short('a'))),
    );
    assert_eq!(
        validate_command_tree(&inconsistent),
        Err(vec![CommandTreeError::ShortFlagInconsistency {
            long: "all".to_owned(),
            command: "app one".to_owned(),
            found: None,
            expected: 'a',
            expected_command: "app two".to_owned(),
        }])
    );
}

#[test]
fn usage_lines_name_the_command_not_the_executable() {
    let app = || {
        return clap::Command::new("demo")
            .subcommand(clap::Command::new("run").arg(clap::Arg::new("file").required(true)));
    };
    let output = |command: clap::Command, args: &[&str]| {
        let mut line = vec!["/opt/tools/demo-v2"];
        line.extend_from_slice(args);
        let ParseOutcome::Exit(output) = parse_command_from(command, line) else {
            panic!("expected an early exit");
        };
        return format!("{}{}", output.stdout, output.stderr);
    };

    for args in [&["run"][..], &["run", "--bogus"], &["run", "--help"], &[]] {
        let text = output(app(), args);
        assert!(text.contains("Usage: demo "), "{args:?}: {text}");
        assert!(!text.contains("demo-v2"), "{args:?}: {text}");

        let text = output(app().bin_name("chosen"), args);
        assert!(text.contains("Usage: chosen "), "{args:?}: {text}");
    }
}

#[test]
fn a_rejected_value_cannot_send_control_sequences() {
    let command =
        clap::Command::new("demo").arg(clap::Arg::new("size").long("size").value_parser(["small"]));

    let ParseOutcome::Exit(output) =
        parse_command_from(command, ["demo", "--size", "a\rb\u{202e}c"])
    else {
        panic!("expected a usage error");
    };

    assert!(
        !output.stderr.contains(['\r', '\u{202e}']),
        "{:?}",
        output.stderr
    );
    assert!(
        output.stderr.contains("a\\rb\\u202ec"),
        "{:?}",
        output.stderr
    );
}

#[test]
fn a_command_that_refuses_color_gets_none_on_errors() {
    if env::var_os("ENCORE_TEST_NEVER_COLOR").is_some() {
        for choice in [clap::ColorChoice::Auto, clap::ColorChoice::Never] {
            let command = clap::Command::new("demo").color(choice);
            let ParseOutcome::Exit(output) = parse_command_from(command, ["demo", "--bogus"])
            else {
                panic!("expected a usage error");
            };
            let text = output.stderr.replace('\x1b', "ESC");
            io::stderr().write_all(text.as_bytes()).expect("stderr");
        }

        return;
    }
    #[cfg(unix)]
    {
        let terminal = pty::Pty::open(100);
        let mut child = pty::scenario_command(
            "a_command_that_refuses_color_gets_none_on_errors",
            "never-color",
        );
        child
            .env("ENCORE_TEST_NEVER_COLOR", "1")
            .env("TERM", "xterm")
            .env_remove("NO_COLOR")
            .env_remove("NOCOLOR")
            .stdout(Stdio::null())
            .stderr(terminal.stdio());
        let status = pty::Reaped(child.spawn().expect("spawn test binary")).wait();
        drop(child);

        let text = terminal.finish();
        assert!(status.success(), "{text}");
        assert_eq!(text.matches("ESC[1;31mdemo:").count(), 1, "{text}");
        assert_eq!(
            text.matches("demo: ").count() + text.matches("demo:ESC").count(),
            2,
            "{text}"
        );
    }
}

#[derive(Debug, Parser)]
#[command(name = "serve")]
struct ServeCli {
    #[command(subcommand)]
    command: ServeCommand,
}

#[derive(Debug, Subcommand)]
enum ServeCommand {
    Start {
        config: PathBuf,

        #[arg(short, long)]
        listen_addr: SocketAddr,

        #[arg(long, conflicts_with = "slow")]
        fast: bool,

        #[arg(short, long)]
        slow: Option<u32>,
    },
    #[command(group(ArgGroup::new("source").required(true).args(["url", "file"])))]
    Fetch {
        #[arg(long)]
        url: Option<String>,

        file: Option<PathBuf>,
    },
}

#[test]
fn errors_name_arguments_as_help_does() {
    for (args, expected) in [
        (
            &["serve", "start"][..],
            &["\n  --listen-addr <address>", "\n  <config>"][..],
        ),
        (
            &["serve", "start", "c", "--listen-addr", "<LISTEN_ADDR>"],
            &["invalid value '<LISTEN_ADDR>' for '--listen-addr <address>'"],
        ),
        (
            &["serve", "start", "c", "--listen-addr"],
            &["a value is required for '--listen-addr <address>'"],
        ),
        (
            &["serve", "start", "c", "--fast", "--slow", "1"],
            &["'--fast'", "'--slow <int>'"],
        ),
        (&["serve", "fetch"], &["\n  <--url <value>|[file]>"]),
        (
            &["serve", "start", "c", "<CONFIG>"],
            &["unexpected argument '<CONFIG>'"],
        ),
    ] {
        let out = exit_output::<ServeCli>(args);
        let (message, _) = out.stderr.split_once("Usage:").expect("usage");
        for part in expected {
            assert!(message.contains(part), "{args:?}: {message}");
        }
    }
}

#[derive(Debug, Parser)]
#[command(name = "out")]
struct OutputCli {
    #[command(subcommand)]
    command: OutputCommand,
}

#[derive(Debug, Subcommand)]
enum OutputCommand {
    Show {
        #[arg(short, long, value_parser = ["table", "json"])]
        output: Option<String>,
    },
    Save {
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
}

#[test]
fn an_output_flag_selects_json_errors_only_when_it_lists_json() {
    for spelling in [&["-o", "json"][..], &["--output=json"]] {
        let args = [&["out", "show"][..], spelling, &["--bogus"]].concat();
        assert!(reports_json::<OutputCli>(&args), "{args:?}");
    }

    assert!(!reports_json::<OutputCli>(&[
        "out", "save", "--output", "json", "--bogus"
    ]));
}

#[derive(Debug, Parser)]
#[command(name = "tool")]
struct GroupJsonCli {
    #[command(subcommand)]
    command: GroupJsonCommand,
}

#[derive(Debug, Subcommand)]
enum GroupJsonCommand {
    Jobs {
        #[command(subcommand)]
        command: JobCommand,
    },
}

#[derive(Debug, Subcommand)]
enum JobCommand {
    List {
        #[arg(long)]
        json: bool,
    },
    Wipe,
}

#[test]
fn json_on_a_group_counts_when_a_command_below_it_takes_it() {
    for args in [
        &["tool", "--json"][..],
        &["tool", "jobs", "--json"],
        &["tool", "--json", "jobs"],
    ] {
        assert!(reports_json::<GroupJsonCli>(args), "{args:?}");
    }

    for args in [
        &["tool", "jobs", "--json=false"][..],
        &["tool", "jobs", "--", "--json"],
        &["tool", "--json", "jobs", "wipe"],
    ] {
        assert!(!reports_json::<GroupJsonCli>(args), "{args:?}");
    }
}

fn prepared_exit(args: &[&str], options: PrepareOptions) -> ExitOutput {
    return match parse_from_with::<DemoCli, _, _>(args.iter().copied(), options) {
        ParseOutcome::Exit(out) => out,
        ParseOutcome::Parsed(parsed) => panic!("expected output for {args:?}, got {parsed:?}"),
    };
}

#[test]
fn with_json_errors_off_json_flags_leave_errors_as_text() {
    let options = PrepareOptions::new().json_errors(false);

    for args in [
        &["demo", "inspect", "--json"][..],
        &["demo", "config", "--json"],
    ] {
        let out = prepared_exit(args, options.clone());
        assert!(
            serde_json::from_str::<JsonError>(&out.stderr).is_err(),
            "{args:?}: {}",
            out.stderr
        );
    }

    let version = options.version(VersionInfo::new("9.9.9"));
    let out = prepared_exit(&["demo", "--version", "--json"], version);
    let parsed: serde_json::Value = serde_json::from_str(&out.stdout).expect("JSON version");
    assert_eq!(parsed["version"], "9.9.9");
}

#[derive(Debug, Parser)]
#[command(name = "lets")]
struct FlagRootCli {
    #[arg(long)]
    schema: bool,

    #[command(subcommand)]
    command: Option<FlagRootCommand>,
}

#[derive(Debug, Subcommand)]
enum FlagRootCommand {
    Run,
}

#[test]
fn a_flag_action_root_shows_help_bare_and_runs_with_flags_alone() {
    let options = PrepareOptions::new().flag_action_root(true);
    let run = |args: &[&str]| {
        return parse_from_with::<FlagRootCli, _, _>(args.iter().copied(), options.clone());
    };

    assert!(matches!(
        run(&["lets", "--schema"]),
        ParseOutcome::Parsed(FlagRootCli { schema: true, .. })
    ));
    let ParseOutcome::Exit(bare) = run(&["lets"]) else {
        panic!("a bare root ran");
    };
    assert_eq!(bare.exit_code, EXIT_USAGE);
    assert!(bare.stderr.is_empty(), "{}", bare.stderr);
    assert!(
        bare.stdout.contains("Usage: lets [command] [flags]"),
        "{}",
        bare.stdout
    );
}
