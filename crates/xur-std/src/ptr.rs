//! `std::ptr`: raw pointer construction and arithmetic.

use xur_runtime::registry::{RawSig, XurType};
use xur_runtime::{BuiltinType, Pointer, Registry, RunResult, RuntimeError, TypeDesc, Value};

pub(crate) fn register(registry: &Registry) {
    registry
        .module("std::ptr")
        .raw_function_sig(
            "null",
            RawSig::new().returns(TypeDesc::PTR).lsp(XurType::PTR),
            |_cx, _args| Ok(Value::ptr(0)),
        )
        .raw_function_sig(
            "from_int",
            RawSig::new()
                .param("addr", TypeDesc::of::<i64>())
                .returns(TypeDesc::PTR)
                .lsp(XurType::PTR),
            |_cx, args| {
                let [Value::Int(addr)] = args else {
                    return Err(RuntimeError::new("`from_int` takes an integer"));
                };
                Ok(Value::ptr(addr.to_u64().ok_or_else(|| {
                    RuntimeError::new(format!("`from_int`: {} does not fit in u64", addr))
                })?))
            },
        );
    registry
        .builtin(BuiltinType::Ptr)
        .raw_method_sig(
            "to_int",
            RawSig::new().returns(TypeDesc::of::<i64>()),
            |_cx, args| {
                let Some(pointer) = this(args) else {
                    return Err(RuntimeError::new("`to_int` takes a pointer"));
                };
                Ok(Value::Int(pointer.address.into()))
            },
        )
        .raw_method_sig(
            "is_null",
            RawSig::new().returns(TypeDesc::of::<bool>()),
            |_cx, args| {
                let Some(pointer) = this(args) else {
                    return Err(RuntimeError::new("`is_null` takes a pointer"));
                };
                Ok(Value::Bool(pointer.address == 0))
            },
        )
        .raw_method_sig(
            "offset",
            RawSig::new()
                .param("n", TypeDesc::of::<i64>())
                .returns(TypeDesc::PTR)
                .lsp(XurType::PTR),
            |_cx, args| {
                let (Some(pointer), [value, Value::Int(n)]) = (this(args), args) else {
                    return Err(RuntimeError::new("`offset` takes an integer"));
                };
                let moved = pointer.address.wrapping_add(n.to_i128() as u64);
                Ok(value.with_pointer(pointer.at(moved)))
            },
        )
        .raw_method_sig(
            "to_hex",
            RawSig::new().returns(TypeDesc::of::<String>()),
            |_cx, args| -> RunResult<Value> {
                let Some(pointer) = this(args) else {
                    return Err(RuntimeError::new("`to_hex` takes a pointer"));
                };
                Ok(Value::str(&format!("0x{:x}", pointer.address)))
            },
        );
}

/// The pointer a method was called on, into whatever memory it is.
fn this(args: &[Value]) -> Option<Pointer> {
    args.first()?.as_pointer()
}
