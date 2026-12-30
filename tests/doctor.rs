//! Integration tests for `encore_cli::doctor`.

#![expect(
    clippy::expect_used,
    reason = "helpers outside test functions fail the test"
)]

use std::cell::{Cell, RefCell};
use std::env;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::rc::Rc;
#[cfg(unix)]
use std::thread;
use std::time::Duration;
#[cfg(unix)]
use std::time::Instant;

use clap::{Arg, ArgAction, Args, Command, FromArgMatches, Parser, Subcommand};

use encore_cli::cli::{EXIT_ERROR, EXIT_OK};
use encore_cli::doctor::{
    BuildInfo, Check, CheckSpec, CheckStatus, ConfigPath, ConfigStatus, DirPath, Doctor,
    DoctorArgs, DoctorError, Fix, FixResult, InstallInfo, NamedPath, Options, Outcome, Paths,
    RenderOptions, Repair, Report, Summary, abbreviate_home, check_config_file, check_dir_writable,
    config_status, render_json, render_text,
};
use encore_cli::doctor::{check_binary, check_path_copies_in};
use encore_cli::version::VersionInfo;
use serde_json::Value;
use tempfile::TempDir;

fn sample_report() -> Report {
    let mut report = Report::new(
        "app",
        "1.4.2",
        BuildInfo {
            commit: Some("3f2c1ab".to_owned()),
            date: Some("2026-09-28".to_owned()),
            dirty: false,
            target: "linux/amd64".to_owned(),
        },
        InstallInfo {
            executable: "/home/alice/.local/bin/app".to_owned(),
            method: Some("cargo".to_owned()),
        },
    );

    report.paths = Paths {
        config: vec![
            ConfigPath {
                path: "./.app.toml".to_owned(),
                status: ConfigStatus::NotFound,
                source: None,
            },
            ConfigPath {
                path: "/home/alice/.config/work.toml".to_owned(),
                status: ConfigStatus::Loaded,
                source: Some("APP_CONFIG".to_owned()),
            },
        ],
        data: Some("/home/alice/.local/share/app".into()),
        cache: Some("/home/alice/.cache/app".into()),
        state: Some("/home/alice/.local/state/app".into()),
        log: None,
        extra: Vec::new(),
    };

    report.set_env("APP_CONFIG", "/home/alice/.config/work.toml");
    report.set_env("APP_MODE", "set");
    report.set_env_secret("APP_TOKEN");

    report.add_check(Check {
        id: "install.path".to_owned(),
        group: "Install".to_owned(),
        label: None,
        status: CheckStatus::Ok,
        message: "/home/alice/.local/bin/app, no other copies on PATH".to_owned(),
        details: Vec::new(),
        needs: None,
        fix: None,
    });
    report.add_check(Check {
        id: "config.keys".to_owned(),
        group: "Config".to_owned(),
        label: None,
        status: CheckStatus::Warn,
        message: "2 unknown keys".to_owned(),
        details: vec![
            "\"colour\" at /home/alice/.config/work.toml:4".to_owned(),
            "\"verbsoe\" at /home/alice/.config/work.toml:9".to_owned(),
        ],
        needs: None,
        fix: Some(Fix::manual("Rename \"colour\" to \"color\"")),
    });
    report.add_check(Check {
        id: "dependencies.gpg".to_owned(),
        group: "Dependencies".to_owned(),
        label: None,
        status: CheckStatus::Info,
        message: "Configured signer found; signing not exercised".to_owned(),
        details: Vec::new(),
        needs: None,
        fix: None,
    });
    report.add_check(Check {
        id: "cache.dir".to_owned(),
        group: "Cache".to_owned(),
        label: None,
        status: CheckStatus::Fail,
        message: "/home/alice/.cache/app is not writable".to_owned(),
        details: Vec::new(),
        needs: None,
        fix: Some(Fix {
            automatic: true,
            ..Fix::command("chmod u+rwx /home/alice/.cache/app")
        }),
    });
    report.add_check(Check {
        id: "cache.index".to_owned(),
        group: "Cache".to_owned(),
        label: None,
        status: CheckStatus::Skip,
        message: "needs cache.dir".to_owned(),
        details: Vec::new(),
        needs: Some("cache.dir".to_owned()),
        fix: None,
    });
    return report;
}

#[test]
fn renders_plain_text_with_home_abbreviation_secrets_and_no_unused_paths() {
    let report = sample_report();
    assert_eq!(report.exit_code(), EXIT_ERROR);
    assert_eq!(report.automatic_fix_count(), 1);
    assert_eq!(report.verdict(), "1 failure and 1 warning need attention.");
    assert_eq!(
        report.summary(),
        Summary {
            ok: 1,
            info: 1,
            warn: 1,
            fail: 1,
            skip: 1,
        }
    );

    let opts = RenderOptions::plain().home_dir(Some(PathBuf::from("/home/alice")));
    let text = render_text(&report, &opts);

    assert!(text.contains("app 1.4.2 (3f2c1ab, 2026-09-28) linux/amd64"));
    assert!(text.contains("  executable  ~/.local/bin/app (cargo)"));
    assert!(text.contains("  config      ./.app.toml (not found)"));
    assert!(text.contains("              ~/.config/work.toml (loaded, via APP_CONFIG)"));
    assert!(text.contains("  data        ~/.local/share/app"));
    assert!(!text.contains("  log "));
    assert!(text.contains("APP_MODE=set"));
    assert!(text.contains("APP_TOKEN (set)"));
    assert!(text.contains("        fix: chmod u+rwx ~/.cache/app (or: app doctor --fix)"));
    assert!(text.contains("1 failure and 1 warning need attention."));
    assert!(text.contains("1 ok, 1 info, 1 warn, 1 fail, 1 skip"));
    assert!(
        !text.contains('\x1b'),
        "plain text must contain zero ANSI codes"
    );
}

