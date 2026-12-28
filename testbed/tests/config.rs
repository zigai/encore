//! Layered configuration, driven through the testbed binary.

#![cfg(unix)]
#![expect(
    clippy::expect_used,
    reason = "helpers outside test functions fail the test"
)]

#[path = "../../tests/support/pty.rs"]
mod pty;
#[allow(dead_code, reason = "each test file uses part of these helpers")]
mod support;

use std::env;
use std::fs;
use std::io::{self, Read, Write};
#[cfg(target_os = "linux")]
use std::os::fd::AsRawFd;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
#[cfg(target_os = "linux")]
use std::thread;
#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

use pty::{Pty, Reaped, new_session};
use support::{Output, Process, run, testbed};
use tempfile::TempDir;

const CANARY: &str = "hunter2canary";

/// An empty home directory, which is also the current directory.
struct Home(TempDir);

impl Home {
    fn new() -> Self {
        // The program prints paths below its current directory without symbolic links.
        let base = env::temp_dir().canonicalize().expect("temporary folder");
        return Self(tempfile::tempdir_in(base).expect("tempdir"));
    }

    fn path(&self, relative: &str) -> PathBuf {
        return self.0.path().join(relative);
    }

    fn write(&self, relative: &str, text: &str) {
        let path = self.path(relative);
        fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        fs::write(path, text).expect("write");
    }

    fn user(&self, text: &str) {
        self.write(".config/testbed/config.toml", text);
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = testbed(args);
        command
            .current_dir(self.0.path())
            .env("HOME", self.0.path())
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("TESTBED_CONFIG")
            .env_remove("TESTBED_PORT")
            .env_remove("TESTBED_TOKEN")
            .env_remove("TESTBED_TELEMETRY");
        return command;
    }

    fn run(&self, args: &[&str]) -> Output {
        return run(&mut self.command(args));
    }
}

fn entries(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in fs::read_dir(dir).expect("read dir") {
        let path = entry.expect("entry").path();
        if path.is_dir() {
            found.extend(entries(&path));
        }
        found.push(path);
    }
    return found;
}

#[test]
fn a_normal_run_creates_nothing() {
    let home = Home::new();

    for args in [&["layered"][..], &["layered", "--health"]] {
        let output = home.run(args);
        assert_eq!(output.code(), 0, "{}", output.stderr);
    }

    assert_eq!(entries(home.0.path()), Vec::<PathBuf>::new());
}

#[test]
fn a_run_reads_the_layers_and_warns_about_unknown_keys_on_stderr() {
    let home = Home::new();
    home.user("port = 1\nprot = 2\ntelemetry = true\n");
    home.write(".testbed.toml", "port = 3\n");
    let mut command = home.command(&["layered", "--telemetry=false"]);
    command.env("TESTBED_TOKEN", CANARY);

    let output = run(&mut command);

    assert_eq!(output.code(), 0, "{}", output.stderr);
    let lines: Vec<&str> = output.stdout.lines().collect();
    let project = home.path(".testbed.toml");
    assert_eq!(lines[0], format!("port=3 ({}:1)", project.display()));
    assert_eq!(
        lines[1],
        "token=\"[redacted]\" (environment variable TESTBED_TOKEN)"
    );
    assert_eq!(lines[2], "telemetry=false (flag --telemetry)");
    let user = home.path(".config/testbed/config.toml");
    assert_eq!(
        output.stderr,
        format!(
            "warning: {}:2: unknown key `prot` (did you mean `port`?)\n",
            user.display()
        )
    );
}

#[test]
fn a_bad_value_fails_the_run_without_repeating_it() {
    let home = Home::new();
    home.user(&format!("\nport = \"{CANARY}\"\n"));

    for args in [&["layered"][..], &["--json", "layered"]] {
        let output = home.run(args);

        assert_eq!(output.code(), 1);
        assert_eq!(output.stdout, "");
        assert!(
            output.stderr.contains("config.toml:2: `port`"),
            "{}",
            output.stderr
        );
        assert!(!output.stderr.contains(CANARY), "{}", output.stderr);
    }
}

