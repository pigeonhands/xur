//! Map keys.

use std::hash::{Hash, Hasher};

use super::Value;
use crate::RuntimeError;

/// A value used as a map key: a str, int, bool, `()` or a unit enum variant.
/// The only way to make one is [`MapKey::new`], which refuses anything else,
/// so every key in a map can be hashed and compared.
#[derive(Debug, Clone)]
pub struct MapKey(Value);

impl MapKey {
    /// `value` as a key, or an error for a value that can't be one (a float,
    /// list, map, ...). An empty tuple is `()`, however it was built.
    pub fn new(value: Value) -> Result<Self, RuntimeError> {
        match value {
            Value::Tuple(items) if items.is_empty() => Ok(Self(Value::Unit)),
            Value::Unit | Value::Bool(_) | Value::Int(_) | Value::Str(_) => Ok(Self(value)),
            Value::Adt(ref adt) if adt.fields.is_empty() => Ok(Self(value)),
            Value::Float(_)
            | Value::Tuple(_)
            | Value::List(_)
            | Value::Map(_)
            | Value::Bytes(_)
            | Value::Ptr(_)
            | Value::ForeignPtr(_)
            | Value::Adt(_)
            | Value::Native(_)
            | Value::NativeEnum(_)
            | Value::Record(_)
            | Value::Fn(_)
            | Value::Ctor(_)
            | Value::NativeFn(_)
            | Value::Closure(_)
            | Value::Iterator(_)
            | Value::Module(_)
            | Value::Range(_)
            | Value::Type(_) => Err(crate::convert::type_error(format!(
                "a {} can't be a map key (use a str, int, bool or unit enum variant)",
                value.kind()
            ))),
        }
    }

    /// The key as a value.
    pub fn value(&self) -> &Value {
        &self.0
    }

    /// The key as a value, consuming it.
    pub fn into_value(self) -> Value {
        self.0
    }
}

impl PartialEq for MapKey {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

impl Eq for MapKey {}

impl Hash for MapKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        std::mem::discriminant(&self.0).hash(state);
        match &self.0 {
            Value::Unit => {}
            Value::Bool(b) => b.hash(state),
            Value::Int(i) => i.hash(state),
            Value::Str(s) => s.hash(state),
            Value::Adt(adt) => adt.ctor.hash(state),
            // `MapKey::new` lets none of these through.
            Value::Float(_)
            | Value::Tuple(_)
            | Value::List(_)
            | Value::Map(_)
            | Value::Bytes(_)
            | Value::Ptr(_)
            | Value::ForeignPtr(_)
            | Value::Native(_)
            | Value::NativeEnum(_)
            | Value::Record(_)
            | Value::Fn(_)
            | Value::Ctor(_)
            | Value::NativeFn(_)
            | Value::Closure(_)
            | Value::Iterator(_)
            | Value::Module(_)
            | Value::Range(_)
            | Value::Type(_) => unreachable!("a {} is never a map key", self.0.kind()),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    #[test]
    fn an_empty_tuple_is_the_unit_key() {
        let empty = Value::Tuple(Arc::from(Vec::new()));
        let key = MapKey::new(empty).expect("`()` can be a key");
        assert!(matches!(key.value(), Value::Unit));
        let map = Value::map(vec![(Value::Unit, Value::int(1))]).unwrap();
        let Value::Map(entries) = &map else {
            unreachable!()
        };
        assert_eq!(
            entries.get(&key).map(|v| v.value().clone()),
            Some(Value::int(1))
        );
        assert!(matches!(key.into_value(), Value::Unit));
    }

    #[test]
    fn a_tuple_with_items_is_not_a_key() {
        assert!(MapKey::new(Value::tuple(vec![Value::int(1)])).is_err());
    }
}