#[test]
fn renders_16_color_status_words_and_hanging_indent_wrapping_on_tty() {
    let mut report = sample_report();
    report.checks[0].message = "A deliberately long diagnostic message that must wrap cleanly across multiple lines when rendered to a narrow terminal".to_owned();

    let tty_opts = RenderOptions::plain()
        .color(true)
        .tty_width(Some(48))
        .home_dir(Some(PathBuf::from("/home/alice")));
    let tty_text = render_text(&report, &tty_opts);

    assert!(tty_text.contains("\x1b[32mok\x1b[0m"));
    assert!(tty_text.contains("\x1b[94minfo\x1b[0m"));
    assert!(tty_text.contains("\x1b[33mwarn\x1b[0m"));
    assert!(tty_text.contains("\x1b[31mfail\x1b[0m"));
    assert!(tty_text.contains("\x1b[90mskip\x1b[0m"));

    let wrapped_continuation = tty_text.lines().any(|line| {
        return line.starts_with("                  ") && line.contains("multiple");
    });
    assert!(
        wrapped_continuation,
        "expected hanging-indent wrapped line in:\n{tty_text}"
    );

    let piped_opts = RenderOptions::plain()
        .color(false)
        .tty_width(None)
        .home_dir(Some(PathBuf::from("/home/alice")));
    let piped_text = render_text(&report, &piped_opts);
    assert!(
        piped_text.lines().any(|line| {
            return line.contains("deliberately long diagnostic message")
                && line.contains("narrow terminal");
        }),
        "piped output must keep each check row on one unwrapped line"
    );
}

#[test]
fn renders_json_matching_schema_and_separating_secrets_from_literal_set() {
    let report = sample_report();
    let json_text = render_json(&report, &RenderOptions::plain()).expect("serialize doctor json");

    assert!(json_text.contains("\n  \"version\": \"1.4.2\",\n"));
    let parsed: Value = serde_json::from_str(&json_text).expect("valid json");

    assert_eq!(parsed["verdict"], "1 failure and 1 warning need attention.");
    assert_eq!(parsed["summary"]["fail"], 1);
    assert_eq!(parsed["summary"]["ok"], 1);
    assert_eq!(parsed["env"]["APP_MODE"], "set");
    assert_eq!(parsed["env_secrets"], serde_json::json!(["APP_TOKEN"]));
    assert!(
        parsed["paths"].get("log").is_none(),
        "absent log path must be omitted"
    );
    assert!(
        parsed.get("fixes").is_none(),
        "empty fixes array must be omitted"
    );
}

#[test]
fn exit_code_is_zero_when_only_warnings_or_ok_exist() {
    let mut report = Report::new(
        "app",
        "0.1.0",
        BuildInfo {
            commit: None,
            date: None,
            dirty: false,
            target: "linux/amd64".to_owned(),
        },
        InstallInfo {
            executable: "/usr/bin/app".to_owned(),
            method: None,
        },
    );
    assert_eq!(report.exit_code(), EXIT_OK);
    assert_eq!(report.verdict(), "No problems found.");

    report.add_check(Check {
        id: "install.update".to_owned(),
        group: "Install".to_owned(),
        label: None,
        status: CheckStatus::Warn,
        message: "newer version available".to_owned(),
        details: Vec::new(),
        needs: None,
        fix: Some(Fix::command("cargo install app")),
    });
    assert_eq!(report.exit_code(), EXIT_OK);
    assert_eq!(report.verdict(), "No failures; 1 warning.");
}

#[test]
fn abbreviate_home_respects_path_boundaries() {
    let home = PathBuf::from("/home/alice");
    assert_eq!(
        abbreviate_home("/home/alice/.config/app.toml", Some(&home)),
        "~/.config/app.toml"
    );
    assert_eq!(
        abbreviate_home("/home/alice2/.config/app.toml", Some(&home)),
        "/home/alice2/.config/app.toml"
    );
}

#[cfg(unix)]
#[test]
fn check_path_copies_handles_missing_single_symlink_dedup_and_duplicates() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let tmp = TempDir::new().expect("tempdir");
    let dir_a = tmp.path().join("bin-a");
    let dir_b = tmp.path().join("bin-b");
    let dir_c = tmp.path().join("bin-c");

    fs::create_dir_all(&dir_a).expect("mkdir a");

    fs::create_dir_all(&dir_b).expect("mkdir b");

    fs::create_dir_all(&dir_c).expect("mkdir c");

    let empty_path = env::join_paths([&dir_a, &dir_b]).expect("join paths");
    let missing = check_path_copies_in("mytool", Some(&empty_path));
    assert_eq!(missing.id, "install.path");
    assert_eq!(missing.status, CheckStatus::Info);

    let bin_a = dir_a.join("mytool");
    fs::write(&bin_a, "#!/bin/sh\n").expect("write bin a");
    fs::set_permissions(&bin_a, fs::Permissions::from_mode(0o755)).expect("chmod a");

    let single = check_path_copies_in("mytool", Some(&empty_path));
    assert_eq!(single.status, CheckStatus::Ok);
    assert!(single.message.contains("no other copies on PATH"));

    let link_b = dir_b.join("mytool");
    symlink(&bin_a, &link_b).expect("symlink");

    let deduped = check_path_copies_in("mytool", Some(&empty_path));
    assert_eq!(
        deduped.status,
        CheckStatus::Ok,
        "symlink to same canonical file must count once"
    );

    let bin_c = dir_c.join("mytool");
    fs::write(&bin_c, "#!/bin/sh\n").expect("write bin c");
    fs::set_permissions(&bin_c, fs::Permissions::from_mode(0o755)).expect("chmod c");

    let dup_path = env::join_paths([&dir_a, &dir_b, &dir_c]).expect("join dup paths");
    let dup = check_path_copies_in("mytool", Some(&dup_path));
    assert_eq!(dup.status, CheckStatus::Warn);
    assert_eq!(dup.details.len(), 2);
    assert_eq!(dup.details[0], bin_a.display().to_string());
    assert_eq!(dup.details[1], bin_c.display().to_string());
    assert!(dup.fix.is_some());
}

