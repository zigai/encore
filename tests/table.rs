//! Integration tests for `encore::table`.

use encore::table::{Column, Table, TableOptions};

#[test]
fn renders_thin_rule_table_with_alignment_summary_and_no_vertical_borders() {
    let table = Table::new(vec![
        Column::left("name"),
        Column::left("region"),
        Column::right("instances"),
        Column::right("cpu (%)"),
    ])
    .row(["prod-worker-01", "us-east-1", "8", "14.2"])
    .row(["staging-api", "eu-west-1", "2", "89.1"])
    .summary(["TOTAL", "", "10", ""]);

    let rendered = table.render();
    let lines: Vec<&str> = rendered.lines().collect();

    assert_eq!(lines.len(), 6);
    assert!(!rendered.contains('│'));
    assert!(!rendered.contains('┼'));

    assert_eq!(lines[0], "name            region     instances  cpu (%)");
    assert_eq!(lines[1], "─".repeat(lines[0].chars().count()));
    assert_eq!(lines[2], "prod-worker-01  us-east-1          8     14.2");
    assert_eq!(lines[3], "staging-api     eu-west-1          2     89.1");
    assert_eq!(lines[4], lines[1]);
    assert_eq!(lines[5], "TOTAL                             10");
}

#[test]
fn renders_clean_empty_state_notice_without_header_or_rules() {
    let table = Table::new(vec![Column::left("name"), Column::right("count")])
        .empty_message("No instances found.");

    let rendered = table.render();
    assert_eq!(rendered, "No instances found.\n");
    assert!(!rendered.contains('─'));
}

#[test]
fn truncates_only_secondary_columns_unless_no_truncate_is_set() {
    let table = Table::new(vec![
        Column::left("id"),
        Column::left("description").secondary(true),
        Column::right("size"),
    ])
    .row([
        "srv-01",
        "Primary production web cluster running in eu-west-1",
        "42",
    ]);

    let truncated = table.render_with(TableOptions::new().max_width(Some(32)));
    assert!(truncated.contains("srv-01"));
    assert!(truncated.contains("42"));
    assert!(truncated.contains('…'));
    for line in truncated.lines() {
        assert!(
            line.chars().count() <= 32,
            "line exceeded width 32: {line:?}"
        );
    }

    let expanded = table.render_with(TableOptions::new().max_width(Some(32)).no_truncate(true));
    assert!(expanded.contains("Primary production web cluster running in eu-west-1"));
    assert!(!expanded.contains('…'));
}

#[test]
fn aligns_columns_ignoring_ansi_escape_sequences() {
    let table = Table::new(vec![Column::left("service"), Column::left("status")])
        .row(["api", "\x1b[32mok\x1b[0m"])
        .row(["worker", "\x1b[31mfail\x1b[0m"]);

    let rendered = table.render();
    let lines: Vec<&str> = rendered.lines().collect();
    assert_eq!(lines[0], "service  status");
    assert_eq!(lines[1], "───────────────");
    assert_eq!(lines[2], "api      \x1b[32mok\x1b[0m");
    assert_eq!(lines[3], "worker   \x1b[31mfail\x1b[0m");
}

fn csi_terminated(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == 0x1b && bytes.get(i + 1) == Some(&b'[') {
            i += 2;
            while i < bytes.len() && (0x20..=0x3f).contains(&bytes[i]) {
                i += 1;
            }
            if i >= bytes.len() || !(0x40..=0x7e).contains(&bytes[i]) {
                return false;
            }
        }
        i += 1;
    }

    return true;
}

fn osc_terminated(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == 0x1b && bytes.get(i + 1) == Some(&b']') {
            i += 2;

            let mut closed = false;
            while i < bytes.len() {
                if bytes[i] == 0x07 {
                    closed = true;
                    break;
                }
                if bytes[i] == 0x1b && bytes.get(i + 1) == Some(&b'\\') {
                    i += 1;
                    closed = true;
                    break;
                }
                i += 1;
            }
            if !closed {
                return false;
            }
        }
        i += 1;
    }

    return true;
}

