//! Integration tests for `encore_cli::log_writer`.

#![cfg(all(unix, feature = "log-writer"))]
#![expect(
    clippy::expect_used,
    clippy::panic,
    reason = "helpers outside test functions fail the test"
)]

#[path = "support/pty.rs"]
mod pty;

use std::env;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::panic;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;

use encore_cli::log_writer::LogWriter;
use pty::{LIMIT, Reaped, scenario, scenario_command};
use serde_json::Value;

const PROCESSES: usize = 3;
const THREADS: usize = 3;
const RECORDS: usize = 60;

fn read(path: &Path) -> String {
    return fs::read_to_string(path).expect("read");
}

fn mode(path: &Path) -> u32 {
    return fs::metadata(path).expect("metadata").permissions().mode() & 0o7777;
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

fn record(writer: &mut LogWriter, text: &str) {
    writer
        .write_all(format!("{text}\n").as_bytes())
        .expect("write");
}

/// Body of the child processes; does nothing in a normal run.
#[test]
fn log_writer_scenario() {
    let Some(scenario) = scenario() else {
        return;
    };
    match scenario.as_str() {
        "concurrent" => write_concurrently(),
        "unwritable" => write_unwritable(),
        "file-too-large" => write_past_the_file_size_limit(),
        "panic" => panic_with_a_previous_hook(),
        #[cfg(target_os = "linux")]
        "reentrant" => reentrant::run(),
        other => panic!("unknown scenario {other}"),
    }
}

fn write_concurrently() {
    let process = env::var("PROCESS").expect("process");
    let writer = LogWriter::new("app.jsonl").max_bytes(400).max_backups(200);

    // Returns when the parent has started every process.
    io::stdin().read_to_end(&mut Vec::new()).expect("start");

    thread::scope(|scope| {
        for thread in 0..THREADS {
            let mut writer = writer.clone();
            let process = &process;
            scope.spawn(move || {
                for index in 0..RECORDS {
                    writeln!(writer, "record {process} {thread} {index:03}").expect("write");
                }
            });
        }
    });
}

fn write_unwritable() {
    let mut silent = LogWriter::new("blocker/app.jsonl");
    silent.set_silent(true);
    record(&mut silent, "silent");

    let mut writer = LogWriter::new("blocker/app.jsonl");
    for _ in 0..5 {
        record(&mut writer, "lost");
    }
    record(&mut writer.clone(), "lost");
}

fn write_past_the_file_size_limit() {
    let mut writer = LogWriter::new("app.jsonl");
    record(&mut writer, "first");

    let limit = libc::rlimit {
        rlim_cur: 10,
        rlim_max: 10,
    };
    // SAFETY: ignoring `SIGXFSZ` makes the write fail instead of killing this process,
    // and `setrlimit` reads a valid struct. Both affect only this short-lived child.
    unsafe {
        libc::signal(libc::SIGXFSZ, libc::SIG_IGN);
        assert_eq!(libc::setrlimit(libc::RLIMIT_FSIZE, &raw const limit), 0);
    }

    record(&mut writer, "much too long");
    record(&mut writer, "ok");
}

fn panic_with_a_previous_hook() {
    panic::set_hook(Box::new(|_| {
        writeln!(io::stderr(), "previous hook ran").expect("stderr");
    }));
    LogWriter::new("app.jsonl").record_panics();

    let thread = thread::Builder::new()
        .name("worker".to_owned())
        .spawn(|| panic!("broke on item {}", 7))
        .expect("spawn");
    thread.join().expect_err("thread panics");
}

#[cfg(target_os = "linux")]
mod reentrant {
    use std::fs::{self, File};
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::MetadataExt;
    use std::os::unix::thread::JoinHandleExt;
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;
    use std::time::{Duration, Instant};
    use std::{mem, process, ptr};

    use encore_cli::log_writer::LogWriter;

    use super::{LIMIT, read, record};

    static WRITER: OnceLock<LogWriter> = OnceLock::new();
    static HANDLED: AtomicBool = AtomicBool::new(false);

    extern "C" fn write_from_handler(_signal: libc::c_int) {
        if let Some(writer) = WRITER.get() {
            record(&mut writer.clone(), "from the handler");
        }

        HANDLED.store(true, Ordering::SeqCst);
    }

    fn wait_until(what: &str, done: impl Fn() -> bool) {
        let started = Instant::now();
        while !done() {
            assert!(started.elapsed() < LIMIT, "{what}");
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// Returns whether a thread of this process waits for a lock on `file`.
    fn has_waiter(file: &File) -> bool {
        let inode = format!(":{}", file.metadata().expect("metadata").ino());
        let pid = process::id().to_string();
        let locks = fs::read_to_string("/proc/locks").expect("locks");

        return locks.lines().any(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            return fields.get(1) == Some(&"->")
                && fields.get(5) == Some(&pid.as_str())
                && fields.get(6).is_some_and(|id| return id.ends_with(&inode));
        });
    }

    /// Interrupts a write that holds the writer and waits for the file lock, and writes
    /// again from the same thread.
    pub(super) fn run() {
        // SAFETY: an all-zero `sigaction` is valid, the handler has the required
        // signature, and no other code in this child uses `SIGUSR1`.
        unsafe {
            let mut action: libc::sigaction = mem::zeroed();
            action.sa_sigaction = write_from_handler as *const () as usize;
            assert_eq!(
                libc::sigaction(libc::SIGUSR1, &raw const action, ptr::null_mut()),
                0
            );
        }

        let writer = WRITER.get_or_init(|| return LogWriter::new("app.jsonl"));
        record(&mut writer.clone(), "first");

        let held = File::open("app.jsonl.lock").expect("lock file");
        // SAFETY: `held` is open, and `flock` accesses no memory of this process.
        assert_eq!(unsafe { libc::flock(held.as_raw_fd(), libc::LOCK_EX) }, 0);

        let thread = thread::spawn(|| record(&mut writer.clone(), "second"));
        wait_until("writer did not wait for the lock", || {
            return has_waiter(&held);
        });

        // SAFETY: the thread has not been joined, so its identifier is valid.
        let rc = unsafe { libc::pthread_kill(thread.as_pthread_t(), libc::SIGUSR1) };
        assert_eq!(rc, 0);
        wait_until("the write in the handler did not return", || {
            return HANDLED.load(Ordering::SeqCst);
        });

        drop(held);

        thread.join().expect("writer thread");
        assert_eq!(read("app.jsonl".as_ref()), "first\nsecond\n");
    }
}

fn scenario_in(directory: &Path, name: &str) -> Command {
    let mut command = scenario_command("log_writer_scenario", name);
    command
        .current_dir(directory)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    return command;
}

/// Waits for a child that writes little output, and returns its stdout and stderr.
fn finish(mut child: Reaped) -> (String, String) {
    let status = child.wait();
    let stdout = io::read_to_string(child.0.stdout.take().expect("stdout")).expect("stdout");
    let stderr = io::read_to_string(child.0.stderr.take().expect("stderr")).expect("stderr");
    assert!(status.success(), "{status}: {stdout}{stderr}");

    return (stdout, stderr);
}

fn run_scenario(directory: &Path, name: &str) -> (String, String) {
    return finish(Reaped(scenario_in(directory, name).spawn().expect("spawn")));
}

#[test]
fn records_from_threads_and_processes_survive_rotation_whole() {
    let directory = tempfile::tempdir().expect("tempdir");

    let mut children: Vec<Reaped> = (0..PROCESSES)
        .map(|process| {
            let child = scenario_in(directory.path(), "concurrent")
                .env("PROCESS", process.to_string())
                .stdin(Stdio::piped())
                .spawn()
                .expect("spawn");
            return Reaped(child);
        })
        .collect();
    for child in &mut children {
        drop(child.0.stdin.take());
    }
    for child in children {
        finish(child);
    }

    let mut found = Vec::new();

    for name in names(directory.path()) {
        let content = read(&directory.path().join(&name));
        assert!(content.len() <= 400, "{name} has {} bytes", content.len());
        found.extend(content.lines().map(str::to_owned));
    }

    found.sort();

    let mut expected = Vec::new();
    for process in 0..PROCESSES {
        for thread in 0..THREADS {
            for index in 0..RECORDS {
                expected.push(format!("record {process} {thread} {index:03}"));
            }
        }
    }

    assert_eq!(found, expected);
}

#[test]
fn a_record_larger_than_the_limit_is_written_whole() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("app.jsonl");
    let mut writer = LogWriter::new(&path).max_bytes(8);

    let (first, last) = ("longer", "the limit");
    writeln!(writer, "{first} {} {last}", "than".trim()).expect("write");

    assert_eq!(read(&path), "longer than the limit\n");
    assert_eq!(names(directory.path()), ["app.jsonl", "app.jsonl.lock"]);
}

#[test]
fn clearing_or_replacing_the_file_leaves_no_hole_and_no_lost_record() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("app.jsonl");
    let moved = directory.path().join("moved");
    let mut writer = LogWriter::new(&path);
    record(&mut writer, "a long first record");

    OpenOptions::new()
        .write(true)
        .open(&path)
        .expect("open")
        .set_len(0)
        .expect("truncate");

    record(&mut writer, "after clear");
    assert_eq!(read(&path), "after clear\n");

    fs::rename(&path, &moved).expect("rename");

    record(&mut writer, "after rename");
    assert_eq!(read(&path), "after rename\n");
    assert_eq!(read(&moved), "after clear\n");

    fs::remove_file(&path).expect("remove");

    record(&mut writer, "after removal");
    assert_eq!(read(&path), "after removal\n");
}

