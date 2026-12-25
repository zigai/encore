//! Thin-rule console table renderer without vertical borders.

use std::cmp::Reverse;
use std::env;
use std::io::{self, IsTerminal};
use std::iter;

use crate::term::{needs_escape, parse_positive_u16, push_escaped, terminal_size};
use crate::width::{Cluster, clusters, visible_width};

const DEFAULT_MIN_WIDTH: usize = 4;
const CARD_INDENT: usize = 2;
const BOLD: &str = "\x1b[1m";
const DIM: &str = "\x1b[2m";
const RESET: &str = "\x1b[0m";

/// Horizontal alignment of a table column.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Align {
    /// Left-align text, names, and identifiers.
    #[default]
    Left,
    /// Right-align numbers, counts, sizes, durations, and timestamps.
    Right,
}

/// What a column does when the table is wider than the limit.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Overflow {
    /// Keep the full content.
    #[default]
    Keep,
    /// Cut the content and end it with an ellipsis.
    Truncate,
    /// Cut the middle of the content and put an ellipsis there, keeping both ends.
    TruncateMiddle,
    /// Continue the content on further lines, breaking between words where possible.
    Wrap,
}

/// Column definition for [`Table`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Column {
    /// Header label displayed in the first row.
    pub header: String,
    /// Column alignment.
    pub align: Align,
    /// What happens to content that does not fit.
    pub overflow: Overflow,
    /// Narrowest width shrinking may give a truncating or wrapping column
    /// (`4` when unset). Narrower content keeps its own width.
    pub min_width: Option<usize>,
    /// Columns with a higher priority give up width first.
    pub shrink_priority: u8,
    /// Optional width cap, applied when the table has a width limit. A column
    /// that keeps its content is truncated at the cap.
    pub max_width: Option<usize>,
    /// Dims the cells when [`TableOptions::color`] is on.
    pub dim: bool,
}

impl Column {
    /// Creates a left-aligned column.
    #[must_use]
    pub fn left(header: impl Into<String>) -> Self {
        return Self {
            header: header.into(),
            align: Align::Left,
            overflow: Overflow::Keep,
            min_width: None,
            shrink_priority: 0,
            max_width: None,
            dim: false,
        };
    }

    /// Creates a right-aligned column.
    #[must_use]
    pub fn right(header: impl Into<String>) -> Self {
        return Self {
            header: header.into(),
            align: Align::Right,
            overflow: Overflow::Keep,
            min_width: None,
            shrink_priority: 0,
            max_width: None,
            dim: false,
        };
    }

    /// Truncates this column when the table does not fit.
    #[must_use]
    pub const fn truncate(mut self) -> Self {
        self.overflow = Overflow::Truncate;
        return self;
    }

    /// Cuts the middle out of this column when the table does not fit, keeping both
    /// ends.
    #[must_use]
    pub const fn truncate_middle(mut self) -> Self {
        self.overflow = Overflow::TruncateMiddle;
        return self;
    }

    /// Wraps this column when the table does not fit.
    #[must_use]
    pub const fn wrap(mut self) -> Self {
        self.overflow = Overflow::Wrap;
        return self;
    }

    /// Sets the narrowest width shrinking may give this column.
    #[must_use]
    pub const fn min_width(mut self, width: usize) -> Self {
        self.min_width = Some(width);
        return self;
    }

    /// Sets the shrink priority; columns with a higher value give up width first.
    #[must_use]
    pub const fn shrink_priority(mut self, priority: u8) -> Self {
        self.shrink_priority = priority;
        return self;
    }

    /// Dims this column's cells when [`TableOptions::color`] is on.
    #[must_use]
    pub const fn dim(mut self) -> Self {
        self.dim = true;
        return self;
    }

    /// Sets an explicit maximum width for this column.
    #[must_use]
    pub const fn max_width(mut self, width: usize) -> Self {
        self.max_width = Some(width);
        return self;
    }
}