fn display_cols(text: &str) -> usize {
    let mut cols = 0usize;
    let bytes = text.as_bytes();
    let mut i = 0usize;

    while i < bytes.len() {
        if bytes[i] == 0x1b && bytes.get(i + 1) == Some(&b'[') {
            i += 2;
            while i < bytes.len() && (0x20..=0x3f).contains(&bytes[i]) {
                i += 1;
            }
            if i < bytes.len() {
                i += 1;
            }

            continue;
        }
        if bytes[i] == 0x1b && bytes.get(i + 1) == Some(&b']') {
            i += 2;
            while i < bytes.len() {
                if bytes[i] == 0x07 {
                    i += 1;
                    break;
                }
                if bytes[i] == 0x1b && bytes.get(i + 1) == Some(&b'\\') {
                    i += 2;
                    break;
                }
                i += 1;
            }

            continue;
        }
        let ch = text[i..].chars().next().expect("valid char boundary");
        if ('\u{2e80}'..='\u{a4cf}').contains(&ch)
            || ('\u{ff01}'..='\u{ff60}').contains(&ch)
            || ('\u{1f300}'..='\u{1f9ff}').contains(&ch)
        {
            cols += 2;
        } else if !('\u{0300}'..='\u{036f}').contains(&ch) {
            cols += 1;
        }
        i += ch.len_utf8();
    }

    return cols;
}

#[test]
fn truncated_ansi_cell_keeps_escape_integrity_and_resets_only_when_opened() {
    let table = Table::new(vec![
        Column::left("service"),
        Column::left("description").secondary(true),
    ])
    .row(["api", "\x1b[32mPrimary production web cluster\x1b[0m"]);

    for target in [12usize, 20] {
        let out = table.render_with(TableOptions::new().max_width(Some(target)));
        assert!(csi_terminated(&out), "truncated CSI at {target}: {out:?}");
        assert_eq!(
            out.matches("\x1b[0m").count(),
            1,
            "reset dropped or duplicated at {target}: {out:?}"
        );
    }

    let pre_color = Table::new(vec![
        Column::left("service"),
        Column::left("description").secondary(true),
    ])
    .row(["api", "prefix \x1b[32mgreen\x1b[0m"]);
    let cut_before_color = pre_color.render_with(TableOptions::new().max_width(Some(14)));
    assert!(csi_terminated(&cut_before_color));
    assert_eq!(
        cut_before_color.matches("\x1b[0m").count(),
        0,
        "must not emit spurious reset when SGR was never opened: {cut_before_color:?}"
    );

    let already_reset = Table::new(vec![
        Column::left("service"),
        Column::left("description").max_width(8),
    ])
    .row(["api", "\x1b[32mhi\x1b[0m world again"]);
    let cut_after_reset = already_reset.render();
    assert!(csi_terminated(&cut_after_reset));
    assert_eq!(
        cut_after_reset.matches("\x1b[0m").count(),
        1,
        "must not duplicate already-emitted reset: {cut_after_reset:?}"
    );
}