#[test]
fn config_flags_and_the_variable_choose_the_file() {
    let home = Home::new();
    home.user("port = 1\n");
    home.write("other.toml", "port = 2\n");
    let with_variable = |args: &[&str], value: &str| {
        let mut command = home.command(args);
        command.env("TESTBED_CONFIG", value);
        return run(&mut command);
    };

    let output = home.run(&["layered", "--config", "other.toml"]);
    assert!(output.stdout.starts_with("port=2 "), "{}", output.stdout);
    let output = with_variable(&["layered"], "other.toml");
    assert!(output.stdout.starts_with("port=2 "), "{}", output.stdout);
    let output = home.run(&["layered", "--config", "missing.toml"]);
    assert_eq!(output.code(), 1);
    assert!(output.stderr.contains("missing.toml"), "{}", output.stderr);
    let output = with_variable(&["layered", "--no-config"], "other.toml");
    assert!(
        output.stdout.starts_with("port=0 (default)"),
        "{}",
        output.stdout
    );
    let output = home.run(&["layered", "--no-config", "--config", "other.toml"]);
    assert_eq!(output.code(), 2);
}

#[test]
fn a_runtime_built_command_takes_the_same_flags() {
    let home = Home::new();
    home.user("port = 1\n");
    home.write("other.toml", "port = 2\ntelemetry = true\n");
    let runtime = |args: &[&str]| {
        let mut command = home.command(args);
        command.env("TESTBED_RUNTIME", "1");
        return run(&mut command);
    };

    let output = runtime(&["layered", "--config", "other.toml", "--telemetry", "false"]);
    assert_eq!(output.code(), 0, "{}", output.stderr);
    assert!(output.stdout.starts_with("port=2 "), "{}", output.stdout);
    assert!(output.stdout.contains("telemetry=false (flag --telemetry)"));

    let output = runtime(&["layered", "--no-config", "--port", "9"]);
    assert!(
        output.stdout.starts_with("port=9 (flag --port)"),
        "{}",
        output.stdout
    );

    let output = runtime(&["layered", "--help"]);
    assert!(
        output.stdout.contains("TESTBED_CONFIG"),
        "{}",
        output.stdout
    );
}

#[test]
fn doctor_shows_a_variable_value_only_while_the_configuration_loads() {
    let home = Home::new();
    let check = |port: &str| {
        let mut command = home.command(&["layered", "--health"]);
        command
            .env("TESTBED_PORT", port)
            .env("TESTBED_TOKEN", CANARY);
        return run(&mut command);
    };

    let output = check("8123");
    assert_eq!(output.code(), 0, "{}", output.stderr);
    assert!(output.stdout.contains("8123"), "{}", output.stdout);
    assert!(!output.stdout.contains(CANARY), "{}", output.stdout);

    let output = check(CANARY);
    assert_eq!(output.code(), 1);
    assert!(output.stdout.contains("TESTBED_PORT"), "{}", output.stdout);
    assert!(!output.stdout.contains(CANARY), "{}", output.stdout);
}

impl Home {
    fn config(&self) -> PathBuf {
        return self.path(".config/testbed/config.toml");
    }

    fn text(&self) -> String {
        return fs::read_to_string(self.config()).expect("config");
    }

    // Runs `config` and expects success.
    fn config_ok(&self, args: &[&str]) -> Output {
        let output = self.run(&[&["config"], args].concat());
        assert_eq!(output.code(), 0, "{args:?}: {}", output.stderr);
        return output;
    }

    // Runs `config` and expects the file to stay as it is.
    fn config_refused(&self, args: &[&str], code: i32) -> Output {
        let before = fs::read(self.config()).ok();
        let output = self.run(&[&["config"], args].concat());
        assert_eq!(output.code(), code, "{args:?}: {}", output.stderr);
        assert_eq!(output.stdout, "", "{args:?}");
        assert_eq!(fs::read(self.config()).ok(), before, "{args:?}");

        return output;
    }