#[test]
fn only_the_newest_backups_up_to_the_limit_are_kept() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("app.jsonl");
    let backup = |index: usize| return directory.path().join(format!("app.jsonl.{index}"));

    let mut writer = LogWriter::new(&path).max_bytes(2).max_backups(3);
    for text in ["1", "2", "3", "4", "5"] {
        record(&mut writer, text);
    }

    assert_eq!(read(&path), "5\n");
    assert_eq!(read(&backup(1)), "4\n");
    assert_eq!(read(&backup(2)), "3\n");
    assert_eq!(read(&backup(3)), "2\n");
    assert!(!backup(4).exists());

    let mut lowered = LogWriter::new(&path).max_bytes(2).max_backups(1);
    record(&mut lowered, "6");
    assert_eq!(
        names(directory.path()),
        ["app.jsonl", "app.jsonl.1", "app.jsonl.lock"]
    );
    assert_eq!(read(&backup(1)), "5\n");

    let mut none = LogWriter::new(&path).max_bytes(2).max_backups(0);
    record(&mut none, "7");
    assert_eq!(read(&path), "7\n");
    assert_eq!(names(directory.path()), ["app.jsonl", "app.jsonl.lock"]);
}

#[test]
fn new_files_are_private_and_existing_modes_stay() {
    let directory = tempfile::tempdir().expect("tempdir");
    let state = directory.path().join("state");
    let path = state.join("app/app.jsonl");

    let mut writer = LogWriter::new(&path).max_bytes(2);
    assert!(!state.exists(), "created before the first record");

    record(&mut writer, "1");
    record(&mut writer, "2");
    assert_eq!(mode(&state), 0o700);
    assert_eq!(mode(&state.join("app")), 0o700);
    for name in ["app.jsonl", "app.jsonl.1", "app.jsonl.lock"] {
        assert_eq!(mode(&state.join("app").join(name)), 0o600, "{name}");
    }

    fs::set_permissions(state.join("app"), fs::Permissions::from_mode(0o750)).expect("chmod");

    fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).expect("chmod");
    let mut unlimited = LogWriter::new(&path);
    record(&mut unlimited, "3");
    assert_eq!(read(&path), "2\n3\n");
    assert_eq!(mode(&path), 0o640);
    assert_eq!(mode(&state.join("app")), 0o750);
}