#[test]
fn wide_chars_respect_column_width_and_right_alignment() {
    let trunc_table = Table::new(vec![
        Column::left("id"),
        Column::left("desc").secondary(true),
    ])
    .row(["a", "日本語日本語日本語日本語"]);
    let trunc_out = trunc_table.render_with(TableOptions::new().max_width(Some(12)));
    for line in trunc_out.lines() {
        assert!(
            display_cols(line) <= 12,
            "line wider than 12 columns: {line:?}"
        );
    }
    assert_eq!(
        trunc_out.lines().nth(2),
        Some("a   日本語…"),
        "expected 7-col truncated cell in 8-col budget: {trunc_out:?}"
    );

    let tighter_out = trunc_table.render_with(TableOptions::new().max_width(Some(10)));
    for line in tighter_out.lines() {
        assert!(
            display_cols(line) <= 10,
            "line wider than 10 columns: {line:?}"
        );
    }
    assert_eq!(
        tighter_out.lines().nth(2),
        Some("a   日本…"),
        "expected 5-col truncated cell in 6-col budget: {tighter_out:?}"
    );

    let aligned_table = Table::new(vec![Column::left("name"), Column::right("n")])
        .row(["日本語", "1"])
        .row(["ab", "2"])
        .row(["Ａ🚀", "3"]);
    let out = aligned_table.render();
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines[0], "name    n");
    assert_eq!(lines[1], "─────────");
    assert_eq!(lines[2], "日本語  1");
    assert_eq!(lines[3], "ab      2");
    assert_eq!(lines[4], "Ａ🚀    3");
}

#[test]
fn osc8_hyperlinks_are_zero_width_and_close_on_truncation() {
    let st_link = "\x1b]8;;https://example.com/x\x1b\\link\x1b]8;;\x1b\\";
    let bel_link = "\x1b]8;;https://example.com/y\x07item\x1b]8;;\x07";
    let linked = Table::new(vec![
        Column::left("id"),
        Column::left("link"),
        Column::right("num"),
    ])
    .row(["a", st_link, "11"])
    .row(["b", bel_link, "22"])
    .row(["c", "plain", "33"])
    .render();

    let lines: Vec<&str> = linked.lines().collect();
    assert_eq!(lines[0], "id  link   num");
    assert_eq!(lines[1], "──────────────");
    assert_eq!(display_cols(lines[2]), 14);
    assert_eq!(display_cols(lines[3]), 14);
    assert_eq!(lines[4], "c   plain   33");

    let long_link = Table::new(vec![
        Column::left("id"),
        Column::left("link").max_width(5),
        Column::right("num"),
    ])
    .row([
        "a",
        "\x1b]8;;https://example.com/long\x1b\\clickable\x1b]8;;\x1b\\",
        "1",
    ])
    .render();

    assert!(osc_terminated(&long_link), "broken OSC-8: {long_link:?}");
    assert_eq!(
        long_link.matches("\x1b]8;;\x1b\\").count(),
        1,
        "truncated hyperlink must emit closing OSC-8: {long_link:?}"
    );
    let data_line = long_link.lines().nth(2).expect("row line");
    assert_eq!(display_cols(data_line), 14);
}

fn render_cell(cell: &str) -> String {
    let rendered = Table::new(vec![Column::left("v")]).row([cell]).render();
    return rendered.lines().nth(2).expect("row line").to_owned();
}

