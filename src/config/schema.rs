// What keys the target type has. The serialized default shows what is present, and a
// trial deserialization with placeholder values shows the fields of types the default
// leaves empty, such as an `Option` of a struct.

use std::collections::BTreeSet;
use std::fmt;

use figment::value::{Dict, Num, Value};
use serde::de::value::{Error as ProbeError, StrDeserializer};
use serde::de::{
    self, DeserializeOwned, DeserializeSeed, Deserializer, Expected, IntoDeserializer, MapAccess,
    SeqAccess, Visitor,
};

use super::path::{self, KeyPath, Segment};

#[derive(Debug, Clone, Default)]
pub(super) enum Node {
    // Nothing is known.
    #[default]
    Open,
    Leaf(Kind),
    Table(Vec<(String, Node)>),
    Map(Box<Node>),
    List(Box<Node>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Bool,
    Integer,
    Float,
    Text,
}

impl Node {
    pub(super) const fn kind(&self) -> Option<Kind> {
        return match self {
            Self::Leaf(kind) => Some(*kind),
            _ => None,
        };
    }

    pub(super) fn child(&self, segment: &Segment) -> Option<&Self> {
        return match (self, segment) {
            (Self::Table(fields), Segment::Key(key)) => fields
                .iter()
                .find(|(name, _)| return name == key)
                .map(|(_, node)| return node),
            (Self::Map(node), Segment::Key(_)) | (Self::List(node), Segment::Index(_)) => {
                Some(node)
            }
            _ => None,
        };
    }

    pub(super) fn at(&self, path: &[Segment]) -> Option<&Self> {
        return path
            .iter()
            .try_fold(self, |node, segment| return node.child(segment));
    }

    // Every key that holds a value, with `*` for map entries and list elements.
    pub(super) fn keys(&self, prefix: &str, out: &mut Vec<String>) {
        let join = |name: &str| {
            if prefix.is_empty() {
                return name.to_owned();
            }
            return format!("{prefix}.{name}");
        };
        match self {
            Self::Table(fields) if !fields.is_empty() => {
                for (name, node) in fields {
                    node.keys(&join(name), out);
                }
            }
            Self::Map(node) | Self::List(node) if matches!(**node, Self::Table(_)) => {
                out.push(prefix.to_owned());
                node.keys(&join("*"), out);
            }
            _ if !prefix.is_empty() => out.push(prefix.to_owned()),
            _ => {}
        }
    }

    // Adds what `value`, part of the serialized default, shows.
    fn learn(&mut self, value: &Value) {
        match value {
            // An empty table may be a map that takes any key.
            Value::Dict(_, dict) if dict.is_empty() => {}
            Value::Dict(_, dict) => match self {
                Self::Map(node) => {
                    for value in dict.values() {
                        node.learn(value);
                    }
                }
                Self::Table(fields) => {
                    for (key, value) in dict {
                        let found = fields.iter().position(|(name, _)| return name == key);
                        let index = found.unwrap_or_else(|| {
                            fields.push((key.clone(), Self::Open));
                            return fields.len() - 1;
                        });
                        if let Some((_, node)) = fields.get_mut(index) {
                            node.learn(value);
                        }
                    }
                }
                _ => {
                    *self = Self::Table(Vec::new());
                    self.learn(value);
                }
            },
            Value::Array(_, list) => {
                if !matches!(self, Self::List(_)) {
                    *self = Self::List(Box::default());
                }
                if let Self::List(node) = self {
                    for value in list {
                        node.learn(value);
                    }
                }
            }
            Value::Bool(..) => *self = Self::Leaf(Kind::Bool),
            Value::Num(_, Num::F32(_) | Num::F64(_)) => *self = Self::Leaf(Kind::Float),
            Value::Num(..) => *self = Self::Leaf(Kind::Integer),
            Value::String(..) | Value::Char(..) => {
                // An enum's unit variant is text too; the probe leaves it open.
                *self = Self::Leaf(Kind::Text);
            }
            Value::Empty(..) => {}
        }
    }
}

pub(super) fn build<T: DeserializeOwned>(defaults: &Value) -> Node {
    let mut skipped = BTreeSet::new();
    loop {
        let mut root = Node::Open;
        let mut failed = None;
        let probe = Probe {
            node: &mut root,
            defaults: Some(defaults),
            path: Vec::new(),
            skipped: &skipped,
            failed: &mut failed,
            structs: &mut Vec::new(),
        };
        // Only what the visit records matters. A type that rejects a placeholder is
        // left out and the probe starts again, so that the fields after it are seen.
        let complete = T::deserialize(probe).is_ok();
        let retry = !complete && failed.is_some_and(|path| return skipped.insert(path));

        if !retry {
            if !matches!(root, Node::Table(_)) {
                root = Node::Table(Vec::new());
            }
            root.learn(defaults);
            return root;
        }
    }
}

struct Probe<'probe> {
    node: &'probe mut Node,
    // The serialized default at this place, when it has one.
    defaults: Option<&'probe Value>,
    path: KeyPath,
    skipped: &'probe BTreeSet<KeyPath>,
    // The deepest value that failed.
    failed: &'probe mut Option<KeyPath>,
    // The structs being visited, to stop at recursive types.
    structs: &'probe mut Vec<&'static str>,
}

