use std::collections::BTreeMap;
use std::str;

use jiff::Timestamp;
use serde_json::{Map, Value};

use super::level::Level;
use super::time::parse_record_time;

const TIME_KEYS: [&str; 4] = ["time", "timestamp", "ts", "@timestamp"];
const LEVEL_KEYS: [&str; 3] = ["level", "lvl", "severity"];
const COMPONENT_KEYS: [&str; 2] = ["component", "subsystem"];
const MESSAGE_KEYS: [&str; 3] = ["message", "msg", "event"];

#[derive(Debug, Clone, Default)]
pub(super) struct Record {
    // The stored line of a JSON record, or the text of a plain one.
    pub(super) raw: String,
    pub(super) time: Option<Timestamp>,
    pub(super) level: Option<Level>,
    pub(super) component: Option<String>,
    pub(super) message: String,
    pub(super) fields: BTreeMap<String, Value>,
    pub(super) structured: bool,
}

impl Record {
    pub(super) fn plain(text: &str) -> Self {
        return Self {
            raw: text.to_owned(),
            message: text.to_owned(),
            ..Self::default()
        };
    }

    // `None` when `line` is not one JSON object in UTF-8.
    pub(super) fn json(line: &[u8]) -> Option<Self> {
        let text = str::from_utf8(line.trim_ascii()).ok()?;
        if !text.starts_with('{') {
            return None;
        }

        let mut fields: Map<String, Value> = serde_json::from_str(text).ok()?;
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
            structured: true,
        });
    }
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