    fn piped(&self, args: &[&str], input: &str) -> Output {
        let mut command = self.command(&[&["config"], args].concat());
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut process = Process::spawn(&mut command, &[]);
        let mut stdin = process.child().stdin.take().expect("stdin");
        stdin.write_all(input.as_bytes()).expect("input");
        drop(stdin);

        return finished(process);
    }

    // An editor that runs `script` with the file as `$1`.
    fn editor(&self, script: &str) -> Command {
        let mut command = self.command(&["config", "edit"]);
        self.write("editor.sh", script);
        command
            .env("VISUAL", format!("sh {}", self.path("editor.sh").display()))
            .env("TMPDIR", self.0.path());
        return command;
    }

    fn kept(&self) -> Vec<String> {
        return entries(self.0.path())
            .into_iter()
            .filter(|path| {
                let name = path.file_name().expect("name").to_string_lossy();
                return name.starts_with("config-");
            })
            .map(|path| return fs::read_to_string(path).expect("kept"))
            .collect();
    }
}

// The output of a command whose few lines fit in its pipes.
fn finished(mut process: Process) -> Output {
    let status = process.wait();
    let mut stdout = String::new();
    let mut stderr = String::new();
    let child = process.child();
    child
        .stdout
        .take()
        .expect("stdout")
        .read_to_string(&mut stdout)
        .expect("stdout");
    child
        .stderr
        .take()
        .expect("stderr")
        .read_to_string(&mut stderr)
        .expect("stderr");
    return Output {
        status,
        stdout,
        stderr,
    };
}

fn on_terminal(mut command: Command) -> (Pty, Reaped) {
    let terminal = Pty::open(100);
    command
        .stdin(terminal.stdio())
        .stdout(terminal.stdio())
        .stderr(terminal.stdio());
    new_session(&mut command, true);
    let child = Reaped(command.spawn().expect("spawn testbed"));
    return (terminal, child);
}

fn mode(path: &Path) -> u32 {
    return fs::metadata(path).expect("metadata").permissions().mode() & 0o777;
}

fn set_mode(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("chmod");
}

const COMMENTED: &str = "# top\n\nname = 'old'   # the name\n\n# about tags\ntags = [\n  \"a\", # first\n]\nprot = 1\n\n# limits\n[limits]\ndepth = 1\nlabel = \"x\"\n";

#[test]
fn set_and_unset_change_one_key_and_leave_every_other_byte() {
    let home = Home::new();
    home.user(COMMENTED);

    home.config_ok(&["set", "name", "new"]);
    let expected = COMMENTED.replace("'old'", "\"new\"");
    assert_eq!(home.text(), expected);

    home.config_ok(&["set", "limits.depth", "2"]);
    let expected = expected.replace("depth = 1", "depth = 2");
    assert_eq!(home.text(), expected);

    home.config_ok(&["set", "retries", "4"]);
    let expected = expected.replace("prot = 1\n", "prot = 1\nretries = 4\n");
    assert_eq!(home.text(), expected);

    home.config_ok(&["unset", "tags"]);
    let expected = expected.replace("tags = [\n  \"a\", # first\n]\n", "");
    assert_eq!(home.text(), expected);

    home.config_ok(&["unset", "limits.label"]);
    home.config_ok(&["unset", "limits.depth"]);
    let expected = expected.replace("[limits]\ndepth = 2\nlabel = \"x\"\n", "");
    assert_eq!(home.text(), expected);
    let output = home.config_ok(&["unset", "limits.depth"]);
    assert!(
        output.stderr.contains("nothing changed"),
        "{}",
        output.stderr
    );
}

