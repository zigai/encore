//! Integration tests for `encore_cli::table`.

#![expect(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::string_slice,
    reason = "helpers outside test functions fail the test"
)]

#[cfg(unix)]
use encore_cli::table::stdout_width;
use encore_cli::table::{Column, Table, TableOptions};
use unicode_width::UnicodeWidthStr;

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
        Column::left("description").truncate(),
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
        Column::left("description").truncate(),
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
        Column::left("description").truncate(),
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
    let cut_after_reset = already_reset.render_with(TableOptions::new().max_width(Some(80)));
    assert!(csi_terminated(&cut_after_reset));
    assert_eq!(
        cut_after_reset.matches("\x1b[0m").count(),
        1,
        "must not duplicate already-emitted reset: {cut_after_reset:?}"
    );
}

#[test]
fn wide_chars_respect_column_width_and_right_alignment() {
    let trunc_table = Table::new(vec![Column::left("id"), Column::left("desc").truncate()])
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
    .render_with(TableOptions::new().max_width(Some(80)));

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
    let table = Table::new(vec![Column::left("v").truncate(), Column::left("next")])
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
    let table = Table::new(vec![Column::left("v").truncate(), Column::right("n")])
        .row(["a\tb\u{9b}", "1"])
        .row(["abcdefg", "2"]);

    let full = table.render();
    let lines: Vec<&str> = full.lines().collect();
    assert_eq!(lines[2], r"a\tb\x9b  1");
    assert_eq!(lines[3], "abcdefg   2");

    let cut = table.render_with(TableOptions::new().max_width(Some(8)));
    assert_eq!(cut.lines().nth(2), Some(r"a\tb…  1"));
}

const UNLINK: &str = "\x1b]8;;\x1b\\";

fn limited(width: usize) -> TableOptions {
    return TableOptions::new().max_width(Some(width));
}

fn plain_width(line: &str) -> usize {
    let mut plain = String::new();
    let mut rest = line;

    while let Some((before, sequence)) = rest.split_once('\x1b') {
        plain.push_str(before);
        let end = if sequence.starts_with('[') {
            sequence.find('m').map(|end| return end + 1)
        } else {
            sequence.find("\x1b\\").map(|end| return end + 2)
        };
        rest = sequence
            .get(end.expect("complete sequence")..)
            .unwrap_or_default();
    }
    plain.push_str(rest);
    return plain.width();
}

#[test]
fn no_line_exceeds_a_limit_the_minimum_widths_fit() {
    let table = Table::new(vec![
        Column::left("id"),
        Column::left("summary of the change").truncate(),
        Column::right("notes about it").wrap().shrink_priority(1),
    ])
    .row([
        "job-1",
        "日本語のとても長い説明 and more",
        "a supercalifragilisticexpialidocious word 👨‍👩‍👧 🇸🇮",
    ])
    .row([
        "job-22",
        "short",
        "\x1b[31mred text that keeps going\x1b[0m",
    ])
    .summary(["total", "two jobs in the queue", "none"]);

    // id 6, two gaps of 2, and two flexible columns of at least 4.
    for limit in 18..90 {
        for options in [limited(limit), limited(limit).full(true)] {
            let out = table.render_with(options);
            for line in out.lines() {
                assert!(plain_width(line) <= limit, "{limit}: {line:?}\n{out}");
            }
        }
    }
}

#[test]
fn wraps_between_words_and_reopens_styles_and_links_on_each_line() {
    let link = "\x1b]8;;https://example.com\x1b\\";
    let cell = format!("\x1b[31malpha beta gamma\x1b[0m {link}delta epsilonzetaeta{UNLINK}");
    let out = Table::new(vec![Column::left("id"), Column::left("notes").wrap()])
        .row(["a", cell.as_str()])
        .row(["b", "one  two"])
        .render_with(limited(14));

    let expected = [
        "id  notes".to_owned(),
        "─".repeat(14),
        "a   \x1b[31malpha beta\x1b[0m".to_owned(),
        "    \x1b[31mgamma\x1b[0m".to_owned(),
        format!("    {link}delta{UNLINK}"),
        format!("    {link}epsilonzet{UNLINK}"),
        format!("    {link}aeta{UNLINK}"),
        "b   one  two".to_owned(),
    ];
    assert_eq!(out.lines().collect::<Vec<_>>(), expected);
}

