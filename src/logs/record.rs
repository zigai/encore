use std::collections::BTreeMap;
use std::str;
use std::time::SystemTime;

use jiff::Timestamp;
use serde_json::{Map, Value};

use super::level::Level;
use super::time::parse_record_time;

const TIME_KEYS: [&str; 4] = ["time", "timestamp", "ts", "@timestamp"];
const LEVEL_KEYS: [&str; 3] = ["level", "lvl", "severity"];
const COMPONENT_KEYS: [&str; 2] = ["component", "subsystem"];
const MESSAGE_KEYS: [&str; 3] = ["message", "msg", "event"];

/// One record that the [parser](super::Source::parser) of an application read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogRecord {
    time: Option<SystemTime>,
    level: Option<Level>,
    component: Option<String>,
    message: String,
    fields: BTreeMap<String, Value>,
}

impl LogRecord {
    /// Creates a record without time, level, component or fields.
    #[must_use]
    pub fn new(message: impl Into<String>) -> Self {
        return Self {
            time: None,
            level: None,
            component: None,
            message: message.into(),
            fields: BTreeMap::new(),
        };
    }

    /// Sets when it was logged. Time filters leave out a record without a time.
    #[must_use]
    pub fn time(mut self, time: SystemTime) -> Self {
        self.time = Some(time);
        return self;
    }

    /// Sets the severity. `--level` leaves out a record without one.
    #[must_use]
    pub fn level(mut self, level: Level) -> Self {
        self.level = Some(level);
        return self;
    }

    /// Names the component that logged it.
    #[must_use]
    pub fn component(mut self, name: impl Into<String>) -> Self {
        self.component = Some(name.into());
        return self;
    }

    /// Adds a structured field, replacing one of the same key.
    #[must_use]
    pub fn field(mut self, key: impl Into<String>, value: impl Into<Value>) -> Self {
        self.fields.insert(key.into(), value.into());
        return self;
    }
}

/// What the [parser](super::Source::parser) of an application found in one line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParsedLine {
    /// The line starts a record.
    Record(LogRecord),
    /// The line belongs to the record before it.
    Continuation,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Origin {
    // A stored JSON object.
    Json,
    // Text shown as it is.
    #[default]
    Plain,
    // Read by the application's parser.
    Parsed,
    // Read by the parser from a line that is itself a JSON object.
    ParsedJson,
}

#[derive(Debug, Clone, Default)]
pub(super) struct Record {
    // The line that starts the record.
    pub(super) raw: String,
    pub(super) time: Option<Timestamp>,
    pub(super) level: Option<Level>,
    pub(super) component: Option<String>,
    pub(super) message: String,
    pub(super) fields: BTreeMap<String, Value>,
    pub(super) origin: Origin,
    // The further lines of a parsed record.
    pub(super) continuation: Vec<String>,
    // Whether `raw` is a JSON object that names no component.
    pub(super) lacks_component: bool,
}

impl Record {
    pub(super) fn plain(text: &str) -> Self {
        return Self {
            raw: text.to_owned(),
            message: text.to_owned(),
            ..Self::default()
        };
    }

    pub(super) fn parsed(line: &str, record: LogRecord) -> Self {
        return Self {
            raw: line.to_owned(),
            time: record
                .time
                .and_then(|time| return Timestamp::try_from(time).ok()),
            level: record.level,
            component: record.component,
            message: record.message,
            fields: record.fields,
            origin: Origin::Parsed,
            continuation: Vec::new(),
            lacks_component: false,
        };
    }

    // `None` when `line` is not one JSON object in UTF-8.
    pub(super) fn json(line: &[u8]) -> Option<Self> {
        let (text, mut fields) = json_object(line)?;
        let lacks_component = !names_component(&fields);
        let time = take(&mut fields, &TIME_KEYS, parse_record_time);
        let level = take(&mut fields, &LEVEL_KEYS, Level::from_record);
        let component = take(&mut fields, &COMPONENT_KEYS, |value| {
            let name = value.as_str()?.trim();
            return (!name.is_empty()).then(|| return name.to_owned());
        });
        let message = take(&mut fields, &MESSAGE_KEYS, |value| {
            return value.as_str().map(str::to_owned);
        });

        return Some(Self {
            raw: text.to_owned(),
            time,
            level,
            component,
            message: message.unwrap_or_default(),
            fields: fields.into_iter().collect(),
            origin: Origin::Json,
            continuation: Vec::new(),
            lacks_component,
        });
    }
}

// The text and members of a line that is one JSON object in UTF-8.
pub(super) fn json_object(line: &[u8]) -> Option<(&str, Map<String, Value>)> {
    let text = str::from_utf8(line.trim_ascii()).ok()?;
    if !text.starts_with('{') {
        return None;
    }
    return Some((text, serde_json::from_str(text).ok()?));
}

pub(super) fn names_component(object: &Map<String, Value>) -> bool {
    return COMPONENT_KEYS
        .iter()
        .any(|&key| return object.contains_key(key));
}

// Removes and returns the first of `keys` whose value `read` understands.
fn take<T>(
    fields: &mut Map<String, Value>,
    keys: &[&str],
    read: impl Fn(&Value) -> Option<T>,
) -> Option<T> {
    for &key in keys {
        if let Some(found) = fields.get(key).and_then(&read) {
            fields.remove(key);
            return Some(found);
        }
    }
    return None;
}

pub(super) fn stringify(value: &Value) -> String {
    return match value {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    };
}