#[test]
fn unwritable_log_warns_once_on_stderr_and_not_at_all_when_silent() {
    let directory = tempfile::tempdir().expect("tempdir");
    fs::write(directory.path().join("blocker"), "a file, not a directory").expect("write");

    let (stdout, stderr) = run_scenario(directory.path(), "unwritable");

    assert!(!stdout.contains("warning"), "{stdout}");
    let warnings: Vec<&str> = stderr.lines().collect();
    assert_eq!(warnings.len(), 1, "{stderr}");
    assert!(
        warnings
            .iter()
            .all(|line| return line.starts_with("warning: log write failed: blocker/app.jsonl: ")),
        "{stderr}"
    );
}

#[test]
fn a_write_cut_short_leaves_no_partial_line() {
    let directory = tempfile::tempdir().expect("tempdir");
    let (_, stderr) = run_scenario(directory.path(), "file-too-large");

    assert_eq!(read(&directory.path().join("app.jsonl")), "first\nok\n");
    assert!(stderr.contains("warning: log write failed"), "{stderr}");
}

#[test]
fn links_and_special_files_in_place_of_the_log_are_not_written() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().to_path_buf();
    fs::write(path.join("secret"), "untouched").expect("write");
    symlink("secret", path.join("linked")).expect("symlink");
    symlink("absent", path.join("dangling")).expect("symlink");
    symlink("secret", path.join("locked.lock")).expect("symlink");
    let fifo = Command::new("mkfifo")
        .arg(path.join("fifo"))
        .status()
        .expect("mkfifo");
    assert!(fifo.success());

    let (done, finished) = mpsc::channel();
    let base = path.clone();
    thread::spawn(move || {
        for name in ["linked", "dangling", "locked", "fifo"] {
            // A limit of zero makes every existing file due for rotation.
            let mut writer = LogWriter::new(base.join(name)).max_bytes(0);
            writer.set_silent(true);
            record(&mut writer, "record");
        }

        done.send(()).expect("send");
    });
    finished.recv_timeout(LIMIT).expect("a write blocked");

    assert_eq!(read(&path.join("secret")), "untouched");
    assert!(!path.join("absent").exists());
    assert!(!path.join("locked").exists());

    for link in ["linked", "dangling"] {
        let metadata = fs::symlink_metadata(path.join(link)).expect("stat");
        assert!(metadata.is_symlink(), "{link}");
    }
}