#[test]
fn line_endings_stay() {
    let home = Home::new();
    home.user("# a\r\nport = 1\r\n");

    home.config_ok(&["set", "port", "2"]);
    home.config_ok(&["set", "limits.depth", "3"]);

    let text = home.text();
    assert!(text.starts_with("# a\r\nport = 2\r\n"), "{text:?}");
    assert_eq!(text.matches('\n').count(), text.matches("\r\n").count());
}

#[test]
fn a_wrong_type_or_unknown_key_changes_nothing() {
    let home = Home::new();
    home.user("port = 1\n");

    for args in [
        &["set", "port", "high"][..],
        &["set", "port", "70000"],
        &["set", "telemetry", "yes"],
        &["set", "tags", "one"],
        &["set", "limits", "{depth = 1, detph = 2}"],
        &["set", "rules.0.weight", "1"],
    ] {
        home.config_refused(args, 1);
    }
    let output = home.config_refused(&["set", "limits.detph", "2"], 1);
    assert!(
        output.stderr.contains("unknown key `limits.detph`")
            && output.stderr.contains("Did you mean `limits.depth`?"),
        "{}",
        output.stderr
    );
    home.config_refused(&["set", "port", "1", "2"], 2);
    home.config_refused(&["set", "port"], 2);
    home.config_refused(&["--no-config", "set", "port", "2"], 2);
}

#[test]
fn a_broken_file_can_be_repaired_one_key_at_a_time() {
    let home = Home::new();
    home.user("port = \"a\"\nretries = \"b\"\n");

    home.config_ok(&["set", "port", "1"]);
    home.config_refused(&["set", "name.first", "x"], 1);
    home.config_refused(&["set", "retries", "c"], 1);
    home.config_ok(&["unset", "retries"]);
    assert_eq!(home.text(), "port = 1\n");

    home.user("port = 1\nname = \n");

    for args in [&["set", "port", "2"][..], &["unset", "port"]] {
        let output = home.config_refused(args, 1);
        assert!(output.stderr.contains("config.toml:2"), "{}", output.stderr);
    }
}

#[test]
fn a_linked_file_stays_linked_and_keeps_its_mode() {
    let home = Home::new();
    home.write("real/settings.toml", "port = 1\n");
    let real = home.path("real/settings.toml");
    set_mode(&real, 0o640);
    fs::create_dir_all(home.config().parent().expect("parent")).expect("mkdir");
    symlink(&real, home.config()).expect("symlink");
    let mut before = fs::File::open(&real).expect("open");

    home.config_ok(&["set", "port", "2"]);

    assert!(home.config().is_symlink());
    assert_eq!(fs::read_to_string(&real).expect("real"), "port = 2\n");
    assert_eq!(mode(&real), 0o640);
    // Replaced, not rewritten: a reader of the old file still has all of it.
    let old = io::read_to_string(&mut before).expect("read");
    assert_eq!(old, "port = 1\n");
}

#[test]
fn a_read_only_file_or_folder_is_refused() {
    let home = Home::new();
    home.user("port = 1\n");
    let folder = home.path(".config/testbed");

    set_mode(&home.config(), 0o400);
    home.config_refused(&["set", "port", "2"], 1);
    home.config_refused(&["unset", "port"], 1);
    home.config_refused(&["init", "--force"], 1);
    set_mode(&home.config(), 0o600);
    set_mode(&folder, 0o500);

    home.config_refused(&["set", "port", "2"], 1);

    set_mode(&folder, 0o700);
}

#[test]
fn only_the_writing_commands_create_anything() {
    let home = Home::new();

    home.config_ok(&["show"]);
    home.config_ok(&["show", "--origins"]);
    home.config_ok(&["path"]);
    home.config_ok(&["unset", "port"]);
    home.config_refused(&["set", "port", "high"], 1);
    home.config_refused(&["set", "prot", "1"], 1);

    assert_eq!(entries(home.0.path()), Vec::<PathBuf>::new());
}

