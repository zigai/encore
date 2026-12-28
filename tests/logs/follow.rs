use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use encore_cli::logs::{Console, Layout, LogFile, Source};

use super::pty::LIMIT;
use super::{Run, at, layout, messages, piped, run};

type Action = (&'static str, Box<dyn FnOnce() + Send>);

/// Collects what a follower prints and runs actions on its thread.
#[derive(Clone, Default)]
pub(crate) struct Screen(Arc<Shared>);

#[derive(Default)]
struct Shared {
    text: Mutex<String>,
    changed: Condvar,
    actions: Mutex<Vec<Action>>,
}

impl Screen {
    pub(crate) fn text(&self) -> String {
        return self.0.text.lock().expect("text").clone();
    }

    fn wait_for(&self, needle: &str) {
        let started = Instant::now();

        let mut text = self.0.text.lock().expect("text");
        while !text.contains(needle) {
            let left = LIMIT.saturating_sub(started.elapsed());
            assert!(!left.is_zero(), "{needle:?} did not appear in {text:?}");
            text = self.0.changed.wait_timeout(text, left).expect("wait").0;
        }
    }

    /// Runs `action` between two records, once `needle` has been printed.
    fn once_printed(&self, needle: &'static str, action: impl FnOnce() + Send + 'static) {
        let mut actions = self.0.actions.lock().expect("actions");
        actions.push((needle, Box::new(action)));
    }
}

impl Write for Screen {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let printed = String::from_utf8_lossy(buf).into_owned();
        self.0.text.lock().expect("text").push_str(&printed);

        let mut actions = self.0.actions.lock().expect("actions");
        if let Some(index) = actions
            .iter()
            .position(|(needle, _)| return printed.contains(needle))
        {
            actions.remove(index).1();
        }

        self.0.changed.notify_all();

        return Ok(buf.len());
    }

    fn flush(&mut self) -> io::Result<()> {
        return Ok(());
    }
}

struct Follower {
    screen: Screen,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<String>>,
}

impl Follower {
    fn start(source: &Source, args: &[&str]) -> Self {
        return Self::start_on(Screen::default(), source, args);
    }

    fn start_on(screen: Screen, source: &Source, args: &[&str]) -> Self {
        let layout = layout();
        let matches = layout
            .command()
            .try_get_matches_from([&["logs", "-w"], args].concat())
            .expect("arguments parse");
        let request = layout.request(&matches).expect("request");
        let stop = Arc::new(AtomicBool::new(false));
        let (flag, mut out, source) = (Arc::clone(&stop), screen.clone(), source.clone());

        let thread = thread::spawn(move || {
            let mut input = io::empty();
            let mut err = Vec::new();
            let stopped = || return flag.load(Ordering::Relaxed);
            let mut console = Console::new(&mut input, &mut out, &mut err).stop_when(&stopped);
            request.run(&source, &mut console).expect("follow");

            return String::from_utf8(err).expect("utf-8 warnings");
        });

        return Self {
            screen,
            stop,
            thread: Some(thread),
        };
    }

    /// Stops following and returns the printed messages and the warnings.
    #[track_caller]
    fn finish(mut self) -> (Vec<String>, String) {
        self.stop.store(true, Ordering::Relaxed);
        let thread = self.thread.take().expect("thread");
        let started = Instant::now();
        while !thread.is_finished() {
            assert!(started.elapsed() < LIMIT, "following did not stop");
            thread::yield_now();
        }
        let warnings = thread.join().expect("follower");
        let shown = Run {
            result: Ok(()),
            out: self.screen.text(),
            err: String::new(),
        };
        return (messages(&shown), warnings);
    }
}

impl Drop for Follower {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// Runs a follower on this thread until `marker` is printed.
pub(crate) fn follow_until(layout: &Layout, source: &Source, args: &[&str], marker: &str) -> Run {
    let matches = layout
        .command()
        .try_get_matches_from([&["logs"], args].concat())
        .expect("arguments parse");
    let screen = Screen::default();
    let mut out = screen.clone();
    let mut input = io::empty();
    let mut err = Vec::new();
    let started = Instant::now();
    let stopped = || return screen.text().contains(marker) || started.elapsed() > LIMIT;

    let result = layout.request(&matches).and_then(|request| {
        let mut console = Console::new(&mut input, &mut out, &mut err).stop_when(&stopped);
        return request.run(source, &mut console);
    });

    return Run {
        result,
        out: screen.text(),
        err: String::from_utf8(err).expect("utf-8 warnings"),
    };
}

fn append(path: &Path, text: &str) {
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .expect("open");
    file.write_all(text.as_bytes()).expect("append");
}

fn record(message: &str) -> String {
    return at(1, "info", message);
}

/// Renames the backups up and the active file to `.1`, as the writer does.
fn rotate(path: &Path) {
    let backup = |number: u32| return PathBuf::from(format!("{}.{number}", path.display()));
    for number in (1..5).rev() {
        if backup(number).exists() {
            fs::rename(backup(number), backup(number + 1)).expect("shift");
        }
    }

    fs::rename(path, backup(1)).expect("rotate");
}

#[test]
fn nothing_is_lost_or_repeated_when_the_files_change() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("app.log");
    let late = directory.path().join("late/late.log");
    fs::write(directory.path().join("app.log.1"), record("backup")).expect("write");

