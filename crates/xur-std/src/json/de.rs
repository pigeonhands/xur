//! Deserialising into xur values: a JSON (or any format) document becomes a
//! `Value` tree without knowing the target type.

use std::collections::HashMap;
use std::fmt;

use serde::de::{self, DeserializeSeed, MapAccess, SeqAccess, Visitor};

use xur_runtime::{Record, Value};
use xur_span::Symbol;

/// An object with up to this many keys is checked for a repeated key by
/// looking through them.
const LINEAR_KEYS: usize = 16;

/// Reads any value.
#[derive(Clone, Copy)]
pub(super) struct AnyValue<'a> {
    /// What a null becomes: `None`, which takes a program to make.
    pub(super) null: &'a Value,
}

impl<'de> DeserializeSeed<'de> for AnyValue<'_> {
    type Value = Value;

    fn deserialize<D: de::Deserializer<'de>>(self, deserializer: D) -> Result<Value, D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for AnyValue<'_> {
    type Value = Value;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any JSON value")
    }

    fn visit_bool<E: de::Error>(self, v: bool) -> Result<Value, E> {
        Ok(Value::Bool(v))
    }

    fn visit_i64<E: de::Error>(self, v: i64) -> Result<Value, E> {
        Ok(Value::int(v))
    }

    fn visit_u64<E: de::Error>(self, v: u64) -> Result<Value, E> {
        match i64::try_from(v) {
            Ok(i) => Ok(Value::int(i)),
            Err(_) => Ok(Value::float(v as f64)),
        }
    }

    fn visit_f64<E: de::Error>(self, v: f64) -> Result<Value, E> {
        Ok(Value::float(v))
    }

    fn visit_str<E: de::Error>(self, v: &str) -> Result<Value, E> {
        Ok(Value::str(v))
    }

    fn visit_string<E: de::Error>(self, v: String) -> Result<Value, E> {
        Ok(Value::str(&v))
    }

    fn visit_none<E: de::Error>(self) -> Result<Value, E> {
        Ok(self.null.clone())
    }

    fn visit_unit<E: de::Error>(self) -> Result<Value, E> {
        Ok(self.null.clone())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        let mut items = Vec::with_capacity(seq.size_hint().unwrap_or(0));
        while let Some(v) = seq.next_element_seed(self)? {
            items.push(v);
        }
        Ok(Value::list(items))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        let mut fields: Vec<(Symbol, Value)> = Vec::with_capacity(map.size_hint().unwrap_or(0));
        // Where each key is in `fields`, once there are enough that looking
        // through them for a repeated key would cost more than a map.
        let mut positions: Option<HashMap<Symbol, usize>> = None;
        while let Some(key) = map.next_key_seed(Key)? {
            let value = map.next_value_seed(self)?;
            let seen = match &positions {
                Some(positions) => positions.get(&key).copied(),
                None => fields.iter().position(|(name, _)| *name == key),
            };
            // A repeated key keeps its place and takes the later value.
            match seen {
                Some(at) => fields[at].1 = value,
                None => {
                    if let Some(positions) = &mut positions {
                        positions.insert(key, fields.len());
                    }
                    fields.push((key, value));
                    if positions.is_none() && fields.len() > LINEAR_KEYS {
                        positions = Some(
                            fields
                                .iter()
                                .enumerate()
                                .map(|(at, (name, _))| (*name, at))
                                .collect(),
                        );
                    }
                }
            }
        }
        Ok(Value::record(Record::new(fields)))
    }
}

/// Reads an object's key.
struct Key;

impl<'de> DeserializeSeed<'de> for Key {
    type Value = Symbol;

    fn deserialize<D: de::Deserializer<'de>>(self, deserializer: D) -> Result<Symbol, D::Error> {
        deserializer.deserialize_str(self)
    }
}

impl Visitor<'_> for Key {
    type Value = Symbol;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a string key")
    }

    fn visit_str<E: de::Error>(self, key: &str) -> Result<Symbol, E> {
        Ok(Symbol::intern(key))
    }
}