struct Fields<'probe> {
    fields: Vec<&'probe str>,
    defaults: Option<&'probe Dict>,
    next: usize,
    table: &'probe mut Vec<(String, Node)>,
    path: KeyPath,
    skipped: &'probe BTreeSet<KeyPath>,
    failed: &'probe mut Option<KeyPath>,
    structs: &'probe mut Vec<&'static str>,
}

impl<'de> MapAccess<'de> for Fields<'_> {
    type Error = ProbeError;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, ProbeError> {
        while let Some(&field) = self.fields.get(self.next) {
            self.next += 1;
            self.table.push((field.to_owned(), Node::Open));
            if !self.skipped.contains(&path::key(&self.path, field)) {
                let key: StrDeserializer<'_, ProbeError> = field.into_deserializer();
                return seed.deserialize(key).map(Some);
            }
        }
        return Ok(None);
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(
        &mut self,
        seed: V,
    ) -> Result<V::Value, ProbeError> {
        let Some((name, node)) = self.table.last_mut() else {
            return Err(de::Error::custom("no field"));
        };
        let path = path::key(&self.path, name);
        let result = seed.deserialize(Probe {
            defaults: self
                .defaults
                .and_then(|dict| return dict.get(name.as_str())),
            node,
            path: path.clone(),
            skipped: self.skipped,
            failed: self.failed,
            structs: self.structs,
        });
        if result.is_err() {
            self.failed.get_or_insert(path);
        }

        return result;
    }
}

// One placeholder entry of a map or list.
struct One<'probe> {
    probe: Option<Probe<'probe>>,
}

impl<'de> SeqAccess<'de> for One<'_> {
    type Error = ProbeError;

    fn next_element_seed<S: DeserializeSeed<'de>>(
        &mut self,
        seed: S,
    ) -> Result<Option<S::Value>, ProbeError> {
        return self
            .probe
            .take()
            .map(|probe| return seed.deserialize(probe))
            .transpose();
    }
}

impl<'de> MapAccess<'de> for One<'_> {
    type Error = ProbeError;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, ProbeError> {
        if self.probe.is_none() {
            return Ok(None);
        }
        let key: StrDeserializer<'_, ProbeError> = "*".into_deserializer();
        return seed.deserialize(key).map(Some);
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(
        &mut self,
        seed: V,
    ) -> Result<V::Value, ProbeError> {
        let Some(probe) = self.probe.take() else {
            return Err(de::Error::custom("no entry"));
        };
        return seed.deserialize(probe);
    }
}

struct Description<'visitor>(&'visitor dyn Expected);

impl fmt::Display for Description<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        return Expected::fmt(self.0, f);
    }
}

impl Probe<'_> {
    fn entry<'short>(&'short mut self, node: &'short mut Node, segment: Segment) -> One<'short> {
        return One {
            probe: Some(Probe {
                defaults: None,
                node,
                path: path::child(&self.path, segment),
                skipped: self.skipped,
                failed: self.failed,
                structs: self.structs,
            }),
        };
    }
}

impl<'probe> Fields<'probe> {
    fn new(
        probe: Probe<'probe>,
        fields: Vec<&'probe str>,
        table: &'probe mut Vec<(String, Node)>,
    ) -> Self {
        let defaults = match probe.defaults {
            Some(Value::Dict(_, dict)) => Some(dict),
            _ => None,
        };
        return Self {
            fields,
            defaults,
            next: 0,
            table,
            path: probe.path,
            skipped: probe.skipped,
            failed: probe.failed,
            structs: probe.structs,
        };
    }
}

macro_rules! leaf {
    ($($method:ident => $kind:ident, $visit:ident($value:expr);)*) => {
        $(
            fn $method<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, ProbeError> {
                *self.node = Node::Leaf(Kind::$kind);
                return visitor.$visit($value);
            }
        )*
    };
}

