//! Integration tests for `encore_cli::version` and `--version` handling.

#![expect(clippy::panic, reason = "helpers outside test functions fail the test")]

use std::fmt::Debug;

use clap::{Parser, Subcommand};
use encore_cli::cli::{EXIT_OK, ParseOutcome, PrepareOptions, parse_from_with};
use encore_cli::version::{VersionInfo, version_info_from_build};
use serde_json::{Value, json};

#[derive(Debug, Parser)]
#[command(name = "vcli", propagate_version = true)]
struct PropagatingCli {
    #[arg(long, global = true)]
    json: bool,

    #[command(subcommand)]
    command: PropagatingCommand,
}

#[derive(Debug, Subcommand)]
enum PropagatingCommand {
    Sync,
    #[command(version = "9.0.0")]
    Plugin,
}

#[derive(Debug, Parser)]
#[command(name = "plain", version = "1.2.3")]
struct PlainCli {
    #[arg(long)]
    json: bool,
}

fn version_stdout<T: Parser + Debug>(args: &[&str], info: Option<&VersionInfo>) -> String {
    let mut opts = PrepareOptions::new();

    if let Some(info) = info {
        opts = opts.version(info.clone());
    }

    let ParseOutcome::Exit(out) = parse_from_with::<T, _, _>(args.iter().copied(), opts) else {
        panic!("expected version exit for {args:?}");
    };
    assert_eq!(out.exit_code, EXIT_OK, "{args:?}: {}", out.stderr);
    assert!(out.stderr.is_empty(), "{args:?}: {}", out.stderr);

    return out.stdout;
}

fn release() -> VersionInfo {
    return VersionInfo::new("2.0.0")
        .commit("abc1234")
        .date("2026-12-20")
        .dirty(true);
}

#[test]
fn version_in_json_mode_keeps_the_build_details_in_any_flag_order() {
    let expected = "{\n  \"version\": \"2.0.0\",\n  \"commit\": \"abc1234\",\n  \"date\": \"2026-12-20\",\n  \"dirty\": true\n}\n";

    for args in [
        &["vcli", "--version", "--json"][..],
        &["vcli", "--json", "--version"],
        &["vcli", "--json", "-V"],
        &["vcli", "sync", "--json", "--version"],
        &["vcli", "--version", "--json", "plugin"],
    ] {
        let stdout = version_stdout::<PropagatingCli>(args, Some(&release()));
        assert_eq!(stdout, expected, "{args:?}");
    }
}

#[test]
fn subcommand_with_its_own_version_reports_only_that_version() {
    let stdout = version_stdout::<PropagatingCli>(
        &["vcli", "--json", "plugin", "--version"],
        Some(&release()),
    );

    let parsed: Value = serde_json::from_str(&stdout).expect("valid json");
    assert_eq!(parsed, json!({"version": "9.0.0"}));
}

#[test]
fn app_without_version_info_reports_its_command_version_in_json() {
    let stdout = version_stdout::<PlainCli>(&["plain", "--version", "--json"], None);

    let parsed: Value = serde_json::from_str(&stdout).expect("valid json");
    assert_eq!(parsed, json!({"version": "1.2.3"}));
}

#[test]
fn version_in_text_mode_lists_only_the_known_details() {
    for (info, expected) in [
        (VersionInfo::new("1.2.3"), "vcli 1.2.3\n"),
        (
            VersionInfo::new("1.2.3").commit("abc1234"),
            "vcli 1.2.3 (abc1234)\n",
        ),
        (
            VersionInfo::new("1.2.3")
                .commit("abc1234")
                .dirty(true)
                .date("2026-12-20"),
            "vcli 1.2.3 (abc1234, dirty, 2026-12-20)\n",
        ),
        (
            VersionInfo::new("1.2.3").date("2026-12-20"),
            "vcli 1.2.3 (2026-12-20)\n",
        ),
    ] {
        let stdout = version_stdout::<PropagatingCli>(&["vcli", "--version"], Some(&info));
        assert_eq!(stdout, expected);
    }
}

#[test]
fn version_info_without_build_variables_holds_only_the_package_version() {
    assert_eq!(
        encore_cli::version_info!(),
        VersionInfo::new(env!("CARGO_PKG_VERSION"))
    );
    assert_eq!(
        version_info_from_build("0.3.0", Some(""), Some(""), Some(""), Some("")),
        VersionInfo::new("0.3.0")
    );
}
