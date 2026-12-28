use std::env;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

pub(crate) use super::follow::follow_until;
use super::{in_child, run_on};
use encore_cli::logs::{Journal, Layout, Source};

/// Stands in for `journalctl`: the journal is the file `journal`, one entry per line,
/// and one entry arrives right after the history was read.
const SCRIPT: &str = r#"#!/bin/sh
cd "${0%/*}"
echo "$*" >> calls
follow=
after=
reverse=
for arg in "$@"; do
    case $arg in
        --follow) follow=1 ;;
        --reverse) reverse=1 ;;
        --after-cursor=*) after=${arg#*=} ;;
        --lines=all) after=start ;;
        --lines=0) after=end ;;
    esac
done
if [ -z "$follow" ]; then
    cp journal history
    [ -f arriving ] && cat arriving >> journal && rm arriving
    if [ -n "$reverse" ]; then sed -n '1!G;h;$p' history; else cat history; fi
    exit 0
fi
case $after in
    start) cat journal ;;
    end) cat arriving ;;
    *) sed "1,/\"__CURSOR\":\"$after\"/d" journal ;;
esac
exec sleep 20
"#;

fn entry(cursor: &str, priority: &str, message: &str) -> String {
    return format!(
        "{{\"__CURSOR\":\"{cursor}\",\"__REALTIME_TIMESTAMP\":\"1773140400000000\",\
         \"PRIORITY\":\"{priority}\",\"SYSLOG_IDENTIFIER\":\"demo\",\"MESSAGE\":\"{message}\"}}\n"
    );
}

/// Installs the script in `directory` with `entries` and returns a `PATH` for it.
fn fake(directory: &Path, entries: &str, arriving: &str) -> String {
    let script = directory.join("journalctl");
    fs::write(&script, SCRIPT).expect("write script");
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).expect("chmod");

    fs::write(directory.join("journal"), entries).expect("write journal");
    fs::write(directory.join("arriving"), arriving).expect("write entry");

    let system = env::var("PATH").expect("PATH");

    return format!("{}:{system}", directory.display());
}

fn calls(directory: &Path) -> Vec<String> {
    let calls = fs::read_to_string(directory.join("calls")).expect("calls");
    return calls.lines().map(str::to_owned).collect();
}

#[test]
fn journal_entries_are_read_and_filtered_like_records() {
    let directory = tempfile::tempdir().expect("tempdir");
    let embedded = r#"{\"level\":\"error\",\"component\":\"db\",\"msg\":\"lost\",\"code\":5}"#;
    let entries = [
        entry("c1", "3", "disk full"),
        entry("c2", "6", embedded),
        "not an entry\n".to_owned(),
        "{\"__CURSOR\":\"c3\",\"PRIORITY\":\"4\",\"MESSAGE\":[104,105,255]}\n".to_owned(),
        entry("c4", "6", "quiet"),
    ]
    .concat();
    let path = fake(directory.path(), &entries, "");
    let path = [("PATH", Path::new(&path))];
    let (out, err) = in_child("--utc -l warn -n 3", &path);

    assert_eq!(
        out.lines().collect::<Vec<_>>(),
        [
            "11:00:00 ERROR demo: disk full",
            "11:00:00 ERROR db: lost code=5",
            "WARN  hi\u{fffd}",
        ]
    );
    assert!(
        err.starts_with("warning: skipped journalctl (malformed journal entry)"),
        "{err}"
    );
    assert_eq!(
        calls(directory.path()),
        ["--user --unit=demo.service --output=json --no-pager --all --reverse"]
    );
    let (out, _) = in_child("-a -g quiet --json", &path);
    assert!(
        out.contains("\"component\":\"demo\",\"message\":\"quiet\""),
        "{out}"
    );
}

#[test]
fn following_resumes_after_the_newest_entry_of_the_history() {
    for (lines, history) in [
        ("-n=2", &["two", "three"][..]),
        ("-a", &["one", "two", "three"]),
    ] {
        let directory = tempfile::tempdir().expect("tempdir");
        let entries = [
            entry("c1", "6", "one"),
            entry("c2", "6", "two"),
            entry("c3", "6", "three"),
        ]
        .concat();
        let path = fake(
            directory.path(),
            &entries,
            &entry("c4", "6", "after-handoff"),
        );
        let args = format!("-w --json {lines}");

        let (out, err) = in_child(&args, &[("PATH", Path::new(&path))]);

        assert_eq!(err, "");
        let mut expected = history.to_vec();
        expected.push("after-handoff");
        let shown: Vec<&str> = out
            .lines()
            .map(|line| {
                let (_, message) = line.split_once("\"message\":\"").expect("message");
                return message.trim_end_matches("\"}");
            })
            .collect();
        assert_eq!(shown, expected, "{lines}");
    }
}

#[test]
fn following_without_history_shows_only_what_arrives() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = fake(
        directory.path(),
        &entry("c1", "6", "old"),
        &entry("c2", "6", "after-handoff"),
    );
    // The first call of the script is the follower, which gets the entry at once.
    let (out, _) = in_child("-w -n 0 --utc", &[("PATH", Path::new(&path))]);

    assert_eq!(out, "2026-03-10 11:00:00 INFO  demo: after-handoff\n");
    assert_eq!(calls(directory.path()).len(), 1);
}

#[test]
fn journal_failures_say_what_is_wrong() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path();
    let (out, err) = in_child("-a", &[("PATH", path)]);
    assert_eq!(out, "");
    assert_eq!(
        err,
        "failed 1: journalctl was not found in PATH; reading these logs needs systemd"
    );

    let script = path.join("journalctl");
    fs::write(
        &script,
        "#!/bin/sh\necho 'no such unit\u{1b}[2J' >&2\nexit 3\n",
    )
    .expect("write");
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).expect("chmod");

    let (_, err) = in_child("-a", &[("PATH", path)]);
    assert!(
        err.starts_with("failed 1: journalctl failed") && err.ends_with("no such unit\\x1b[2J"),
        "{err:?}"
    );

    // Nothing is run when nothing was asked for, and `path` only names the command.
    let journal = Source::journal(Journal::unit("demo.service"));
    let shown = run_on(
        &Layout::new(),
        &journal,
        &["path"],
        &super::Terminal::default(),
    );
    assert_eq!(shown.lines(), ["journalctl --unit=demo.service"]);
}
