use std::fs;
use std::os::unix::fs::{MetadataExt, symlink};
use std::path::Path;
use std::process::Command;
use std::sync::mpsc;
use std::thread;

use encore::logs::{Journal, Layout, LogFile, Source};

use super::pty::LIMIT;
use super::{Run, Terminal, layout, run, run_on};

fn names(directory: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(directory)
        .expect("read_dir")
        .map(|entry| {
            let name = entry.expect("entry").file_name();
            return name.to_string_lossy().into_owned();
        })
        .collect();
    names.sort();
    return names;
}

fn write(directory: &Path, names: &[&str]) {
    for name in names {
        fs::write(directory.join(name), name).expect("write");
    }
}

fn read(path: &Path) -> String {
    return fs::read_to_string(path).expect("read");
}

fn source(directory: &Path) -> Source {
    return Source::file(LogFile::new(directory.join("app.log")));
}

#[test]
fn clear_empties_the_file_in_place_and_removes_only_its_backups() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path();
    let unrelated = [
        "app.log.01",
        "app.log.1x",
        "app.log.bak",
        "app.log.0",
        "other.log",
        "other.log.1",
    ];
    write(path, &unrelated);
    write(path, &["app.log", "app.log.1", "app.log.12"]);
    let inode = fs::metadata(path.join("app.log")).expect("stat").ino();

    let shown = run(&source(path), &["clear", "--yes"]);

    assert_eq!(shown.lines(), ["Cleared 3 log file(s)."]);
    let mut left = unrelated.map(str::to_owned).to_vec();
    left.push("app.log".to_owned());
    left.sort();
    assert_eq!(names(path), left);
    assert_eq!(read(&path.join("app.log")), "");
    assert_eq!(
        fs::metadata(path.join("app.log")).expect("stat").ino(),
        inode
    );
    for name in unrelated {
        assert_eq!(read(&path.join(name)), name);
    }
}

/// Runs `clear --yes` on another thread, so that blocking fails instead of hanging.
fn clear_in_time(source: Source) -> Run {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || return sender.send(run(&source, &["clear", "-y"])));
    return receiver.recv_timeout(LIMIT).expect("clear blocked");
}

#[test]
fn clear_refuses_links_and_special_files() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path();
    for name in ["linked", "piped", "backup", "real"] {
        fs::create_dir_all(path.join(name)).expect("mkdir");
    }
    write(path, &["target"]);
    write(&path.join("real"), &["app.log", "app.log.1"]);

    symlink(path.join("target"), path.join("linked/app.log")).expect("symlink");
    write(&path.join("linked"), &["app.log.1"]);
    let fifo = Command::new("mkfifo")
        .arg(path.join("piped/app.log"))
        .status()
        .expect("mkfifo");
    assert!(fifo.success());
    write(&path.join("backup"), &["app.log"]);
    symlink(path.join("target"), path.join("backup/app.log.1")).expect("symlink");
    symlink(path.join("real"), path.join("alias")).expect("symlink");

    for name in ["linked", "piped", "backup", "alias"] {
        let shown = clear_in_time(source(&path.join(name)));
        assert_eq!(shown.failure().0, 1, "{name}");
        assert_eq!(shown.out, "", "{name}");
    }

    assert_eq!(read(&path.join("target")), "target");
    assert_eq!(read(&path.join("real/app.log")), "app.log");
    assert_eq!(names(&path.join("linked")), ["app.log", "app.log.1"]);
    assert_eq!(names(&path.join("piped")), ["app.log"]);
    assert_eq!(names(&path.join("backup")), ["app.log", "app.log.1"]);
    assert_eq!(names(&path.join("real")), ["app.log", "app.log.1"]);
}

#[test]
fn clear_needs_consent() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path();
    let fill = || write(path, &["app.log", "app.log.1"]);
    fill();
    let source = source(path);
    let untouched = || {
        assert_eq!(read(&path.join("app.log")), "app.log");
        assert_eq!(names(path), ["app.log", "app.log.1"]);
    };
    let answer = |args: &[&str], input: &'static str| {
        let terminal = Terminal {
            input,
            input_terminal: true,
            ..Terminal::default()
        };
        return run_on(&layout(), &source, args, &terminal);
    };
    let refused = (
        2,
        "clearing logs requires --yes in non-interactive or --json mode".to_owned(),
    );

    assert_eq!(run(&source, &["clear"]).failure(), refused);
    assert_eq!(answer(&["clear", "--json"], "y\n").failure(), refused);
    untouched();
    for input in ["", "\n", "n\n", "no\n"] {
        let shown = answer(&["clear"], input);
        assert!(shown.lines().is_empty(), "{input:?}");
        assert_eq!(
            shown.err,
            format!(
                "Truncate {} and remove rotated backups? [y/N] ",
                path.join("app.log").display()
            )
        );
        untouched();
    }

    assert_eq!(
        answer(&["clear"], "yes\n").lines(),
        ["Cleared 2 log file(s)."]
    );
    assert_eq!(names(path), ["app.log"]);

    let json = run(&source, &["clear", "--yes", "--json"]);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&json.out).expect("json"),
        serde_json::json!({ "cleared": true, "path": path.join("app.log") })
    );
}

#[test]
fn clear_takes_only_the_selected_components_and_nothing_by_mistake() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path();
    let fill = || write(path, &["sync.log", "sync.log.1", "api.log", "api.log.1"]);
    fill();
    let source = Source::files([
        LogFile::new(path.join("sync.log")).component("sync"),
        LogFile::new(path.join("api.log")).component("api"),
    ]);
    let layout = Layout::new().component_files().clear();
    let cleared = |args: &[&str]| return run_on(&layout, &source, args, &Terminal::default());

    // A selection given before the subcommand must not widen to every file.
    let misplaced = cleared(&["-c", "sync", "clear", "--yes"]);
    assert_eq!(misplaced.failure().0, 2);
    assert_eq!(read(&path.join("api.log")), "api.log");

    let json = cleared(&["clear", "-y", "--json", "-c", "nothing,API"]);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&json.out).expect("json"),
        serde_json::json!({ "cleared": true, "path": path.join("api.log") })
    );
    assert_eq!(names(path), ["api.log", "sync.log", "sync.log.1"]);
    assert_eq!(read(&path.join("sync.log")), "sync.log");

    fill();
    let json = cleared(&["clear", "-y", "--json"]);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&json.out).expect("json"),
        serde_json::json!({
            "cleared": true,
            "files": [
                path.join("sync.log"),
                path.join("sync.log.1"),
                path.join("api.log"),
                path.join("api.log.1"),
            ],
        })
    );

    let empty = Source::file(LogFile::new(path.join("absent/app.log")));
    let shown = run_on(&layout, &empty, &["clear", "-y"], &Terminal::default());
    assert_eq!(shown.lines(), ["No log files to clear."]);
    assert!(!path.join("absent").exists());

    let journal = Source::journal(Journal::unit("demo.service"));
    let shown = run_on(&layout, &journal, &["clear", "-y"], &Terminal::default());
    assert_eq!(shown.failure().0, 1);
}
