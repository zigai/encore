//! Shell completion scripts, checked in the real shells.

#![cfg(all(unix, feature = "completion"))]
#![expect(
    clippy::expect_used,
    clippy::panic,
    reason = "helpers outside test functions fail the test"
)]

use std::fs;
use std::io::{self, Write};
use std::path::Path;
use std::process::{Command as Process, Output, Stdio};

use clap::builder::PossibleValue;
use clap::{Arg, ArgAction, Command};
use encore_cli::cli::{
    self, EXIT_ERROR, EXIT_OK, EXIT_USAGE, ExitOutput, ParseOutcome, PrepareOptions,
};
use encore_cli::completion::{Completion, Shell};
#[cfg(feature = "logs")]
use encore_cli::logs::Layout;
use tempfile::TempDir;

const SHELLS: [&str; 3] = ["bash", "zsh", "fish"];

// A command built at runtime, with a required positional, a hyphen in its name and
// something hidden of each kind.
fn sample() -> Command {
    return Command::new("sample-tool")
        .about("Sample tool")
        .arg(Arg::new("target").required(true))
        .arg(
            Arg::new("color")
                .long("color")
                .global(true)
                .value_parser(["always", "never"]),
        )
        .arg(Arg::new("debug-dump").long("debug-dump").hide(true))
        .subcommand(Command::new("remote").about("Manage remotes").subcommand(
            Command::new("prune").arg(Arg::new("force").long("force").action(ArgAction::SetTrue)),
        ))
        .subcommand(
            Command::new("export")
                .about("Export data")
                .arg(Arg::new("format").long("format").value_parser([
                    "table".into(),
                    "json".into(),
                    PossibleValue::new("secret-format").hide(true),
                ]))
                .arg(
                    Arg::new("kind").value_parser([
                        "full".into(),
                        PossibleValue::new("secret-kind").hide(true),
                    ]),
                ),
        )
        .subcommand(
            Command::new("secret-command")
                .hide(true)
                .subcommand(Command::new("secret-child")),
        )
        .subcommand(Command::new("doctor").about("Check the setup"));
}

fn parse(command: Command, style: Completion, line: &str) -> ExitOutput {
    let mut options = PrepareOptions::new();
    options.completion = Some(style);
    let args: Vec<&str> = line.split(' ').collect();
    return match cli::parse_command_from_with(command, args, options) {
        ParseOutcome::Exit(output) => output,
        ParseOutcome::Parsed(matches) => panic!("{line:?} ran the app: {matches:?}"),
    };
}

fn script(command: Command, style: Completion, shell: &str) -> String {
    let request = match style {
        Completion::Command => "completion",
        Completion::Flag => "--completion",
    };
    let line = format!("/opt/bin/renamed {request} {shell}");
    let output = parse(command, style, &line);
    assert_eq!(output.exit_code, EXIT_OK, "{}", output.stderr);
    assert_eq!(output.stderr, "");

    return output.stdout;
}

fn workspace() -> TempDir {
    return tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("temporary directory");
}

// Runs a shell without the user's configuration, or returns `None` when it is not
// installed.
fn shell(name: &str, args: &[&str]) -> Option<Output> {
    let bare: &[&str] = match name {
        "bash" => &["--norc", "--noprofile"],
        "zsh" => &["-f"],
        _ => &["--no-config"],
    };
    let installed = Process::new(name)
        .args(bare)
        .args(["-c", "exit 0"])
        .stdin(Stdio::null())
        .status();
    if installed.is_err() {
        writeln!(io::stderr(), "skipped: {name} is not installed").expect("report the skip");
        return None;
    }
    let output = Process::new("timeout")
        .arg("10")
        .arg(name)
        .args(bare)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .expect("run the shell");
    return Some(output);
}

