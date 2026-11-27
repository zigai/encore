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
