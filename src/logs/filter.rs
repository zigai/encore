use jiff::Timestamp;
use regex::Regex;
use serde_json::Value;

use super::level::Level;
use super::record::{Record, stringify};

#[derive(Debug, Clone)]
pub(super) struct FieldFilter {
    pub(super) key: String,
    pub(super) value: String,
    pub(super) negated: bool,
}

#[derive(Debug, Clone, Default)]
pub(super) struct Filter {
    pub(super) level: Option<Level>,
    pub(super) components: Vec<String>,
    pub(super) exclude_components: Vec<String>,
    pub(super) fields: Vec<FieldFilter>,
    pub(super) since: Option<Timestamp>,
    pub(super) until: Option<Timestamp>,
    pub(super) grep: Option<Regex>,
    pub(super) invert: bool,
}

impl Filter {
    pub(super) fn matches(&self, record: &Record) -> bool {
        if let Some(minimum) = self.level {
            if record.level.is_none_or(|level| return level < minimum) {
                return false;
            }
        }

        return self.matches_component(record.component.as_deref())
            && self.matches_time(record.time)
            && self
                .fields
                .iter()
                .all(|field| return matches_field(field, record))
            && self
                .grep
                .as_ref()
                .is_none_or(|pattern| return grep(pattern, record) != self.invert);
    }

    fn matches_component(&self, component: Option<&str>) -> bool {
        let listed = |names: &[String]| {
            return component.is_some_and(|component| {
                let component = component.to_lowercase();
                return names
                    .iter()
                    .any(|name| return name.to_lowercase() == component);
            });
        };
        return !listed(&self.exclude_components)
            && (self.components.is_empty() || listed(&self.components));
    }

    fn matches_time(&self, time: Option<Timestamp>) -> bool {
        if self.since.is_none() && self.until.is_none() {
            return true;
        }
        return time.is_some_and(|time| {
            return self.since.is_none_or(|since| return since <= time)
                && self.until.is_none_or(|until| return time <= until);
        });
    }
}

fn matches_field(filter: &FieldFilter, record: &Record) -> bool {
    let stored = record.fields.get(&filter.key).map(stringify);
    let actual = stored.or_else(|| {
        return match filter.key.as_str() {
            "component" => record.component.clone(),
            "level" => record.level.map(|level| return level.name().to_owned()),
            "message" => Some(record.message.clone()),
            _ => None,
        };
    });
    let equal = actual.is_some_and(|actual| {
        if filter.key == "level" {
            return level_name(&actual) == level_name(&filter.value);
        }
        return actual == filter.value;
    });
    return equal != filter.negated;
}

// A level under the one name that all its stored spellings share.
fn level_name(text: &str) -> String {
    return Level::from_record(&Value::from(text)).map_or_else(
        || return text.trim().to_ascii_lowercase(),
        |level| return level.name().to_owned(),
    );
}

fn grep(pattern: &Regex, record: &Record) -> bool {
    return pattern.is_match(&record.raw)
        || record
            .continuation
            .iter()
            .any(|line| return pattern.is_match(line))
        || pattern.is_match(&record.message)
        || record
            .component
            .as_deref()
            .is_some_and(|component| return pattern.is_match(component))
        || record
            .level
            .is_some_and(|level| return pattern.is_match(level.name()))
        || record.fields.iter().any(|(key, value)| {
            return pattern.is_match(&format!("{key}={}", stringify(value)));
        });
}
