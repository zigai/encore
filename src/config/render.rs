// TOML and table text for `config show` and `config init`.

use std::fmt::Write as _;

use serde_json::Value as Json;

use super::loader::Setting;
use super::origin::Layer;
use super::schema::Node;
use crate::table::{Column, Table, TableOptions, stdout_width};
use crate::term;

pub(super) fn quoted_key(key: &str) -> String {
    let bare = !key.is_empty()
        && key
            .chars()
            .all(|ch| return ch.is_ascii_alphanumeric() || ch == '_' || ch == '-');
    if bare {
        return key.to_owned();
    }
    return quoted(key);
}

// A TOML basic string on one line, with nothing a terminal would act on.
#[expect(
    clippy::let_underscore_must_use,
    reason = "writing to a String cannot fail"
)]
fn quoted(text: &str) -> String {
    let mut out = String::from("\"");
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            _ if term::needs_escape(ch) => {
                let _ = write!(out, "\\u{:04X}", u32::from(ch));
            }
            _ => out.push(ch),
        }
    }

    out.push('"');
    return out;
}

/// Returns `value` as TOML, or `None` for an unset one, which TOML cannot write.
pub(super) fn toml_value(value: &Json) -> Option<String> {
    return match value {
        Json::Null => None,
        Json::Bool(value) => Some(value.to_string()),
        Json::Number(value) => Some(value.to_string()),
        Json::String(value) => Some(quoted(value)),
        Json::Array(list) => {
            let items: Vec<String> = list.iter().filter_map(toml_value).collect();
            Some(format!("[{}]", items.join(", ")))
        }
        Json::Object(entries) => {
            let members: Vec<String> = entries
                .iter()
                .filter_map(|(key, value)| {
                    let value = toml_value(value)?;
                    return Some(format!("{} = {value}", quoted_key(key)));
                })
                .collect();
            if members.is_empty() {
                return Some("{}".to_owned());
            }
            Some(format!("{{ {} }}", members.join(", ")))
        }
    };
}

pub(super) fn lines(settings: &[Setting]) -> String {
    return settings
        .iter()
        .map(|setting| {
            return toml_value(&setting.value).map_or_else(
                || return format!("# {} is unset\n", setting.key),
                |value| return format!("{} = {value}\n", setting.key),
            );
        })
        .collect();
}

const fn layer_name(layer: Layer) -> &'static str {
    return match layer {
        Layer::Default => "default",
        Layer::System => "system",
        Layer::User => "user",
        Layer::Project => "project",
        Layer::Explicit => "explicit",
        Layer::Env => "env",
        Layer::Flag => "flag",
    };
}

pub(super) fn table(settings: &[Setting]) -> String {
    let mut table = Table::new(vec![
        Column::left("KEY"),
        Column::left("VALUE").wrap().shrink_priority(2),
        Column::left("LAYER"),
        Column::left("PLACE").wrap().shrink_priority(1),
    ])
    .empty_message("No configuration settings.");

    for setting in settings {
        let origin = &setting.origin;
        let place = match (&origin.path, &origin.name) {
            (Some(path), _) => {
                let line = origin.line.map(|line| return format!(":{line}"));
                format!("{}{}", path.display(), line.unwrap_or_default())
            }
            (None, Some(name)) => name.clone(),
            (None, None) => "-".to_owned(),
        };
        table.add_row([
            setting.key.clone(),
            toml_value(&setting.value).unwrap_or_else(|| return "(unset)".to_owned()),
            layer_name(origin.layer).to_owned(),
            place,
        ]);
    }

    return rendered(&table);
}

pub(super) fn rendered(table: &Table) -> String {
    return table.render_with(
        TableOptions::new()
            .max_width(stdout_width())
            .card_fallback(true),
    );
}

// Every key with its default, all commented out so that the file changes nothing.
pub(super) fn template(
    app: &str,
    schema: &Node,
    defaults: &Json,
    secret: &dyn Fn(&[String]) -> bool,
) -> String {
    let mut text = format!(
        "# Configuration of {}. Remove the `#` of a line to change that setting.\n\n",
        term::escape_controls(app)
    );
    entries(schema, Some(defaults), &mut Vec::new(), secret, &mut text);
    return text;
}

#[expect(
    clippy::let_underscore_must_use,
    reason = "writing to a String cannot fail"
)]
fn entries(
    node: &Node,
    value: Option<&Json>,
    at: &mut Vec<String>,
    secret: &dyn Fn(&[String]) -> bool,
    out: &mut String,
) {
    let object = value.and_then(Json::as_object);
    match node {
        Node::Table(fields) if !fields.is_empty() => {
            for (name, node) in fields {
                at.push(name.clone());
                let value = object.and_then(|object| return object.get(name));
                entries(node, value, at, secret, out);
                at.pop();
            }
        }
        _ => {
            if let (Node::Map(_), Some(object)) =
                (node, object.filter(|map| return !map.is_empty()))
            {
                for (name, value) in object {
                    at.push(name.clone());
                    entries(&Node::Open, Some(value), at, secret, out);
                    at.pop();
                }

                return;
            }
            let key: Vec<String> = at.iter().map(|part| return quoted_key(part)).collect();
            let shown = value
                .filter(|_| return !secret(at))
                .and_then(toml_value)
                .map_or_else(String::new, |value| return format!(" {value}"));
            let _ = writeln!(out, "# {} ={shown}", key.join("."));
        }
    }
}