#[test]
fn init_writes_a_template_that_changes_nothing_and_does_not_overwrite() {
    let home = Home::new();
    let defaults = home.config_ok(&["show"]).stdout;

    home.config_ok(&["init"]);

    let template = home.text();
    for line in [
        "# port = 0\n",
        "# note =\n",
        "# token =\n",
        "# limits.depth = 0\n",
    ] {
        assert!(template.contains(line), "{line:?} not in {template}");
    }

    assert!(
        template
            .lines()
            .all(|line| return line.is_empty() || line.starts_with('#')),
        "{template}"
    );
    assert_eq!(home.config_ok(&["show"]).stdout, defaults);
    home.user("port = 1\n");
    let output = home.config_refused(&["init"], 1);
    assert!(output.stderr.contains("--force"), "{}", output.stderr);
    home.config_ok(&["init", "-f"]);
    assert_eq!(home.text(), template);

    // A line taken out of the template sets its key, also after `set` added others.
    home.config_ok(&["set", "name", "n"]);
    home.config_ok(&["set", "server.host", "h"]);
    // Added keys go below the comments of the template.
    assert!(home.text().starts_with(&template), "{}", home.text());
    home.user(
        &home
            .text()
            .replace("# limits.depth = 0", "limits.depth = 4"),
    );
    let shown = home.config_ok(&["show"]).stdout;

    for line in [
        "limits.depth = 4\n",
        "name = \"n\"\n",
        "server.host = \"h\"\n",
    ] {
        assert!(shown.contains(line), "{line:?} not in {shown}");
    }
}

#[test]
fn a_secret_is_read_from_input_and_stored_for_the_owner_only() {
    let home = Home::new();

    for args in [
        &["set", "token", CANARY][..],
        &["set", "token", CANARY, CANARY],
        &["set", "token", "-hunter2canary"],
        &["set", "tokne", CANARY],
        &["set", "token=hunter2canary"],
    ] {
        let output = home.run(&[&["config"], args].concat());
        assert_ne!(output.code(), 0, "{args:?}");
        let text = format!("{}{}", output.stdout, output.stderr);
        assert!(!text.contains("hunter2"), "{args:?}: {text}");
    }

    let output = home.run(&["--json", "config", "set", "token", CANARY]);
    assert_eq!(output.code(), 2);
    assert!(
        output.stderr.contains("config set token -"),
        "{}",
        output.stderr
    );
    assert!(!output.stderr.contains(CANARY), "{}", output.stderr);
    let output = home.piped(&["set", "token"], "");
    assert_eq!(output.code(), 2, "{}", output.stderr);
    assert!(!home.config().exists());

    let output = home.piped(&["set", "token"], &format!("{CANARY}\n"));

    assert_eq!(output.code(), 0, "{}", output.stderr);
    assert!(!output.stderr.contains(CANARY), "{}", output.stderr);
    assert_eq!(home.text(), format!("token = \"{CANARY}\"\n"));
    assert_eq!(mode(&home.config()), 0o600);
    for args in [
        &["show"][..],
        &["show", "--origins"],
        &["show", "--json"],
        &["show", "--origins", "--json"],
    ] {
        let output = home.config_ok(args);
        assert!(
            output.stdout.contains("[redacted]"),
            "{args:?}: {}",
            output.stdout
        );
        assert!(
            !output.stdout.contains(CANARY),
            "{args:?}: {}",
            output.stdout
        );
    }

    set_mode(&home.config(), 0o644);
    let output = home.piped(&["set", "token", "-"], "other");
    assert!(
        output.stderr.contains("others can read"),
        "{}",
        output.stderr
    );
    assert_eq!(mode(&home.config()), 0o644);
}

#[test]
fn a_typed_secret_is_not_echoed() {
    let home = Home::new();
    let (mut terminal, mut child) = on_terminal(home.command(&["config", "set", "token"]));

    terminal.wait_for("Value for token: ");
    terminal.send(format!("{CANARY}\n").as_bytes());

    assert!(child.wait().success());
    let seen = terminal.finish();
    assert!(seen.contains("Set token in"), "{seen}");
    assert!(!seen.contains(CANARY), "{seen}");
    assert_eq!(home.text(), format!("token = \"{CANARY}\"\n"));
}

