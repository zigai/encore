//! Thin-rule console table renderer without vertical borders.

use std::fmt::Write as _;

/// Horizontal alignment of a table column.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Align {
    /// Left-align text, names, and identifiers.
    #[default]
    Left,
    /// Right-align numbers, counts, sizes, durations, and timestamps.
    Right,
}

/// Column definition for [`Table`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Column {
    /// Header label displayed in the first row.
    pub header: String,
    /// Column alignment.
    pub align: Align,
    /// Marks a secondary column eligible for ellipsis truncation when width is constrained.
    pub secondary: bool,
    /// Optional explicit width cap applied when truncation is enabled.
    pub max_width: Option<usize>,
}

impl Column {
    /// Creates a left-aligned column.
    #[must_use]
    pub fn left(header: impl Into<String>) -> Self {
        return Self {
            header: header.into(),
            align: Align::Left,
            secondary: false,
            max_width: None,
        };
    }

    /// Creates a right-aligned column.
    #[must_use]
    pub fn right(header: impl Into<String>) -> Self {
        return Self {
            header: header.into(),
            align: Align::Right,
            secondary: false,
            max_width: None,
        };
    }

    /// Marks this column as secondary (eligible for truncation under constrained width).
    #[must_use]
    pub const fn secondary(mut self, secondary: bool) -> Self {
        self.secondary = secondary;
        return self;
    }

    /// Sets an explicit maximum width for this column when truncation is enabled.
    #[must_use]
    pub const fn max_width(mut self, width: usize) -> Self {
        self.max_width = Some(width);
        return self;
    }
}

/// Rendering options for [`Table::render_with`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TableOptions {
    /// Optional target maximum line width; only `secondary` columns shrink to fit.
    pub max_width: Option<usize>,
    /// Disables all truncation even when `max_width` is exceeded.
    pub no_truncate: bool,
    /// Spaces inserted between adjacent columns (defaults to `2`).
    pub column_gap: usize,
}

impl Default for TableOptions {
    fn default() -> Self {
        return Self {
            max_width: None,
            no_truncate: false,
            column_gap: 2,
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

    /// Disables column truncation when `no_truncate` is `true`.
    #[must_use]
    pub const fn no_truncate(mut self, no_truncate: bool) -> Self {
        self.no_truncate = no_truncate;
        return self;
    }

    /// Sets the gap in spaces between columns.
    #[must_use]
    pub const fn column_gap(mut self, gap: usize) -> Self {
        self.column_gap = gap;
        return self;
    }
}

/// Thin-rule console table with a single `─` header separator and zero vertical borders.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Table {
    columns: Vec<Column>,
    rows: Vec<Vec<String>>,
    summary: Option<Vec<String>>,
    empty_message: String,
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
        };
    }

    /// Sets the concise plain-text notice printed when the table has zero rows.
    #[must_use]
    pub fn empty_message(mut self, message: impl Into<String>) -> Self {
        self.empty_message = message.into();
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
        if self.rows.is_empty() || self.columns.is_empty() {
            return format!("{}\n", self.empty_message);
        }

        let widths = self.compute_widths(opts);
        let gap = opts.column_gap.max(1);
        let total_width = total_table_width(&widths, gap);
        let rule = "─".repeat(total_width);

        let mut out = String::new();
        let headers: Vec<&str> = self
            .columns
            .iter()
            .map(|col| {
                return col.header.as_str();
            })
            .collect();
        write_formatted_row(
            &mut out,
            &headers,
            &self.columns,
            &widths,
            gap,
            opts.no_truncate,
        );
        let _ = writeln!(out, "{rule}");

        for row in &self.rows {
            let cells: Vec<&str> = row.iter().map(String::as_str).collect();
            write_formatted_row(
                &mut out,
                &cells,
                &self.columns,
                &widths,
                gap,
                opts.no_truncate,
            );
        }

        if let Some(summary) = &self.summary {
            let _ = writeln!(out, "{rule}");
            let cells: Vec<&str> = summary.iter().map(String::as_str).collect();
            write_formatted_row(
                &mut out,
                &cells,
                &self.columns,
                &widths,
                gap,
                opts.no_truncate,
            );
        }

        return out;
    }

    fn compute_widths(&self, opts: TableOptions) -> Vec<usize> {
        let mut widths: Vec<usize> = self
            .columns
            .iter()
            .map(|col| {
                return visible_width(&col.header);
            })
            .collect();

        for row in &self.rows {
            for (cell, width) in row.iter().zip(widths.iter_mut()) {
                let w = visible_width(cell);
                if w > *width {
                    *width = w;
                }
            }
        }

        if let Some(summary) = &self.summary {
            for (cell, width) in summary.iter().zip(widths.iter_mut()) {
                let w = visible_width(cell);
                if w > *width {
                    *width = w;
                }
            }
        }

        if opts.no_truncate {
            return widths;
        }

        for (col, width) in self.columns.iter().zip(widths.iter_mut()) {
            if let Some(cap) = col.max_width {
                let floor = visible_width(&col.header).min(cap).max(1);
                if *width > cap {
                    *width = cap.max(floor);
                }
            }
        }

        if let Some(target_max) = opts.max_width {
            let gap = opts.column_gap.max(1);
            shrink_secondary_columns(&self.columns, &mut widths, gap, target_max);
        }

        return widths;
    }
}