#[test]
fn quiet_mode_config_statuses_and_fix_results_render_cleanly() {
    let mut report = sample_report();
    report.paths.config.push(ConfigPath {
        path: "/etc/app/config.toml".to_owned(),
        status: ConfigStatus::Skipped,
        source: Some("--no-config".to_owned()),
    });
    report.fixes.push(FixResult {
        id: "cache.dir".to_owned(),
        action: "chmod u+rwx ~/.cache/app".to_owned(),
        result: "applied".to_owned(),
    });

    let quiet_opts = RenderOptions::plain()
        .quiet(true)
        .home_dir(Some(PathBuf::from("/home/alice")));
    let quiet_text = render_text(&report, &quiet_opts);
    assert!(quiet_text.contains("skipped (--no-config)"));
    assert!(quiet_text.contains("Config"));
    assert!(quiet_text.contains("Cache"));
    assert!(quiet_text.contains("needs cache.dir"));
    assert!(!quiet_text.contains("Install\n"));
    assert!(!quiet_text.contains("Dependencies\n"));
    assert!(quiet_text.contains("1 ok, 1 info, 1 warn, 1 fail, 1 skip"));

    let json_text = render_json(&report, &RenderOptions::plain()).expect("serialize with fixes");
    let parsed: Value = serde_json::from_str(&json_text).expect("valid json");
    assert_eq!(parsed["fixes"][0]["id"], "cache.dir");
    assert_eq!(parsed["fixes"][0]["result"], "applied");
}

#[test]
fn abbreviate_home_requires_leading_and_trailing_boundaries() {
    let home = PathBuf::from("/srv/alice");

    assert_eq!(
        abbreviate_home("/mnt/srv/alice/db", Some(&home)),
        "/mnt/srv/alice/db"
    );
    assert_eq!(
        abbreviate_home("https://site.test/srv/alice/x", Some(&home)),
        "https://site.test/srv/alice/x"
    );
    assert_eq!(
        abbreviate_home("/mnt//srv/alice/db", Some(&home)),
        "/mnt//srv/alice/db"
    );
    assert_eq!(
        abbreviate_home("/srv/alice/sub/srv/alice", Some(&home)),
        "~/sub/srv/alice"
    );
    assert_eq!(abbreviate_home("/srv/alice/db", Some(&home)), "~/db");
    assert_eq!(
        abbreviate_home("see /srv/alice/a and \"/srv/alice/b\"", Some(&home)),
        "see ~/a and \"~/b\""
    );
    assert_eq!(
        abbreviate_home("/usr/bin:/srv/alice/bin", Some(&home)),
        "/usr/bin:~/bin"
    );
    assert_eq!(abbreviate_home("HOME=/srv/alice", Some(&home)), "HOME=~");
}

#[cfg(unix)]
#[test]
fn check_path_copies_ignores_binaries_current_user_cannot_execute() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = TempDir::new().expect("tempdir");
    let bin = tmp.path().join("mytool");
    fs::write(&bin, "#!/bin/sh\n").expect("write");
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o001)).expect("chmod 001");

    let path = env::join_paths([tmp.path()]).expect("join");
    let only_other_x = check_path_copies_in("mytool", Some(&path));
    assert_eq!(only_other_x.status, CheckStatus::Info);

    fs::set_permissions(&bin, fs::Permissions::from_mode(0o644)).expect("chmod 644");

    let non_exec = check_path_copies_in("mytool", Some(&path));
    assert_eq!(non_exec.status, CheckStatus::Info);

    fs::set_permissions(&bin, fs::Permissions::from_mode(0o700)).expect("chmod 700");

    let owner_exec = check_path_copies_in("mytool", Some(&path));
    assert_eq!(owner_exec.status, CheckStatus::Ok);
}

#[test]
fn doctor_check_rows_align_and_wrap_wide_characters_by_columns() {
    let mut report = Report::new(
        "app",
        "1.0.0",
        BuildInfo {
            commit: None,
            date: None,
            dirty: false,
            target: "linux/amd64".to_owned(),
        },
        InstallInfo {
            executable: "/usr/bin/app".to_owned(),
            method: None,
        },
    );
    report.add_check(Check {
        id: "config.日本語名称".to_owned(),
        group: "Config".to_owned(),
        label: None,
        status: CheckStatus::Ok,
        message: "ok".to_owned(),
        details: Vec::new(),
        needs: None,
        fix: None,
    });
    report.add_check(Check {
        id: "config.alpha".to_owned(),
        group: "Config".to_owned(),
        label: None,
        status: CheckStatus::Ok,
        message: "日本語日本語 日本語日本語".to_owned(),
        details: Vec::new(),
        needs: None,
        fix: None,
    });

    let opts = RenderOptions::plain().tty_width(Some(38));
    let rendered = render_text(&report, &opts);
    let check_lines: Vec<&str> = rendered
        .lines()
        .filter(|line| {
            return line.starts_with("  ok    ");
        })
        .collect();
    assert_eq!(check_lines.len(), 2);
    assert_eq!(check_lines[0], "  ok    日本語名称  ok");
    assert_eq!(check_lines[1], "  ok    alpha       日本語日本語");
}

fn doctor() -> Doctor {
    return Doctor::new("app", VersionInfo::new("1.0.0"));
}

