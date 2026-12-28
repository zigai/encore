//! Integration tests for the help that `encore_cli::cli` renders.
//!
//! Standard output is not a terminal here, so help is 100 columns wide and plain.

#![expect(clippy::panic, reason = "helpers outside test functions fail the test")]

use std::env;
use std::fmt::Debug;
use std::path::PathBuf;

use clap::{Arg, ArgAction, ArgGroup, Command, CommandFactory, Parser, Subcommand, ValueEnum};
use encore_cli::cli::{
    EXIT_OK, EXIT_USAGE, ExitOutput, ParseOutcome, PrepareOptions, parse_command_from, parse_from,
    render_help,
};

#[derive(Debug, Parser)]
#[command(name = "shop", about = "Run the shop")]
struct Shop {
    /// Print JSON
    #[arg(long, global = true)]
    json: bool,

    #[command(subcommand)]
    command: ShopCommand,
}

#[derive(Debug, Subcommand)]
enum ShopCommand {
    /// Take in new stock
    #[command(visible_alias = "in")]
    Receive {
        /// Delivery to take in
        delivery: String,

        /// Shelf to fill
        shelf: Option<String>,

        /// Count without storing
        #[arg(short = 'n', long, visible_alias = "check")]
        dry_run: bool,

        /// Where it is stored
        #[arg(long, value_enum, default_value_t = Room::Cold)]
        room: Room,

        /// Label format
        #[arg(long, value_parser = ["plain", "barcode"])]
        labels: Option<String>,

        /// Boxes handled at once
        #[arg(long, default_value_t = 8)]
        batch: u32,

        /// Boxes to skip
        #[arg(long, default_value_t = 0)]
        skip: u32,

        /// Manifest to read
        #[arg(long)]
        manifest: Option<PathBuf>,

        /// Internal switch
        #[arg(long, hide = true)]
        secret_door: bool,
    },
    #[command(hide = true)]
    Audit,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum Room {
    Cold,
    Dry,
    #[value(hide = true)]
    Vault,
}

fn exit<T: Parser + Debug>(args: &[&str]) -> ExitOutput {
    return match parse_from::<T, _, _>(args.iter().copied()) {
        ParseOutcome::Exit(output) => output,
        ParseOutcome::Parsed(parsed) => panic!("expected output for {args:?}, got {parsed:?}"),
    };
}

fn built(command: Command, args: &[&str]) -> ExitOutput {
    return match parse_command_from(command, args) {
        ParseOutcome::Exit(output) => output,
        ParseOutcome::Parsed(parsed) => panic!("expected output for {args:?}, got {parsed:?}"),
    };
}

// The rows of one section, which a blank line ends.
fn section<'help>(help: &'help str, title: &str) -> Vec<&'help str> {
    return help
        .lines()
        .skip_while(|line| return *line != title)
        .skip(1)
        .take_while(|line| return !line.is_empty())
        .collect();
}

#[test]
fn lists_everything_visible_and_nothing_hidden() {
    let root = exit::<Shop>(&["shop", "--help"]).stdout;
    assert_eq!(
        root,
        "Run the shop

Usage: shop <command> [flags]

Commands:
  receive, in  Take in new stock
  help         Show help for a command

Flags:
  --json       Print JSON
  --help       Show help
"
    );

    let receive = exit::<Shop>(&["shop", "receive", "--help"]).stdout;
    assert_eq!(
        receive,
        "Take in new stock

Usage: shop receive <delivery> [shelf] [flags]

Arguments:
  <delivery>                    Delivery to take in
  [shelf]                       Shelf to fill

Flags:
  -n, --dry-run                 Count without storing [aliases: --check]
      --room <cold|dry>         Where it is stored [default: cold]
      --labels <plain|barcode>  Label format
      --batch <int>             Boxes handled at once [default: 8]
      --skip <int>              Boxes to skip
      --manifest <path>         Manifest to read

Global Flags:
      --json                    Print JSON
      --help                    Show help
"
    );
}

