//! `serde::Deserialize` for xur values: a JSON (or any format) document
//! becomes a `Value` tree without knowing the target type.

use std::collections::HashMap;
use std::fmt;

use serde::de::{self, DeserializeSeed, MapAccess, SeqAccess, Visitor};

use xur_runtime::{Record, Value};
use xur_span::Symbol;

use super::JsonValue;

impl<'de> de::Deserialize<'de> for JsonValue {
    fn deserialize<D: de::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(JsonVisitor)
    }
}

/// An object with up to this many keys is checked for a repeated key by
/// looking through them.
const LINEAR_KEYS: usize = 16;

struct JsonVisitor;

impl<'de> Visitor<'de> for JsonVisitor {
    type Value = JsonValue;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any JSON value")
    }

    fn visit_bool<E: de::Error>(self, v: bool) -> Result<JsonValue, E> {
        Ok(JsonValue(Value::Bool(v)))
    }

    fn visit_i64<E: de::Error>(self, v: i64) -> Result<JsonValue, E> {
        Ok(JsonValue(Value::int(v)))
    }

    fn visit_u64<E: de::Error>(self, v: u64) -> Result<JsonValue, E> {
        match i64::try_from(v) {
            Ok(i) => Ok(JsonValue(Value::int(i))),
            Err(_) => Ok(JsonValue(Value::float(v as f64))),
        }
    }

    fn visit_f64<E: de::Error>(self, v: f64) -> Result<JsonValue, E> {
        Ok(JsonValue(Value::float(v)))
    }

    fn visit_str<E: de::Error>(self, v: &str) -> Result<JsonValue, E> {
        Ok(JsonValue(Value::str(v)))
    }

    fn visit_string<E: de::Error>(self, v: String) -> Result<JsonValue, E> {
        Ok(JsonValue(Value::str(&v)))
    }

    fn visit_none<E: de::Error>(self) -> Result<JsonValue, E> {
        Ok(JsonValue::null())
    }

    fn visit_unit<E: de::Error>(self) -> Result<JsonValue, E> {
        Ok(JsonValue::null())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<JsonValue, A::Error> {
        let mut items = Vec::with_capacity(seq.size_hint().unwrap_or(0));
        while let Some(JsonValue(v)) = seq.next_element()? {
            items.push(v);
        }
        Ok(JsonValue(Value::list(items)))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<JsonValue, A::Error> {
        let mut fields: Vec<(Symbol, Value)> = Vec::with_capacity(map.size_hint().unwrap_or(0));
        // Where each key is in `fields`, once there are enough that looking
        // through them for a repeated key would cost more than a map.
        let mut positions: Option<HashMap<Symbol, usize>> = None;
        while let Some((key, JsonValue(value))) = map.next_entry::<String, JsonValue>()? {
            let key = Symbol::intern(&key);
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
        Ok(JsonValue(Value::record(Record::new(fields))))
    }
}

/// Allows `JsonValue` to be used as a map value / sequence element
/// without an extra wrapper.
impl<'de> DeserializeSeed<'de> for JsonVisitor {
    type Value = JsonValue;

    fn deserialize<D: de::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        de::Deserialize::deserialize(deserializer)
    }
}