fn spec(id: &str, status: fn(&'static str) -> Outcome) -> CheckSpec {
    return CheckSpec::new(id, "State", move || return Ok(status("done")));
}

fn collect(doctor: &Doctor, options: Options) -> Report {
    return doctor
        .collect_with_io(&options, false, &mut io::empty(), &mut Vec::new())
        .expect("consistent checks");
}

fn statuses(report: &Report) -> Vec<(&str, CheckStatus)> {
    return report
        .checks
        .iter()
        .map(|check| return (check.id.as_str(), check.status))
        .collect();
}

fn fix_options() -> Options {
    return Options {
        fix: true,
        ..Options::default()
    };
}

#[test]
fn an_error_or_panic_fails_its_own_row_and_the_rest_still_run() {
    let doctor = doctor()
        .check(CheckSpec::new("state.error", "State", || {
            return Err("disk on fire\nsecond line".into());
        }))
        .check(CheckSpec::new("state.panic", "State", || {
            panic!("index {} out of range", 7);
        }))
        .check(spec("state.after", Outcome::ok))
        .check(
            CheckSpec::new("state.applicability", "State", || {
                return Ok(Outcome::ok(""));
            })
            .applicable(|| panic!("cannot tell")),
        );

    let report = collect(&doctor, Options::default());

    assert_eq!(
        statuses(&report),
        [
            ("state.error", CheckStatus::Fail),
            ("state.panic", CheckStatus::Fail),
            ("state.after", CheckStatus::Ok),
            ("state.applicability", CheckStatus::Fail),
        ]
    );
    assert_eq!(report.checks[0].message, "disk on fire");
    assert_eq!(report.checks[0].details, ["second line"]);
    assert_eq!(
        report.checks[1].message,
        "check panicked: index 7 out of range"
    );
    assert!(report.checks[1].fix.is_some());
}

#[test]
fn a_check_whose_prerequisite_failed_or_was_skipped_is_not_run() {
    let runs = Rc::new(Cell::new(0));
    let counted = |id: &str, needs: &str| {
        let runs = Rc::clone(&runs);
        return CheckSpec::new(id, "State", move || {
            runs.set(runs.get() + 1);
            return Ok(Outcome::ok("ran"));
        })
        .needs(needs);
    };
    // Registered before what they need, so order comes from the prerequisites.
    let doctor = doctor()
        .check(counted("state.second", "state.first"))
        .check(counted("state.first", "state.broken"))
        .check(counted("state.degraded", "state.slow"))
        .check(spec("state.broken", Outcome::fail))
        .check(spec("state.slow", Outcome::warn));

    let report = collect(&doctor, Options::default());

    assert_eq!(runs.get(), 1, "only the check behind a warning runs");
    assert_eq!(report.checks[0].status, CheckStatus::Skip);
    assert_eq!(report.checks[0].message, "needs state.first");
    assert_eq!(report.checks[1].needs.as_deref(), Some("state.broken"));
    assert_eq!(report.checks[2].status, CheckStatus::Ok);
    assert_eq!(report.summary().fail, 1);
}

#[test]
fn unknown_prerequisites_cycles_and_duplicate_ids_are_reported_instead_of_run() {
    let error = |doctor: Doctor| {
        return doctor
            .collect_with_io(
                &Options::default(),
                false,
                &mut io::empty(),
                &mut Vec::new(),
            )
            .expect_err("inconsistent checks");
    };

    let unknown = doctor().check(spec("state.a", Outcome::ok).needs("state.gone"));
    assert_eq!(
        error(unknown),
        DoctorError::UnknownPrerequisite {
            check: "state.a".to_owned(),
            needs: "state.gone".to_owned(),
        }
    );

    let cycle = doctor()
        .check(spec("state.a", Outcome::ok).needs("state.b"))
        .check(spec("state.b", Outcome::ok).needs("state.c"))
        .check(spec("state.c", Outcome::ok).needs("state.b"));
    assert_eq!(
        error(cycle),
        DoctorError::Cycle("state.b -> state.c -> state.b".to_owned())
    );

    let twice = doctor()
        .check(spec("state.a", Outcome::ok))
        .check(spec("state.a", Outcome::ok));
    assert_eq!(
        error(twice),
        DoctorError::DuplicateCheck("state.a".to_owned())
    );
}

#[test]
fn offline_runs_no_network_check() {
    let requests = Rc::new(Cell::new(0));
    let seen = Rc::clone(&requests);
    let doctor = doctor().check(
        CheckSpec::new("network.api", "Network", move || {
            seen.set(seen.get() + 1);
            return Ok(Outcome::ok("reached"));
        })
        .network(),
    );

    let offline = collect(
        &doctor,
        Options {
            offline: true,
            ..Options::default()
        },
    );
    assert_eq!(requests.get(), 0);
    assert_eq!(statuses(&offline), [("network.api", CheckStatus::Skip)]);
    assert_eq!(offline.checks[0].message, "--offline");

    collect(&doctor, Options::default());
    assert_eq!(requests.get(), 1);
}

#[test]
fn inapplicable_checks_and_their_dependents_leave_no_trace() {
    let doctor = doctor()
        .check(spec("state.kept", Outcome::ok))
        .check(
            CheckSpec::new("auth.token", "Auth", || return Ok(Outcome::fail("no")))
                .applicable(|| return false),
        )
        .check(
            CheckSpec::new("auth.scope", "Auth", || return Ok(Outcome::fail("no")))
                .needs("auth.token"),
        );

    let report = collect(&doctor, Options::default());

    assert_eq!(statuses(&report), [("state.kept", CheckStatus::Ok)]);
    let text = render_text(&report, &RenderOptions::plain());
    assert!(!text.contains("Auth"), "{text}");
    assert!(
        text.contains("1 ok, 0 info, 0 warn, 0 fail, 0 skip"),
        "{text}"
    );
}

#[test]
fn rows_follow_the_canonical_group_order() {
    let grouped = |id: &str, group: &str| {
        return CheckSpec::new(id, group, || return Ok(Outcome::ok("fine")));
    };
    let doctor = doctor()
        .check(grouped("plugins.a", "Plugins"))
        .check(grouped("smoke.a", "Smoke"))
        .check(grouped("network.a", "Network"))
        .check(grouped("cache.a", "Cache"))
        .check(grouped("auth.a", "Auth"))
        .check(grouped("dependencies.a", "Dependencies"))
        .check(grouped("config.a", "Config"))
        .check(grouped("install.a", "Install"))
        .check(grouped("cache.b", "Cache"));

    let report = collect(&doctor, Options::default());
    let ids: Vec<&str> = statuses(&report)
        .into_iter()
        .map(|(id, _)| return id)
        .collect();

    assert_eq!(
        ids,
        [
            "install.a",
            "config.a",
            "dependencies.a",
            "auth.a",
            "cache.a",
            "cache.b",
            "network.a",
            "smoke.a",
            "plugins.a",
        ]
    );
}

// A problem that stays until its repair runs.
fn repairable(id: &str, broken: &Rc<Cell<bool>>) -> CheckSpec {
    let state = Rc::clone(broken);
    let repaired = Rc::clone(broken);
    return CheckSpec::new(id, "State", move || {
        if state.get() {
            return Ok(Outcome::fail("broken"));
        }
        return Ok(Outcome::ok("fine"));
    })
    .repair(Repair::new("mend it", move || {
        repaired.set(false);
        return Ok(());
    }));
}

#[test]
fn destructive_repairs_need_consent_and_a_terminal() {
    let answered = |is_tty: bool, options: Options, typed: &str| {
        let deleted = Rc::new(Cell::new(false));
        let harmless = Rc::new(Cell::new(true));
        let delete = Rc::clone(&deleted);
        let doctor = doctor()
            .check(
                CheckSpec::new("state.old", "State", || {
                    return Ok(Outcome::warn("old data"));
                })
                .repair(
                    Repair::new("delete old data", move || {
                        delete.set(true);
                        return Ok(());
                    })
                    .destructive(),
                ),
            )
            .check(repairable("state.other", &harmless));
        let mut shown = Vec::new();
        let report = doctor
            .collect_with_io(&options, is_tty, &mut typed.as_bytes(), &mut shown)
            .expect("consistent checks");

        assert!(!harmless.get(), "the other repair still runs");
        let shown = String::from_utf8(shown).expect("utf-8");
        return (deleted.get(), report.fixes[0].result.clone(), shown);
    };
    let yes = Options {
        yes: true,
        ..fix_options()
    };
    let json = Options {
        json: true,
        ..fix_options()
    };

    for typed in ["\n", "n\n", ""] {
        let (deleted, result, shown) = answered(true, fix_options(), typed);
        assert!(!deleted, "{typed:?}");
        assert_eq!(result, "skipped");
        assert!(
            shown.contains("Apply repair for state.old (delete old data)? [y/N]"),
            "{shown}"
        );
    }

    for (is_tty, options) in [(false, fix_options()), (true, json)] {
        let (deleted, result, _) = answered(is_tty, options, "y\n");
        assert!(!deleted);
        assert!(
            result.starts_with("failed: ") && result.contains("--yes"),
            "{result}"
        );
    }

    assert!(answered(true, fix_options(), "y\n").0);
    assert!(answered(false, yes, "").0);
}

#[test]
fn without_fix_no_repair_runs() {
    let broken = Rc::new(Cell::new(true));
    let doctor = doctor().check(repairable("state.a", &broken));

    let report = collect(&doctor, Options::default());

    assert!(broken.get());
    assert!(report.fixes.is_empty());
    assert_eq!(report.automatic_fix_count(), 1);
}

#[test]
fn after_repairs_rows_counts_and_exit_code_describe_the_new_state() {
    let first = Rc::new(Cell::new(true));
    let second = Rc::new(Cell::new(true));
    let doctor = doctor()
        // Skipped until its prerequisite is repaired, then repaired itself.
        .check(repairable("state.second", &second).needs("state.first"))
        .check(repairable("state.first", &first))
        .check(spec("state.third", Outcome::ok).needs("state.second"))
        .check(spec("state.stuck", Outcome::warn).repair(Repair::new("try", || {
            return Err("no luck".into());
        })));

    let report = collect(&doctor, fix_options());

    assert_eq!(
        statuses(&report),
        [
            ("state.second", CheckStatus::Ok),
            ("state.first", CheckStatus::Ok),
            ("state.third", CheckStatus::Ok),
            ("state.stuck", CheckStatus::Warn),
        ]
    );
    assert_eq!(report.exit_code(), EXIT_ERROR);
    assert_eq!(report.verdict(), "No failures; 1 warning.");
    assert_eq!(report.automatic_fix_count(), 1);
    let results: Vec<(&str, &str)> = report
        .fixes
        .iter()
        .map(|fix| return (fix.id.as_str(), fix.result.as_str()))
        .collect();
    assert_eq!(
        results,
        [
            ("state.first", "applied"),
            ("state.second", "applied"),
            ("state.stuck", "failed: no luck"),
        ]
    );
}

#[test]
fn a_repair_is_offered_only_for_findings_it_can_fix() {
    let tmp = TempDir::new().expect("tempdir");
    let file = tmp.path().join("file");
    fs::write(&file, "").expect("write");

    let ran = Rc::new(Cell::new(false));
    let seen = Rc::clone(&ran);
    let doctor = doctor().check(
        CheckSpec::new("cache.dir", "Cache", move || {
            return Ok(check_dir_writable(&file));
        })
        .repair(Repair::new("chmod", move || {
            seen.set(true);
            return Ok(());
        })),
    );

    let report = collect(&doctor, fix_options());

    assert!(!ran.get());
    assert_eq!(report.automatic_fix_count(), 0);
}

#[cfg(target_os = "linux")]
fn process_is_gone(pid: &str) -> bool {
    let started = Instant::now();
    loop {
        // A zombie has ended and only waits for its new parent to reap it.
        let running = fs::read_to_string(format!("/proc/{}/stat", pid.trim()))
            .is_ok_and(|stat| return !stat.contains(") Z "));
        if !running {
            return true;
        }
        if started.elapsed() > Duration::from_secs(5) {
            return false;
        }
        thread::sleep(Duration::from_millis(5));
    }
}

#[cfg(target_os = "linux")]
#[test]
fn a_slow_binary_is_cut_off_and_its_children_end_with_it() {
    let tmp = TempDir::new().expect("tempdir");
    let pid = tmp.path().join("pid");

    for (tail, timeout, status) in [
        ("sleep 30", Duration::from_millis(500), CheckStatus::Warn),
        ("echo tool 1.0", Duration::from_secs(10), CheckStatus::Ok),
    ] {
        let script = format!("sleep 30 & echo $! > {}; {tail}", pid.display());
        let doctor = doctor().check(CheckSpec::new(
            "dependencies.sh",
            "Dependencies",
            move || {
                return Ok(check_binary("/bin/sh", &["-c", &script], timeout));
            },
        ));

        let started = Instant::now();
        let report = collect(&doctor, Options::default());

        assert!(started.elapsed() < Duration::from_secs(20));
        assert_eq!(report.checks[0].status, status, "{report:?}");
        let child = fs::read_to_string(&pid).expect("child pid");
        assert!(process_is_gone(&child), "{tail}: {child} still runs");
    }
}

#[cfg(unix)]
#[test]
fn a_binary_that_floods_its_output_is_cut_off_and_its_first_line_kept() {
    let doctor = doctor().check(CheckSpec::new("dependencies.sh", "Dependencies", || {
        return Ok(check_binary(
            "/bin/sh",
            &["-c", "echo first; while :; do echo more; done"],
            Duration::from_millis(300),
        ));
    }));

    let report = collect(&doctor, Options::default());

    assert_eq!(report.checks[0].details, ["first"]);
}

#[cfg(unix)]
#[test]
fn a_socket_check_removes_no_stale_socket_and_sends_nothing() {
    use std::io::Read;
    use std::os::unix::net::UnixListener;

    use encore_cli::doctor::check_socket;

    let tmp = TempDir::new().expect("tempdir");
    let live = tmp.path().join("live.sock");
    let stale = tmp.path().join("stale.sock");
    let listener = UnixListener::bind(&live).expect("bind");

    drop(UnixListener::bind(&stale).expect("bind stale"));
    let checked = |path: PathBuf| {
        let doctor = doctor().check(CheckSpec::new("state.socket", "State", move || {
            return Ok(check_socket(&path));
        }));
        return collect(&doctor, Options::default()).checks[0].status;
    };

    assert_eq!(checked(live), CheckStatus::Ok);
    assert_eq!(checked(stale.clone()), CheckStatus::Fail);
    assert!(stale.exists(), "the stale socket was removed");
    assert_eq!(checked(tmp.path().join("none.sock")), CheckStatus::Warn);

    let (mut peer, _) = listener.accept().expect("the check connected");
    peer.set_nonblocking(true).expect("nonblocking");
    let mut received = Vec::new();
    peer.read_to_end(&mut received).expect("read to the end");
    assert_eq!(received, b"");
}

#[cfg(unix)]
#[test]
fn a_directory_check_reports_permissions_without_creating_anything() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = TempDir::new().expect("tempdir");
    let locked = tmp.path().join("locked");
    fs::create_dir_all(&locked).expect("mkdir");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o500)).expect("chmod");
    let checked = |path: PathBuf| {
        let doctor = doctor().check(CheckSpec::new("cache.dir", "Cache", move || {
            return Ok(check_dir_writable(&path));
        }));
        return collect(&doctor, Options::default()).checks.remove(0);
    };

    let missing = tmp.path().join("a/b");
    assert_eq!(checked(missing).status, CheckStatus::Info);
    assert!(!tmp.path().join("a").exists());

    // Root may write everywhere.
    // SAFETY: `geteuid` has no arguments and cannot fail.
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    assert_eq!(checked(locked.join("child")).status, CheckStatus::Fail);
    let blocked = checked(locked.clone());
    assert_eq!(blocked.status, CheckStatus::Fail);
    assert_eq!(
        blocked.fix.and_then(|fix| return fix.command),
        Some(format!("chmod u+rwx {}", locked.display()))
    );
}