#[test]
fn inherited_flags_are_listed_once_under_global_flags() {
    let command = Command::new("tree")
        .arg(
            Arg::new("profile")
                .long("profile")
                .global(true)
                .help("Profile"),
        )
        .subcommand(
            Command::new("remote").subcommand(
                Command::new("add")
                    .arg(Arg::new("url").long("url").help("Address"))
                    .next_help_heading("Extra")
                    .arg(Arg::new("tag").long("tag").help("Tag")),
            ),
        );

    let help = built(command, &["tree", "remote", "add", "--help"]).stdout;

    assert_eq!(help.matches("--profile").count(), 1, "{help}");
    assert_eq!(help.matches("--help").count(), 1, "{help}");
    let global = section(&help, "Global Flags:");
    assert!(
        global.iter().any(|row| return row.contains("--profile")),
        "{help}"
    );
    assert!(
        global.iter().any(|row| return row.contains("--help")),
        "{help}"
    );
    assert_eq!(section(&help, "Flags:").len(), 1, "{help}");
    assert_eq!(section(&help, "Extra:").len(), 1, "{help}");
}

#[test]
fn wide_characters_keep_one_description_column() {
    let command = Command::new("wide")
        .subcommand(Command::new("list").about("First"))
        .subcommand(Command::new("配置する").about("Second"))
        .arg(
            Arg::new("name")
                .long("name")
                .value_name("名前")
                .help("Third"),
        );

    let help = built(command, &["wide", "--help"]).stdout;

    let column = |description: &str| {
        let line = help
            .lines()
            .find(|line| return line.ends_with(description))
            .unwrap_or_default();
        return line
            .strip_suffix(description)
            .unwrap_or_default()
            .chars()
            .map(|ch| return if ch.is_ascii() { 1 } else { 2 })
            .sum::<usize>();
    };
    assert_eq!(column("First"), column("Second"), "{help}");
    assert_eq!(column("First"), column("Third"), "{help}");
}

#[test]
fn text_the_author_broke_or_indented_stays_as_written() {
    let long = "word ".repeat(30);
    let example = format!("  tool run {}", "--flag ".repeat(20).trim_end());
    let broken = format!("- {long}end\n- second item");
    let about = format!("{long}end\n\n{broken}");
    let command = Command::new("tool")
        .long_about(about)
        .after_help(format!("Examples:\n{example}"))
        .arg(
            Arg::new("mode")
                .long("mode")
                .help("Modes:\n  a  one\n  b  two"),
        );

    let help = built(command, &["tool", "--help"]).stdout;

    assert!(help.contains(&broken), "{help}");
    assert!(help.contains(&format!("Examples:\n{example}\n")), "{help}");
    assert!(
        help.contains("Modes:\n                    a  one\n                    b  two\n"),
        "{help}"
    );
    // The paragraph the author did not break is wrapped.
    assert!(!help.contains(&format!("{long}end\n\n- ")), "{help}");
}

#[test]
fn commands_keep_their_order_with_doctor_and_help_last() {
    let command = Command::new("app")
        .subcommand(Command::new("start"))
        .subcommand(Command::new("doctor"))
        .subcommand(Command::new("abort"));

    let help = built(command, &["app", "--help"]).stdout;

    let names: Vec<&str> = section(&help, "Commands:")
        .iter()
        .filter_map(|row| return row.split_whitespace().next())
        .collect();
    assert_eq!(names, ["start", "abort", "doctor", "help"], "{help}");
}

#[test]
fn every_way_of_asking_prints_the_same_text() {
    let command = Command::new("app").subcommand(
        Command::new("config")
            .about("Change settings")
            .long_about("Change settings.\n\nThey live in one file.")
            .subcommand(Command::new("show").about("Show them")),
    );

    let flag = built(command.clone(), &["app", "config", "--help"]);
    assert_eq!(flag.exit_code, EXIT_OK);
    assert!(
        flag.stdout.contains("They live in one file."),
        "{}",
        flag.stdout
    );

    let bare = built(command.clone(), &["app", "config"]);
    assert_eq!(bare.exit_code, EXIT_USAGE);
    assert_eq!(bare.stdout, flag.stdout);

    for args in [
        &["app", "help", "config"][..],
        &["app", "help", "config", "--help"],
    ] {
        let help = built(command.clone(), args);
        assert_eq!(help.exit_code, EXIT_OK);
        assert_eq!(help.stdout, flag.stdout, "{args:?}");
    }
}