/// Rendering options for [`Table::render_with`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each switch is independent of the others"
)]
pub struct TableOptions {
    /// Maximum line width. Without it nothing is truncated or wrapped.
    pub max_width: Option<usize>,
    /// Ignores every width limit, so each row is one complete line.
    pub no_truncate: bool,
    /// Wraps every column instead of truncating, so all content fits the width.
    pub full: bool,
    /// Prints rows as `Header: value` lines when the minimum widths do not fit.
    pub card_fallback: bool,
    /// Spaces inserted between adjacent columns (defaults to `2`).
    pub column_gap: usize,
    /// Makes the header bold, the rule dim, and the cells of [`Column::dim`] dim.
    pub color: bool,
}

impl Default for TableOptions {
    fn default() -> Self {
        return Self {
            max_width: None,
            no_truncate: false,
            full: false,
            card_fallback: false,
            column_gap: 2,
            color: false,
        };
    }
}

impl TableOptions {
    /// Creates default table rendering options.
    #[must_use]
    pub fn new() -> Self {
        return Self::default();
    }

    /// Sets an optional maximum target line width.
    #[must_use]
    pub const fn max_width(mut self, width: Option<usize>) -> Self {
        self.max_width = width;
        return self;
    }

    /// Ignores every width limit when `no_truncate` is `true`.
    #[must_use]
    pub const fn no_truncate(mut self, no_truncate: bool) -> Self {
        self.no_truncate = no_truncate;
        return self;
    }

    /// Wraps every column instead of truncating when `full` is `true`.
    #[must_use]
    pub const fn full(mut self, full: bool) -> Self {
        self.full = full;
        return self;
    }

    /// Enables the `Header: value` fallback for widths the table cannot fit.
    #[must_use]
    pub const fn card_fallback(mut self, card_fallback: bool) -> Self {
        self.card_fallback = card_fallback;
        return self;
    }

    /// Styles the header, the rule and dimmed columns. Pass
    /// [`color_enabled`](crate::term::color_enabled) to follow the terminal and
    /// `NO_COLOR`.
    #[must_use]
    pub const fn color(mut self, color: bool) -> Self {
        self.color = color;
        return self;
    }

    /// Sets the gap in spaces between columns.
    #[must_use]
    pub const fn column_gap(mut self, gap: usize) -> Self {
        self.column_gap = gap;
        return self;
    }
}

/// Width of the terminal on standard output. When standard output is not a terminal,
/// it is a positive `COLUMNS`, or else `None`. Pass it to [`TableOptions::max_width`]
/// so piped output is only cut when `COLUMNS` asks for a width.
#[must_use]
pub fn stdout_width() -> Option<usize> {
    if !io::stdout().is_terminal() {
        return parse_positive_u16(env::var_os("COLUMNS").as_deref()).map(usize::from);
    }

    return terminal_size().map(|(columns, _)| return usize::from(columns));
}

/// Thin-rule console table with a single `─` header separator and zero vertical borders.
///
/// Headers, cells, the summary row and the empty message may hold untrusted text.
/// Rendering keeps SGR styles and OSC 8 links, closing any a cell leaves open, and
/// escapes every other control character as
/// [`escape_controls`](crate::term::escape_controls) does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Table {
    columns: Vec<Column>,
    rows: Vec<Vec<String>>,
    summary: Option<Vec<String>>,
    empty_message: String,
    show_header_when_empty: bool,
}

impl Table {
    /// Creates a new empty table with the given columns.
    #[must_use]
    pub fn new(columns: Vec<Column>) -> Self {
        return Self {
            columns,
            rows: Vec::new(),
            summary: None,
            empty_message: "No items found.".to_owned(),
            show_header_when_empty: false,
        };
    }

    /// Sets the concise plain-text notice printed when the table has zero rows.
    #[must_use]
    pub fn empty_message(mut self, message: impl Into<String>) -> Self {
        self.empty_message = message.into();
        return self;
    }

    /// Prints the header and rule instead of the empty notice when there are no rows.
    #[must_use]
    pub const fn show_header_when_empty(mut self, show: bool) -> Self {
        self.show_header_when_empty = show;
        return self;
    }

