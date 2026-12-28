//! Integration tests for `encore_cli::files`.

#![cfg(unix)]
#![expect(
    clippy::expect_used,
    reason = "helpers outside test functions fail the test"
)]

#[path = "support/pty.rs"]
mod pty;

use std::env;
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::{FileTypeExt, PermissionsExt, symlink};
use std::path::Path;
use std::process::{Command, Stdio};

use encore_cli::files::{atomic_write, create_output, open_input};
use pty::{Reaped, scenario, scenario_command};

fn read(path: &Path) -> String {
    return fs::read_to_string(path).expect("read");
}

fn names(directory: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(directory)
        .expect("read_dir")
        .map(|entry| {
            return entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .into_owned();
        })
        .collect();
    names.sort();
    return names;
}

fn mode(path: &Path) -> u32 {
    return fs::metadata(path).expect("metadata").permissions().mode() & 0o7777;
}

/// Body of the child process; does nothing in a normal run.
#[test]
fn files_scenario() {
    let Some(scenario) = scenario() else {
        return;
    };
    match scenario.as_str() {
        "dash" => {
            let mut text = String::new();
            open_input("-")
                .expect("open input")
                .read_to_string(&mut text)
                .expect("read");

            let mut out = create_output("-").expect("create output");
            write!(out, "<{text}>").expect("write");
            out.flush().expect("flush");
        }
        "file-too-large" => {
            let limit = libc::rlimit {
                rlim_cur: 4,
                rlim_max: 4,
            };
            // SAFETY: ignoring `SIGXFSZ` makes the write fail instead of killing this
            // process, and `setrlimit` reads a valid struct. Both affect only this
            // short-lived child.
            unsafe {
                libc::signal(libc::SIGXFSZ, libc::SIG_IGN);
                assert_eq!(libc::setrlimit(libc::RLIMIT_FSIZE, &raw const limit), 0);
            }

            atomic_write("target", "much too long").expect_err("write must fail");
        }
        other => panic!("unknown scenario {other}"),
    }
}

fn run_scenario(name: &str, directory: &Path, input: &str) -> String {
    let mut command = scenario_command("files_scenario", name);
    command
        .current_dir(directory)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    let mut child = Reaped(command.spawn().expect("spawn"));
    let mut stdin = child.0.stdin.take().expect("stdin");
    stdin.write_all(input.as_bytes()).expect("write input");
    drop(stdin);

    assert!(child.wait().success());
    let stdout = child.0.stdout.take().expect("stdout");
    return io::read_to_string(stdout).expect("read output");
}

#[test]
fn failed_write_keeps_the_old_file_and_leaves_nothing_behind() {
    let directory = tempfile::tempdir().expect("tempdir");
    let target = directory.path().join("target");
    fs::write(&target, "old").expect("write");

    run_scenario("file-too-large", directory.path(), "");

    assert_eq!(read(&target), "old");
    assert_eq!(names(directory.path()), ["target"]);
}

#[test]
fn replacing_keeps_the_mode_of_the_existing_file() {
    let directory = tempfile::tempdir().expect("tempdir");
    let target = directory.path().join("secret");
    fs::write(&target, "old").expect("write");
    fs::set_permissions(&target, fs::Permissions::from_mode(0o640)).expect("chmod");

    atomic_write(&target, "new").expect("atomic write");

    assert_eq!(read(&target), "new");
    assert_eq!(mode(&target), 0o640);
    assert_eq!(names(directory.path()), ["secret"]);
}

#[test]
fn new_file_is_readable_like_any_other_and_gets_its_directories() {
    let directory = tempfile::tempdir().expect("tempdir");
    let target = directory.path().join("a/b/new");

    atomic_write(&target, "new").expect("atomic write");

    assert_eq!(read(&target), "new");
    // Whatever the umask, the owner can read and write and nobody else can write.
    assert_eq!(mode(&target) & 0o622, 0o600);
}

#[test]
fn symlinks_stay_and_their_targets_are_replaced() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path();
    fs::create_dir_all(path.join("data")).expect("mkdir");
    fs::write(path.join("data/real"), "old").expect("write");
    symlink("data/real", path.join("direct")).expect("symlink");
    symlink("direct", path.join("chained")).expect("symlink");
    symlink("data/absent", path.join("dangling")).expect("symlink");

    atomic_write(path.join("chained"), "new").expect("through chain");
    atomic_write(path.join("dangling"), "made").expect("through dangling link");

    for link in ["direct", "chained", "dangling"] {
        assert!(
            fs::symlink_metadata(path.join(link))
                .expect("stat")
                .is_symlink(),
            "{link}"
        );
    }

    assert_eq!(read(&path.join("data/real")), "new");
    assert_eq!(read(&path.join("data/absent")), "made");
}

#[test]
fn targets_that_cannot_be_replaced_are_refused_and_left_alone() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path();
    fs::create_dir_all(path.join("folder")).expect("mkdir");
    symlink("loop", path.join("loop")).expect("symlink");
    let fifo = Command::new("mkfifo")
        .arg(path.join("fifo"))
        .status()
        .expect("mkfifo");
    assert!(fifo.success());

    atomic_write(path.join("folder"), "new").expect_err("directory");
    atomic_write(path.join("loop"), "new").expect_err("link loop");
    atomic_write(path.join("fifo"), "new").expect_err("special file");

    assert_eq!(names(path), ["fifo", "folder", "loop"]);
    assert!(
        fs::metadata(path.join("fifo"))
            .expect("stat")
            .file_type()
            .is_fifo()
    );
}

#[test]
fn dash_means_standard_streams_not_a_file() {
    let directory = tempfile::tempdir().expect("tempdir");
    fs::write(directory.path().join("-"), "from the file").expect("write");

    let output = run_scenario("dash", directory.path(), "piped");

    assert!(output.contains("<piped>"), "{output:?}");
    assert_eq!(read(&directory.path().join("-")), "from the file");
}

#[test]
fn paths_other_than_dash_are_files() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("-");

    create_output(&path)
        .expect("create")
        .write_all(b"text")
        .expect("write");

    let mut text = String::new();
    open_input(&path)
        .expect("open")
        .read_to_string(&mut text)
        .expect("read");

    assert_eq!(text, "text");
    assert!(env::current_dir().is_ok_and(|cwd| return !cwd.join("-").exists()));
}