#[test]
fn a_value_takes_the_type_of_its_key() {
    let home = Home::new();

    for (key, value) in [
        ("name", "123"),
        ("limits.label", "true"),
        ("server.port", "8"),
        ("retries", "5"),
        ("ratio", "2"),
        ("telemetry", "true"),
        ("tags", "[\"1\"]"),
        ("limits", "{depth = 2, label = \"l\"}"),
        ("note", "false"),
        ("workers", "8"),
    ] {
        home.config_ok(&["set", key, value]);
    }
    home.piped(&["set", "name", "-"], "from input\n");

    let shown = home.config_ok(&["show", "--json"]).stdout;
    let value: serde_json::Value = serde_json::from_str(&shown).expect("json");
    assert_eq!(
        value,
        serde_json::json!({
            "port": 0, "token": "", "telemetry": true, "server": {"port": "8"},
            "name": "from input", "note": "false", "retries": 5, "ratio": 2.0,
            "tags": ["1"], "limits": {"depth": 2, "label": "l"}, "rules": [], "workers": 8
        })
    );
    assert!(home.text().contains("ratio = 2.0\n"), "{}", home.text());
}

#[test]
fn a_hidden_value_is_said_to_be_hidden() {
    let home = Home::new();
    let warning = |output: &Output, origin: &str| {
        let expected = format!("is still taken from {origin}");
        assert!(output.stderr.contains(&expected), "{}", output.stderr);
    };

    let mut command = home.command(&["config", "set", "port", "1"]);
    command.env("TESTBED_PORT", "9");
    warning(&run(&mut command), "environment variable TESTBED_PORT");
    warning(
        &home.config_ok(&["--json", "--port", "9", "set", "port", "2"]),
        "flag --port",
    );
    home.write(".testbed.toml", "tags = []\n[limits]\ndepth = 1\n");
    let project = home.path(".testbed.toml");
    warning(
        &home.config_ok(&["set", "limits.depth", "2"]),
        &format!("{}:3", project.display()),
    );
    let output = home.config_ok(&["set", "limits.label", "seen"]);
    assert!(!output.stderr.contains("still taken"), "{}", output.stderr);
}

#[test]
fn keys_are_found_in_inline_dotted_and_listed_tables() {
    let home = Home::new();
    home.user("limits = { depth = 1 } # in\n\n[[rules]]\nname = \"a\"\n\n[[rules]]\nname = \"b\"\nweight = 1\n");

    home.config_ok(&["set", "limits.depth", "2"]);
    home.config_ok(&["set", "limits.label", "l"]);
    home.config_ok(&["set", "rules.1.weight", "3"]);
    home.config_ok(&["set", "rules.0.weight", "4"]);

    assert_eq!(
        home.text(),
        "limits = { depth = 2, label = \"l\" } # in\n\n[[rules]]\nname = \"a\"\nweight = 4\n\n[[rules]]\nname = \"b\"\nweight = 3\n"
    );
    home.config_ok(&["unset", "rules.1.weight"]);
    home.config_ok(&["unset", "limits.depth"]);
    home.config_ok(&["unset", "limits.label"]);
    assert_eq!(
        home.text(),
        "\n[[rules]]\nname = \"a\"\nweight = 4\n\n[[rules]]\nname = \"b\"\n"
    );

    for start in [
        "[limits]\ndepth = 1\n",
        "limits.depth = 1\n",
        "[limits]\nlabel = \"l\"\ndepth = 1\n",
    ] {
        home.user(start);
        home.config_ok(&["set", "limits.depth", "7"]);
        assert_eq!(home.text().matches("depth").count(), 1, "{}", home.text());
        assert!(home.text().contains("depth = 7"), "{}", home.text());
    }
}