#[test]
fn help_the_app_wrote_is_kept() {
    let command = Command::new("app")
        .subcommand(Command::new("over").override_help("My own help"))
        .subcommand(
            Command::new("templated")
                .help_template("Template for {name}")
                .subcommand(Command::new("leaf")),
        )
        .subcommand(
            Command::new("usage")
                .override_usage("app usage <thing>...")
                .arg(Arg::new("thing")),
        );

    for args in [&["app", "over", "--help"][..], &["app", "help", "over"]] {
        assert_eq!(built(command.clone(), args).stdout, "My own help\n");
    }

    for args in [
        &["app", "templated", "--help"][..],
        &["app", "templated"],
        &["app", "help", "templated"],
    ] {
        let help = built(command.clone(), args).stdout;
        assert_eq!(help, "Template for app-templated\n", "{args:?}");
    }

    let help = built(command.clone(), &["app", "usage", "--help"]).stdout;
    assert!(help.contains("Usage: app usage <thing>..."), "{help}");
    assert!(help.contains("Arguments:"), "{help}");
    let error = built(command, &["app", "usage", "--bogus"]).stderr;
    assert!(
        error.contains("\n\nUsage: app usage <thing>...\n\n"),
        "{error}"
    );
}

#[derive(Debug, Parser)]
#[command(name = "wrap", about = "Wrap a tool")]
struct ToolRun {
    /// Name of the run
    #[arg(long, required = true)]
    name: String,

    /// Times to try
    #[arg(short, long, default_value_t = 3)]
    tries: u8,

    /// Arguments for the tool
    #[arg(last = true)]
    argv: Vec<String>,
}

#[test]
fn a_command_built_at_runtime_renders_like_the_derived_one() {
    let runtime = Command::new("wrap")
        .about("Wrap a tool")
        .arg(
            Arg::new("name")
                .long("name")
                .required(true)
                .help("Name of the run"),
        )
        .arg(
            Arg::new("tries")
                .short('t')
                .long("tries")
                .value_parser(clap::value_parser!(u8))
                .default_value("3")
                .help("Times to try"),
        )
        .arg(
            Arg::new("argv")
                .action(ArgAction::Append)
                .num_args(1..)
                .last(true)
                .help("Arguments for the tool"),
        );

    let derived = exit::<ToolRun>(&["wrap", "--help"]).stdout;

    assert_eq!(built(runtime, &["wrap", "--help"]).stdout, derived);
    assert!(
        derived.contains("Usage: wrap --name <value> [flags] [-- <argv>...]\n"),
        "{derived}"
    );
    assert_eq!(ToolRun::command().get_name(), "wrap");
}

#[test]
fn usage_errors_show_one_line_with_what_is_required() {
    let command = Command::new("app").subcommand(
        Command::new("send")
            .arg(Arg::new("file").required(true))
            .arg(Arg::new("to").long("to").short('t').required(true))
            .arg(Arg::new("stdin").long("stdin").action(ArgAction::SetTrue))
            .arg(Arg::new("text").long("text"))
            .group(ArgGroup::new("body").args(["stdin", "text"]).required(true)),
    );

    let error = built(command, &["app", "send", "--bogus"]).stderr;

    assert!(
        error.contains(
            "\n\nUsage: app send --to <value> <--stdin|--text <value>> <file> [flags]\n\n"
        ),
        "{error}"
    );
}