fn shrink_secondary_columns(
    columns: &[Column],
    widths: &mut [usize],
    gap: usize,
    target_max: usize,
) {
    while total_table_width(widths, gap) > target_max {
        let mut best_idx: Option<usize> = None;
        let mut best_width: usize = 0;

        for (idx, (col, width)) in columns.iter().zip(widths.iter()).enumerate() {
            if !col.secondary {
                continue;
            }
            let min_width = visible_width(&col.header).clamp(1, 4);

            if *width > min_width && *width > best_width {
                best_width = *width;
                best_idx = Some(idx);
            }
        }

        let Some(idx) = best_idx else {
            break;
        };

        if let Some(width) = widths.get_mut(idx) {
            *width = width.saturating_sub(1);
        }
    }
}

fn total_table_width(widths: &[usize], gap: usize) -> usize {
    let sum: usize = widths.iter().sum();
    let gaps = gap.saturating_mul(widths.len().saturating_sub(1));
    return sum.saturating_add(gaps);
}

fn write_formatted_row(
    out: &mut String,
    cells: &[&str],
    columns: &[Column],
    widths: &[usize],
    gap: usize,
    no_truncate: bool,
) {
    let mut line = String::new();
    let gap_str = " ".repeat(gap);

    for (idx, (col, &width)) in columns.iter().zip(widths.iter()).enumerate() {
        if idx > 0 {
            line.push_str(&gap_str);
        }

        let raw = cells.get(idx).copied().unwrap_or("");
        let display = if !no_truncate && visible_width(raw) > width {
            truncate_with_ellipsis(raw, width)
        } else {
            raw.to_owned()
        };

        let cell_width = visible_width(&display);
        let pad = width.saturating_sub(cell_width);

        match col.align {
            Align::Left => {
                line.push_str(&display);
                for _ in 0..pad {
                    line.push(' ');
                }
            }
            Align::Right => {
                for _ in 0..pad {
                    line.push(' ');
                }
                line.push_str(&display);
            }
        }
    }

    let trimmed = line.trim_end_matches(' ');
    out.push_str(trimmed);
    out.push('\n');
}

fn truncate_with_ellipsis(text: &str, max_width: usize) -> String {
    if max_width == 0 {
        return String::new();
    }
    if visible_width(text) <= max_width {
        return text.to_owned();
    }
    if max_width == 1 {
        return "…".to_owned();
    }

    let mut out = String::new();
    let limit = max_width - 1;
    let mut count = 0;

    for ch in text.chars() {
        if count >= limit {
            break;
        }
        out.push(ch);
        count += 1;
    }

    out.push('…');
    return out;
}

pub(crate) fn visible_width(text: &str) -> usize {
    let mut width = 0;
    let mut chars = text.chars().peekable();

    while let Some(ch) = chars.next() {
        if ch == '\x1b' && chars.peek() == Some(&'[') {
            let _ = chars.next();
            for seq_ch in chars.by_ref() {
                if seq_ch.is_ascii_alphabetic() {
                    break;
                }
            }

            continue;
        }

        width += 1;
    }

    return width;
}
