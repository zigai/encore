use std::fs;
use std::path::Path;

use encore_cli::logs::{LogFile, Source};

use super::{entry, in_child, log_in, messages, run};

/// Around "now", 2026-03-10T12:00:00Z, each message being its own time.
const STAMPS: [&str; 14] = [
    "2026-03-03T12:00:00Z",
    "2026-03-08T23:59:59Z",
    "2026-03-09T00:00:00Z",
    "2026-03-09T12:00:00Z",
    "2026-03-09T12:30:00Z",
    "2026-03-09T23:59:59Z",
    "2026-03-10T00:00:00Z",
    "2026-03-10T09:30:00Z",
    "2026-03-10T10:00:00Z",
    "2026-03-10T11:44:59Z",
    "2026-03-10T11:45:00Z",
    "2026-03-10T12:00:00Z",
    "2026-03-10T12:30:00Z",
    "2026-03-11T00:00:00Z",
];

#[test]
fn each_time_form_bounds_the_records_inclusively() {
    let directory = tempfile::tempdir().expect("tempdir");
    let mut content: String = STAMPS
        .iter()
        .map(|stamp| return entry(stamp, "info", stamp))
        .collect();
    // Records without a readable time never match a time bound.
    content += "{\"msg\":\"untimed\"}\n";
    content += "{\"time\":\"soon\",\"msg\":\"unreadable\"}\n";
    let (_, source) = log_in(&directory, &content);

    // The first and last stamp that each bound keeps.
    let since: &[(&str, &str)] = &[
        ("15m", "2026-03-10T11:45:00Z"),
        ("2h", "2026-03-10T10:00:00Z"),
        ("1d", "2026-03-09T12:00:00Z"),
        ("1w", "2026-03-03T12:00:00Z"),
        ("1h30m", "2026-03-10T11:44:59Z"),
        ("1d2h30m", "2026-03-09T12:00:00Z"),
        ("today", "2026-03-10T00:00:00Z"),
        ("yesterday", "2026-03-09T00:00:00Z"),
        ("2026-03-10", "2026-03-10T00:00:00Z"),
        ("2026-03-09 12:30", "2026-03-09T12:30:00Z"),
        ("2026-03-09 12:30:00", "2026-03-09T12:30:00Z"),
        ("2026-03-10T11:30:00+02:00", "2026-03-10T09:30:00Z"),
        ("09:30", "2026-03-10T09:30:00Z"),
        ("09:30:00", "2026-03-10T09:30:00Z"),
        // Still ahead of now, so it is yesterday's.
        ("12:30", "2026-03-09T12:30:00Z"),
    ];
    for (value, first) in since {
        let shown = run(&source, &["--utc", "-a", "--since", value]);
        assert_eq!(messages(&shown)[0], *first, "--since {value}");
    }

    let until: &[(&str, &str)] = &[
        ("15m", "2026-03-10T11:45:00Z"),
        ("today", "2026-03-10T12:30:00Z"),
        ("yesterday", "2026-03-09T23:59:59Z"),
        ("2026-03-09", "2026-03-09T23:59:59Z"),
        ("2026-03-10T09:30:00Z", "2026-03-10T09:30:00Z"),
        ("10:00", "2026-03-10T10:00:00Z"),
    ];
    for (value, last) in until {
        let shown = run(&source, &["--utc", "-a", "--until", value]);
        assert_eq!(
            messages(&shown).last().map(String::as_str),
            Some(*last),
            "--until {value}"
        );
    }

    let both = run(
        &source,
        &[
            "--utc",
            "--since",
            "2026-03-10 10:00",
            "--until",
            "2026-03-10 10:00",
        ],
    );
    assert_eq!(messages(&both), ["2026-03-10T10:00:00Z"]);
}

#[test]
fn invalid_time_forms_are_refused() {
    let source = Source::files([]);
    for value in [
        "",
        "15",
        "m",
        "1y",
        "1h 30m",
        "0m",
        "-2h",
        "25:00",
        "2026-02-30",
        "tomorrow",
        "2026-03-10T10:00",
        "200000d",
    ] {
        for flag in ["--since", "--until"] {
            let (code, message) = run(&source, &[&format!("{flag}={value}")]).failure();
            assert_eq!(code, 2, "{flag} {value:?}");
            assert!(
                message.starts_with(&format!("invalid time filter \"{value}\": ")),
                "{message}"
            );
        }
    }
}

#[test]
fn local_time_applies_across_daylight_saving_changes() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("app.log");
    // In Berlin clocks went from 02:00 to 03:00 on 2025-03-30, and "now" is in 2026.
    let stamps = [
        "2025-03-29T22:59:59Z",
        "2025-03-29T23:00:00Z",
        "2025-03-30T00:59:59Z",
        "2025-03-30T01:30:00Z",
        "2025-03-30T21:59:59Z",
        "2025-03-30T22:00:00Z",
    ];
    let content: String = stamps
        .iter()
        .map(|stamp| return entry(stamp, "info", stamp))
        .collect();
    fs::write(&path, content).expect("write");
    let berlin = |args: &str| {
        let (out, err) = in_child(
            args,
            &[("LOGS_FILE", &path), ("TZ", Path::new("Europe/Berlin"))],
        );
        assert_eq!(err, "");
        return out;
    };

    // The day is 23 hours long, and both ends are local midnights.
    let day = berlin("-a --since 2025-03-30 --until 2025-03-30");
    let shown: Vec<&str> = day
        .lines()
        .map(|line| return line.get(..19).expect("timestamp"))
        .collect();
    assert_eq!(
        shown,
        [
            "2025-03-30 00:00:00",
            "2025-03-30 01:59:59",
            "2025-03-30 03:30:00",
            "2025-03-30 23:59:59",
        ]
    );
    // 02:30 does not exist that day and counts as 03:30.
    let from_gap = berlin("-a --since 2025-03-30_02:30 --until 2025-03-30");
    let shown: Vec<&str> = from_gap
        .lines()
        .map(|line| return line.get(11..19).expect("clock"))
        .collect();
    assert_eq!(shown, ["03:30:00", "23:59:59"]);
}

#[test]
fn utc_changes_how_times_are_read_and_shown() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("app.log");
    fs::write(&path, entry("2026-03-09T23:30:00Z", "info", "late")).expect("write");
    let tokyo = |args: &str| {
        let zone = Path::new("Asia/Tokyo");
        return in_child(args, &[("LOGS_FILE", &path), ("TZ", zone)]).0;
    };

    // In Tokyo the record is from today, so a finite run shows the time only.
    assert_eq!(tokyo("--since today"), "08:30:00 INFO  late\n");
    assert_eq!(tokyo("--since today --utc"), "");
    assert_eq!(tokyo("--utc"), "2026-03-09 23:30:00 INFO  late\n");

    let source = Source::file(LogFile::new(&path));
    assert!(
        run(&source, &["--utc", "--since", "today"])
            .lines()
            .is_empty()
    );
}
