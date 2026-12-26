// Changes one key of a TOML text. An existing value is replaced or removed in place, so
// that every other byte stays; only what is new goes through `toml_edit`'s writer.

use std::ops::Range;

use toml_edit::{Document, DocumentMut, InlineTable, Item, Table, TableLike, Value};

use super::path::Segment;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum EditError {
    // A value that is not a table, or a list element that is not there, is in the way.
    Blocked,
    Syntax,
}

const BOM: char = '\u{feff}';

enum Found {
    // A value written as `key = value`, with the start of its key.
    Entry { key: usize, value: Range<usize> },
    // A member of an inline table or an element of a list.
    Inline { value: Range<usize> },
    // A table with a header, a dotted table or a list of tables.
    Section,
}

fn parse(text: &str) -> Result<Document<&str>, EditError> {
    return Document::parse(text).map_err(|_error| return EditError::Syntax);
}

fn locate(table: &Table, at: &[Segment]) -> Option<Found> {
    let (Segment::Key(name), rest) = at.split_first()? else {
        return None;
    };
    let item = table.get(name)?;

    if rest.is_empty() {
        return match item {
            Item::Value(value) => Some(Found::Entry {
                key: table.key(name)?.span()?.start,
                value: value.span()?,
            }),
            Item::Table(_) | Item::ArrayOfTables(_) => Some(Found::Section),
            Item::None => None,
        };
    }
    return match (item, rest.split_first()?) {
        (Item::Table(table), _) => locate(table, rest),
        (Item::Value(value), _) => locate_inline(value, rest),
        (Item::ArrayOfTables(tables), (Segment::Index(index), rest)) => {
            let table = tables.get(*index)?;

            if rest.is_empty() {
                return Some(Found::Section);
            }
            locate(table, rest)
        }
        _ => None,
    };
}

fn locate_inline(value: &Value, at: &[Segment]) -> Option<Found> {
    let Some((segment, rest)) = at.split_first() else {
        return Some(Found::Inline {
            value: value.span()?,
        });
    };
    let next = match (value, segment) {
        (Value::InlineTable(table), Segment::Key(name)) => table.get(name)?,
        (Value::Array(array), Segment::Index(index)) => array.get(*index)?,
        _ => return None,
    };
    return locate_inline(next, rest);
}

// The body of `text` without a byte order mark, and the mark.
fn split_mark(text: &str) -> (&str, &str) {
    return text
        .strip_prefix(BOM)
        .map_or(("", text), |rest| return ("\u{feff}", rest));
}

fn splice(text: &str, range: Range<usize>, with: &str) -> String {
    let mut changed = text.get(..range.start).unwrap_or_default().to_owned();
    changed.push_str(with);
    changed.push_str(text.get(range.end..).unwrap_or_default());
    return changed;
}

// Writes `document` with the line endings of `original`.
fn written(document: &DocumentMut, original: &str) -> String {
    let text = document.to_string();

    if original.contains("\r\n") {
        return text.replace("\r\n", "\n").replace('\n', "\r\n");
    }
    return text;
}

pub(super) fn set(text: &str, at: &[Segment], value: Value) -> Result<String, EditError> {
    let (mark, body) = split_mark(text);
    let changed = match locate(parse(body)?.as_table(), at) {
        Some(Found::Entry { value: span, .. } | Found::Inline { value: span }) => {
            let mut value = value;
            value.decor_mut().clear();
            splice(body, span, &value.to_string())
        }
        found => {
            let mut document = parse(body)?.into_mut();
            let trailing = document.trailing().as_str().unwrap_or_default().to_owned();
            let mut moved = false;
            let replaces = matches!(found, Some(Found::Section));
            // In a file of comments only, the first key goes below them.
            let first = match at {
                [Segment::Key(name)] if document.as_table().is_empty() => Some(name),
                _ => None,
            };
            insert(
                document.as_table_mut(),
                false,
                at,
                value,
                replaces,
                &mut |table: &mut Table| {
                    // Comments at the end stay above a new table, not inside it.
                    if !trailing.trim().is_empty() {
                        table.decor_mut().set_prefix(format!("{trailing}\n"));
                        moved = true;
                    }
                },
            )?;
            if let Some(name) = first.filter(|_| return !trailing.trim().is_empty()) {
                if let Some(mut key) = document.as_table_mut().key_mut(name) {
                    key.leaf_decor_mut().set_prefix(format!("{trailing}\n"));
                    moved = true;
                }
            }

            if moved {
                document.set_trailing("");
            }
            written(&document, body)
        }
    };
    return Ok(format!("{mark}{changed}"));
}