#[test]
fn escapes_terminal_sequences_other_than_styles_and_links() {
    for (name, cell, expected) in [
        ("clear screen", "a\x1b[2Jb", r"a\x1b[2Jb"),
        ("cursor move", "\x1b[10;5H", r"\x1b[10;5H"),
        ("private cursor mode", "\x1b[?25m", r"\x1b[?25m"),
        ("private key mode", "\x1b[>4m", r"\x1b[>4m"),
        ("window title", "\x1b]0;owned\x07", r"\x1b]0;owned\x07"),
        ("device control", "\x1bPq#0\x1b\\", r"\x1bPq#0\x1b\"),
        ("lone escape", "a\x1b", r"a\x1b"),
        ("cut-off style", "\x1b[31", r"\x1b[31"),
        ("cut-off link", "\x1b]8;;https://a", r"\x1b]8;;https://a"),
        ("control in link", "\x1b]8;;a\nb\x07", r"\x1b]8;;a\nb\x07"),
        ("C1 in link", "\x1b]8;;a\u{9c}\x07", r"\x1b]8;;a\x9c\x07"),
        (
            "bidi in link",
            "\x1b]8;;\u{202e}\x07",
            r"\x1b]8;;\u202e\x07",
        ),
        ("C1 sequence introducer", "\u{9b}2J", r"\x9b2J"),
        ("bell and delete", "\x07\x7f", r"\x07\x7f"),
    ] {
        assert_eq!(render_cell(cell), expected, "{name}");
    }
}

#[test]
fn line_breaks_and_tabs_in_cells_cannot_add_lines_or_shift_columns() {
    let rendered = Table::new(vec![Column::left("name"), Column::left("state")])
        .row(["a\nfake  ok\r\tz", "up"])
        .render();

    let lines: Vec<&str> = rendered.split('\n').collect();
    assert_eq!(lines.len(), 4, "{rendered:?}");
    assert_eq!(lines[2], r"a\nfake  ok\r\tz  up");
}

#[test]
fn escapes_bidirectional_controls_in_cells() {
    assert_eq!(
        render_cell("\u{202e}txt\u{2066}\u{200f}\u{061c}"),
        r"\u202etxt\u2066\u200f\u061c"
    );
}

#[test]
fn escapes_headers_and_summary() {
    let rendered = Table::new(vec![Column::left("na\x1b[2Jme")])
        .row(["x"])
        .summary(["to\ntal\u{202e}"])
        .render();

    let lines: Vec<&str> = rendered.lines().collect();
    assert_eq!(lines.len(), 5, "{rendered:?}");
    assert_eq!(lines[0], r"na\x1b[2Jme");
    assert_eq!(lines[4], r"to\ntal\u202e");
}

#[test]
fn closes_styles_and_links_a_cell_leaves_open() {
    const RESET: &str = "\x1b[0m";
    const UNLINK: &str = "\x1b]8;;\x1b\\";
    for (name, cell, closer) in [
        ("color", "\x1b[31mred", RESET),
        ("reset then set", "\x1b[0;31mred", RESET),
        ("indexed color zero", "\x1b[38;5;0mink", RESET),
        ("true color black", "\x1b[38;2;0;0;0mink", RESET),
        ("one of two left open", "\x1b[1;31mred\x1b[39m", RESET),
        ("link ended by BEL", "\x1b]8;;https://a\x07a", UNLINK),
        ("link ended by ST", "\x1b]8;;https://a\x1b\\a", UNLINK),
        ("set then reset", "\x1b[31;0mplain", ""),
        ("color switched off", "\x1b[31mred\x1b[39m", ""),
        ("bold switched off", "\x1b[1mb\x1b[22m", ""),
        ("underline switched off", "\x1b[4:3mu\x1b[4:0m", ""),
        ("empty reset", "\x1b[32mok\x1b[m", ""),
    ] {
        assert_eq!(render_cell(cell), format!("{cell}{closer}"), "{name}");
    }

    let open = "\x1b]8;;https://a\x07\x1b[31mabcdefgh";
    let table = Table::new(vec![
        Column::left("v").secondary(true),
        Column::left("next"),
    ])
    .row([open, "n"])
    .row(["plain", "n"]);

    let full = table.render();
    assert_eq!(
        full.lines().nth(2),
        Some(format!("{open}{UNLINK}{RESET}  n").as_str())
    );

    let cut = table.render_with(TableOptions::new().max_width(Some(11)));
    assert_eq!(
        cut.lines().nth(2),
        Some(format!("\x1b]8;;https://a\x07\x1b[31mabcd…{UNLINK}{RESET}  n").as_str())
    );
}

#[test]
fn measures_escaped_cells_by_their_escaped_width() {
    let table = Table::new(vec![Column::left("v").secondary(true), Column::right("n")])
        .row(["a\tb\u{9b}", "1"])
        .row(["abcdefg", "2"]);

    let full = table.render();
    let lines: Vec<&str> = full.lines().collect();
    assert_eq!(lines[2], r"a\tb\x9b  1");
    assert_eq!(lines[3], "abcdefg   2");

    let cut = table.render_with(TableOptions::new().max_width(Some(8)));
    assert_eq!(cut.lines().nth(2), Some(r"a\tb…  1"));
}