#[test]
fn full_wraps_truncating_and_plain_columns_instead_of_cutting() {
    let out = Table::new(vec![
        Column::left("name"),
        Column::right("description").truncate().max_width(5),
    ])
    .row(["alpha beta", "one two"])
    .render_with(limited(12).full(true));

    let expected = [
        "name   descr",
        "       iptio",
        "           n",
        "────────────",
        "alpha    one",
        "beta     two",
    ];
    assert_eq!(out.lines().collect::<Vec<_>>(), expected);
}

#[test]
fn higher_priority_columns_give_up_width_first() {
    let table = Table::new(vec![
        Column::left("name").truncate(),
        Column::left("desc").truncate().shrink_priority(1),
    ])
    .row(["abcdefghijklmn", "klmnopqrst"]);

    for (limit, row) in [(22, "abcdefghijklmn  klmno…"), (14, "abcdefg…  klm…")] {
        let out = table.render_with(limited(limit));
        assert_eq!(out.lines().nth(2), Some(row), "{out}");
    }
}

#[test]
fn shrinking_stops_at_each_column_minimum() {
    let out = Table::new(vec![
        Column::left("a").truncate().min_width(8),
        Column::left("b").wrap().min_width(6),
    ])
    .row(["abcdefghij", "one two three"])
    .render_with(limited(10));

    let expected = [
        "a         b",
        "────────────────",
        "abcdefg…  one",
        "          two",
        "          three",
    ];
    assert_eq!(out.lines().collect::<Vec<_>>(), expected);
}

#[test]
fn falls_back_to_records_only_when_the_minimum_widths_do_not_fit() {
    let table = Table::new(vec![
        Column::left("id"),
        Column::left("path").truncate(),
        Column::left("notes").wrap(),
    ])
    .row(["svc-alpha", "/var/log/a.log", "healthy"])
    .row(["svc-beta", "/var/log/b.log"])
    .summary(["TOTAL", "", "2"]);

    assert_eq!(
        table.render_with(limited(20).card_fallback(true)),
        "id: svc-alpha\npath: /var/log/a.log\nnotes: healthy\n\n\
         id: svc-beta\npath: /var/log/b.log\nnotes:\n\n\
         id: TOTAL\nnotes: 2\n"
    );

    for options in [
        limited(21).card_fallback(true),
        limited(20),
        limited(20).card_fallback(true).no_truncate(true),
    ] {
        let out = table.render_with(options);
        assert!(out.contains('─') && !out.contains("id:"), "{out}");
    }
}

#[test]
fn truncation_keeps_characters_and_emoji_sequences_whole() {
    let table = |cell: &str| {
        return Table::new(vec![Column::left("v").truncate().min_width(1)]).row([cell]);
    };

    for (name, cell, limit, expected) in [
        ("joined emoji dropped", "ab👨‍👩‍👧cd", 4, "ab…"),
        ("joined emoji kept", "ab👨‍👩‍👧cd", 5, "ab👨‍👩‍👧…"),
        ("flags", "🇸🇮🇫🇷🇩🇪", 4, "🇸🇮…"),
        ("skin tone", "👋🏽👋🏽👋🏽", 4, "👋🏽…"),
        (
            "keycap",
            "1\u{fe0f}\u{20e3}2\u{fe0f}\u{20e3}3",
            4,
            "1\u{fe0f}\u{20e3}…",
        ),
        (
            "variation selector",
            "❤\u{fe0f}❤\u{fe0f}❤\u{fe0f}",
            4,
            "❤\u{fe0f}…",
        ),
        ("combining accent", "cafe\u{301}teria", 5, "cafe\u{301}…"),
        ("spacing vowel sign", "काकाका", 4, "का…"),
        ("consonants joined by a virama", "क्षक्षक्ष", 4, "क्ष…"),
        (
            "style before an accent",
            "cafe\x1b[31m\u{301}teria",
            5,
            "cafe\x1b[31m\u{301}…\x1b[0m",
        ),
    ] {
        let out = table(cell).render_with(limited(limit));
        assert_eq!(out.lines().nth(2), Some(expected), "{name}");
    }
}