#[test]
fn a_config_file_is_ok_missing_invalid_or_unreadable() {
    let tmp = TempDir::new().expect("tempdir");
    let good = tmp.path().join("good");
    let bad = tmp.path().join("bad");

    fs::write(&good, "fine").expect("write");

    fs::write(&bad, "broken").expect("write");
    let checked = |path: PathBuf| {
        let doctor = doctor().check(CheckSpec::new("config.file", "Config", move || {
            return Ok(check_config_file(&path, |text| {
                if text == "fine" {
                    return Ok(());
                }
                return Err("line 1: nonsense");
            }));
        }));
        let check = collect(&doctor, Options::default()).checks.remove(0);
        return (check.status, check.details);
    };

    assert_eq!(checked(good).0, CheckStatus::Ok);
    assert_eq!(checked(tmp.path().join("none")).0, CheckStatus::Info);
    assert_eq!(
        checked(bad),
        (CheckStatus::Fail, vec!["line 1: nonsense".to_owned()])
    );
    assert_eq!(checked(tmp.path().to_path_buf()).0, CheckStatus::Fail);
}

#[test]
fn the_build_comes_from_version_info_and_names_a_dirty_tree() {
    for dirty in [false, true] {
        let version = VersionInfo::new("2.0.0")
            .commit("abc1234")
            .date("2026-01-02")
            .dirty(dirty);
        let report = collect(&Doctor::new("app", version), Options::default());

        let text = render_text(&report, &RenderOptions::plain());
        let json = render_json(&report, &RenderOptions::plain()).expect("json");
        let parsed: Value = serde_json::from_str(&json).expect("valid json");

        let header = if dirty {
            "app 2.0.0 (abc1234, dirty, 2026-01-02) "
        } else {
            "app 2.0.0 (abc1234, 2026-01-02) "
        };
        assert!(text.starts_with(header), "{text}");
        assert_eq!(parsed["build"]["commit"], "abc1234");
        assert_eq!(parsed["build"]["date"], "2026-01-02");
        assert_eq!(
            parsed["build"].get("dirty").and_then(Value::as_bool),
            dirty.then_some(true)
        );
    }
}

