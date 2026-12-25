// The file, environment and flag layers, each with where its keys came from.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};

use figment::value::{Dict, Map, Tag, Value};
use figment::{Metadata, Profile, Provider};
use toml_edit::{Document, InlineTable, Item, Table};

use super::de;
use super::error::Problem;
use super::origin::{Layer, Origin};
use super::path::{self, KeyPath, Segment};
use super::schema::Node;

#[derive(Debug)]
pub(super) struct Source {
    pub(super) layer: Layer,
    pub(super) file: Option<PathBuf>,
    pub(super) data: Dict,
    pub(super) lines: BTreeMap<KeyPath, usize>,
    pub(super) names: BTreeMap<KeyPath, String>,
}

impl Source {
    pub(super) const fn new(layer: Layer) -> Self {
        return Self {
            layer,
            file: None,
            data: Dict::new(),
            lines: BTreeMap::new(),
            names: BTreeMap::new(),
        };
    }

    pub(super) fn origin(&self, at: &[Segment]) -> Origin {
        let mut origin = Origin::new(self.layer);
        origin.path.clone_from(&self.file);
        origin.line = path::nearest(&self.lines, at).copied();
        origin.name = path::nearest(&self.names, at).cloned();
        return origin;
    }
}

// Hands one layer to figment, named by its position.
pub(super) struct Provided {
    pub(super) index: usize,
    pub(super) data: Dict,
}

impl Provider for Provided {
    fn metadata(&self) -> Metadata {
        return Metadata::named(self.index.to_string());
    }

    fn data(&self) -> Result<Map<Profile, Dict>, figment::Error> {
        return Ok(Map::from([(Profile::Default, self.data.clone())]));
    }
}

pub(super) enum ReadError {
    Missing,
    Unreadable(String),
}

pub(super) fn read_text(file: &Path) -> Result<String, ReadError> {
    let unreadable = |error: io::Error| {
        if error.kind() == io::ErrorKind::NotFound {
            return ReadError::Missing;
        }
        return ReadError::Unreadable(error.to_string());
    };
    // Reading a pipe or a device could block forever.
    if !fs::metadata(file).map_err(unreadable)?.is_file() {
        return Err(ReadError::Unreadable("not a regular file".to_owned()));
    }
    return fs::read_to_string(file).map_err(unreadable);
}

pub(super) fn parse_toml(layer: Layer, file: &Path, text: &str) -> Result<Source, Problem> {
    let mut source = Source::new(layer);
    source.file = Some(file.to_path_buf());

    let document = Document::parse(text).map_err(|error| {
        let mut origin = Origin::new(layer);
        origin.path = Some(file.to_path_buf());
        origin.line = error.span().map(|span| return line_of(text, span.start));
        return Problem::new(error.message()).at(origin);
    })?;
    let mut lines = Lines {
        text,
        lines: &mut source.lines,
    };
    source.data = lines.table(document.as_table(), &[]);
    return Ok(source);
}

fn line_of(text: &str, offset: usize) -> usize {
    return 1 + text
        .bytes()
        .take(offset)
        .filter(|&byte| return byte == b'\n')
        .count();
}

struct Lines<'text> {
    text: &'text str,
    lines: &'text mut BTreeMap<KeyPath, usize>,
}

impl Lines<'_> {
    fn record(&mut self, at: &[Segment], span: Option<Range<usize>>) {
        if let Some(span) = span {
            let line = line_of(self.text, span.start);
            self.lines.insert(at.to_vec(), line);
        }
    }

    fn table(&mut self, table: &Table, at: &[Segment]) -> Dict {
        let mut dict = Dict::new();
        for (name, item) in table.iter() {
            let at = path::key(at, name);
            let span = table.key(name).and_then(toml_edit::Key::span);
            self.record(&at, span.or_else(|| return item.span()));
            let value = match item {
                Item::None => continue,
                Item::Value(value) => self.value(value, &at),
                Item::Table(table) => Value::from(self.table(table, &at)),
                Item::ArrayOfTables(tables) => {
                    let list: Vec<Value> = tables
                        .iter()
                        .enumerate()
                        .map(|(index, table)| {
                            let at = path::child(&at, Segment::Index(index));
                            self.record(&at, table.span());
                            return Value::from(self.table(table, &at));
                        })
                        .collect();
                    Value::from(list)
                }
            };
            // A table without its own header starts where its first key is.
            if !self.lines.contains_key(&at) {
                let first = self
                    .lines
                    .range(at.clone()..)
                    .take_while(|(path, _)| return path.starts_with(&at))
                    .map(|(_, &line)| return line)
                    .min();
                if let Some(first) = first {
                    self.lines.insert(at, first);
                }
            }

            dict.insert(name.to_owned(), value);
        }

        return dict;
    }

    fn inline(&mut self, table: &InlineTable, at: &[Segment]) -> Dict {
        let mut dict = Dict::new();
        for (name, value) in table.iter() {
            let at = path::key(at, name);
            let span = table.key(name).and_then(toml_edit::Key::span);
            self.record(&at, span.or_else(|| return value.span()));
            dict.insert(name.to_owned(), self.value(value, &at));
        }

        return dict;
    }

    fn value(&mut self, value: &toml_edit::Value, at: &[Segment]) -> Value {
        return match value {
            toml_edit::Value::String(text) => Value::from(text.value().as_str()),
            toml_edit::Value::Integer(number) => Value::from(*number.value()),
            toml_edit::Value::Float(number) => Value::from(*number.value()),
            toml_edit::Value::Boolean(flag) => Value::from(*flag.value()),
            toml_edit::Value::Datetime(time) => Value::from(time.value().to_string()),
            toml_edit::Value::Array(array) => {
                let list: Vec<Value> = array
                    .iter()
                    .enumerate()
                    .map(|(index, value)| {
                        let at = path::child(at, Segment::Index(index));
                        self.record(&at, value.span());
                        return self.value(value, &at);
                    })
                    .collect();
                Value::from(list)
            }
            toml_edit::Value::InlineTable(table) => Value::from(self.inline(table, at)),
        };
    }
}

