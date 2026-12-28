//! Integration tests for `encore_cli::testing`.
#![cfg(feature = "testing")]

#[cfg(unix)]
#[path = "support/pty.rs"]
mod pty;

use std::env;
use std::path::PathBuf;
#[cfg(unix)]
use std::process::Stdio;

use clap::Args as _;
use clap::{
    Arg, ArgAction, ArgMatches, Command, CommandFactory, Parser, Subcommand, ValueEnum,
    value_parser,
};
use encore_cli::cli::PrepareOptions;
#[cfg(feature = "completion")]
use encore_cli::completion::Completion;
use encore_cli::doctor::DoctorArgs;
use encore_cli::run::{App, Failure};
use encore_cli::testing::{Contract, Rule, Violation};
use encore_cli::version::VersionInfo;
#[cfg(unix)]
use pty::{Pty, Reaped};

/// Manage demo jobs.
#[derive(Debug, Parser)]
#[command(name = "demo", version = "1.2.3")]
struct Demo {
    /// Print JSON
    #[arg(long, global = true)]
    json: bool,

    #[command(subcommand)]
    command: DemoCommand,
}

#[derive(Debug, Subcommand)]
enum DemoCommand {
    /// Run a workflow
    ///
    /// A second paragraph makes the long help differ from the short one.
    Run {
        /// Workflow file
        file: PathBuf,
        /// Workflow to start
        #[arg(short, long)]
        workflow: Option<String>,
        /// Listen port
        #[arg(short, long, default_value_t = 8080)]
        port: u16,
        /// Execution mode
        #[arg(long, value_enum, default_value_t = Mode::Fast)]
        mode: Mode,
    },
    /// Inspect jobs
    ///
    /// Jobs are listed from the local queue.
    Jobs {
        #[command(subcommand)]
        action: JobsAction,
    },
    /// Check the local setup
    Doctor,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum Mode {
    Fast,
    Safe,
}

#[derive(Debug, Subcommand)]
enum JobsAction {
    /// List jobs
    #[command(visible_alias = "ls")]
    List {
        /// Include finished jobs
        #[arg(short, long)]
        all: bool,
    },
    /// Connect to a host
    Connect {
        /// Host to reach
        #[arg(short, long)]
        host: String,
    },
}

fn command(name: &'static str) -> Command {
    return Command::new(name).about("Do something");
}

fn app() -> Command {
    return command("app").version("1.0.0");
}

fn switch(name: &'static str) -> Arg {
    return Arg::new(name)
        .long(name)
        .action(ArgAction::SetTrue)
        .help("Change behavior");
}

fn value(name: &'static str) -> Arg {
    return Arg::new(name)
        .long(name)
        .value_name("VALUE")
        .help("Set a value");
}

// A format that `--format json` alone cannot satisfy.
fn pair_format() -> Arg {
    return value("format").value_parser(["table", "json"]).num_args(2);
}

fn violations(factory: impl Fn() -> Command) -> Vec<Violation> {
    return Contract::new(factory).check().err().unwrap_or_default();
}

fn assert_only(violations: &[Violation], rule: Rule, at: &str) {
    assert!(
        !violations.is_empty()
            && violations
                .iter()
                .all(|violation| return violation.rule() == rule && violation.command() == at),
        "expected only {rule:?} on '{at}', got {violations:#?}"
    );
}

// Name, broken CLI, expected rule and the command it is reported on.
type Case = (&'static str, fn() -> Command, Rule, &'static str);

#[test]
fn reports_each_broken_rule_on_its_command() {
    let cases: Vec<Case> = vec![
        (
            "short h bound to help",
            || {
                return app().subcommand(
                    command("run").arg(
                        Arg::new("help")
                            .short('h')
                            .long("help")
                            .action(ArgAction::Help),
                    ),
                );
            },
            Rule::ShortHelp,
            "app run",
        ),
        (
            "short h alias of help",
            || {
                return app().subcommand(
                    command("run").arg(
                        Arg::new("help")
                            .long("help")
                            .short_alias('h')
                            .action(ArgAction::Help),
                    ),
                );
            },
            Rule::ShortHelp,
            "app run",
        ),
        (
            "help flag taken over",
            || return app().subcommand(command("run").arg(switch("help"))),
            Rule::HelpOutput,
            "app run",
        ),
        ("no version", || return command("app"), Rule::Version, "app"),
        (
            "version on -v",
            || {
                return command("app")
                    .version("1.0.0")
                    .disable_version_flag(true)
                    .arg(
                        Arg::new("version")
                            .short('v')
                            .long("version")
                            .action(ArgAction::Version)
                            .help("Print version"),
                    );
            },
            Rule::Version,
            "app",
        ),
        (
            "version handled by the application",
            || return command("app").arg(switch("version").short('V')),
            Rule::Version,
            "app",
        ),
        (
            "letter drift",
            || {
                return app()
                    .subcommand(command("one").arg(value("target").short('t')))
                    .subcommand(command("two").arg(value("tag").short('t')));
            },
            Rule::ShortFlagDrift,
            "app two",
        ),
        (
            "short flag missing on one command",
            || {
                return app()
                    .subcommand(command("one").arg(switch("all").short('a')))
                    .subcommand(command("two").arg(switch("all")));
            },
            Rule::ShortFlagConsistency,
            "app two",
        ),
        (
            "digit short flag",
            || return app().subcommand(command("run").arg(switch("one").short('1'))),
            Rule::ShortFlagLetter,
            "app run",
        ),
        (
            "short negation",
            || return app().subcommand(command("run").arg(switch("no-cache").short('C'))),
            Rule::LongOnlyFlag,
            "app run",
        ),
        (
            "buried doctor",
            || return app().subcommand(command("admin").subcommand(command("doctor"))),
            Rule::DoctorPlacement,
            "app admin doctor",
        ),
        (
            "json and format",
            || {
                return app().subcommand(
                    command("list")
                        .arg(switch("json"))
                        .arg(value("format").value_parser(["table", "json"])),
                );
            },
            Rule::JsonAndFormat,
            "app list",
        ),
        (
            "global json and local format",
            || {
                return app().arg(switch("json").global(true)).subcommand(
                    command("list").arg(value("format").value_parser(["table", "json"])),
                );
            },
            Rule::JsonAndFormat,
            "app list",
        ),
        (
            "negated per-run flag",
            || return app().subcommand(command("run").arg(switch("no-force"))),
            Rule::BooleanNegation,
            "app run",
        ),
        (
            "plain flag",
            || return app().subcommand(command("run").arg(switch("plain"))),
            Rule::PlainFlag,
            "app run",
        ),
        (
            "secret flag",
            || return app().subcommand(command("login").arg(value("token"))),
            Rule::SecretFlag,
            "app login",
        ),
        (
            "secret alias",
            || return app().subcommand(command("login").arg(value("key").alias("password"))),
            Rule::SecretFlag,
            "app login",
        ),
        (
            "redefined global",
            || {
                return app()
                    .arg(switch("verbose").global(true))
                    .subcommand(command("run").arg(switch("verbose")));
            },
            Rule::ShadowedGlobalFlag,
            "app run",
        ),
        (
            "colon name",
            || return app().subcommand(command("db:migrate")),
            Rule::ColonInName,
            "app db:migrate",
        ),
        (
            "colon alias",
            || return app().subcommand(command("migrate").visible_alias("db:migrate")),
            Rule::ColonInName,
            "app migrate",
        ),
        (
            "doctor not second to last",
            || {
                return app()
                    .subcommand(command("doctor"))
                    .subcommand(command("run"));
            },
            Rule::CommandOrder,
            "app",
        ),
        (
            "help not last",
            || return app().subcommand(command("run").display_order(2000)),
            Rule::CommandOrder,
            "app",
        ),
        (
            "alphabetical order",
            || {
                return app()
                    .disable_help_subcommand(true)
                    .next_display_order(None)
                    .subcommand(command("start"))
                    .subcommand(command("abort"));
            },
            Rule::CommandOrder,
            "app",
        ),
        (
            "heading on a short list",
            || {
                return app()
                    .subcommand_help_heading("Tools")
                    .subcommand(command("run"));
            },
            Rule::CommandHeading,
            "app",
        ),
        (
            "lowercase command description",
            || return app().subcommand(Command::new("run").about("run it")),
            Rule::Description,
            "app run",
        ),
        (
            "missing command description",
            || return app().subcommand(Command::new("run")),
            Rule::Description,
            "app run",
        ),
        (
            "lowercase flag description",
            || return app().subcommand(command("run").arg(switch("all").help("`all` of them"))),
            Rule::Description,
            "app run",
        ),
        (
            "missing flag description",
            || {
                return app().subcommand(
                    command("run").arg(Arg::new("all").long("all").action(ArgAction::SetTrue)),
                );
            },
            Rule::Description,
            "app run",
        ),
        (
            "false default in a custom template",
            || {
                return app().subcommand(
                    command("run")
                        .help_template("{all-args}")
                        .arg(value("color").default_value("false")),
                );
            },
            Rule::RedundantDefault,
            "app run",
        ),
        (
            "true and false values in a custom template",
            || {
                return app().subcommand(
                    command("run")
                        .help_template("{all-args}")
                        .arg(value("cache").value_parser(value_parser!(bool))),
                );
            },
            Rule::BooleanValues,
            "app run",
        ),
        (
            "default stated twice",
            || {
                return app().subcommand(
                    command("run").arg(
                        value("jobs")
                            .default_value("4")
                            .help("Job count (default 4)"),
                    ),
                );
            },
            Rule::DuplicateDefault,
            "app run",
        ),
        (
            "stuttering placeholder",
            || return app().subcommand(command("run").arg(value("status").value_name("<status>"))),
            Rule::StutteringPlaceholder,
            "app run",
        ),
        (
            "temporary directory default",
            || {
                let socket = env::temp_dir().join("app.sock").display().to_string();
                return app().subcommand(command("run").arg(value("socket").default_value(socket)));
            },
            Rule::HostPath,
            "app run",
        ),
        (
            "home directory in help",
            || {
                let home = env::home_dir().unwrap().display().to_string();
                return app().subcommand(
                    command("run")
                        .arg(value("socket").help(format!("Socket, usually {home}/app.sock"))),
                );
            },
            Rule::HostPath,
            "app run",
        ),
        (
            "group runs bare",
            || {
                return app().subcommand(
                    command("jobs")
                        .override_help("Manage jobs")
                        .subcommand(command("list")),
                );
            },
            Rule::BareGroup,
            "app jobs",
        ),
        (
            "group with its own flags and an optional subcommand",
            || {
                return app().subcommand(
                    command("jobs")
                        .arg(switch("watch"))
                        .subcommand(command("list")),
                );
            },
            Rule::OptionalSubcommand,
            "app jobs",
        ),
        (
            "help not the last flag",
            || {
                return app().subcommand(
                    command("run")
                        .override_help("Flags:\n      --help  Show help\n      --all   All"),
                );
            },
            Rule::HelpLayout,
            "app run",
        ),
        (
            "custom help lists commands out of order",
            || {
                return app()
                    .override_help("Commands:\n  stop  Stop\n  start  Start\n  help  Help")
                    .subcommand(command("start"))
                    .subcommand(command("stop"));
            },
            Rule::CommandOrder,
            "app",
        ),
        (
            "home directory in custom help",
            || {
                let home = env::home_dir().unwrap().display().to_string();
                return app().subcommand(command("run").override_help(format!("See {home}/app")));
            },
            Rule::HostPath,
            "app run",
        ),
        (
            "unknown flags ignored",
            || return app().ignore_errors(true),
            Rule::UsageError,
            "app",
        ),
        (
            "bare group rejects json as a format",
            || {
                return app().subcommand(
                    command("jobs")
                        .subcommand_required(true)
                        .arg(pair_format())
                        .subcommand(command("list")),
                );
            },
            Rule::JsonError,
            "app jobs",
        ),
    ];

    for (name, factory, rule, at) in cases {
        let found = violations(factory);
        assert!(
            !found.is_empty()
                && found
                    .iter()
                    .all(|violation| return violation.rule() == rule && violation.command() == at),
            "{name}: expected only {rule:?} on '{at}', got {found:#?}"
        );
    }
}

#[test]
fn messages_name_the_flag_and_the_change() {
    let found = violations(|| return app().subcommand(command("login").arg(value("token"))));
    let [violation] = found.as_slice() else {
        panic!("expected one violation, got {found:#?}");
    };

    let text = violation.to_string();
    assert!(text.contains("'app login'"), "{text}");
    assert!(text.contains("'--token'"), "{text}");
    assert!(text.contains("environment variable"), "{text}");
}

#[test]
#[should_panic(expected = "'app' [Version]")]
fn assert_panics_with_violations_of_every_command() {
    Contract::new(|| return command("app").subcommand(command("run").arg(switch("plain"))))
        .assert();
}

#[test]
fn accepts_derived_nested_cli() {
    Contract::new(Demo::command).assert();
}

#[test]
fn accepts_runtime_built_cli_with_version_from_options() {
    let names = vec![String::from("build"), String::from("test")];
    let factory = move || {
        let mut root = command("tasks");
        for name in &names {
            root = root.subcommand(Command::new(name.clone()).about("Run a task"));
        }
        return root;
    };

    Contract::new(factory)
        .prepare_options(PrepareOptions::new().version(VersionInfo::new("2.0.0")))
        .assert();
}

#[test]
fn accepts_pass_through_commands() {
    Contract::new(|| {
        return app()
            .arg(switch("json").global(true))
            .subcommand(
                command("exec").arg(
                    Arg::new("args")
                        .num_args(..)
                        .trailing_var_arg(true)
                        .allow_hyphen_values(true)
                        .help("Command to run"),
                ),
            )
            .subcommand(
                command("forward").arg(
                    Arg::new("args")
                        .num_args(..)
                        .last(true)
                        .help("Arguments for the child"),
                ),
            )
            .subcommand(command("plugin").allow_external_subcommands(true));
    })
    .assert();
}

#[test]
fn accepts_conventions_that_look_like_violations() {
    Contract::new(|| {
        return app()
            .subcommand(
                command("apply")
                    .arg(switch("dry-run").short('n'))
                    .arg(value("version").help("Release to apply"))
                    .arg(value("format").help("Template for each line"))
                    .arg(switch("json"))
                    .arg(value("path").value_name("PATH"))
                    .arg(
                        Arg::new("revision")
                            .long("revision")
                            .help("Revision to apply"),
                    )
                    .arg(value("retries").default_value("0"))
                    .arg(switch("token").help("Print the token"))
                    .arg(value("socket").help("Socket, by default under /tmp")),
            )
            .subcommand(
                command("logs")
                    .arg(value("lines").short('n'))
                    .arg(value("level").short('l')),
            )
            .subcommand(
                command("list")
                    .arg(value("limit").short('l'))
                    .arg(switch("secret-one").short('s').hide(true)),
            )
            .subcommand(command("sync").arg(switch("since").short('s')))
            .subcommand(Command::new("internal").hide(true));
    })
    .assert();
}

#[test]
fn accepts_templated_help_and_defaults_that_encore_leaves_out() {
    Contract::new(|| {
        return app().help_template("{usage}\n\n{all-args}").subcommand(
            command("run")
                .arg(value("color").default_value("false"))
                .arg(value("cache").value_parser(value_parser!(bool))),
        );
    })
    .assert();
}

#[test]
fn accepts_default_action_root() {
    let factory = || {
        return app()
            .arg(Arg::new("title").help("Note to open"))
            .subcommand(command("list"));
    };

    Contract::new(factory)
        .prepare_options(PrepareOptions::new().default_action_root(true))
        .assert();
}

#[test]
fn waiving_a_rule_drops_that_rule_and_no_other() {
    let broken = || return command("app").arg(switch("plain"));
    let found = |rules: &[Rule]| {
        let contract = rules.iter().fold(Contract::new(broken), |contract, &rule| {
            return contract.allow(rule);
        });
        return contract.check().err().unwrap_or_default();
    };

    assert_only(&found(&[Rule::Version]), Rule::PlainFlag, "app");
    assert_only(&found(&[Rule::PlainFlag]), Rule::Version, "app");
    assert!(found(&[Rule::Version, Rule::PlainFlag]).is_empty());
}

#[test]
fn waiving_a_short_listing_heading_keeps_the_one_word_rule() {
    let grouped = |heading: &'static str| {
        return Contract::new(move || {
            return app()
                .subcommand_help_heading(heading)
                .subcommand(command("run"));
        })
        .allow(Rule::CommandHeading)
        .check()
        .err()
        .unwrap_or_default();
    };

