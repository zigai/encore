//! Integration tests for `encore_cli::term`.

use std::borrow::Cow;
use std::collections::HashMap;
use std::io::Cursor;

use encore_cli::cli::EXIT_USAGE;
use encore_cli::term::{
    ConfirmError, CursorGuard, color_enabled_with_env, confirm_with_io, escape_controls,
    reset_sigpipe, terminal_height_from_env, terminal_size_from_env,
};

#[test]
fn color_policy_follows_no_color_spec_and_tty_rules() {
    let empty: HashMap<&str, &str> = HashMap::new();
    assert!(!color_enabled_with_env(false, |k| return empty
        .get(k)
        .copied()));
    assert!(color_enabled_with_env(true, |k| return empty
        .get(k)
        .copied()));

    let mut empty_no_color = HashMap::new();
    empty_no_color.insert("NO_COLOR", "");
    assert!(
        color_enabled_with_env(true, |k| return empty_no_color.get(k).copied()),
        "empty NO_COLOR must not disable color per no-color.org"
    );

    let mut set_no_color = HashMap::new();
    set_no_color.insert("NO_COLOR", "1");
    assert!(!color_enabled_with_env(true, |k| return set_no_color
        .get(k)
        .copied()));

    let mut empty_nocolor = HashMap::new();
    empty_nocolor.insert("NOCOLOR", "");
    assert!(color_enabled_with_env(true, |k| return empty_nocolor
        .get(k)
        .copied()));

    let mut set_nocolor = HashMap::new();
    set_nocolor.insert("NOCOLOR", "true");
    assert!(!color_enabled_with_env(true, |k| return set_nocolor
        .get(k)
        .copied()));

    let mut dumb_term = HashMap::new();
    dumb_term.insert("TERM", "dumb");
    assert!(!color_enabled_with_env(true, |k| return dumb_term
        .get(k)
        .copied()));

    let mut xterm = HashMap::new();
    xterm.insert("TERM", "xterm-256color");
    assert!(color_enabled_with_env(true, |k| return xterm
        .get(k)
        .copied()));
}

#[test]
fn clicolor_force_turns_color_on_unless_no_color_or_a_dumb_terminal_says_off() {
    for (variables, terminal, expected) in [
        (&[("CLICOLOR_FORCE", "1")][..], false, true),
        (&[("CLICOLOR_FORCE", "0")], false, false),
        (&[("CLICOLOR_FORCE", "0")], true, true),
        (&[("CLICOLOR_FORCE", "")], false, false),
        (&[("CLICOLOR_FORCE", "1"), ("NO_COLOR", "1")], true, false),
        (&[("CLICOLOR_FORCE", "1"), ("TERM", "dumb")], true, false),
    ] {
        let found = color_enabled_with_env(terminal, |key| {
            return variables
                .iter()
                .find(|(name, _)| return *name == key)
                .map(|(_, value)| return *value);
        });
        assert_eq!(found, expected, "{variables:?} terminal={terminal}");
    }
}

#[test]
fn terminal_size_env_fallback_validates_positive_numbers() {
    let mut env = HashMap::new();
    env.insert("COLUMNS", "120");
    env.insert("LINES", "40");
    assert_eq!(
        terminal_size_from_env(|k| return env.get(k).copied()),
        Some((120, 40))
    );
    assert_eq!(
        terminal_height_from_env(|k| return env.get(k).copied()),
        Some(40)
    );

    let mut only_lines = HashMap::new();
    only_lines.insert("LINES", "24");
    assert_eq!(
        terminal_size_from_env(|k| return only_lines.get(k).copied()),
        None
    );
    assert_eq!(
        terminal_height_from_env(|k| return only_lines.get(k).copied()),
        Some(24)
    );

    let mut invalid = HashMap::new();
    invalid.insert("COLUMNS", "0");
    invalid.insert("LINES", "abc");
    assert_eq!(
        terminal_size_from_env(|k| return invalid.get(k).copied()),
        None
    );
    assert_eq!(
        terminal_height_from_env(|k| return invalid.get(k).copied()),
        None
    );
}