    append(&path, &record("start"));
    let source = Source::files([LogFile::new(&path), LogFile::new(&late)]);

    let follower = Follower::start(&source, &[]);
    let screen = follower.screen.clone();
    screen.wait_for("start");

    // A file and directory that did not exist at the start.
    fs::create_dir_all(late.parent().expect("parent")).expect("mkdir");
    append(&late, &record("created"));

    screen.wait_for("created");

    rotate(&path);
    append(&path, &record("rotated"));

    screen.wait_for("rotated");

    // Rotated away with the new file not yet there.
    rotate(&path);
    append(&path.with_extension("log.1"), &record("after-rename"));

    screen.wait_for("after-rename");

    append(&path, &record("recreated"));

    screen.wait_for("recreated");

    File::create(&path).expect("truncate");
    append(&path, &record("cut"));

    screen.wait_for("cut");

    let replacement = directory.path().join("replacement");
    fs::write(&replacement, record("replaced")).expect("write");
    fs::rename(&replacement, &path).expect("replace");

    screen.wait_for("replaced");

    fs::remove_file(&path).expect("remove");
    append(&path, &record("anew"));

    screen.wait_for("anew");

    let (shown, warnings) = follower.finish();
    assert_eq!(
        shown,
        [
            "backup",
            "start",
            "created",
            "rotated",
            "after-rename",
            "recreated",
            "cut",
            "replaced",
            "anew",
        ]
    );
    // Only the truncation: replacing and removing the file are not a rotation.
    assert_eq!(
        warnings,
        format!(
            "warning: truncated {} (reading it from the start)\n",
            path.display()
        )
    );
}

#[test]
fn several_changes_between_two_looks_lose_nothing() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("app.log");
    let other = directory.path().join("other.log");

    append(&path, &record("start"));

    let screen = Screen::default();

    // "go" is in the second file, so the first one was already looked at.
    let log = path.clone();
    screen.once_printed("go", move || {
        append(&log, &record("last-before"));

        for message in ["second", "third", "fourth"] {
            rotate(&log);
            append(&log, &record(message));
        }
    });
    // Truncated and already longer than before by the next look.
    let log = path.clone();
    screen.once_printed("fourth", move || {
        File::create(&log).expect("truncate");
        append(&log, &record(&"long".repeat(100)));
        append(&log, &record("refilled"));
    });

    let source = Source::files([LogFile::new(&path), LogFile::new(&other)]);
    let follower = Follower::start_on(screen, &source, &[]);
    follower.screen.wait_for("start");

    append(&other, &record("go"));

    follower.screen.wait_for("refilled");

    let long = "long".repeat(100);
    let (shown, _) = follower.finish();
    assert_eq!(
        shown,
        [
            "start",
            "go",
            "last-before",
            "second",
            "third",
            "fourth",
            long.as_str(),
            "refilled"
        ]
    );
}

#[test]
fn a_line_is_printed_only_once_it_is_complete() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("app.log");
    let other = directory.path().join("other.log");

    append(&path, &(record("start") + "{\"msg\":\"ha"));
    append(&other, "");
    let source = Source::files([LogFile::new(&path), LogFile::new(&other)]);

    let follower = Follower::start(&source, &[]);
    let screen = follower.screen.clone();
    screen.wait_for("start");
    // Two markers in the second file: the first file was looked at in between.
    let looked = |first: &str, second: &str| {
        for message in [first, second] {
            append(&other, &record(message));
            screen.wait_for(message);
        }
    };
    looked("one", "two");

    append(&path, "l");

    looked("three", "four");

    append(&path, "f\"}\n");

    screen.wait_for("half");

    let (shown, warnings) = follower.finish();
    assert_eq!(shown, ["start", "one", "two", "three", "four", "half"]);
    assert_eq!(warnings, "");
}

#[test]
fn following_reports_bad_lines_and_goes_on() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("app.log");
    append(&path, &record("start"));
    let source = Source::file(LogFile::new(&path));

    let follower = Follower::start(&source, &[]);
    follower.screen.wait_for("start");

    append(&path, &"x".repeat(4 * 1024 * 1024 + 1));
    append(&path, "\nbroken\n");
    append(&path, &record("after"));

    follower.screen.wait_for("after");

    let (shown, warnings) = follower.finish();
    assert_eq!(shown, ["start", "after"]);
    assert_eq!(
        warnings,
        format!(
            "warning: skipped {0}:2 (exceeds 4194304-byte record cap)\n\
             warning: skipped {0}:3 (malformed JSON record)\n",
            path.display()
        )
    );
}