    /// Appends a data row in place.
    pub fn add_row<I, S>(&mut self, cells: I) -> &mut Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.rows.push(cells.into_iter().map(Into::into).collect());
        return self;
    }

    /// Appends a data row using builder chaining.
    #[must_use]
    pub fn row<I, S>(mut self, cells: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.add_row(cells);
        return self;
    }

    /// Sets an optional summary or total row separated by a second thin horizontal rule.
    pub fn set_summary<I, S>(&mut self, cells: I) -> &mut Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.summary = Some(cells.into_iter().map(Into::into).collect());
        return self;
    }

    /// Sets an optional summary row using builder chaining.
    #[must_use]
    pub fn summary<I, S>(mut self, cells: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.set_summary(cells);
        return self;
    }

    /// Renders the table using default [`TableOptions`].
    #[must_use]
    pub fn render(&self) -> String {
        return self.render_with(TableOptions::default());
    }

    /// Renders the table with explicit [`TableOptions`].
    #[must_use]
    pub fn render_with(&self, opts: TableOptions) -> String {
        if self.columns.is_empty() || (self.rows.is_empty() && !self.show_header_when_empty) {
            return format!("{}\n", clean_cell(&self.empty_message));
        }

        let columns: Vec<Column> = self
            .columns
            .iter()
            .map(|col| {
                return Column {
                    header: clean_cell(&col.header),
                    overflow: if opts.full {
                        Overflow::Wrap
                    } else {
                        col.overflow
                    },
                    ..col.clone()
                };
            })
            .collect();
        let headers: Vec<String> = columns
            .iter()
            .map(|col| return col.header.clone())
            .collect();
        let rows: Vec<Vec<String>> = self.rows.iter().map(|row| return clean_row(row)).collect();
        let summary = self.summary.as_deref().map(clean_row);

        let gap = opts.column_gap.max(1);
        let limit = opts.max_width.filter(|_| return !opts.no_truncate);
        let cells = iter::once(&headers).chain(&rows).chain(&summary);
        let mut widths = natural_widths(columns.len(), cells.clone());

        if let Some(limit) = limit {
            fit_widths(&columns, &mut widths, cells, gap, limit);

            let too_wide = total_table_width(&widths, gap) > limit;

            if too_wide && opts.card_fallback && !rows.is_empty() {
                return render_cards(&columns, &rows, summary.as_deref(), limit, opts.color);
            }
        }

        let header_styles = vec![style(BOLD, opts.color); columns.len()];
        let cell_styles: Vec<&str> = columns
            .iter()
            .map(|col| return style(DIM, opts.color && col.dim))
            .collect();
        let rule = styled(
            &"─".repeat(total_table_width(&widths, gap)),
            style(DIM, opts.color),
        );
        let mut out = String::new();
        write_row(&mut out, &headers, &columns, &widths, &header_styles, gap);
        push_line(&mut out, &rule);

        for row in &rows {
            write_row(&mut out, row, &columns, &widths, &cell_styles, gap);
        }

        if let Some(summary) = &summary {
            push_line(&mut out, &rule);
            write_row(&mut out, summary, &columns, &widths, &cell_styles, gap);
        }

        return out;
    }
}

fn natural_widths<'row>(count: usize, rows: impl Iterator<Item = &'row Vec<String>>) -> Vec<usize> {
    let mut widths = vec![0; count];

    for row in rows {
        for (cell, width) in row.iter().zip(widths.iter_mut()) {
            *width = visible_width(cell).max(*width);
        }
    }

    return widths;
}