    assert!(grouped("Harnesses").is_empty());
    assert_only(&grouped("Git Tools"), Rule::HeadingWords, "app");
}

fn unversioned() -> Command {
    return command("app")
        .arg(pair_format())
        .subcommand(command("list"));
}

#[test]
fn an_app_gives_its_contract_with_its_own_settings() {
    let found = |app: App<ArgMatches>| return app.contract().check().err().unwrap_or_default();
    let version = || return VersionInfo::new("1.0.0");

    App::<Demo>::new().contract().assert();
    assert_only(&found(App::command(command("app"))), Rule::Version, "app");
    assert_only(
        &found(App::command(unversioned()).version(version())),
        Rule::JsonError,
        "app",
    );

    let app = App::command(unversioned())
        .version(version())
        .default_action_root();
    app.contract().assert();
    // The app is still there to run.
    let code = app.run_from(["app", "list"], |_, _| return Ok::<(), Failure>(()));
    assert_eq!(code, 0);
}

#[cfg(feature = "completion")]
#[test]
fn an_app_contract_offers_the_completion_the_app_asks_for() {
    let own = || {
        return app()
            .subcommand(command("list"))
            .subcommand(command("completion"));
    };
    App::command(own()).contract().assert();

    let asking = App::command(own()).completion(Completion::Command);
    let found = asking.contract().check().err().unwrap_or_default();
    assert_only(&found, Rule::Completion, "app");
    asking.contract().allow(Rule::Completion).assert();
}

