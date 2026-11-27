//! Integration tests for `encore::pager`.

use encore::pager::{PagerCommand, resolve_pager_command, run_pager, should_page};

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