fn fit_widths<'row>(
    columns: &[Column],
    widths: &mut [usize],
    rows: impl Iterator<Item = &'row Vec<String>> + Clone,
    gap: usize,
    limit: usize,
) {
    let mut floors = Vec::with_capacity(columns.len());

    for (index, (col, width)) in columns.iter().zip(widths.iter_mut()).enumerate() {
        // A wrapping column cannot get narrower than its widest character.
        let widest = if col.overflow == Overflow::Wrap {
            rows.clone()
                .filter_map(|row| return row.get(index))
                .flat_map(|cell| return clusters(cell))
                .map(|cluster| return cluster.width)
                .max()
                .unwrap_or(0)
        } else {
            0
        };

        if let Some(cap) = col.max_width {
            *width = (*width).min(cap.max(col.min_width.unwrap_or(1)).max(widest));
        }

        floors.push(if col.overflow == Overflow::Keep {
            *width
        } else {
            let min_width = col.min_width.unwrap_or(DEFAULT_MIN_WIDTH).max(1);
            min_width.max(widest).min(*width)
        });
    }

    while total_table_width(widths, gap) > limit {
        let next = columns
            .iter()
            .zip(widths.iter_mut())
            .zip(&floors)
            .enumerate()
            .filter(|(_, ((_, width), floor))| return **width > **floor)
            .max_by_key(|(index, ((col, width), floor))| {
                return (col.shrink_priority, **width - **floor, Reverse(*index));
            });
        let Some((_, ((_, width), _))) = next else {
            break;
        };
        *width -= 1;
    }
}

fn total_table_width(widths: &[usize], gap: usize) -> usize {
    let sum: usize = widths.iter().sum();
    let gaps = gap.saturating_mul(widths.len().saturating_sub(1));
    return sum.saturating_add(gaps);
}

fn push_line(out: &mut String, line: &str) {
    out.push_str(line.trim_end_matches(' '));
    out.push('\n');
}

fn style(style: &str, enabled: bool) -> &str {
    return if enabled { style } else { "" };
}

// Applies `style` to all of a cleaned `text`, again after each of its own styles,
// which may have switched it off.
fn styled(text: &str, style: &str) -> String {
    if style.is_empty() || text.is_empty() {
        return text.to_owned();
    }

    let mut out = style.to_owned();
    let mut copied = 0;

    for (position, _) in text.match_indices('\x1b') {
        let found = text.get(position..).and_then(match_kept_sequence);
        if let Some((len, KeptSequence::Style(_))) = found {
            out.push_str(text.get(copied..position + len).unwrap_or_default());
            out.push_str(style);
            copied = position + len;
        }
    }

    out.push_str(text.get(copied..).unwrap_or_default());
    out.push_str(RESET);
    return out;
}

fn write_row(
    out: &mut String,
    cells: &[String],
    columns: &[Column],
    widths: &[usize],
    styles: &[&str],
    gap: usize,
) {
    let wrapped: Vec<Vec<String>> = columns
        .iter()
        .zip(widths)
        .enumerate()
        .map(|(index, (col, &width))| {
            let cell = cells.get(index).map_or("", String::as_str);
            return cell_lines(cell, width, col.overflow);
        })
        .collect();
    let height = wrapped.iter().map(Vec::len).max().unwrap_or(0).max(1);
    let gap_str = " ".repeat(gap);

    for line_index in 0..height {
        let mut line = String::new();

        let cells = columns.iter().zip(widths).zip(&wrapped).zip(styles);
        for (index, (((col, &width), lines), style)) in cells.enumerate() {
            if index > 0 {
                line.push_str(&gap_str);
            }

            let text = lines.get(line_index).map_or("", String::as_str);
            let pad = " ".repeat(width.saturating_sub(visible_width(text)));
            let text = styled(text, style);

            match col.align {
                Align::Left => {
                    line.push_str(&text);
                    line.push_str(&pad);
                }
                Align::Right => {
                    line.push_str(&pad);
                    line.push_str(&text);
                }
            }
        }

        push_line(out, &line);
    }
}