#[test]
fn wrapping_keeps_emoji_sequences_and_marks_whole() {
    for (cell, limit, expected) in [
        ("🇸🇮🇫🇷🇩🇪", 5, vec!["🇸🇮🇫🇷", "🇩🇪"]),
        ("cafe\u{301}", 3, vec!["caf", "e\u{301}"]),
        ("👨‍👩‍👧👨‍👩‍👧", 3, vec!["👨‍👩‍👧", "👨‍👩‍👧"]),
    ] {
        let out = Table::new(vec![Column::left("v").wrap().min_width(1)])
            .row([cell])
            .render_with(limited(limit));
        assert_eq!(out.lines().skip(2).collect::<Vec<_>>(), expected, "{out}");
    }
}

#[test]
fn emoji_sequences_take_two_columns_when_aligning() {
    let out = Table::new(vec![Column::left("v"), Column::right("n")])
        .row(["👨‍👩‍👧", "1"])
        .row(["👋🏽", "2"])
        .row(["ab", "3"])
        .render();

    let expected = ["v   n", "─────", "👨‍👩‍👧  1", "👋🏽  2", "ab  3"];
    assert_eq!(out.lines().collect::<Vec<_>>(), expected);
}

#[test]
fn nothing_is_cut_or_wrapped_without_a_width_limit() {
    let long = "a long value that would not fit in a narrow column";
    let table = Table::new(vec![
        Column::left("a").truncate(),
        Column::left("b").wrap(),
        Column::left("c").max_width(5),
    ])
    .row([long, long, long]);
    let row = format!("{long}  {long}  {long}");

    for options in [
        TableOptions::new(),
        TableOptions::new().full(true).card_fallback(true),
        limited(10).no_truncate(true).card_fallback(true),
    ] {
        let out = table.render_with(options);
        assert_eq!(out.lines().nth(2), Some(row.as_str()), "{out}");
        assert_eq!(out.lines().count(), 3, "{out}");
    }
}

#[test]
fn escaped_text_stays_escaped_when_wrapped_listed_or_empty() {
    let table = Table::new(vec![Column::left("v\x1b").wrap()]).row(["one\ntwo\x1b[2J three"]);

    let wrapped = table.render_with(limited(6));
    let expected = [r"v\x1b", "──────", r"one\nt", r"wo\x1b", "[2J", "three"];
    assert_eq!(wrapped.lines().collect::<Vec<_>>(), expected);

    assert_eq!(
        table.render_with(limited(3).card_fallback(true)),
        "v\\x1b:\n  one\\\n  ntwo\n  \\x1b\n  [2J\n  thre\n  e\n"
    );

    let empty = Table::new(vec![Column::left("na\x1b[2Jme")]).empty_message("no\x1b[2J");
    assert_eq!(empty.render(), "no\\x1b[2J\n");
    assert_eq!(
        empty.show_header_when_empty(true).render(),
        format!("na\\x1b[2Jme\n{}\n", "─".repeat(11))
    );
}

