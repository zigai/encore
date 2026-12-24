//! Integration tests for `encore::doctor`.

use std::env;
use std::fs;
use std::path::PathBuf;

use encore::cli::{EXIT_ERROR, EXIT_OK};
use encore::doctor::{
    BuildInfo, Check, CheckStatus, ConfigPath, ConfigStatus, Fix, InstallInfo, Paths,
    RenderOptions, Report, Summary, abbreviate_home, check_path_copies_in, render_json,
    render_text,
};
use serde_json::Value;
use tempfile::TempDir;

fn sample_report() -> Report {
    let mut report = Report::new(
        "app",
        "1.4.2",
        BuildInfo {
            commit: Some("3f2c1ab".to_owned()),
            date: Some("2026-09-28".to_owned()),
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
        data: Some("/home/alice/.local/share/app".to_owned()),
        cache: Some("/home/alice/.cache/app".to_owned()),
        state: Some("/home/alice/.local/state/app".to_owned()),
        log: None,
    };

    report.set_env("APP_CONFIG", "/home/alice/.config/work.toml");
    report.set_env("APP_MODE", "set");
    report.set_env_secret("APP_TOKEN");

    report.add_check(Check {
        id: "install.path".to_owned(),
        group: "Install".to_owned(),
        status: CheckStatus::Ok,
        message: "/home/alice/.local/bin/app, no other copies on PATH".to_owned(),
        details: Vec::new(),
        needs: None,
        fix: None,
    });
    report.add_check(Check {
        id: "config.keys".to_owned(),
        group: "Config".to_owned(),
        status: CheckStatus::Warn,
        message: "2 unknown keys".to_owned(),
        details: vec![
            "\"colour\" at /home/alice/.config/work.toml:4".to_owned(),
            "\"verbsoe\" at /home/alice/.config/work.toml:9".to_owned(),
        ],
        needs: None,
        fix: Some(Fix {
            manual: "Rename \"colour\" to \"color\"".to_owned(),
            automatic: false,
        }),
    });
    report.add_check(Check {
        id: "dependencies.gpg".to_owned(),
        group: "Dependencies".to_owned(),
        status: CheckStatus::Info,
        message: "Configured signer found; signing not exercised".to_owned(),
        details: Vec::new(),
        needs: None,
        fix: None,
    });
    report.add_check(Check {
        id: "cache.dir".to_owned(),
        group: "Cache".to_owned(),
        status: CheckStatus::Fail,
        message: "/home/alice/.cache/app is not writable".to_owned(),
        details: Vec::new(),
        needs: None,
        fix: Some(Fix {
            manual: "chmod u+rwx /home/alice/.cache/app".to_owned(),
            automatic: true,
        }),
    });
    report.add_check(Check {
        id: "cache.index".to_owned(),
        group: "Cache".to_owned(),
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
    let json_text = render_json(&report).expect("serialize doctor json");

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
        status: CheckStatus::Warn,
        message: "newer version available".to_owned(),
        details: Vec::new(),
        needs: None,
        fix: Some(Fix {
            manual: "cargo install app".to_owned(),
            automatic: false,
        }),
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
    report.fixes.push(encore::doctor::FixResult {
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
    assert!(!quiet_text.contains("Install\n"));
    assert!(!quiet_text.contains("Dependencies\n"));
    assert!(quiet_text.contains("1 ok, 1 info, 1 warn, 1 fail, 1 skip"));

    let json_text = render_json(&report).expect("serialize with fixes");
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
        status: CheckStatus::Ok,
        message: "ok".to_owned(),
        details: Vec::new(),
        needs: None,
        fix: None,
    });
    report.add_check(Check {
        id: "config.alpha".to_owned(),
        group: "Config".to_owned(),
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