#[test]
fn a_key_that_needs_quotes_gets_them() {
    let home = Home::new();

    home.config_ok(&["set", "server.\"a b.c\"", "v"]);

    assert_eq!(home.text(), "[server]\n\"a b.c\" = \"v\"\n");
    let shown = home.config_ok(&["show"]).stdout;
    assert!(shown.contains("server.\"a b.c\" = \"v\"\n"), "{shown}");
    home.config_ok(&["unset", "server.\"a b.c\""]);
    assert_eq!(home.text(), "");
}

// Waits until the kernel lists `child` as blocked on a lock.
#[cfg(target_os = "linux")]
fn wait_for_lock(id: u32) {
    let started = Instant::now();
    let id = id.to_string();
    loop {
        let locks = fs::read_to_string("/proc/locks").expect("locks");
        let blocked = locks.lines().any(|line| {
            let mut words = line.split_whitespace();
            return words.nth(1) == Some("->") && words.nth(3) == Some(id.as_str());
        });
        if blocked {
            return;
        }
        assert!(started.elapsed() < Duration::from_secs(10), "{locks}");
        thread::sleep(Duration::from_millis(5));
    }
}

#[cfg(target_os = "linux")]
#[test]
fn a_set_reads_the_file_only_after_it_holds_the_lock() {
    let home = Home::new();
    home.user("port = 1\n");
    let folder = fs::File::open(home.path(".config/testbed")).expect("open");
    // SAFETY: The descriptor stays open for the call, and `flock` takes no pointer.
    assert_eq!(unsafe { libc::flock(folder.as_raw_fd(), libc::LOCK_EX) }, 0);
    let mut command = home.command(&["config", "set", "name", "second"]);
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut process = Process::spawn(&mut command, &[]);
    let id = process.child().id();
    wait_for_lock(id);

    home.user("port = 1\nretries = 2\n");

    drop(folder);

    let output = finished(process);
    assert_eq!(output.code(), 0, "{}", output.stderr);
    assert_eq!(home.text(), "port = 1\nretries = 2\nname = \"second\"\n");
}

// A script that edits the file in place; the option for that differs between seds.
fn substitute(from: &str, to: &str) -> String {
    return format!("text=$(sed 's/{from}/{to}/' \"$1\"); printf '%s\\n' \"$text\" > \"$1\"");
}

#[test]
fn edit_saves_a_valid_text_and_nothing_otherwise() {
    let home = Home::new();
    let (terminal, mut child) = on_terminal(home.editor("true"));
    assert!(child.wait().success());
    assert!(terminal.finish().contains("No changes made."));
    assert!(!home.config().exists());

    let (terminal, mut child) = on_terminal(home.editor(&substitute("# port = 0", "port = 6")));
    assert!(child.wait().success(), "{}", terminal.finish());
    assert!(home.text().contains("\nport = 6\n"), "{}", home.text());
}

#[test]
fn an_invalid_edit_is_kept_and_can_be_reopened() {
    let home = Home::new();
    home.user("port = 1\n");

    let broken = "printf 'port = \"x\"\\n# mine\\n' > \"$1\"";

    let (mut terminal, mut child) = on_terminal(home.editor(broken));
    terminal.wait_for("Reopen the editor");
    terminal.send(b"\n");
    assert_eq!(child.wait().code(), Some(1));
    let seen = terminal.finish();
    assert!(seen.contains("config.toml:1: `port`"), "{seen}");
    assert_eq!(home.text(), "port = 1\n");
    assert_eq!(home.kept(), ["port = \"x\"\n# mine\n"]);

    // The second round gets the text of the first and repairs it.
    let repair = format!(
        "if grep -q mine \"$1\"; then {}; else {broken}; fi",
        substitute("\"x\"", "8")
    );
    let (mut terminal, mut child) = on_terminal(home.editor(&repair));
    terminal.wait_for("Reopen the editor");
    terminal.send(b"y\n");
    assert!(child.wait().success(), "{}", terminal.finish());
    assert_eq!(home.text(), "port = 8\n# mine\n");
    assert_eq!(home.kept().len(), 1);
}

