use std::collections::BTreeMap;

use figment::value::Value;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Segment {
    Key(String),
    Index(usize),
}

pub(super) type KeyPath = Vec<Segment>;

pub(super) fn parse(dotted: &str) -> KeyPath {
    return dotted
        .split('.')
        .map(|part| return Segment::Key(part.to_owned()))
        .collect();
}

pub(super) fn dotted(path: &[Segment]) -> String {
    let parts: Vec<String> = path
        .iter()
        .map(|segment| {
            return match segment {
                Segment::Key(key) => key.clone(),
                Segment::Index(index) => index.to_string(),
            };
        })
        .collect();
    return parts.join(".");
}

pub(super) fn child(path: &[Segment], segment: Segment) -> KeyPath {
    let mut path = path.to_vec();
    path.push(segment);
    return path;
}

pub(super) fn key(path: &[Segment], name: &str) -> KeyPath {
    return child(path, Segment::Key(name.to_owned()));
}

pub(super) fn get<'value>(root: &'value Value, path: &[Segment]) -> Option<&'value Value> {
    let Some((first, rest)) = path.split_first() else {
        return Some(root);
    };
    let next = match (first, root) {
        (Segment::Key(key), Value::Dict(_, dict)) => dict.get(key),
        (Segment::Index(index), Value::Array(_, list)) => list.get(*index),
        _ => None,
    };
    return get(next?, rest);
}

// Replaces the value at `path`, or removes its key when `value` is `None`.
pub(super) fn set(root: &mut Value, path: &[Segment], value: Option<Value>) {
    let Some((first, rest)) = path.split_first() else {
        if let Some(value) = value {
            *root = value;
        }

        return;
    };
    match (first, root) {
        (Segment::Key(key), Value::Dict(_, dict)) => {
            if rest.is_empty() {
                match value {
                    Some(value) => drop(dict.insert(key.clone(), value)),
                    None => drop(dict.remove(key)),
                }
            } else if let Some(next) = dict.get_mut(key) {
                set(next, rest, value);
            }
        }
        (Segment::Index(index), Value::Array(_, list)) => {
            if let Some(next) = list.get_mut(*index) {
                set(next, rest, value);
            }
        }
        _ => {}
    }
}

// The entry for `path`, or for its nearest ancestor that has one.
pub(super) fn nearest<'map, V>(
    map: &'map BTreeMap<KeyPath, V>,
    path: &[Segment],
) -> Option<&'map V> {
    let mut current = path;
    loop {
        if let Some(found) = map.get(current) {
            return Some(found);
        }
        current = current.split_last()?.1;
    }
}

// Whether `pattern`, whose `*` matches any segment, names `path` or one of its parents.
pub(super) fn covers(pattern: &[String], path: &[Segment]) -> bool {
    return pattern.len() <= path.len()
        && pattern.iter().zip(path).all(|(part, segment)| {
            return part == "*" || matches!(segment, Segment::Key(key) if key == part);
        });
}
