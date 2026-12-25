// Deserializes the merged tree. Text from the environment and flags is parsed as the
// type the target asks for, and errors record the key and the expected type, never a
// message that could quote a value.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::error::Error;
use std::fmt;
use std::vec;

use figment::value::{Dict, Num, Tag, Value};
use serde::de::value::StrDeserializer;
use serde::de::{
    self, DeserializeOwned, DeserializeSeed, Deserializer, Expected, IntoDeserializer, MapAccess,
    SeqAccess, Unexpected, Visitor,
};

use super::path::{self, KeyPath, Segment};
use super::schema::{Kind, Node};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Failure {
    // A value of the wrong type or out of range.
    Type,
    Variant(&'static [&'static str]),
    Missing,
    UnknownField,
    Duplicate,
    // Raised by the type's own code.
    Custom,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct DeError {
    pub(super) failure: Failure,
    pub(super) path: Option<KeyPath>,
    pub(super) expected: Option<String>,
    // A field name, which is a key and not a value.
    field: Option<String>,
}

impl DeError {
    const fn of(failure: Failure) -> Self {
        return Self {
            failure,
            path: None,
            expected: None,
            field: None,
        };
    }

    pub(super) fn message(&self) -> String {
        let expected = self.expected.as_deref();
        return match &self.failure {
            Failure::Type => expected.map_or_else(
                || return "invalid value".to_owned(),
                |expected| return format!("expected {expected}"),
            ),
            Failure::Variant(variants) => {
                let names: Vec<String> = variants
                    .iter()
                    .map(|name| return format!("`{name}`"))
                    .collect();
                format!("expected one of {}", names.join(", "))
            }
            Failure::Missing => "required key is missing".to_owned(),
            Failure::UnknownField => "unknown key".to_owned(),
            Failure::Duplicate => "key is set twice".to_owned(),
            Failure::Custom => expected.map_or_else(
                || return "invalid value".to_owned(),
                |expected| return format!("invalid value, expected {expected} in another form"),
            ),
        };
    }
}

impl fmt::Display for DeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        return f.write_str(&self.message());
    }
}

impl Error for DeError {}

impl de::Error for DeError {
    fn custom<T: fmt::Display>(_message: T) -> Self {
        return Self::of(Failure::Custom);
    }

    fn invalid_type(_unexpected: Unexpected<'_>, _expected: &dyn Expected) -> Self {
        return Self::of(Failure::Type);
    }

    fn invalid_value(_unexpected: Unexpected<'_>, _expected: &dyn Expected) -> Self {
        return Self::of(Failure::Type);
    }

    fn invalid_length(_length: usize, _expected: &dyn Expected) -> Self {
        return Self::of(Failure::Type);
    }

    fn unknown_variant(_variant: &str, expected: &'static [&'static str]) -> Self {
        return Self::of(Failure::Variant(expected));
    }

    fn unknown_field(field: &str, _expected: &'static [&'static str]) -> Self {
        let mut error = Self::of(Failure::UnknownField);
        error.field = Some(field.to_owned());
        return error;
    }

    fn missing_field(field: &'static str) -> Self {
        let mut error = Self::of(Failure::Missing);
        error.field = Some(field.to_owned());
        return error;
    }

    fn duplicate_field(field: &'static str) -> Self {
        let mut error = Self::of(Failure::Duplicate);
        error.field = Some(field.to_owned());
        return error;
    }
}

pub(super) struct Settings<'tree> {
    // The tags of values that arrived as text.
    pub(super) textual: &'tree dyn Fn(Tag) -> bool,
    // Guesses the type of text when the target does not say it.
    pub(super) infer: bool,
}

pub(super) fn deserialize<T: DeserializeOwned>(
    value: &Value,
    schema: &Node,
    settings: &Settings<'_>,
) -> Result<(T, BTreeSet<KeyPath>), DeError> {
    let ignored = RefCell::new(BTreeSet::new());
    let root = ValueDe {
        value,
        node: Some(schema),
        path: Vec::new(),
        settings,
    };
    let result = serde_ignored::deserialize(root, |found| {
        ignored.borrow_mut().insert(segments(&found));
    })?;
    return Ok((result, ignored.into_inner()));
}

fn segments(found: &serde_ignored::Path<'_>) -> KeyPath {
    return match found {
        serde_ignored::Path::Root => Vec::new(),
        serde_ignored::Path::Seq { parent, index } => {
            path::child(&segments(parent), Segment::Index(*index))
        }
        serde_ignored::Path::Map { parent, key } => path::key(&segments(parent), key),
        serde_ignored::Path::Some { parent }
        | serde_ignored::Path::NewtypeStruct { parent }
        | serde_ignored::Path::NewtypeVariant { parent } => segments(parent),
    };
}

