//! Wrapper types for the typed function API that extract from Value
//! without copying.

use std::sync::{Arc, Mutex};

use crate::convert::{ConvertCx, type_error};
use crate::{ForeignPtr, RunResult, Value};

use super::{FromValue, IntoXurValue, TypeDesc};

/// A shared mutable list, extracted from `Value::List` without copying.
#[derive(Debug)]
pub struct XurList(pub Arc<Mutex<crate::ListData>>);

impl FromValue for XurList {
    fn type_desc() -> TypeDesc {
        TypeDesc::Name("list")
    }
    fn from_value(_cx: &dyn ConvertCx, value: &Value) -> RunResult<Self> {
        match value {
            Value::List(arc) => Ok(XurList(Arc::clone(arc))),
            _ => Err(type_error("expected a list")),
        }
    }
}

impl IntoXurValue for XurList {
    fn type_desc() -> TypeDesc {
        TypeDesc::Name("list")
    }
    fn into_xur_value(self, _cx: &dyn ConvertCx) -> RunResult<Value> {
        Ok(Value::list_shared(self.0))
    }
}

/// A string extracted from `Value::Str` without copying.
#[derive(Debug)]
pub struct XurStr(pub Arc<str>);

impl std::ops::Deref for XurStr {
    type Target = str;
    fn deref(&self) -> &str {
        &self.0
    }
}

impl FromValue for XurStr {
    fn type_desc() -> TypeDesc {
        TypeDesc::Name("str")
    }
    fn from_value(_cx: &dyn ConvertCx, value: &Value) -> RunResult<Self> {
        match value {
            Value::Str(arc) => Ok(XurStr(Arc::clone(arc))),
            _ => Err(type_error("expected a string")),
        }
    }
}

impl IntoXurValue for XurStr {
    fn type_desc() -> TypeDesc {
        TypeDesc::Name("str")
    }
    fn into_xur_value(self, _cx: &dyn ConvertCx) -> RunResult<Value> {
        Ok(Value::str_shared(self.0))
    }
}

/// A shared mutable byte buffer, extracted from `Value::Bytes` without copying.
#[derive(Debug)]
pub struct XurBytes(pub Arc<Mutex<Vec<u8>>>);

impl FromValue for XurBytes {
    fn type_desc() -> TypeDesc {
        TypeDesc::Name("bytes")
    }
    fn from_value(_cx: &dyn ConvertCx, value: &Value) -> RunResult<Self> {
        match value {
            Value::Bytes(arc) => Ok(XurBytes(Arc::clone(arc))),
            _ => Err(type_error("expected bytes")),
        }
    }
}

impl IntoXurValue for XurBytes {
    fn type_desc() -> TypeDesc {
        TypeDesc::Name("bytes")
    }
    fn into_xur_value(self, _cx: &dyn ConvertCx) -> RunResult<Value> {
        Ok(Value::bytes_shared(self.0))
    }
}

/// A raw pointer address, extracted from `Value::Ptr`.
///
/// `Value::Ptr` holds a pointer with no `Facet` type, so it can't be a typed
/// arg via the blanket impl; this wrapper lets `.function`/`.method` take a
/// pointer directly (e.g. `|p: XurPtr|`) instead of hand-matching in a
/// `raw_function`.
#[derive(Debug, Clone, Copy)]
pub struct XurPtr(pub u64);

impl FromValue for XurPtr {
    fn type_desc() -> TypeDesc {
        TypeDesc::Name("ptr")
    }
    fn from_value(_cx: &dyn ConvertCx, value: &Value) -> RunResult<Self> {
        match value {
            Value::Ptr(pointer) => Ok(XurPtr(pointer.address)),
            Value::ForeignPtr(_) => Err(ForeignPtr::not_here()),
            _ => Err(type_error("expected a pointer")),
        }
    }
}

impl IntoXurValue for XurPtr {
    fn type_desc() -> TypeDesc {
        TypeDesc::Name("ptr")
    }
    fn into_xur_value(self, _cx: &dyn ConvertCx) -> RunResult<Value> {
        Ok(Value::ptr(self.0))
    }
}

impl IntoXurValue for ForeignPtr {
    fn type_desc() -> TypeDesc {
        TypeDesc::PTR
    }
    fn into_xur_value(self, _cx: &dyn ConvertCx) -> RunResult<Value> {
        Ok(Value::ForeignPtr(self.into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lock;

    #[test]
    fn xur_list_shares_the_arc() {
        let list = Value::list(vec![Value::int(1), Value::int(2)]);
        let Value::List(arc) = &list else { panic!() };
        let orig = Arc::clone(arc);

        let XurList(inner) = XurList(Arc::clone(arc));
        lock(&inner).push(Value::int(3));

        assert_eq!(lock(&orig).len(), 3);
    }

    #[test]
    fn xur_bytes_shares_the_arc() {
        let bytes = Value::Bytes(Arc::new(Mutex::new(vec![1, 2])));
        let Value::Bytes(arc) = &bytes else { panic!() };
        let orig = Arc::clone(arc);

        let XurBytes(inner) = XurBytes(Arc::clone(arc));
        lock(&inner).push(3);

        assert_eq!(lock(&orig).len(), 3);
    }
}
