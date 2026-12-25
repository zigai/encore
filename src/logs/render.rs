use std::collections::BTreeMap;
use std::iter;

use jiff::tz::TimeZone;
use jiff::{Timestamp, ZonedDateTime};
use serde::Serialize;
use serde_json::Value;

use super::record::{Origin, Record};
use crate::doctor::escape_json;
use crate::term::escape_controls;
use crate::width::visible_width;

const RESET: &str = "\x1b[0m";
const TIME: &str = "\x1b[90m";
const COMPONENT: &str = "\x1b[1;2m";
const FIELD_KEY: &str = "\x1b[2m";
const HIGHLIGHT: &str = "\x1b[36m";

const HIGH_SIGNAL: [&str; 8] = [
    "error",
    "code",
    "status",
    "duration",
    "duration_ms",
    "duration_us",
    "duration_ns",
    "operation",
];

const PRUNED: [&str; 3] = ["pid", "version", "commit"];

const HIGHLIGHTED: [&str; 7] = [
    "status",
    "code",
    "error_code",
    "duration",
    "duration_ms",
    "duration_us",
    "duration_ns",
];

const MIN_WRAP_BODY: usize = 16;
// Keeps a continuation line from looking like a record of its own.
const MIN_CONTINUATION_INDENT: usize = 4;
// The keys of a normalized JSON record, which fields cannot take.
const STANDARD_KEYS: [&str; 5] = ["time", "level", "component", "message", "continuation"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Format {
    Text,
    Json,
    PrettyJson,
}

#[derive(Debug, Clone)]
#[expect(clippy::struct_excessive_bools, reason = "independent switches")]
pub(super) struct Renderer {
    pub(super) format: Format,
    pub(super) zone: TimeZone,
    // `None` reads the clock for every record.
    pub(super) now: Option<Timestamp>,
    pub(super) color: bool,
    // `None` keeps every record on one line.
    pub(super) wrap: Option<usize>,
    pub(super) verbose: bool,
    pub(super) relative: bool,
    pub(super) time_only: bool,
    // Fields that only verbose text shows.
    pub(super) hidden_fields: Vec<String>,
    // Fields that compact text leaves out while they are zero or false.
    pub(super) hidden_zero_fields: Vec<String>,
}

#[derive(Serialize)]
struct Normalized<'record> {
    #[serde(skip_serializing_if = "Option::is_none")]
    time: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    level: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    component: Option<&'record str>,
    message: &'record str,
    #[serde(flatten)]
    fields: BTreeMap<&'record str, &'record Value>,
    #[serde(skip_serializing_if = "<[String]>::is_empty")]
    continuation: &'record [String],
}

impl Renderer {
    // Returns the text of `record` without the final newline.
    pub(super) fn render(&self, record: &Record) -> serde_json::Result<String> {
        if self.format == Format::Text {
            return Ok(self.text(record));
        }

        // A stored object is shown as written, unless lines that follow it belong to it.
        let as_written = record.origin == Origin::Json
            || record.origin == Origin::ParsedJson && record.continuation.is_empty();
        let stored = if as_written {
            match record.component.as_deref() {
                Some(name) if record.lacks_component => with_component(&record.raw, name)?,
                _ => record.raw.clone(),
            }
        } else {
            escape_json(&serde_json::to_string(&Normalized {
                time: record.time.map(|time| return time.to_string()),
                level: record.level.map(|level| return level.name()),
                component: record.component.as_deref(),
                message: &record.message,
                fields: record
                    .fields
                    .iter()
                    .filter(|(key, _)| return !STANDARD_KEYS.contains(&key.as_str()))
                    .map(|(key, value)| return (key.as_str(), value))
                    .collect(),
                continuation: &record.continuation,
            })?)
        };
        if self.format == Format::PrettyJson {
            return Ok(indent(&stored));
        }
        return Ok(stored);
    }