#[cfg(unix)]
#[test]
fn stdout_width_is_the_terminal_width_and_a_positive_columns_when_piped() {
    use std::env;
    use std::fs::File;
    use std::io::{self, Write};
    use std::os::fd::{FromRawFd, OwnedFd};
    use std::process::{Command, Stdio};
    use std::ptr;
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    const PROBE: &str = "ENCORE_TEST_PRINT_WIDTH";

    if env::var_os(PROBE).is_some() {
        writeln!(io::stderr(), "width={:?}", stdout_width()).expect("write width");
        return;
    }

    let report = |stdout: Stdio, columns: Option<&str>| {
        let mut command = Command::new(env::current_exe().expect("test binary"));
        command
            .args([
                "--exact",
                "stdout_width_is_the_terminal_width_and_a_positive_columns_when_piped",
                "--nocapture",
            ])
            .env(PROBE, "1")
            .env_remove("COLUMNS")
            .env("LINES", "10")
            .stdout(stdout)
            .stderr(Stdio::piped());

        if let Some(columns) = columns {
            command.env("COLUMNS", columns);
        }
        let child = command.spawn().expect("spawn probe");
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || return tx.send(child.wait_with_output()));
        let output = rx
            .recv_timeout(Duration::from_secs(10))
            .expect("probe finishes")
            .expect("probe output");
        return String::from_utf8(output.stderr).expect("utf-8");
    };

    let mut size = libc::winsize {
        ws_row: 10,
        ws_col: 57,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    let (mut controller, mut terminal) = (0, 0);
    // SAFETY: both descriptors and `size` are valid for the call, and the name and
    // termios arguments may be null.
    let rc = unsafe {
        libc::openpty(
            &raw mut controller,
            &raw mut terminal,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::from_mut(&mut size),
        )
    };
    assert_eq!(rc, 0, "openpty: {}", io::Error::last_os_error());
    // SAFETY: `openpty` succeeded, so both are open descriptors owned by nothing else.
    let (controller, terminal) = unsafe {
        (
            OwnedFd::from_raw_fd(controller),
            File::from_raw_fd(terminal),
        )
    };

    assert!(report(terminal.into(), Some("33")).contains("width=Some(57)"));
    for (columns, width) in [
        (Some("33"), "width=Some(33)"),
        (Some("0"), "width=None"),
        (Some("abc"), "width=None"),
        (None, "width=None"),
    ] {
        let found = report(Stdio::piped(), columns);
        assert!(found.contains(width), "{columns:?}: {found}");
    }

    drop(controller);
}

fn styled_sample() -> Table {
    return Table::new(vec![
        Column::left("name"),
        Column::right("size"),
        Column::left("note").dim(),
    ])
    .row(["alpha", "1", "\x1b[31mred\x1b[0m and plain"])
    .row(["beta", "20", ""])
    .summary(["TOTAL", "21", "two"]);
}

#[test]
fn color_makes_the_header_bold_and_the_rule_and_dim_columns_dim() {
    let plain = styled_sample().render();
    let colored = styled_sample().render_with(TableOptions::new().color(true));
    let lines: Vec<&str> = colored.lines().collect();

    assert_eq!(
        lines[0],
        "\x1b[1mname\x1b[0m   \x1b[1msize\x1b[0m  \x1b[1mnote\x1b[0m"
    );
    assert!(lines[1].starts_with("\x1b[2m─"), "{colored:?}");
    assert!(lines[1].ends_with("─\x1b[0m"), "{colored:?}");
    // Dimming starts again after the cell's own reset.
    assert_eq!(
        lines[2],
        "alpha     1  \x1b[2m\x1b[31m\x1b[2mred\x1b[0m\x1b[2m and plain\x1b[0m"
    );
    assert_eq!(lines[3], "beta     20");
    assert_eq!(lines[5], "TOTAL    21  \x1b[2mtwo\x1b[0m");

    let stripped = colored
        .replace("\x1b[1m", "")
        .replace("\x1b[2m", "")
        .replace("\x1b[0m", "")
        .replace("\x1b[31m", "");
    let plain_stripped = plain.replace("\x1b[31m", "").replace("\x1b[0m", "");
    assert_eq!(stripped, plain_stripped);
    assert!(
        !plain.contains("\x1b[1m") && !plain.contains("\x1b[2m"),
        "{plain:?}"
    );
}

#[test]
fn every_wrapped_or_cut_line_of_a_dim_column_is_dim() {
    for column in [Column::left("note").wrap(), Column::left("note").truncate()] {
        let table = Table::new(vec![column.dim()]).row(["several words that do not fit"]);
        let out = table.render_with(limited(12).color(true));

        for line in out.lines().skip(2) {
            assert!(line.starts_with("\x1b[2m"), "{out:?}");
            assert!(line.ends_with("\x1b[0m"), "{out:?}");
        }
        assert!(out.lines().count() > 2, "{out:?}");
    }
}

fn cards(column: Column, value: &str, limit: usize) -> String {
    // A first column too wide for the limit forces the fallback.
    return Table::new(vec![Column::left("id"), column])
        .row(["a-rather-long-identifier-here", value])
        .render_with(limited(limit).card_fallback(true))
        .strip_prefix("id: a-rather-long-id\n    entifier-here\n")
        .expect("the identifier's record")
        .to_owned();
}