#[test]
fn defaults_under_the_home_directory_are_shortened() {
    let home = env::home_dir()
        .expect("set by the test runner")
        .display()
        .to_string();
    let command = Command::new("app")
        .arg(
            Arg::new("data")
                .long("data")
                .default_value(format!("{home}/data")),
        )
        .arg(
            Arg::new("search")
                .long("search")
                .default_value(format!("/usr/share:{home}/share")),
        )
        .arg(
            Arg::new("other")
                .long("other")
                .default_value(format!("{home}-other/data")),
        );

    let help = built(command, &["app", "--help"]).stdout;

    assert!(help.contains("[default: ~/data]"), "{help}");
    assert!(help.contains("[default: /usr/share:~/share]"), "{help}");
    // A sibling that only starts with the same text is not inside it.
    assert!(
        help.contains(&format!("[default: {home}-other/data]")),
        "{help}"
    );
}

fn tool() -> Command {
    return Command::new("tool")
        .about("A tool whose descriptions are long enough to be wrapped at a narrow width")
        .arg(Arg::new("file").required(true))
        .args_conflicts_with_subcommands(true)
        .subcommand(Command::new("alpha").about("First"))
        .subcommand(Command::new("beta").about("Second"))
        .subcommand(Command::new("gamma").about("Third"))
        .subcommand(Command::new("delta").about("Fourth"));
}

#[test]
fn render_help_gives_the_help_of_a_command_path_at_the_width() {
    let command =
        Command::new("tool").subcommand(Command::new("sync").visible_alias("sy").subcommand(
            Command::new("push").about("Copy every local change to the server and report it"),
        ));
    let help = |path: &[&str], width| {
        return render_help(&command, path, PrepareOptions::new(), width);
    };

    let ParseOutcome::Exit(printed) =
        parse_command_from(command.clone(), ["tool", "sync", "push", "--help"])
    else {
        panic!("expected help");
    };
    // Piped help is 100 columns wide, which a terminal of 101 columns gives.
    assert_eq!(help(&["sy", "push"], Some(101)), Some(printed.stdout));

    let narrow = help(&["sync", "push"], Some(30)).expect("help");
    assert!(
        narrow.lines().all(|line| return line.len() < 30),
        "{narrow}"
    );
    assert_eq!(
        help(&["sync", "push"], None),
        help(&["sync", "push"], Some(80))
    );
    assert_eq!(help(&["sync", "pull"], None), None);

    let own = Command::new("tool").subcommand(Command::new("raw").override_help("Written by hand"));
    let written = render_help(&own, &["raw"], PrepareOptions::new(), None).expect("help");
    assert_eq!(written.trim_end(), "Written by hand");
}

#[test]
fn a_command_whose_arguments_exclude_subcommands_shows_both_usage_forms() {
    let forms = "Usage: tool <file> [flags]\n       tool <command>";

    for subcommand_negates in [false, true] {
        let command = tool().subcommand_negates_reqs(subcommand_negates);
        let help = built(command.clone(), &["tool", "--help"]).stdout;
        assert!(help.contains(forms), "{help}");
        let error = built(command, &["tool", "x", "--bogus"]).stderr;
        assert!(error.contains(forms), "{error}");
    }

    let own = tool().override_usage("tool <anything>");
    let help = built(own.clone(), &["tool", "--help"]).stdout;
    let error = built(own, &["tool", "x", "--bogus"]).stderr;

    for text in [help, error] {
        assert!(text.contains("Usage: tool <anything>"), "{text}");
        assert!(!text.contains("tool <command>"), "{text}");
    }
}

#[test]
fn command_headings_stand_where_their_first_command_is() {
    let options = PrepareOptions::new()
        .command_heading("Late", ["delta", "missing"])
        .command_heading("Early", ["alpha"]);

    let help = render_help(&tool(), &[], options, None).expect("help");

    let titles: Vec<&str> = help
        .lines()
        .filter(|line| return line.ends_with(':') && !line.starts_with(' '))
        .collect();
    assert_eq!(
        titles,
        ["Arguments:", "Early:", "Commands:", "Late:", "Flags:"],
        "{help}"
    );

    for (title, name) in [("Early:", "alpha"), ("Late:", "delta")] {
        let rows = section(&help, title);
        assert_eq!(rows.len(), 1, "{help}");
        assert!(rows[0].trim_start().starts_with(name), "{help}");
    }
}
