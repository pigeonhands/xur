//! `std::assert`: test assertions.

use xur_runtime::TypeDesc;
use xur_runtime::registry::RawSig;
use xur_runtime::{Context, Registry, RunResult, RuntimeError, Value};

pub(crate) fn register(registry: &Registry) {
    registry
        .module("std::assert")
        .raw_function_sig(
            "is_eq",
            RawSig::new()
                .param("left", TypeDesc::T)
                .param("right", TypeDesc::T),
            |cx, args| is_eq(cx, args),
        )
        .raw_function_sig(
            "is_ne",
            RawSig::new()
                .param("left", TypeDesc::T)
                .param("right", TypeDesc::T),
            |cx, args| is_ne(cx, args),
        )
        .raw_function_sig(
            "is_true",
            RawSig::new().param("value", TypeDesc::of::<bool>()),
            |_, args| is_true(args),
        )
        .raw_function_sig(
            "is_false",
            RawSig::new().param("value", TypeDesc::of::<bool>()),
            |_, args| is_false(args),
        )
        .raw_function_sig(
            "fail",
            RawSig::new().optional("message", TypeDesc::ANY),
            |cx, args| fail(cx, args),
        );
}

fn coerce_repr(cx: &dyn Context, value: &Value) -> Option<Value> {
    if let Value::Adt(adt) = value
        && adt.fields.is_empty()
    {
        return cx.repr_value(adt.ctor).map(Value::int);
    }
    None
}

fn values_eq(cx: &dyn Context, left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Native(a), Value::Native(b)) => cx.registry().native_eq(a, b),
        _ => left == right,
    }
}

fn repr_eq(cx: &dyn Context, left: &Value, right: &Value) -> bool {
    let lc = coerce_repr(cx, left);
    let rc = coerce_repr(cx, right);
    match (&lc, &rc) {
        // Two repr enums compare structurally — not by a shared discriminant.
        (Some(_), Some(_)) => values_eq(cx, left, right),
        // A repr enum vs a plain int coerces the enum to its value.
        (Some(l), None) => values_eq(cx, l, right),
        (None, Some(r)) => values_eq(cx, left, r),
        (None, None) => values_eq(cx, left, right),
    }
}

fn is_eq(cx: &mut dyn Context, args: &[Value]) -> RunResult<Value> {
    let [left, right] = args else {
        return Err(RuntimeError::new("`is_eq` takes two arguments"));
    };
    if !repr_eq(cx, left, right) {
        return Err(RuntimeError::new(format!(
            "assertion failed: {} != {}",
            cx.display(left),
            cx.display(right),
        )));
    }
    Ok(Value::Unit)
}

fn is_ne(cx: &mut dyn Context, args: &[Value]) -> RunResult<Value> {
    let [left, right] = args else {
        return Err(RuntimeError::new("`is_ne` takes two arguments"));
    };
    if repr_eq(cx, left, right) {
        return Err(RuntimeError::new(format!(
            "assertion failed: values are equal: {}",
            cx.display(left),
        )));
    }
    Ok(Value::Unit)
}

fn is_true(args: &[Value]) -> RunResult<Value> {
    match args {
        [Value::Bool(true)] => Ok(Value::Unit),
        [Value::Bool(false)] => Err(RuntimeError::new("assertion failed: expected true")),
        _ => Err(RuntimeError::new("`is_true` takes a bool")),
    }
}

fn is_false(args: &[Value]) -> RunResult<Value> {
    match args {
        [Value::Bool(false)] => Ok(Value::Unit),
        [Value::Bool(true)] => Err(RuntimeError::new("assertion failed: expected false")),
        _ => Err(RuntimeError::new("`is_false` takes a bool")),
    }
}

fn fail(cx: &mut dyn Context, args: &[Value]) -> RunResult<Value> {
    match args {
        [Value::Str(msg)] => Err(RuntimeError::new(format!("assertion failed: {}", &**msg))),
        [] => Err(RuntimeError::new("assertion failed")),
        [value] => Err(RuntimeError::new(format!(
            "assertion failed: {}",
            cx.display(value)
        ))),
        _ => Err(RuntimeError::new("`fail` takes an optional message")),
    }
}