    // Whether every timed record shown is from today, so that the date says nothing.
    pub(super) fn all_today<'record>(
        &self,
        records: impl IntoIterator<Item = &'record Record>,
    ) -> bool {
        let today = self.now().date();
        let mut timed = records
            .into_iter()
            .filter_map(|record| return record.time)
            .peekable();
        return timed.peek().is_some()
            && timed.all(|time| return time.to_zoned_datetime(self.zone.clone()).date() == today);
    }

    fn now(&self) -> ZonedDateTime {
        return self
            .now
            .unwrap_or_else(Timestamp::now)
            .to_zoned_datetime(self.zone.clone());
    }

    fn text(&self, record: &Record) -> String {
        let mut prefix = String::new();
        let mut hang = 0;
        let mut push = |plain: &str, style: &str| {
            prefix.push_str(&self.styled(plain, style));
            prefix.push(' ');
            hang += visible_width(plain) + 1;
        };

        if let Some(time) = record.time {
            push(&self.timestamp(time), TIME);
        }

        let level = record
            .level
            .or_else(|| return (record.origin == Origin::Json).then_some(super::Level::Info));
        if let Some(level) = level {
            let style = match level {
                super::Level::Trace => "\x1b[1;37m",
                super::Level::Debug => "\x1b[1;34m",
                super::Level::Info => "\x1b[1;32m",
                super::Level::Warn => "\x1b[1;33m",
                super::Level::Error => "\x1b[1;31m",
                super::Level::Fatal => "\x1b[1;7;31m",
            };
            push(level.label(), style);
        }

        let tokens = self.body(record);
        let mut text = if tokens.is_empty() {
            prefix.truncate(prefix.trim_end().len());
            prefix
        } else if let Some(width) = self.wrap {
            wrap(prefix, hang, &tokens, width)
        } else {
            prefix + &tokens.join(" ")
        };

        let indent = " ".repeat(hang.max(MIN_CONTINUATION_INDENT));

        for line in &record.continuation {
            text.push('\n');
            text.push_str(&indent);
            text.push_str(&escape_controls(line));
        }
        return text;
    }

    fn timestamp(&self, time: Timestamp) -> String {
        let local = time.to_zoned_datetime(self.zone.clone());
        if self.relative {
            let seconds = self.now().timestamp().duration_since(time).as_secs().max(0);
            let age = match seconds {
                0..5 => "just now".to_owned(),
                5..60 => format!("{seconds}s ago"),
                60..3_600 => format!("{}m ago", seconds / 60),
                3_600..86_400 => format!("{}h ago", seconds / 3_600),
                86_400..2_592_000 => format!("{}d ago", seconds / 86_400),
                _ => local.strftime("%Y-%m-%d").to_string(),
            };
            return format!("{age:>10}");
        }
        if self.time_only {
            return local.strftime("%H:%M:%S").to_string();
        }
        return local.strftime("%Y-%m-%d %H:%M:%S").to_string();
    }

    // The words and fields after the level, each of which stays on one line.
    fn body(&self, record: &Record) -> Vec<String> {
        let mut tokens = Vec::new();

        if let Some(component) = &record.component {
            let name = format!("{}:", escape_controls(component));
            tokens.push(self.styled(&name, COMPONENT));
        }

        if !record.message.is_empty() {
            let message = escape_controls(&record.message);
            tokens.extend(message.split(' ').map(str::to_owned));
        }

        let first = HIGH_SIGNAL
            .iter()
            .filter_map(|&key| return record.fields.get_key_value(key));
        let rest = record
            .fields
            .iter()
            .filter(|(key, _)| return !HIGH_SIGNAL.contains(&key.as_str()));
        for (key, value) in first.chain(rest) {
            let noise = PRUNED.contains(&key.as_str())
                || value.is_null()
                || value.as_str().is_some_and(str::is_empty)
                || self.hidden_fields.contains(key)
                || is_zero(value) && self.hidden_zero_fields.contains(key);
            if self.verbose || !noise {
                tokens.push(self.field(key, value));
            }
        }
        return tokens;
    }

    fn field(&self, key: &str, value: &Value) -> String {
        let mut shown = match (duration(key, value), value) {
            (Some(duration), _) => duration,
            (None, Value::String(text)) => escape_controls(&quoted(text)).into_owned(),
            (None, other) => escape_controls(&other.to_string()).into_owned(),
        };
        if HIGHLIGHTED.contains(&key) {
            shown = self.styled(&shown, HIGHLIGHT);
        }
        let name = format!("{}=", escape_controls(&quoted_key(key)));
        return self.styled(&name, FIELD_KEY) + &shown;
    }

    fn styled(&self, text: &str, style: &str) -> String {
        if !self.color {
            return text.to_owned();
        }
        return format!("{style}{text}{RESET}");
    }
}

