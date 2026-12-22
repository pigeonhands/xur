//! Map keys.

use std::hash::{Hash, Hasher};

use super::Value;
use crate::RuntimeError;

/// A value used as a map key: a str, int, bool, `()` or a unit enum variant.
/// Build one with [`MapKey::new`], which refuses anything else.
#[derive(Debug, Clone)]
pub struct MapKey(pub Value);

impl MapKey {
    /// `value` as a key, or an error for a value that can't be one (a float,
    /// list, map, ...).
    pub fn new(value: Value) -> Result<Self, RuntimeError> {
        if Self::hashable(&value) {
            Ok(Self(value))
        } else {
            Err(RuntimeError::new(format!(
                "a {} can't be a map key (use a str, int, bool or unit enum variant)",
                value.kind()
            )))
        }
    }

    fn hashable(value: &Value) -> bool {
        match value {
            Value::Unit | Value::Bool(_) | Value::Int(_) | Value::Str(_) => true,
            Value::Adt(adt) => adt.fields.is_empty(),
            _ => false,
        }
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
            Value::Adt(adt) if adt.fields.is_empty() => adt.ctor.hash(state),
            // MapKey::new refuses these; equal values still hash alike.
            _ => {}
        }
    }
}