// One `Header: value` line per cell, with long values continued under the value.
fn render_cards(
    columns: &[Column],
    rows: &[Vec<String>],
    summary: Option<&[String]>,
    limit: usize,
    color: bool,
) -> String {
    let mut out = String::new();

    for (index, row) in rows.iter().enumerate() {
        if index > 0 {
            out.push('\n');
        }

        for (position, column) in columns.iter().enumerate() {
            let value = row.get(position).map_or("", String::as_str);
            write_field(&mut out, column, value, limit, color);
        }
    }

    let totals: Vec<(&Column, &String)> = summary
        .into_iter()
        .flat_map(|cells| return columns.iter().zip(cells))
        .filter(|(_, value)| return !value.is_empty())
        .collect();

    if !totals.is_empty() {
        out.push('\n');
        for (column, value) in totals {
            write_field(&mut out, column, value, limit, color);
        }
    }

    return out;
}

fn write_field(out: &mut String, column: &Column, value: &str, limit: usize, color: bool) {
    let min_width = column.min_width.unwrap_or(DEFAULT_MIN_WIDTH).max(1);
    let cap = column
        .max_width
        .map(|cap| return cap.max(column.min_width.unwrap_or(1)));
    // A column that keeps its content is cut at its cap, as in the table.
    let value = match cap {
        Some(cap) if column.overflow == Overflow::Keep => {
            cell_lines(value, cap, Overflow::Truncate).concat()
        }
        _ => value.to_owned(),
    };

    let header = styled(&column.header, style(BOLD, color));
    let label_width = visible_width(&column.header) + 2;
    let room = limit.saturating_sub(label_width);
    // Too little room beside the header puts the value on the lines below it.
    let below = room < min_width && visible_width(&value) > room;
    let indent = if below { CARD_INDENT } else { label_width };
    let width = limit.saturating_sub(indent).max(min_width);
    let width = cap.map_or(width, |cap| return width.min(cap));
    let overflow = match column.overflow {
        Overflow::Truncate | Overflow::TruncateMiddle => column.overflow,
        Overflow::Keep | Overflow::Wrap => Overflow::Wrap,
    };
    let cell_style = style(DIM, color && column.dim);
    let mut lines = cell_lines(&value, width, overflow)
        .into_iter()
        .map(|line| return styled(&line, cell_style));

    if below {
        push_line(out, &format!("{header}:"));
    } else {
        let first = lines.next().unwrap_or_default();
        push_line(out, &format!("{header}: {first}"));
    }

    let indent = " ".repeat(indent);

    for line in lines {
        push_line(out, &format!("{indent}{line}"));
    }
}

fn cell_lines(text: &str, width: usize, overflow: Overflow) -> Vec<String> {
    if visible_width(text) <= width {
        return vec![text.to_owned()];
    }
    return match overflow {
        Overflow::Wrap => wrap(text, width),
        Overflow::TruncateMiddle => vec![truncate_middle(text, width)],
        Overflow::Keep | Overflow::Truncate => vec![truncate_with_ellipsis(text, width)],
    };
}

// Keeps the start and the end of `text`, which is wider than `max_width`, giving the
// start the larger half.
fn truncate_middle(text: &str, max_width: usize) -> String {
    let Some(room) = max_width.checked_sub(1) else {
        return String::new();
    };
    let clusters = clusters(text);

    let mut head_width = 0;
    let mut head_end = 0;

    for cluster in &clusters {
        if head_width + cluster.width > room.div_ceil(2) {
            break;
        }
        head_width += cluster.width;
        head_end = cluster.end;
    }

    // A wide character that did not fit the start leaves its column to the end.
    let mut tail_width = 0;
    let mut tail_start = text.len();

    for cluster in clusters.iter().rev() {
        if cluster.start < head_end || head_width + tail_width + cluster.width > room {
            break;
        }
        tail_width += cluster.width;
        tail_start = cluster.start;
    }

    return reopen_styles(text, &[(0, head_end), (tail_start, text.len())]).join("…");
}

