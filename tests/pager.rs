//! Integration tests for `encore_cli::pager`.

#[cfg(unix)]
use encore_cli::pager::run_pager;
use encore_cli::pager::{PagerCommand, resolve_pager_command, should_page};

#[test]
fn should_page_skips_non_tty_disabled_and_short_output() {
    let ten_lines = "line\n".repeat(10);
    let twenty_five_lines = "line\n".repeat(25);

    assert!(!should_page(&twenty_five_lines, false, Some(24), false));
    assert!(!should_page(&twenty_five_lines, true, Some(24), true));
    assert!(!should_page(&ten_lines, true, Some(24), false));
    assert!(!should_page(&ten_lines, true, Some(10), false));
    assert!(!should_page(&twenty_five_lines, true, None, false));
    assert!(!should_page(&twenty_five_lines, true, Some(0), false));
    assert!(!should_page("", true, Some(10), false));

    assert!(should_page(&twenty_five_lines, true, Some(24), false));
}

#[test]
fn resolve_pager_honors_env_as_is_and_falls_back_to_less_firx() {
    let unset = resolve_pager_command(None);
    assert_eq!(
        unset,
        PagerCommand {
            program: "less".to_owned(),
            args: vec!["-FIRX".to_owned()],
        }
    );

    let blank = resolve_pager_command(Some("   "));
    assert_eq!(blank, unset);
    assert_eq!(resolve_pager_command(Some("''")), unset);
    assert_eq!(resolve_pager_command(Some("\"\"")), unset);
    assert_eq!(resolve_pager_command(Some("'' -R")), unset);

    let cat = resolve_pager_command(Some("cat"));
    assert_eq!(
        cat,
        PagerCommand {
            program: "cat".to_owned(),
            args: Vec::new(),
        }
    );

    let custom = resolve_pager_command(Some("bat --style=plain --paging=always"));
    assert_eq!(
        custom,
        PagerCommand {
            program: "bat".to_owned(),
            args: vec!["--style=plain".to_owned(), "--paging=always".to_owned()],
        }
    );

    let quoted = resolve_pager_command(Some("\"/usr/local/bin/my pager\" --prompt='page %p'"));
    assert_eq!(
        quoted,
        PagerCommand {
            program: "/usr/local/bin/my pager".to_owned(),
            args: vec!["--prompt=page %p".to_owned()],
        }
    );
}

#[cfg(unix)]
#[test]
fn run_pager_ignores_broken_pipe_when_pager_exits_early() {
    let early_exit = PagerCommand {
        program: "sh".to_owned(),
        args: vec!["-c".to_owned(), "exit 0".to_owned()],
    };
    let large_payload = "0123456789abcdef\n".repeat(32_768);
    run_pager(&early_exit, &large_payload).expect("early pager exit must not fail with EPIPE");
}

#[test]
fn double_quoted_backslash_preserves_literal_before_ordinary_chars() {
    let prompt_escape = resolve_pager_command(Some("\"a\\nb\" arg"));
    assert_eq!(prompt_escape.program, "a\\nb");
    assert_eq!(prompt_escape.args, ["arg"]);

    let windows_path = resolve_pager_command(Some("\"C:\\Program Files\\pager\" -x"));
    assert_eq!(windows_path.program, "C:\\Program Files\\pager");
    assert_eq!(windows_path.args, ["-x"]);

    let special_escapes =
        resolve_pager_command(Some("\"a\\\\b\" \"say \\\"hi\\\"\" \"\\$PAGER \\`id\\`\""));
    assert_eq!(special_escapes.program, "a\\b");
    assert_eq!(special_escapes.args, ["say \"hi\"", "$PAGER `id`"]);

    let trailing_backslash = resolve_pager_command(Some("\"abc\\"));
    assert_eq!(trailing_backslash.program, "abc\\");

    let bare_backslash = resolve_pager_command(Some("\\"));
    assert_eq!(bare_backslash.program, "\\");
    assert!(bare_backslash.args.is_empty());
}