#[test]
fn a_secret_name_never_shows_a_value_however_it_is_recorded() {
    let mut report = sample_report();
    report.set_env_secret("APP_KEY");
    report.set_env("APP_KEY", "hunter2");

    let text = render_text(&report, &RenderOptions::plain());
    let json = render_json(&report, &RenderOptions::plain()).expect("json");

    assert!(!text.contains("hunter2") && !json.contains("hunter2"));
}

#[test]
fn control_characters_never_reach_the_terminal_raw() {
    let hostile = "a\x1b]0;title\x07b\x1b[2Jc\rd\u{9b}e\u{7f}f\u{202e}g";
    let mut report = sample_report();
    report.name = hostile.to_owned();
    report.paths.data = Some(hostile.into());
    report.paths.extra = vec![NamedPath::new(hostile, hostile)];
    report.set_env(hostile, hostile);
    report.add_check(Check {
        id: hostile.to_owned(),
        group: hostile.to_owned(),
        label: None,
        status: CheckStatus::Warn,
        message: hostile.to_owned(),
        details: vec![hostile.to_owned()],
        needs: None,
        fix: Some(Fix::command(hostile)),
    });

    for width in [None, Some(40)] {
        let options = RenderOptions::plain().tty_width(width);
        let outputs = [
            render_text(&report, &options),
            render_json(&report, &options).expect("json"),
        ];
        for output in outputs {
            let raw: Vec<char> = output
                .chars()
                .filter(|&ch| return ch != '\n' && (ch.is_control() || ch == '\u{202e}'))
                .collect();
            assert!(raw.is_empty(), "{raw:?} in {output}");
        }
    }

    let json = render_json(&report, &RenderOptions::plain()).expect("json");
    let parsed: Value = serde_json::from_str(&json).expect("valid json");
    assert_eq!(parsed["build"]["target"], "linux/amd64");
    assert_eq!(parsed["paths"]["data"], hostile);
}