fn normalized(name: &str) -> String {
    return name.replace(['-', '.'], "_").to_ascii_uppercase();
}

pub(super) fn variable_name(prefix: &str, key: &str) -> String {
    let parts: Vec<String> = key.split('.').map(normalized).collect();
    return format!("{prefix}_{}", parts.join("__"));
}

// The key that `PREFIX_A__B` names, or `None` when the type has no such key.
fn key_of(schema: &Node, rest: &str) -> Option<KeyPath> {
    let mut node = schema;
    let mut at = Vec::new();
    for part in rest.split("__") {
        if part.is_empty() {
            return None;
        }
        let (name, next) = match node {
            Node::Table(fields) => {
                let (name, next) = fields
                    .iter()
                    .find(|(name, _)| return normalized(name) == part)?;
                (name.clone(), next)
            }
            Node::Map(next) => (part.to_ascii_lowercase(), &**next),
            Node::Open => (part.to_ascii_lowercase(), node),
            Node::Leaf(_) | Node::List(_) => return None,
        };
        at.push(Segment::Key(name));
        node = next;
    }

    return Some(at);
}

pub(super) fn environment(
    env: &BTreeMap<OsString, OsString>,
    prefix: &str,
    own_names: &BTreeMap<String, String>,
    schema: &Node,
) -> Result<Source, Vec<Problem>> {
    let start = format!("{prefix}_");
    let reserved = format!("{prefix}_CONFIG");
    let mut found: Vec<(KeyPath, String, &OsString)> = Vec::new();

    for (name, value) in env {
        let Some(name) = name.to_str() else {
            continue;
        };
        if let Some((key, _)) = own_names.iter().find(|(_, own)| return *own == name) {
            found.push((path::parse(key), name.to_owned(), value));
            continue;
        }
        if name == reserved {
            continue;
        }
        let at = name
            .strip_prefix(&start)
            .and_then(|rest| return key_of(schema, rest));
        if let Some(at) = at {
            // A key with its own variable is not also read from the derived one.
            if !own_names.contains_key(&path::dotted(&at)) {
                found.push((at, name.to_owned(), value));
            }
        }
    }

    // A variable for a table applies before the variables for its keys.
    found.sort_by_key(|(at, ..)| return at.len());

    let mut source = Source::new(Layer::Env);
    let mut problems = Vec::new();

    for (at, name, value) in found {
        let Some(text) = value.to_str() else {
            let mut origin = Origin::new(Layer::Env);
            origin.name = Some(name);
            problems.push(Problem::new("is not valid UTF-8").at(origin));
            continue;
        };
        let table = matches!(
            schema.at(&at),
            Some(Node::Table(_) | Node::Map(_) | Node::Open)
        );
        let value = table
            .then(|| return de::parse_table(text))
            .flatten()
            .map_or_else(
                || return Value::from(text),
                |dict| return Value::Dict(Tag::Default, dict),
            );
        source.names.insert(at.clone(), name);
        insert(&mut source.data, &at, value);
    }

    if problems.is_empty() {
        return Ok(source);
    }
    return Err(problems);
}

// Puts `value` at `at`, merging tables and replacing anything else.
pub(super) fn insert(dict: &mut Dict, at: &[Segment], value: Value) {
    let Some((Segment::Key(name), rest)) = at.split_first() else {
        return;
    };
    if rest.is_empty() {
        match (dict.get_mut(name), value) {
            (Some(Value::Dict(_, old)), Value::Dict(_, new)) => old.extend(new),
            (_, value) => drop(dict.insert(name.clone(), value)),
        }

        return;
    }
    let next = dict
        .entry(name.clone())
        .or_insert_with(|| return Value::from(Dict::new()));
    if !matches!(next, Value::Dict(..)) {
        *next = Value::from(Dict::new());
    }

    if let Value::Dict(_, next) = next {
        insert(next, rest, value);
    }
}