// Loads `script` in bash and asks its completion function about the last word.
fn candidates(script: &str, words: &[&str]) -> Vec<String> {
    let directory = workspace();
    let path = directory.path().join("script.bash");
    fs::write(&path, script).expect("write the script");

    let ask = r#"source "$1" || exit 1; shift
        COMP_WORDS=("$@"); COMP_CWORD=$(($# - 1))
        read -ra spec <<< "$(complete -p "$1")"
        for i in "${!spec[@]}"; do [[ ${spec[i]} == -F ]] && function=${spec[i + 1]}; done
        "$function" "$1" "${COMP_WORDS[COMP_CWORD]}" "${COMP_WORDS[COMP_CWORD - 1]}"
        printf '%s\n' "${COMPREPLY[@]}""#;
    let mut args = vec!["-c", ask, "bash", path.to_str().expect("path")];
    args.extend(words);
    let output = shell("bash", &args).expect("bash is needed to ask for candidates");
    assert!(output.status.success(), "{output:?}");

    return String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::to_owned)
        .collect();
}

fn assert_offers(script: &str, words: &[&str], expected: &[&str]) {
    let offered = candidates(script, words);
    for candidate in expected {
        assert!(
            offered.iter().any(|offered| return offered == candidate),
            "{words:?} does not offer {candidate}: {offered:?}"
        );
    }
}

#[test]
fn scripts_pass_the_syntax_check_of_their_shell() {
    let directory = workspace();
    for (name, check) in SHELLS.into_iter().zip(["-n", "-n", "--no-execute"]) {
        let path = directory.path().join(name);
        fs::write(&path, script(sample(), Completion::Command, name)).expect("write the script");

        let path = Path::to_str(&path).expect("path");
        if let Some(output) = shell(name, &[check, path]) {
            assert!(output.status.success(), "{name}: {output:?}");
        }
    }
}

#[test]
fn bash_offers_subcommands_flags_and_choices() {
    let script = script(sample(), Completion::Flag, "bash");
    let tool = "sample-tool";

    assert_offers(&script, &[tool, ""], &["remote", "export", "doctor"]);
    assert_offers(
        &script,
        &[tool, "-"],
        &["--color", "--completion", "--help"],
    );
    assert_offers(&script, &[tool, "--completion", ""], &SHELLS);
    assert_offers(&script, &[tool, "remote", ""], &["prune"]);
    assert_offers(
        &script,
        &[tool, "remote", "prune", "--"],
        &["--force", "--color", "--help"],
    );
    assert_offers(
        &script,
        &[tool, "export", "--format", ""],
        &["table", "json"],
    );
    assert_offers(
        &script,
        &[tool, "export", "--color", ""],
        &["always", "never"],
    );
}

#[test]
fn short_h_is_not_offered_as_help() {
    let bash = script(sample(), Completion::Command, "bash");
    for words in [
        &["sample-tool", "-"][..],
        &["sample-tool", "remote", "prune", "-"],
        &["sample-tool", "help", "-"],
    ] {
        let offered = candidates(&bash, words);
        assert!(
            !offered.iter().any(|candidate| return candidate == "-h"),
            "{words:?}: {offered:?}"
        );
    }

    let zsh = script(sample(), Completion::Command, "zsh");
    assert!(!zsh.contains("-h["), "{zsh}");
    let fish = script(sample(), Completion::Command, "fish");
    assert!(!fish.contains("-s h "), "{fish}");
}

#[test]
fn hidden_commands_flags_and_values_are_left_out() {
    for name in SHELLS {
        let script = script(sample(), Completion::Command, name);

        for hidden in ["secret", "debug-dump"] {
            assert!(!script.contains(hidden), "{name} offers {hidden}: {script}");
        }
    }
}

#[test]
fn the_script_is_for_the_command_name_and_not_the_typed_path() {
    for name in SHELLS {
        let named = script(sample(), Completion::Command, name);
        assert!(named.contains("sample-tool"), "{name}: {named}");
        assert!(!named.contains("renamed"), "{name}: {named}");

        let chosen = script(sample().bin_name("chosen"), Completion::Command, name);
        assert!(chosen.contains("chosen"), "{name}: {chosen}");
    }
}

#[test]
fn a_completion_command_line_with_a_mistake_is_a_usage_error() {
    for (style, line) in [
        (Completion::Command, "sample-tool completion"),
        (Completion::Command, "sample-tool completion tcsh"),
        (Completion::Command, "sample-tool completion bash extra"),
        (Completion::Flag, "sample-tool --completion"),
        (Completion::Flag, "sample-tool --completion tcsh"),
    ] {
        let output = parse(sample(), style, line);

        assert_eq!(output.exit_code, EXIT_USAGE, "{line}: {output:?}");
        assert_eq!(output.stdout, "", "{line}");
        assert!(
            output.stderr.contains("shell") || output.stderr.contains("extra"),
            "{output:?}"
        );
    }
}

#[test]
fn an_app_with_its_own_completion_keeps_it_and_is_told_of_the_conflict() {
    let own_command = || {
        return Command::new("demo").subcommand(Command::new("list").visible_alias("completion"));
    };
    let own_flag = || return Command::new("demo").arg(Arg::new("shell").long("completion"));

    for (command, style) in [
        (own_command(), Completion::Command),
        (own_flag(), Completion::Flag),
    ] {
        let mut options = PrepareOptions::new();
        options.completion = Some(style);
        let prepared = cli::prepare_with(command.clone(), options);
        let count = |command: &Command| {
            return (
                command.get_subcommands().count(),
                command.get_arguments().count(),
            );
        };
        assert_eq!(count(&prepared), count(&cli::prepare(command.clone())));

        let output = parse(command, style, "demo --help");
        assert_eq!(output.exit_code, EXIT_ERROR, "{output:?}");
        assert_eq!(output.stdout, "");
        assert!(output.stderr.contains("already has"), "{output:?}");
    }
}

#[test]
fn completion_is_listed_before_doctor_and_help() {
    let help = parse(sample(), Completion::Command, "sample-tool --help").stdout;
    let listed: Vec<&str> = help
        .lines()
        .filter_map(|line| return line.split_whitespace().next())
        .filter(|word| return ["export", "completion", "doctor", "help"].contains(word))
        .collect();

    assert_eq!(listed, ["export", "completion", "doctor", "help"], "{help}");
}

#[test]
fn the_shell_argument_is_described_apart_from_the_command() {
    let help = |style, line: &str| return parse(sample(), style, line).stdout;

    let command = help(Completion::Command, "sample-tool completion --help");
    let row = command
        .lines()
        .find(|line| return line.trim_start().starts_with("<shell>"))
        .expect("argument row");
    assert!(row.contains("Shell to write the script for"), "{command}");
    assert!(
        command.starts_with("Generate shell completion scripts"),
        "{command}"
    );

    let flag = help(Completion::Flag, "sample-tool --help");
    let row = flag
        .lines()
        .find(|line| return line.contains("--completion"))
        .expect("flag row");
    assert!(row.contains("Generate shell completion scripts"), "{flag}");
}

#[cfg(feature = "testing")]
#[test]
fn the_contract_accepts_encores_completion_and_reports_a_conflict() {
    use encore_cli::testing::{Contract, Rule};

    let options = |style| {
        let mut options = PrepareOptions::new();
        options.completion = Some(style);
        return options;
    };
    let plain = || {
        return Command::new("demo")
            .about("Demo tool")
            .subcommand(Command::new("list").about("List things"));
    };
    for style in [Completion::Command, Completion::Flag] {
        Contract::new(plain)
            .prepare_options(options(style))
            .allow(Rule::Version)
            .assert();
    }

    let conflicting = || {
        return plain().subcommand(Command::new("completion").about("Complete things"));
    };
    let contract = Contract::new(conflicting)
        .prepare_options(options(Completion::Command))
        .allow(Rule::Version);
    let violations = contract.check().expect_err("conflict");
    assert_eq!(violations.len(), 1, "{violations:?}");
    assert_eq!(violations[0].rule(), Rule::Completion);

    Contract::new(conflicting)
        .prepare_options(options(Completion::Command))
        .allow(Rule::Version)
        .allow(Rule::Completion)
        .assert();
}

#[test]
fn the_offered_shells_get_a_script_and_others_an_error() {
    let shells = [Shell::Bash, Shell::PowerShell, Shell::Elvish];
    for style in [Completion::Command, Completion::Flag] {
        let mut options = PrepareOptions::new().completion_shells(&shells);
        options.completion = Some(style);
        let request = match style {
            Completion::Command => "completion",
            Completion::Flag => "--completion",
        };
        let run = |shell: &str| {
            let args = ["sample-tool", request, shell];
            return match cli::parse_command_from_with(sample(), args, options.clone()) {
                ParseOutcome::Exit(output) => output,
                ParseOutcome::Parsed(matches) => panic!("{shell} ran the app: {matches:?}"),
            };
        };

        for (shell, mark) in [
            ("bash", "complete -F"),
            ("powershell", "Register-ArgumentCompleter"),
            ("elvish", "edit:completion:arg-completer"),
        ] {
            let output = run(shell);
            assert_eq!(output.exit_code, EXIT_OK, "{shell}: {}", output.stderr);
            assert!(output.stdout.contains(mark), "{shell}: {}", output.stdout);
            assert!(
                !output.stdout.contains("secret"),
                "{shell}: {}",
                output.stdout
            );
        }

        let refused = run("fish");
        assert_eq!(refused.exit_code, EXIT_USAGE, "{}", refused.stdout);
        assert!(refused.stdout.is_empty(), "{}", refused.stdout);
    }

    let output = parse(
        sample(),
        Completion::Command,
        "sample-tool completion powershell",
    );
    assert_eq!(output.exit_code, EXIT_USAGE, "{}", output.stdout);
}

#[cfg(feature = "logs")]
#[test]
fn bash_offers_the_levels_of_logs() {
    let command = Command::new("sample-tool").subcommand(Layout::new().command());
    let script = script(command, Completion::Command, "bash");

    for flag in ["--level", "-l"] {
        assert_eq!(
            candidates(&script, &["sample-tool", "logs", flag, ""]),
            ["trace", "debug", "info", "warn", "error"],
            "{flag}"
        );
    }
}