#[test]
fn zero_lines_read_no_history() {
    let directory = tempfile::tempdir().expect("tempdir");
    // Reading a directory fails, so success shows that nothing was opened.
    let unread = Source::file(LogFile::new(directory.path()));
    assert!(run(&unread, &["-n", "0"]).lines().is_empty());
    assert_eq!(run(&unread, &["-w", "-n", "0"]).failure().0, 1);

    let path = directory.path().join("app.log");
    let other = directory.path().join("other.log");
    fs::write(directory.path().join("app.log.1"), record("backup")).expect("write");

    // A line that is being written when following starts was never complete before.
    let line = record("begun");
    let (begun, rest) = line.split_at(10);
    append(&path, &("junk\n".to_owned() + &record("old") + begun));
    let source = Source::files([LogFile::new(&path), LogFile::new(&other)]);

    let follower = Follower::start(&source, &["-n", "0"]);
    let screen = follower.screen.clone();
    // Nothing is printed to wait for, so a marker is added until one shows.
    let started = Instant::now();
    while !screen.text().contains("ready") {
        assert!(started.elapsed() < LIMIT, "not following");
        append(&other, &record("ready"));

        thread::sleep(Duration::from_millis(20));
    }

    append(&path, rest);
    append(&path, &record("new"));

    screen.wait_for("new");

    rotate(&path);
    append(&path, &record("next"));

    screen.wait_for("next");

    let (mut shown, warnings) = follower.finish();
    shown.retain(|message| return message != "ready");
    assert_eq!(shown, ["begun", "new", "next"]);
    assert_eq!(warnings, "");
}

#[test]
fn parsed_records_appended_while_following_keep_their_continuations() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("app.log");
    append(&path, "1|info||start\n");
    let source = Source::file(LogFile::new(&path)).parser(piped);

    let follower = Follower::start(&source, &["--grep", "trace|start|after"]);
    let screen = follower.screen.clone();
    screen.wait_for("start");

    // The filter looks at the whole record, and nothing has to follow it.
    append(&path, "2|error||crash\n trace\n");

    screen.wait_for("crash");

    // A line that comes after its record was printed is not lost.
    append(&path, " trace-late\n");

    screen.wait_for("trace-late");

    rotate(&path);
    append(&path, "3|info||after\n");

    screen.wait_for("after");

    let (_, warnings) = follower.finish();
    let lines: Vec<String> = screen
        .text()
        .lines()
        .map(|line| {
            let words: Vec<&str> = line.split_whitespace().skip(2).collect();
            return words.join(" ");
        })
        .collect();
    assert_eq!(warnings, "");
    assert_eq!(
        lines,
        [
            "INFO start",
            "ERROR crash",
            "",
            "ERROR trace-late",
            "INFO after"
        ]
    );
    assert!(
        screen
            .text()
            .contains("crash\n                           trace\n")
    );
}

#[test]
fn a_truncated_file_is_reported_once_and_read_from_its_start() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("app.log");
    append(&path, &(record("start") + &record("second")));

    let follower = Follower::start(&Source::file(LogFile::new(&path)), &[]);
    let screen = follower.screen.clone();
    let truncated = path.clone();
    screen.once_printed("second", move || {
        fs::write(&truncated, record("again")).expect("truncate");
    });
    screen.wait_for("again");

    let (shown, warnings) = follower.finish();
    assert_eq!(shown, ["start", "second", "again"]);
    assert_eq!(
        warnings,
        format!(
            "warning: truncated {} (reading it from the start)\n",
            path.display()
        )
    );
}

#[test]
fn rotating_twice_past_the_backups_between_two_looks_is_reported() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("app.log");
    append(&path, &record("start"));

    let follower = Follower::start(&Source::file(LogFile::new(&path)), &[]);
    let screen = follower.screen.clone();
    let rotated = path.clone();
    screen.once_printed("start", move || {
        // One backup is kept, so the second rotation removes the followed file.
        let backup = PathBuf::from(format!("{}.1", rotated.display()));
        for message in ["between", "last"] {
            fs::rename(&rotated, &backup).expect("rotate");
            append(&rotated, &record(message));
        }
    });
    screen.wait_for("last");

    let (shown, warnings) = follower.finish();
    assert_eq!(shown, ["start", "between", "last"]);
    assert_eq!(
        warnings,
        format!(
            "warning: gap in {} (rotation may have removed records before they were read)\n",
            path.display()
        )
    );
}