#[derive(Clone)]
struct ValueDe<'tree> {
    value: &'tree Value,
    node: Option<&'tree Node>,
    path: KeyPath,
    settings: &'tree Settings<'tree>,
}

impl<'tree> ValueDe<'tree> {
    fn child(&self, value: &'tree Value, segment: Segment) -> Self {
        return Self {
            value,
            node: self.node.and_then(|node| return node.child(&segment)),
            path: path::child(&self.path, segment),
            settings: self.settings,
        };
    }

    fn text(&self) -> Option<&'tree str> {
        return match self.value {
            Value::String(tag, text) if (self.settings.textual)(*tag) => Some(text),
            _ => None,
        };
    }

    // Records where an error arose, unless a value further in already did.
    fn locate(path: &[Segment], expected: Option<&str>, mut error: DeError) -> DeError {
        if error.path.is_some() {
            return error;
        }
        let mut path = path.to_vec();

        if let Some(field) = &error.field {
            path.push(Segment::Key(field.clone()));
        } else if error.expected.is_none() {
            error.expected = expected.map(str::to_owned);
        }
        error.path = Some(path);
        return error;
    }

    fn any<'de, V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DeError> {
        return match self.value {
            Value::String(_, text) => visitor.visit_str(text),
            Value::Char(_, value) => visitor.visit_char(*value),
            Value::Bool(_, value) => visitor.visit_bool(*value),
            Value::Num(_, number) => visit_number(*number, visitor),
            Value::Empty(..) => visitor.visit_unit(),
            Value::Dict(_, dict) => visitor.visit_map(Entries::new(&self, dict)),
            Value::Array(_, list) => visitor.visit_seq(Elements {
                items: list
                    .iter()
                    .enumerate()
                    .map(|(index, value)| return self.child(value, Segment::Index(index)))
                    .collect::<Vec<_>>()
                    .into_iter(),
            }),
        };
    }

    // Text read as a scalar of `kind`, or the value as it is.
    fn scalar<'de, V: Visitor<'de>>(
        self,
        kind: Kind,
        expected: &str,
        visitor: V,
    ) -> Result<V::Value, DeError> {
        let path = self.path.clone();
        let result = match self.text() {
            Some(text) => visit_text(text, kind, visitor),
            None => self.any(visitor),
        };
        return result.map_err(|error| return Self::locate(&path, Some(expected), error));
    }
}

fn visit_text<'de, V: Visitor<'de>>(
    text: &str,
    kind: Kind,
    visitor: V,
) -> Result<V::Value, DeError> {
    return match kind {
        Kind::Text => visitor.visit_str(text),
        Kind::Bool => match text {
            "true" | "1" => visitor.visit_bool(true),
            "false" | "0" => visitor.visit_bool(false),
            _ => Err(DeError::of(Failure::Type)),
        },
        Kind::Integer => {
            if let Ok(value) = text.parse::<u64>() {
                visitor.visit_u64(value)
            } else if let Ok(value) = text.parse::<i64>() {
                visitor.visit_i64(value)
            } else if let Ok(value) = text.parse::<u128>() {
                visitor.visit_u128(value)
            } else if let Ok(value) = text.parse::<i128>() {
                visitor.visit_i128(value)
            } else {
                Err(DeError::of(Failure::Type))
            }
        }
        Kind::Float => text.parse::<f64>().map_or_else(
            |_| return Err(DeError::of(Failure::Type)),
            |value| return visitor.visit_f64(value),
        ),
    };
}

fn visit_number<'de, V: Visitor<'de>>(number: Num, visitor: V) -> Result<V::Value, DeError> {
    return match number {
        Num::U8(value) => visitor.visit_u8(value),
        Num::U16(value) => visitor.visit_u16(value),
        Num::U32(value) => visitor.visit_u32(value),
        Num::U64(value) => visitor.visit_u64(value),
        Num::U128(value) => visitor.visit_u128(value),
        Num::USize(value) => visitor.visit_u64(value as u64),
        Num::I8(value) => visitor.visit_i8(value),
        Num::I16(value) => visitor.visit_i16(value),
        Num::I32(value) => visitor.visit_i32(value),
        Num::I64(value) => visitor.visit_i64(value),
        Num::I128(value) => visitor.visit_i128(value),
        Num::ISize(value) => visitor.visit_i64(value as i64),
        Num::F32(value) => visitor.visit_f32(value),
        Num::F64(value) => visitor.visit_f64(value),
    };
}

struct Entries<'tree> {
    entries: vec::IntoIter<(&'tree str, ValueDe<'tree>)>,
    value: Option<ValueDe<'tree>>,
}