#[test]
fn records_wrap_long_values_under_the_value() {
    let value = "alpha beta gamma delta epsilon";

    for column in [Column::left("notes"), Column::left("notes").wrap()] {
        assert_eq!(
            cards(column, value, 20),
            "notes: alpha beta\n       gamma delta\n       epsilon\n"
        );
    }
}

#[test]
fn records_honor_truncation_and_width_caps() {
    let value = "alpha beta gamma delta epsilon";

    for (name, column, expected) in [
        (
            "truncating",
            Column::left("notes").truncate(),
            "notes: alpha beta g…\n",
        ),
        (
            "truncating with a cap",
            Column::left("notes").truncate().max_width(8),
            "notes: alpha b…\n",
        ),
        (
            "kept with a cap",
            Column::left("notes").max_width(8),
            "notes: alpha b…\n",
        ),
        (
            "kept with a cap wider than the line",
            Column::left("notes").max_width(20),
            "notes: alpha beta\n       gamma de…\n",
        ),
        (
            "wrapping with a cap",
            Column::left("notes").wrap().max_width(11),
            "notes: alpha beta\n       gamma delta\n       epsilon\n",
        ),
    ] {
        assert_eq!(cards(column, value, 20), expected, "{name}");
    }
}

#[test]
fn records_put_the_value_below_a_header_that_leaves_no_room() {
    let out = cards(
        Column::left("a-very-long-header"),
        "alpha beta gamma delta",
        20,
    );

    assert_eq!(out, "a-very-long-header:\n  alpha beta gamma\n  delta\n");
}

#[test]
fn records_wrap_totals_and_style_headers_and_dim_values() {
    let table = Table::new(vec![Column::left("id"), Column::left("notes").dim()])
        .row(["a-rather-long-identifier-here", "alpha beta gamma delta"])
        .summary(["", "alpha beta gamma delta"]);
    let out = table.render_with(limited(20).card_fallback(true).color(true));

    let value = "\x1b[1mnotes\x1b[0m: \x1b[2malpha beta\x1b[0m\n       \x1b[2mgamma delta\x1b[0m\n";
    assert_eq!(
        out,
        format!("\x1b[1mid\x1b[0m: a-rather-long-id\n    entifier-here\n{value}\n{value}")
    );
}

#[test]
fn a_long_word_breaks_after_its_last_slash_that_fits() {
    for (word, lines) in [
        ("abcdefghijkl", &["abcdefgh", "ijkl"][..]),
        ("ab/cd/efghij", &["ab/cd/", "efghij"]),
        ("abcdefghij/kl", &["abcdefgh", "ij/kl"]),
        ("/abcdefghij", &["/abcdefg", "hij"]),
        ("/abc/defghij", &["/abc/", "defghij"]),
    ] {
        let table = Table::new(vec![Column::left("v").wrap().min_width(8)]).row([word]);
        let rendered = table.render_with(TableOptions::new().max_width(Some(8)));
        let shown: Vec<&str> = rendered.lines().skip(2).collect();
        assert_eq!(shown, lines, "{word}");
    }
}

#[test]
fn middle_truncation_keeps_both_ends_within_the_width() {
    for (value, width, shown) in [
        ("abcdefghij", 7, "abc…hij"),
        ("abcdefghij", 6, "abc…ij"),
        ("abcdefghij", 1, "…"),
        ("abcdefghij", 0, ""),
        ("一二三四五", 7, "一…四五"),
        ("一二三四五", 6, "一…五"),
        ("一二三四五", 2, "…"),
        (
            "\x1b[31mabcdefghij\x1b[0m",
            5,
            "\x1b[31mab\x1b[0m…\x1b[31mij\x1b[0m",
        ),
    ] {
        let column = Column::left("v")
            .truncate_middle()
            .min_width(0)
            .max_width(width);
        let table = Table::new(vec![column]).row([value]);
        let rendered = table.render_with(TableOptions::new().max_width(Some(80)));
        assert_eq!(rendered.lines().nth(2), Some(shown), "{value:?} at {width}");
    }
}