#[test]
fn text_names_path_sources_and_json_matches_the_shared_shape() {
    let mut report = sample_report();
    report.paths.cache = Some(DirPath::from("/home/alice/c").source("--cache-dir"));
    report.paths.extra = vec![NamedPath::new(
        "control socket",
        DirPath::from("/home/alice/s").source("APP_SOCKET"),
    )];
    report.checks[3].fix = Some(Fix::command("chmod u+rwx '/home/alice/my dir'"));
    let options = RenderOptions::plain().home_dir(Some(PathBuf::from("/home/alice")));

    let text = render_text(&report, &options);
    assert!(
        text.contains("  cache           ~/c (via --cache-dir)"),
        "{text}"
    );
    assert!(
        text.contains("  control socket  ~/s (via APP_SOCKET)"),
        "{text}"
    );
    // A shell would not expand `~` there.
    assert!(
        text.contains("fix: chmod u+rwx '/home/alice/my dir'"),
        "{text}"
    );

    let json = render_json(&report, &options).expect("json");
    let parsed: Value = serde_json::from_str(&json).expect("valid json");
    assert_eq!(parsed["paths"]["cache"], "~/c");
    assert_eq!(
        parsed["paths"]["extra"],
        serde_json::json!([{"name": "control socket", "path": "~/s", "source": "APP_SOCKET"}])
    );
    assert_eq!(parsed["install"]["executable"], "~/.local/bin/app");
    assert_eq!(
        parsed["checks"][3]["fix"],
        serde_json::json!({"command": "chmod u+rwx '/home/alice/my dir'", "automatic": false})
    );
}

#[test]
fn flags_appear_only_when_the_checks_call_for_them() {
    let plain = doctor().check(spec("state.a", Outcome::ok));
    for flag in ["--fix", "--yes", "--offline"] {
        let parsed = plain.command().try_get_matches_from(["doctor", flag]);
        assert!(parsed.is_err(), "{flag}");
    }

    let derived = DoctorArgs::<false, false>::augment_args(Command::new("doctor"));
    assert!(derived.try_get_matches_from(["doctor", "--fix"]).is_err());

    let full = doctor().check(
        spec("network.a", Outcome::ok)
            .network()
            .repair(Repair::new("x", || return Ok(()))),
    );
    let parsed =
        full.command()
            .try_get_matches_from(["doctor", "--fix", "-y", "--offline", "-q", "--json"]);
    assert!(parsed.is_ok(), "{parsed:?}");
    assert!(
        full.command()
            .try_get_matches_from(["doctor", "--yes"])
            .is_err()
    );

    let refused = full
        .run(&DoctorArgs::<false, true>::default())
        .expect_err("no --fix");
    assert!(refused.message().contains("--fix"), "{}", refused.message());
}

#[test]
fn a_label_renames_the_text_row_and_nothing_else() {
    let doctor = doctor()
        .check(
            CheckSpec::new("rust.binary", "Rust", || {
                return Ok(Outcome::fail("missing"));
            })
            .label("veri-rs executable"),
        )
        .check(
            CheckSpec::new("rust.doctor", "Rust", || return Ok(Outcome::ok("ready")))
                .needs("rust.binary")
                .label("backend"),
        )
        .check(CheckSpec::new("rust.toolchain", "Rust", || {
            return Ok(Outcome::ok("stable"));
        }));
    let report = collect(&doctor, Options::default());

    let text = render_text(&report, &RenderOptions::plain());
    for row in [
        "  fail  veri-rs executable  missing\n",
        "  skip  backend             needs rust.binary\n",
        "  ok    toolchain           stable\n",
    ] {
        assert!(text.contains(row), "{row:?} in {text}");
    }

    let json = render_json(&report, &RenderOptions::plain()).expect("JSON");
    assert!(!json.contains("veri-rs executable"), "{json}");
    assert!(!json.contains("label"), "{json}");
    let value: Value = serde_json::from_str(&json).expect("JSON");
    assert_eq!(value["checks"][0]["id"], "rust.binary");
    assert_eq!(value["checks"][1]["needs"], "rust.binary");
}