// Parse errors are colored for a terminal, which the contract must not report.
#[cfg(unix)]
#[test]
fn the_contract_passes_with_standard_error_on_a_terminal() {
    if pty::scenario().is_some() {
        Contract::new(|| return app().subcommand(command("run"))).assert();
        return;
    }

    let terminal = Pty::open(80);
    let mut child = pty::scenario_command(
        "the_contract_passes_with_standard_error_on_a_terminal",
        "contract",
    );
    child
        .env("TERM", "xterm")
        .env_remove("NO_COLOR")
        .env_remove("NOCOLOR");
    child.stderr(terminal.stdio()).stdout(Stdio::null());
    let status = Reaped(child.spawn().expect("spawn test binary")).wait();
    drop(child);

    let text = terminal.finish();
    assert!(status.success(), "{text}");
}

#[test]
fn json_error_check_replaces_the_envelope_check() {
    let factory = || return app().arg(switch("json"));

    Contract::new(factory)
        .json_error_check(|stderr, code| {
            if stderr.contains(code) {
                return Ok(());
            }
            return Err(format!("no {code}"));
        })
        .assert();

    let found = Contract::new(factory)
        .json_error_check(|_, _| return Err(String::from("schema version is missing")))
        .check()
        .err()
        .unwrap_or_default();
    assert_only(&found, Rule::JsonError, "app");
    assert!(found[0].message().contains("schema version is missing"));
}