fn insert(
    table: &mut dyn TableLike,
    inline: bool,
    at: &[Segment],
    value: Value,
    replaces: bool,
    created: &mut dyn FnMut(&mut Table),
) -> Result<(), EditError> {
    let Some((Segment::Key(name), rest)) = at.split_first() else {
        return Err(EditError::Blocked);
    };
    let Some((next, after)) = rest.split_first() else {
        put(table, inline, name, value, replaces);
        return Ok(());
    };

    if let Segment::Index(index) = next {
        let element: Option<&mut dyn TableLike> = match table.get_mut(name) {
            Some(Item::ArrayOfTables(tables)) => tables
                .get_mut(*index)
                .map(|table| return table as &mut dyn TableLike),
            Some(Item::Value(Value::Array(array))) => array
                .get_mut(*index)
                .and_then(Value::as_inline_table_mut)
                .map(|table| return table as &mut dyn TableLike),
            _ => None,
        };
        let element = element.ok_or(EditError::Blocked)?;
        return insert(element, inline, after, value, replaces, created);
    }

    let new = !table.contains_key(name);
    if new {
        let item = if inline {
            Item::Value(Value::InlineTable(InlineTable::new()))
        } else {
            let mut table = Table::new();
            table.set_implicit(true);
            Item::Table(table)
        };
        put_item(table, inline, name, item);
    }

    return match table.get_mut(name) {
        Some(Item::Table(child)) => {
            // Only the table that gets the value has a header.
            if new && after.is_empty() {
                created(child);
            }

            insert(child, false, rest, value, replaces, created)
        }
        Some(Item::Value(Value::InlineTable(child))) => {
            insert(child, true, rest, value, replaces, created)
        }
        _ => Err(EditError::Blocked),
    };
}

fn put(table: &mut dyn TableLike, inline: bool, name: &str, value: Value, replaces: bool) {
    // A table with a header keeps it, and takes the keys of the new value.
    if replaces {
        if let (Some(Item::Table(old)), Value::InlineTable(new)) = (table.get_mut(name), &value) {
            let gone: Vec<String> = old
                .iter()
                .map(|(key, _)| return key.to_owned())
                .filter(|key| return !new.contains_key(key))
                .collect();
            for key in gone {
                old.remove(&key);
            }

            for (key, value) in new.iter() {
                let mut value = value.clone();
                value.decor_mut().clear();
                if let Some(previous) = old.get(key).and_then(Item::as_value) {
                    *value.decor_mut() = previous.decor().clone();
                }
                put_item(old, false, key, Item::Value(value));
            }

            return;
        }
        table.remove(name);
    }

    put_item(table, inline, name, Item::Value(value));
}

fn put_item(table: &mut dyn TableLike, inline: bool, name: &str, mut item: Item) {
    if let Some(existing) = table.get_mut(name) {
        *existing = item;
        return;
    }
    // The space before `}` belongs after the new last member.
    if inline {
        let last = table.iter().last().map(|(key, _)| return key.to_owned());
        let previous = last
            .and_then(|key| return table.get_mut(&key))
            .and_then(Item::as_value_mut);
        if let (Some(previous), Some(value)) = (previous, item.as_value_mut()) {
            if let Some(suffix) = previous.decor().suffix().cloned() {
                previous.decor_mut().set_suffix("");
                value.decor_mut().set_prefix(" ");
                value.decor_mut().set_suffix(suffix);
            }
        }
    }

    table.insert(name, item);
}

// The whole lines from the one holding `start` to the one holding `end`.
fn lines(text: &str, start: usize, end: usize) -> Range<usize> {
    let first = text
        .get(..start)
        .and_then(|before| return before.rfind('\n'))
        .map_or(0, |newline| return newline + 1);
    let last = text
        .get(end..)
        .and_then(|after| return after.find('\n'))
        .map_or(text.len(), |newline| return end + newline + 1);
    return first..last;
}