#[test]
fn an_invalid_edit_is_kept_when_nothing_can_be_asked() {
    let home = Home::new();
    home.user("port = 1\n");
    let mut command = home.editor("echo 'port = false' > \"$1\"");
    let terminal = Pty::open(100);
    command
        .stdin(terminal.stdio())
        .stdout(terminal.stdio())
        .stderr(Stdio::piped());
    new_session(&mut command, true);
    let mut child = Reaped(command.spawn().expect("spawn"));

    assert_eq!(child.wait().code(), Some(1));

    let mut stderr = String::new();
    let mut pipe = child.0.stderr.take().expect("stderr");
    pipe.read_to_string(&mut stderr).expect("stderr");
    assert!(stderr.contains("your text is in"), "{stderr}");
    assert_eq!(home.text(), "port = 1\n");
    assert_eq!(home.kept(), ["port = false\n"]);
}

#[test]
fn an_edit_does_not_undo_a_change_made_while_it_was_open() {
    let home = Home::new();
    home.user("port = 1\n");
    let script = format!(
        "echo 'port = 2' > {}; echo 'port = 3' > \"$1\"",
        home.config().display()
    );

    let (terminal, mut child) = on_terminal(home.editor(&script));

    assert_eq!(child.wait().code(), Some(1));
    let seen = terminal.finish();
    assert!(seen.contains("changed while"), "{seen}");
    assert_eq!(home.text(), "port = 2\n");
    assert_eq!(home.kept(), ["port = 3\n"]);
}

#[test]
fn path_lists_the_files_that_apply() {
    let home = Home::new();
    home.user("port = 1\n");

    let shown = home.config_ok(&["path", "--json"]).stdout;

    let value: serde_json::Value = serde_json::from_str(&shown).expect("json");
    assert_eq!(
        value,
        serde_json::json!([
            {"layer": "system", "path": "/etc/testbed/config.toml", "exists": false},
            {"layer": "user", "path": home.config(), "exists": true}
        ])
    );
    let shown = home.config_ok(&["--config", "other.toml", "path"]).stdout;
    assert!(
        shown.contains("explicit") && shown.contains("no"),
        "{shown}"
    );
}

#[test]
fn a_runtime_built_config_command_behaves_like_the_derived_one() {
    let home = Home::new();
    home.user("port = 1\n");
    for args in [
        &["config"][..],
        &["config", "--help"],
        &["config", "set", "--help"],
        &["config", "show"],
        &["config", "show", "--origins", "--json"],
        &["--json", "config", "path"],
        &["config", "--port", "5", "show"],
        &["config", "set", "token", "x"],
        &["config", "set", "prot", "1"],
    ] {
        let derived = home.run(args);
        let built = run(home.command(args).env("TESTBED_RUNTIME", "1"));
        // The two testbed commands word their own flags differently.
        let own = |text: &str| {
            return text
                .lines()
                .filter(|line| {
                    let line = line.trim_start();
                    return !["--config", "--no-config", "--port", "--telemetry"]
                        .iter()
                        .any(|flag| return line.starts_with(flag));
                })
                // The widest flag sets the width of the columns.
                .map(|line| {
                    let words: Vec<&str> = line.split_whitespace().collect();
                    return format!("{}\n", words.join(" "));
                })
                .collect::<String>();
        };
        assert_eq!(built.code(), derived.code(), "{args:?}: {}", built.stderr);
        assert_eq!(own(&built.stdout), own(&derived.stdout), "{args:?}");
        assert_eq!(built.stderr, derived.stderr, "{args:?}");
    }

    let mut command = home.command(&["config", "set", "port", "3"]);
    command.env("TESTBED_RUNTIME", "1");
    assert_eq!(run(&mut command).code(), 0);
    assert_eq!(home.text(), "port = 3\n");
}