#[test]
fn a_dry_run_plans_the_repairs_that_wait_for_other_repairs() {
    let first = Rc::new(Cell::new(true));
    let second = Rc::new(Cell::new(true));
    let fine = Rc::new(Cell::new(false));
    let doctor = doctor()
        .check(repairable("state.second", &second).needs("state.first"))
        .check(repairable("state.first", &first))
        // Its own check finds nothing, so there is nothing to plan.
        .check(repairable("state.third", &fine).needs("state.first"));

    let report = collect(
        &doctor,
        Options {
            dry_run: true,
            ..fix_options()
        },
    );

    assert!(first.get() && second.get());
    let planned: Vec<(&str, &str)> = report
        .fixes
        .iter()
        .map(|fix| return (fix.id.as_str(), fix.result.as_str()))
        .collect();
    assert_eq!(
        planned,
        [("state.first", "planned"), ("state.second", "planned")]
    );
    // The rows still describe the present.
    assert_eq!(
        statuses(&report),
        [
            ("state.second", CheckStatus::Skip),
            ("state.first", CheckStatus::Fail),
            ("state.third", CheckStatus::Skip),
        ]
    );
}

#[test]
fn an_optional_repair_runs_on_an_info_row_without_counting_as_a_problem() {
    let ran = Rc::new(RefCell::new(Vec::new()));
    let repair = |id: &'static str| {
        let ran = Rc::clone(&ran);
        return Repair::new(format!("build {id}"), move || {
            ran.borrow_mut().push(id);
            return Ok(());
        });
    };
    let doctor = doctor()
        .check(spec("state.optional", Outcome::info).repair(repair("optional").optional()))
        .check(spec("state.plain", Outcome::info).repair(repair("plain")))
        .check(spec("state.ok", Outcome::ok).repair(repair("ok").optional()));

    let report = collect(&doctor, Options::default());
    assert_eq!(report.automatic_fix_count(), 0);
    let text = render_text(&report, &RenderOptions::plain());
    assert_eq!(text.matches("fix: app doctor --fix").count(), 1, "{text}");
    assert!(
        text.contains("optional  done\n        fix: app doctor --fix\n"),
        "{text}"
    );

    collect(&doctor, fix_options());
    assert_eq!(*ran.borrow(), ["optional"]);
}

#[derive(Parser)]
struct QuietApp {
    #[arg(long, global = true)]
    quiet: bool,
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    task: QuietTask,
}

#[derive(Subcommand)]
enum QuietTask {
    Doctor(DoctorArgs),
}

#[test]
fn doctor_takes_global_quiet_and_json_from_either_side() {
    let runtime = || {
        let global = |id: &'static str| {
            return Arg::new(id)
                .long(id)
                .global(true)
                .action(ArgAction::SetTrue);
        };
        return Command::new("app")
            .arg(global("quiet"))
            .arg(global("json"))
            .subcommand(doctor().command());
    };

    for args in [
        ["app", "--quiet", "--json", "doctor"],
        ["app", "doctor", "--quiet", "--json"],
    ] {
        let QuietTask::Doctor(derived) = QuietApp::try_parse_from(args).expect("parses").task;
        let matches = runtime().try_get_matches_from(args).expect("parses");
        let built = matches.subcommand_matches("doctor").expect("doctor");
        let built = DoctorArgs::<false, false>::from_arg_matches(built).expect("options");

        for options in [derived.options, built.options] {
            assert!(options.quiet && options.json, "{args:?}: {options:?}");
        }
    }
}

#[test]
fn the_path_header_describes_what_the_repairs_left() {
    let directory = tempfile::tempdir().expect("tempdir");
    let file = directory.path().join("config.toml");
    let shown = file.clone();
    let checked = file.clone();
    let repaired = file.clone();
    let app = doctor()
        .paths_with(move || {
            return Paths {
                config: vec![ConfigPath {
                    path: shown.display().to_string(),
                    status: config_status(&shown, |_| return Ok::<(), String>(())),
                    source: None,
                }],
                ..Paths::default()
            };
        })
        .check(
            CheckSpec::new("config.file", "Config", move || {
                if checked.exists() {
                    return Ok(Outcome::ok("present"));
                }
                return Ok(Outcome::warn("absent"));
            })
            .repair(Repair::new("write the file", move || {
                fs::write(&repaired, "")?;
                return Ok(());
            })),
        );
    let status = |options: Options| return collect(&app, options).paths.config[0].status;

    assert_eq!(status(Options::default()), ConfigStatus::NotFound);
    assert!(!file.exists());
    assert_eq!(status(fix_options()), ConfigStatus::Loaded);
}

#[cfg(windows)]
#[test]
fn windows_path_copies_and_binary_checks_find_exe_and_cmd() {
    let tmp = TempDir::new().expect("tempdir");
    let dir_a = tmp.path().join("bin-a");
    let dir_b = tmp.path().join("bin-b");
    fs::create_dir_all(&dir_a).expect("mkdir a");
    fs::create_dir_all(&dir_b).expect("mkdir b");

    let empty_path = env::join_paths([&dir_a, &dir_b]).expect("join paths");
    let missing = check_path_copies_in("mytool", Some(&empty_path));
    assert_eq!(missing.status, CheckStatus::Info);

    let tool_a = dir_a.join("mytool.cmd");
    fs::write(&tool_a, "@echo off\r\necho mytool 1.2.3\r\n").expect("write tool a");

    let single = check_path_copies_in("mytool", Some(&empty_path));
    assert_eq!(single.status, CheckStatus::Ok);
    assert!(single.message.contains("mytool.cmd"));

    let tool_b = dir_b.join("mytool.exe");
    fs::write(&tool_b, b"").expect("write tool b");

    let dup = check_path_copies_in("mytool", Some(&empty_path));
    assert_eq!(dup.status, CheckStatus::Warn);
    assert_eq!(dup.details.len(), 2);

    let tool_a_path = tool_a.display().to_string();
    let report = collect(
        &doctor().check(CheckSpec::new("tools.mytool", "Tools", move || {
            return Ok(check_binary(&tool_a_path, &[], Duration::from_secs(5)));
        })),
        Options::default(),
    );
    assert_eq!(report.checks[0].status, CheckStatus::Ok);

    let cmd_report = collect(
        &doctor().check(CheckSpec::new("tools.cmd", "Tools", || {
            return Ok(check_binary(
                "cmd",
                &["/C", "echo ok"],
                Duration::from_secs(5),
            ));
        })),
        Options::default(),
    );
    assert_eq!(cmd_report.checks[0].status, CheckStatus::Ok);
}