/// Removes the key and the tables that leaves empty. Returns `None` when it is not set.
pub(super) fn unset(text: &str, at: &[Segment]) -> Result<Option<String>, EditError> {
    let (mark, body) = split_mark(text);
    let mut changed = match locate(parse(body)?.as_table(), at) {
        None => return Ok(None),
        Some(Found::Entry { key, value }) => splice(body, lines(body, key, value.end), ""),
        Some(Found::Inline { .. } | Found::Section) => {
            let mut document = parse(body)?.into_mut();
            remove(document.as_table_mut(), at)?;
            written(&document, body)
        }
    };

    for length in (1..at.len()).rev() {
        let parent = at.get(..length).unwrap_or_default();
        let document = parse(&changed)?;
        match empty(document.as_table(), parent) {
            Empty::No => break,
            // A dotted or implicit table leaves nothing behind.
            Empty::Gone => {}
            Empty::Header(start) => {
                changed = splice(&changed, lines(&changed, start, start), "");
            }
            Empty::Value => {
                return Ok(unset(&changed, parent)?.map(|text| return format!("{mark}{text}")));
            }
        }
    }

    return Ok(Some(format!("{mark}{changed}")));
}

enum Empty {
    No,
    Gone,
    // Where the header of an empty table starts.
    Header(usize),
    // An empty inline table.
    Value,
}

fn empty(table: &Table, at: &[Segment]) -> Empty {
    let Some((Segment::Key(name), rest)) = at.split_first() else {
        return Empty::No;
    };
    let Some(item) = table.get(name) else {
        return Empty::Gone;
    };
    return match (item, rest.split_first()) {
        (Item::Table(child), Some(_)) => empty(child, rest),
        (Item::Table(child), None) if child.is_empty() => child
            .span()
            .map_or(Empty::Gone, |span| return Empty::Header(span.start)),
        (Item::ArrayOfTables(tables), Some((Segment::Index(index), after)))
            if !after.is_empty() =>
        {
            tables
                .get(*index)
                .map_or(Empty::Gone, |child| return empty(child, after))
        }
        (Item::Value(value), Some(_)) => empty_inline(value, rest),
        (Item::Value(Value::InlineTable(child)), None) if child.is_empty() => Empty::Value,
        _ => Empty::No,
    };
}

fn empty_inline(value: &Value, at: &[Segment]) -> Empty {
    let Some((segment, rest)) = at.split_first() else {
        return match value {
            Value::InlineTable(child) if child.is_empty() => Empty::Value,
            _ => Empty::No,
        };
    };
    let next = match (value, segment) {
        (Value::InlineTable(table), Segment::Key(name)) => table.get(name),
        (Value::Array(array), Segment::Index(index)) => array.get(*index),
        _ => return Empty::No,
    };
    let Some(next) = next else {
        return Empty::Gone;
    };
    return empty_inline(next, rest);
}

fn remove(table: &mut dyn TableLike, at: &[Segment]) -> Result<(), EditError> {
    let Some((Segment::Key(name), rest)) = at.split_first() else {
        return Err(EditError::Blocked);
    };
    let Some((next, after)) = rest.split_first() else {
        table.remove(name);
        return Ok(());
    };
    let child = table.get_mut(name).ok_or(EditError::Blocked)?;
    let child: Option<&mut dyn TableLike> = match (child, next) {
        (Item::ArrayOfTables(tables), Segment::Index(index)) if !after.is_empty() => {
            let element = tables.get_mut(*index).ok_or(EditError::Blocked)?;
            return remove(element, after);
        }
        (Item::Value(Value::Array(array)), Segment::Index(index)) if !after.is_empty() => {
            let element = array
                .get_mut(*index)
                .and_then(Value::as_inline_table_mut)
                .ok_or(EditError::Blocked)?;
            return remove(element, after);
        }
        (item, Segment::Key(_)) => item.as_table_like_mut(),
        _ => None,
    };
    return remove(child.ok_or(EditError::Blocked)?, rest);
}