// Records of several files are printed together, so each names where it comes from.
fn with_component(object: &str, name: &str) -> serde_json::Result<String> {
    let members = object.strip_prefix('{').unwrap_or(object).trim_start();
    let comma = if members.starts_with('}') { "" } else { "," };
    let name = escape_json(&serde_json::to_string(name)?);
    return Ok(format!("{{\"component\":{name}{comma}{members}"));
}

fn quoted_key(key: &str) -> String {
    if key.is_empty() {
        return String::new();
    }
    return quoted(key);
}

// Keeps each `key=value` one readable token.
fn quoted(text: &str) -> String {
    if !text.is_empty() && !text.contains([' ', '"', '=']) {
        return text.to_owned();
    }
    return format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""));
}

// Text logs store numbers and booleans as words.
fn is_zero(value: &Value) -> bool {
    return match value {
        Value::Bool(set) => !set,
        Value::String(text) => matches!(text.as_str(), "0" | "false"),
        other => other.as_f64() == Some(0.0),
    };
}

fn duration(key: &str, value: &Value) -> Option<String> {
    let number = value.as_f64().filter(|number| return *number >= 0.0)?;
    let millis = match key {
        "duration_ms" => number,
        "duration_us" => number / 1e3,
        "duration_ns" => number / 1e6,
        _ => return None,
    };

    let whole = |number: f64, unit: &str| {
        if number.fract() == 0.0 {
            return format!("{number:.0}{unit}");
        }
        return format!("{number:.1}{unit}");
    };
    if millis < 0.001 {
        return Some(format!("{:.0}ns", millis * 1e6));
    }
    if millis < 1.0 {
        return Some(whole(millis * 1e3, "us"));
    }
    if millis < 1e3 {
        return Some(whole(millis, "ms"));
    }
    if millis < 6e4 {
        return Some(format!("{:.1}s", millis / 1e3));
    }
    let seconds = (millis / 1e3).round();

    return Some(format!(
        "{:.0}m{:.0}s",
        (seconds / 60.0).floor(),
        seconds % 60.0
    ));
}

fn wrap(prefix: String, hang: usize, tokens: &[String], width: usize) -> String {
    let available = width.saturating_sub(hang).max(MIN_WRAP_BODY);
    let indent = " ".repeat(hang);
    let mut text = prefix;
    let mut used = None;

    for token in tokens {
        let size = visible_width(token);
        used = Some(match used {
            None => size,
            Some(used) if used + 1 + size <= available => {
                text.push(' ');
                used + 1 + size
            }
            Some(_) => {
                text.push('\n');
                text.push_str(&indent);
                size
            }
        });
        text.push_str(token);
    }
    return text;
}

// Re-indents valid JSON by two spaces without touching keys, numbers or strings.
fn indent(json: &str) -> String {
    let mut out = String::with_capacity(json.len() * 2);
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    let mut opened = false;
    let newline = |out: &mut String, depth: usize| {
        out.push('\n');
        out.extend(iter::repeat_n("  ", depth));
    };

    for ch in json.chars() {
        if in_string {
            out.push(ch);
            in_string = escaped || ch != '"';
            escaped = !escaped && ch == '\\';
            continue;
        }

        if ch.is_ascii_whitespace() {
            continue;
        }
        if matches!(ch, '}' | ']') {
            depth = depth.saturating_sub(1);
            if !opened {
                newline(&mut out, depth);
            }
            opened = false;
            out.push(ch);
            continue;
        }

        if opened {
            newline(&mut out, depth);
            opened = false;
        }
        out.push(ch);
        match ch {
            '{' | '[' => {
                depth += 1;
                opened = true;
            }
            ',' => newline(&mut out, depth),
            ':' => out.push(' '),
            '"' => in_string = true,
            _ => {}
        }
    }

    return out;
}