impl<'tree> Entries<'tree> {
    fn new(parent: &ValueDe<'tree>, dict: &'tree Dict) -> Self {
        return Self {
            entries: dict
                .iter()
                .map(|(key, value)| {
                    let value = parent.child(value, Segment::Key(key.clone()));
                    return (key.as_str(), value);
                })
                .collect::<Vec<_>>()
                .into_iter(),
            value: None,
        };
    }
}

impl<'de> MapAccess<'de> for Entries<'_> {
    type Error = DeError;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, DeError> {
        let Some((key, value)) = self.entries.next() else {
            return Ok(None);
        };
        let path = value.path.clone();
        self.value = Some(value);
        let key: StrDeserializer<'_, DeError> = key.into_deserializer();

        return seed.deserialize(key).map(Some).map_err(|error| {
            // An unknown field names itself, so it belongs to the table.
            let end = path.len() - usize::from(error.field.is_some());
            return ValueDe::locate(path.get(..end).unwrap_or_default(), None, error);
        });
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(&mut self, seed: V) -> Result<V::Value, DeError> {
        let Some(value) = self.value.take() else {
            return Err(DeError::of(Failure::Custom));
        };
        let path = value.path.clone();
        return seed
            .deserialize(value)
            .map_err(|error| return ValueDe::locate(&path, None, error));
    }
}

struct Elements<I> {
    items: I,
}

impl<'de, 'tree, I: ExactSizeIterator<Item = ValueDe<'tree>>> SeqAccess<'de> for Elements<I> {
    type Error = DeError;

    fn next_element_seed<S: DeserializeSeed<'de>>(
        &mut self,
        seed: S,
    ) -> Result<Option<S::Value>, DeError> {
        let Some(value) = self.items.next() else {
            return Ok(None);
        };
        let path = value.path.clone();
        return seed
            .deserialize(value)
            .map(Some)
            .map_err(|error| return ValueDe::locate(&path, None, error));
    }

    fn size_hint(&self) -> Option<usize> {
        return Some(self.items.len());
    }
}

// The items of `[a, "b c"]` or `a,b`, and of `{key = value}`, all still text.
pub(super) fn parse_list(text: &str, tag: Tag) -> Option<Vec<Value>> {
    let trimmed = text.trim();
    if trimmed.starts_with('[') {
        let (value, rest) = parse_item(trimmed, tag)?;
        return match value {
            Value::Array(_, list) if rest.trim().is_empty() => Some(list),
            _ => None,
        };
    }
    if trimmed.is_empty() {
        return Some(Vec::new());
    }
    return Some(
        trimmed
            .split(',')
            .map(|item| return Value::String(tag, item.trim().to_owned()))
            .collect(),
    );
}

pub(super) fn parse_table(text: &str) -> Option<Dict> {
    let trimmed = text.trim();
    if !trimmed.starts_with('{') {
        return None;
    }
    return match parse_item(trimmed, Tag::Default)? {
        (Value::Dict(_, dict), rest) if rest.trim().is_empty() => Some(dict),
        _ => None,
    };
}

fn parse_item(text: &str, tag: Tag) -> Option<(Value, &str)> {
    let text = text.trim_start();
    if let Some(mut rest) = text.strip_prefix('[') {
        let mut list = Vec::new();
        loop {
            rest = rest.trim_start();
            if let Some(after) = rest.strip_prefix(']') {
                return Some((Value::Array(tag, list), after));
            }
            let (value, after) = parse_item(rest, tag)?;
            list.push(value);
            rest = after_separator(after, ']')?;
        }
    }
    if let Some(mut rest) = text.strip_prefix('{') {
        let mut dict = Dict::new();
        loop {
            rest = rest.trim_start();
            if let Some(after) = rest.strip_prefix('}') {
                return Some((Value::Dict(tag, dict), after));
            }
            let (key, after) = rest.split_once('=')?;
            let (value, after) = parse_item(after, tag)?;
            dict.insert(key.trim().trim_matches(['"', '\'']).to_owned(), value);
            rest = after_separator(after, '}')?;
        }
    }
    for quote in ['"', '\''] {
        if let Some(rest) = text.strip_prefix(quote) {
            let (inner, after) = rest.split_once(quote)?;
            return Some((Value::String(tag, inner.to_owned()), after));
        }
    }
    let end = text.find([',', ']', '}']).unwrap_or(text.len());
    let (item, rest) = text.split_at_checked(end)?;
    let item = item.trim_end();
    if item.is_empty() {
        return None;
    }
    return Some((Value::String(tag, item.to_owned()), rest));
}

fn after_separator(text: &str, close: char) -> Option<&str> {
    let text = text.trim_start();
    if let Some(rest) = text.strip_prefix(',') {
        return Some(rest);
    }
    return text.starts_with(close).then_some(text);
}