pub(crate) fn wrap(text: &str, width: usize) -> Vec<String> {
    let clusters = clusters(text);
    let total = |part: &[Cluster]| -> usize {
        return part.iter().map(|cluster| return cluster.width).sum();
    };
    let mut spans = Vec::new();
    let mut line: Option<(usize, usize)> = None;
    let mut used = 0;
    let mut rest = clusters.as_slice();

    loop {
        let spaces = rest
            .iter()
            .take_while(|cluster| return cluster.space)
            .count();
        let length = rest
            .iter()
            .skip(spaces)
            .take_while(|cluster| return !cluster.space)
            .count();
        let Some((taken, after)) = rest.split_at_checked(spaces + length) else {
            break;
        };
        let Some((_, word)) = taken.split_at_checked(spaces) else {
            break;
        };
        let (Some(first), Some(last)) = (word.first(), word.last()) else {
            break;
        };
        let needed = total(taken);

        if used + needed <= width {
            // Indentation stays when it fits in front of the first word.
            let indent = taken
                .first()
                .map_or(first.start, |cluster| return cluster.start);
            let start = line.map_or(indent, |(start, _)| return start);
            line = Some((start, last.end));
            used += needed;
            rest = after;
            continue;
        }

        let mut skipped = spaces;

        if let Some(span) = line.take() {
            spans.push(span);
            used = 0;
        } else if total(word) > width {
            let mut filled = 0;
            let fitting = word
                .iter()
                .take_while(|cluster| {
                    filled += cluster.width;
                    return filled <= width;
                })
                .count()
                .max(1);
            // A path reads best broken after a `/`, though not one that would stand
            // alone on its line.
            let after_slash = word
                .iter()
                .take(fitting)
                .rposition(|cluster| return text.get(cluster.start..cluster.end) == Some("/"))
                .filter(|&index| return index > 0);
            let fitting = after_slash.map_or(fitting, |index| return index + 1);
            if let Some(end) = word.get(fitting - 1) {
                spans.push((first.start, end.end));
            }
            skipped += fitting;
        }

        rest = rest.get(skipped..).unwrap_or_default();
    }

    spans.extend(line);
    return reopen_styles(text, &spans);
}

/// Cuts `spans` out of `text`, closing what each one leaves open and reopening it
/// on the next.
fn reopen_styles(text: &str, spans: &[(usize, usize)]) -> Vec<String> {
    let mut open = OpenState::default();
    let mut applied = 0;

    return spans
        .iter()
        .map(|&(start, mut end)| {
            while let Some((len, _)) = text.get(end..).and_then(match_kept_sequence) {
                end += len;
            }

            open.apply_all(text.get(applied..start).unwrap_or_default());
            let mut line = String::new();
            open.push_openers(&mut line);

            let body = text.get(start..end).unwrap_or_default();
            line.push_str(body);
            open.apply_all(body);
            open.push_closers(&mut line);
            applied = end;

            return line;
        })
        .collect();
}

fn truncate_with_ellipsis(text: &str, max_width: usize) -> String {
    if max_width == 0 {
        return String::new();
    }

    let mut used = 0;
    let mut end = 0;

    for cluster in clusters(text) {
        used += cluster.width;
        if used >= max_width {
            break;
        }
        end = cluster.end;
    }

    let kept = text.get(..end).unwrap_or_default();
    let mut open = OpenState::default();
    open.apply_all(kept);

    let mut out = format!("{kept}…");
    open.push_closers(&mut out);
    return out;
}

fn clean_row(cells: &[String]) -> Vec<String> {
    return cells.iter().map(|cell| return clean_cell(cell)).collect();
}

pub(crate) fn clean_cell(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut open = OpenState::default();
    let mut rest = text;

    while let Some(ch) = rest.chars().next() {
        let mut len = ch.len_utf8();

        if let Some((sequence_len, sequence)) = match_kept_sequence(rest) {
            len = sequence_len;
            let raw = rest.get(..len).unwrap_or_default();
            open.apply(raw, &sequence);
            out.push_str(raw);
        } else {
            push_escaped(&mut out, ch);
        }

        let Some((_, after)) = rest.split_at_checked(len) else {
            break;
        };
        rest = after;
    }

    open.push_closers(&mut out);
    return out;
}

enum KeptSequence<'text> {
    Style(&'text str),
    Link { opens: bool },
}