#[test]
fn cursor_guard_emits_escapes_on_tty_and_restores_explicitly_and_on_drop() {
    let mut guard = CursorGuard::new(Vec::new(), true);
    guard.enter_alt_screen().expect("enter alt screen");
    guard.hide_cursor().expect("hide cursor");
    assert!(guard.is_alt_screen());
    assert!(guard.is_cursor_hidden());

    guard.restore().expect("explicit restore");
    assert!(!guard.is_alt_screen());
    assert!(!guard.is_cursor_hidden());

    let after_first_restore = guard.writer().clone();
    guard.restore().expect("second restore is idempotent");
    assert_eq!(guard.writer(), &after_first_restore);
    assert_eq!(
        String::from_utf8(after_first_restore).expect("utf8"),
        "\x1b[?1049h\x1b[?25l\x1b[?1049l\x1b[?25h"
    );

    let mut non_tty = CursorGuard::new(Vec::new(), false);
    non_tty.enter_alt_screen().expect("noop");
    non_tty.hide_cursor().expect("noop");
    non_tty.restore().expect("noop");
    assert!(non_tty.writer().is_empty());

    let mut shared = Vec::new();
    {
        let mut drop_guard = CursorGuard::new(&mut shared, true);
        drop_guard.hide_cursor().expect("hide");
    }
    assert_eq!(
        String::from_utf8(shared).expect("utf8"),
        "\x1b[?25l\x1b[?25h"
    );
}

#[test]
fn confirm_enforces_safe_default_case_insensitivity_and_non_tty_refusal() {
    let mut out = Vec::new();
    let mut input = Cursor::new(b"");
    let bypassed = confirm_with_io("Delete?", true, false, &mut input, &mut out)
        .expect("--yes bypasses non-tty");
    assert!(bypassed);
    assert!(out.is_empty());

    let mut out = Vec::new();
    let mut input = Cursor::new(b"y\n");
    let err = confirm_with_io("Delete?", false, false, &mut input, &mut out)
        .expect_err("non-tty without --yes must fail");
    assert!(matches!(err, ConfirmError::NonInteractive));
    assert_eq!(err.exit_code(), EXIT_USAGE);

    for (raw, expected) in [
        ("\n", false),
        ("", false),
        ("n\n", false),
        ("NO\n", false),
        ("y\n", true),
        ("YES\n", true),
        ("  YeS \n", true),
        ("maybe\ny\n", true),
    ] {
        let mut out = Vec::new();
        let mut reader = Cursor::new(raw.as_bytes());
        let answer = confirm_with_io("Proceed?", false, true, &mut reader, &mut out)
            .expect("confirm succeeds on tty");
        assert_eq!(answer, expected, "unexpected result for input {raw:?}");
        let prompt_text = String::from_utf8(out).expect("utf8");
        assert!(prompt_text.contains("Proceed? [y/N] "));
    }
}

#[test]
fn reset_sigpipe_runs_cleanly() {
    reset_sigpipe();
}

#[test]
fn escape_controls_rewrites_only_control_characters_and_borrows_clean_text() {
    let controls = ('\0'..='\u{9f}')
        .filter(|ch| return ch.is_control())
        .chain(['\u{061c}', '\u{200e}', '\u{200f}'])
        .chain('\u{202a}'..='\u{202e}')
        .chain('\u{2066}'..='\u{2069}');
    for ch in controls {
        let escaped = escape_controls(&ch.to_string()).into_owned();
        assert!(
            escaped.starts_with('\\') && escaped.is_ascii(),
            "{ch:?} became {escaped:?}"
        );
    }

    assert_eq!(
        escape_controls("a\n\r\t\0\x1b\x7f\u{9b}\u{202e}z"),
        r"a\n\r\t\x00\x1b\x7f\x9b\u202ez"
    );

    let clean = "C:\\n \u{a0}é 日本 🚀 \u{200d}\u{2029}\u{206a}";
    assert!(matches!(escape_controls(clean), Cow::Borrowed(text) if text == clean));
}