impl<'de> Deserializer<'de> for Probe<'_> {
    type Error = ProbeError;

    leaf! {
        deserialize_bool => Bool, visit_bool(false);
        deserialize_i8 => Integer, visit_i8(1);
        deserialize_i16 => Integer, visit_i16(1);
        deserialize_i32 => Integer, visit_i32(1);
        deserialize_i64 => Integer, visit_i64(1);
        deserialize_i128 => Integer, visit_i128(1);
        deserialize_u8 => Integer, visit_u8(1);
        deserialize_u16 => Integer, visit_u16(1);
        deserialize_u32 => Integer, visit_u32(1);
        deserialize_u64 => Integer, visit_u64(1);
        deserialize_u128 => Integer, visit_u128(1);
        deserialize_f32 => Float, visit_f32(1.0);
        deserialize_f64 => Float, visit_f64(1.0);
        deserialize_char => Text, visit_char('a');
    }

    // The default's own text satisfies a type that parses it.
    fn deserialize_str<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, ProbeError> {
        *self.node = Node::Leaf(Kind::Text);
        return match self.defaults {
            Some(Value::String(_, text)) => visitor.visit_str(text),
            _ => visitor.visit_str(""),
        };
    }

    fn deserialize_string<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, ProbeError> {
        return self.deserialize_str(visitor);
    }

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, ProbeError> {
        return visitor.visit_unit();
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, ProbeError> {
        return visitor.visit_some(self);
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, ProbeError> {
        return visitor.visit_newtype_struct(self);
    }

    fn deserialize_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, ProbeError> {
        if self.structs.contains(&name) {
            *self.node = Node::Table(Vec::new());
            return visitor.visit_map(Fields::new(self, Vec::new(), &mut Vec::new()));
        }
        self.structs.push(name);

        let mut table = Vec::new();
        let Probe {
            node,
            defaults,
            path,
            skipped,
            failed,
            structs,
        } = self;
        let probe = Probe {
            node: &mut Node::Open,
            defaults,
            path,
            skipped,
            failed,
            structs: &mut *structs,
        };
        let result = visitor.visit_map(Fields::new(probe, fields.to_vec(), &mut table));
        structs.pop();
        *node = Node::Table(table);

        return result;
    }

    fn deserialize_map<V: Visitor<'de>>(mut self, visitor: V) -> Result<V::Value, ProbeError> {
        // A struct with a flattened field asks for a map, but describes itself as a struct.
        // Its field names are not listed, so the default's keys stand in for them.
        if Description(&visitor).to_string().starts_with("struct ") {
            let fields = match self.defaults {
                Some(Value::Dict(_, dict)) => dict.keys().map(String::as_str).collect(),
                _ => Vec::new(),
            };
            let mut table = Vec::new();
            let node = self.node;
            let mut unused = Node::Open;
            let probe = Probe {
                node: &mut unused,
                defaults: self.defaults,
                path: self.path,
                skipped: self.skipped,
                failed: self.failed,
                structs: self.structs,
            };
            let result = visitor.visit_map(Fields::new(probe, fields, &mut table));
            *node = Node::Table(table);

            return result;
        }

        let mut node = Node::Open;
        let result = visitor.visit_map(self.entry(&mut node, Segment::Key("*".to_owned())));
        *self.node = Node::Map(Box::new(node));

        return result;
    }

    fn deserialize_seq<V: Visitor<'de>>(mut self, visitor: V) -> Result<V::Value, ProbeError> {
        let mut node = Node::Open;
        let result = visitor.visit_seq(self.entry(&mut node, Segment::Index(0)));
        *self.node = Node::List(Box::new(node));
        return result;
    }

    fn deserialize_tuple<V: Visitor<'de>>(
        self,
        _len: usize,
        visitor: V,
    ) -> Result<V::Value, ProbeError> {
        return self.deserialize_seq(visitor);
    }

    fn deserialize_tuple_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _len: usize,
        visitor: V,
    ) -> Result<V::Value, ProbeError> {
        return self.deserialize_seq(visitor);
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        _name: &'static str,
        variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, ProbeError> {
        let first: StrDeserializer<'_, ProbeError> = variants
            .first()
            .copied()
            .unwrap_or_default()
            .into_deserializer();
        return visitor.visit_enum(first);
    }

    serde::forward_to_deserialize_any! {
        bytes byte_buf unit unit_struct identifier ignored_any
    }
}