#[test]
fn a_panic_is_logged_and_the_previous_hook_still_runs() {
    let directory = tempfile::tempdir().expect("tempdir");
    let minute = || {
        let output = Command::new("date")
            .args(["-u", "+%Y-%m-%dT%H:%M:"])
            .output()
            .expect("date");
        return String::from_utf8_lossy(&output.stdout).trim().to_owned();
    };

    let before = minute();
    let (_, stderr) = run_scenario(directory.path(), "panic");
    let after = minute();

    assert!(stderr.contains("previous hook ran"), "{stderr}");
    let log = read(&directory.path().join("app.jsonl"));
    assert!(log.ends_with('\n'), "{log:?}");
    let record: Value = serde_json::from_str(&log).expect("one JSON line");
    assert_eq!(record["level"], "error");
    assert_eq!(record["message"], "panic: broke on item 7");
    assert_eq!(record["thread"], "worker");
    let location = record["location"].as_str().expect("location");
    assert!(location.starts_with("tests/log_writer.rs:"), "{location}");
    let time = record["time"].as_str().expect("time");
    assert!(
        time.starts_with(&before) || time.starts_with(&after),
        "{time} is not {before} or {after}"
    );
    assert!(time.ends_with('Z'), "{time}");
}

#[cfg(target_os = "linux")]
#[test]
fn a_write_that_interrupts_a_write_on_its_thread_does_not_deadlock() {
    let directory = tempfile::tempdir().expect("tempdir");

    run_scenario(directory.path(), "reentrant");
}