#[test]
fn prepare_options_change_which_root_is_a_bare_group() {
    let factory = || return app().arg(pair_format()).subcommand(command("list"));

    assert_only(&violations(factory), Rule::JsonError, "app");
    Contract::new(factory)
        .prepare_options(PrepareOptions::new().default_action_root(true))
        .assert();
}

#[test]
fn accepts_doctor_flags_beside_global_flags_of_the_same_value() {
    for short in [None, Some('q')] {
        Contract::new(move || {
            let mut quiet = switch("quiet").global(true);
            if let Some(short) = short {
                quiet = quiet.short(short);
            }
            let doctor = DoctorArgs::<true, true>::augment_args(Command::new("doctor"));
            return app()
                .arg(quiet)
                .arg(switch("json").global(true))
                .subcommand(doctor);
        })
        .assert();
    }
}

#[test]
fn a_doctor_flag_written_by_the_app_still_may_not_shadow_a_global_one() {
    let found = violations(|| {
        return app()
            .arg(switch("quiet").global(true))
            .subcommand(command("doctor").arg(switch("quiet")));
    });

    assert_only(&found, Rule::ShadowedGlobalFlag, "app doctor");
}

#[test]
fn an_app_with_json_errors_off_is_not_asked_for_json_errors() {
    App::command(app().arg(switch("json")).subcommand(command("list")))
        .version(VersionInfo::new("1.0.0"))
        .json_errors(false)
        .contract()
        .assert();
}