macro_rules! scalars {
    ($($method:ident => $kind:ident, $expected:expr;)*) => {
        $(
            fn $method<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DeError> {
                return self.scalar(Kind::$kind, &$expected, visitor);
            }
        )*
    };
}

fn integer<T: fmt::Display>(min: T, max: T) -> String {
    return format!("an integer from {min} to {max}");
}

impl<'de> Deserializer<'de> for ValueDe<'_> {
    type Error = DeError;

    scalars! {
        deserialize_bool => Bool, "a boolean";
        deserialize_i8 => Integer, integer(i8::MIN, i8::MAX);
        deserialize_i16 => Integer, integer(i16::MIN, i16::MAX);
        deserialize_i32 => Integer, integer(i32::MIN, i32::MAX);
        deserialize_i64 => Integer, "an integer";
        deserialize_i128 => Integer, "an integer";
        deserialize_u8 => Integer, integer(u8::MIN, u8::MAX);
        deserialize_u16 => Integer, integer(u16::MIN, u16::MAX);
        deserialize_u32 => Integer, integer(u32::MIN, u32::MAX);
        deserialize_u64 => Integer, "a non-negative integer";
        deserialize_u128 => Integer, "a non-negative integer";
        deserialize_f32 => Float, "a number";
        deserialize_f64 => Float, "a number";
        deserialize_char => Text, "a single character";
        deserialize_str => Text, "a string";
        deserialize_string => Text, "a string";
    }

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DeError> {
        let path = self.path.clone();
        let hint = self.node.and_then(Node::kind);
        let result = match self.text() {
            Some(text) => {
                let kind = hint.or_else(|| {
                    return self.settings.infer.then(|| return guess(text));
                });
                visit_text(text, kind.unwrap_or(Kind::Text), visitor)
            }
            None => self.any(visitor),
        };
        return result.map_err(|error| return Self::locate(&path, None, error));
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DeError> {
        if matches!(self.value, Value::Empty(..)) {
            return visitor.visit_none();
        }
        return visitor.visit_some(self);
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, DeError> {
        return visitor.visit_newtype_struct(self);
    }

    fn deserialize_seq<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DeError> {
        let path = self.path.clone();
        let is_list = matches!(self.value, Value::Array(..));
        let result = match (self.text(), self.value) {
            (Some(text), Value::String(tag, _)) => match parse_list(text, *tag) {
                Some(list) => {
                    let list = Value::Array(*tag, list);
                    let parsed = ValueDe {
                        value: &list,
                        node: self.node,
                        path: self.path.clone(),
                        settings: self.settings,
                    };
                    parsed.any(visitor)
                }
                None => Err(DeError::of(Failure::Type)),
            },
            _ => self.any(visitor),
        };
        let expected = (!is_list).then_some("a list");

        return result.map_err(|error| return Self::locate(&path, expected, error));
    }

    fn deserialize_tuple<V: Visitor<'de>>(
        self,
        _len: usize,
        visitor: V,
    ) -> Result<V::Value, DeError> {
        return self.deserialize_seq(visitor);
    }

    fn deserialize_tuple_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _len: usize,
        visitor: V,
    ) -> Result<V::Value, DeError> {
        return self.deserialize_seq(visitor);
    }

    fn deserialize_map<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DeError> {
        let path = self.path.clone();
        let expected = (!matches!(self.value, Value::Dict(..))).then_some("a table");
        return self
            .any(visitor)
            .map_err(|error| return Self::locate(&path, expected, error));
    }

    fn deserialize_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, DeError> {
        return self.deserialize_map(visitor);
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, DeError> {
        let path = self.path.clone();
        let result = match self.value {
            Value::String(_, text) => {
                let variant: StrDeserializer<'_, DeError> = text.as_str().into_deserializer();
                visitor.visit_enum(variant)
            }
            Value::Dict(_, dict) => visitor.visit_enum(de::value::MapAccessDeserializer::new(
                Entries::new(&self, dict),
            )),
            _ => Err(DeError::of(Failure::Type)),
        };
        return result.map_err(|mut error| {
            // In the table form the variant is a key, which must not be named.
            if matches!(error.failure, Failure::Variant(_)) {
                error.path = None;
            }
            return Self::locate(&path, Some("a variant name"), error);
        });
    }

    serde::forward_to_deserialize_any! {
        bytes byte_buf unit unit_struct identifier ignored_any
    }
}

fn guess(text: &str) -> Kind {
    if matches!(text, "true" | "false") {
        return Kind::Bool;
    }
    if text.parse::<i128>().is_ok() {
        return Kind::Integer;
    }
    if text.parse::<f64>().is_ok() {
        return Kind::Float;
    }
    return Kind::Text;
}