/// Matches an SGR style or OSC 8 link at the start of `text`, the only sequences
/// a cell may send to the terminal.
fn match_kept_sequence(text: &str) -> Option<(usize, KeptSequence<'_>)> {
    if let Some(body) = text.strip_prefix("\x1b[") {
        let end = body.find(|ch: char| return !matches!(ch, '0'..='9' | ';' | ':'))?;
        let (params, after) = body.split_at_checked(end)?;
        let after = after.strip_prefix('m')?;
        return Some((text.len() - after.len(), KeptSequence::Style(params)));
    }

    let body = text.strip_prefix("\x1b]8;")?;
    let end = body.find(needs_escape)?;
    let (payload, terminator) = body.split_at_checked(end)?;
    let after = terminator
        .strip_prefix('\x07')
        .or_else(|| return terminator.strip_prefix("\x1b\\"))?;
    let (_, uri) = payload.split_once(';')?;
    let opens = !uri.is_empty();
    return Some((text.len() - after.len(), KeptSequence::Link { opens }));
}

#[derive(Default)]
struct OpenState<'text> {
    // One bit per SGR code that switches an attribute off; bit 0 stands for
    // attributes that only a full reset clears.
    styles: u128,
    // The style sequences that rebuild `styles` when replayed in order.
    history: Vec<&'text str>,
    link: Option<&'text str>,
}

impl<'text> OpenState<'text> {
    fn apply(&mut self, raw: &'text str, sequence: &KeptSequence<'_>) {
        match *sequence {
            KeptSequence::Style(params) => {
                self.apply_style(params);
                self.history.retain(|&earlier| return earlier != raw);
                self.history.push(raw);

                if self.styles == 0 {
                    self.history.clear();
                }
            }
            KeptSequence::Link { opens } => self.link = opens.then_some(raw),
        }
    }

    fn apply_all(&mut self, text: &'text str) {
        for (position, _) in text.match_indices('\x1b') {
            let Some(rest) = text.get(position..) else {
                continue;
            };
            if let Some((len, sequence)) = match_kept_sequence(rest) {
                self.apply(rest.get(..len).unwrap_or_default(), &sequence);
            }
        }
    }

    fn push_openers(&self, out: &mut String) {
        out.extend(self.link);
        out.extend(self.history.iter().copied());
    }

    fn apply_style(&mut self, params: &str) {
        let mut params = params.split(';');

        while let Some(param) = params.next() {
            let (code, sub_params) = param
                .split_once(':')
                .map_or((param, None), |(code, subs)| return (code, Some(subs)));
            let code: u32 = if code.is_empty() {
                0
            } else {
                code.parse().unwrap_or(u32::MAX)
            };

            // The arguments of `38;5;n` and `38;2;r;g;b` are not codes of their own.
            if matches!(code, 38 | 48 | 58) && sub_params.is_none() {
                match params.next() {
                    Some("5") => {
                        params.next();
                    }
                    Some("2") => {
                        params.nth(2);
                    }
                    _ => {}
                }
            }

            let off_code = match code {
                0 => {
                    self.styles = 0;
                    continue;
                }
                10 | 22..=25 | 27..=29 | 39 | 49 | 54 | 55 | 59 | 75 => {
                    self.styles &= !(1 << code);
                    continue;
                }
                4 if sub_params == Some("0") => {
                    self.styles &= !(1 << 24);
                    continue;
                }
                1 | 2 => 22,
                3 | 20 => 23,
                4 | 21 => 24,
                5 | 6 => 25,
                7 => 27,
                8 => 28,
                9 => 29,
                11..=19 => 10,
                30..=38 | 90..=97 => 39,
                40..=48 | 100..=107 => 49,
                51 | 52 => 54,
                53 => 55,
                58 => 59,
                73 | 74 => 75,
                _ => 0,
            };
            self.styles |= 1 << off_code;
        }
    }

    fn push_closers(&self, out: &mut String) {
        if self.link.is_some() {
            out.push_str("\x1b]8;;\x1b\\");
        }
        if self.styles != 0 {
            out.push_str("\x1b[0m");
        }
    }
}