#[test]
fn a_flag_action_root_passes_the_contract() {
    Contract::new(|| {
        return app()
            .arg(switch("json"))
            .arg(switch("schema"))
            .subcommand(command("list"));
    })
    .prepare_options(PrepareOptions::new().flag_action_root(true))
    .assert();
}

fn many_commands() -> Command {
    let names = [
        "add", "build", "check", "clean", "copy", "diff", "edit", "fetch", "find", "init", "list",
        "move", "open", "pack", "pull", "push", "show", "sort", "sync", "test",
    ];
    let mut root = app();
    for name in names {
        root = root.subcommand(command(name));
    }
    return root;
}

#[test]
fn command_headings_keep_the_order_within_each_section() {
    Contract::new(many_commands)
        .prepare_options(
            PrepareOptions::new()
                .command_heading("Network", ["fetch", "push"])
                .command_heading("Files", ["add", "copy", "move"]),
        )
        .assert();
}

#[test]
fn a_command_heading_is_checked_for_unknown_names_and_the_heading_rules() {
    let found = Contract::new(many_commands)
        .prepare_options(PrepareOptions::new().command_heading("Network", ["fetch", "gone"]))
        .check()
        .err()
        .unwrap_or_default();
    assert_only(&found, Rule::HeadingCommands, "app");
    assert!(found[0].message().contains("'gone'"), "{found:?}");

    let short = || return app().subcommand(command("list"));
    let found = Contract::new(short)
        .prepare_options(PrepareOptions::new().command_heading("Network", ["list"]))
        .check()
        .err()
        .unwrap_or_default();
    assert_only(&found, Rule::CommandHeading, "app");
}
