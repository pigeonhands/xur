//! `std::reflect`: looking inside values at runtime.
//!
//! Fields and methods can be listed, read and called by name, whatever the
//! value: a Xur struct or enum variant, a record, a tuple, a native object
//! or a built-in value.
//!
//! ```text
//! let p = Point { x: 1, y: 2 };
//! reflect::fields(p)              // ["x", "y"]
//! reflect::get(p, "x")            // 1
//! reflect::set(p, "x", 5)         // Point { x: 5, y: 2 }, a copy
//! reflect::call(p, "norm", [])    // p.norm()
//! ```
//!
//! `methods` lists a type's own methods, not `to_bytes` and `byte_size`,
//! which every struct has (see [`layout`]).
//!
//! [`walk`] is the Rust-only counterpart: given a library's facet shapes it
//! registers each reachable struct and enum as a Xur type in a chosen module
//! (used to expose a runtime's reflected types). It knows about no particular
//! library, so it is a generic registration utility, not reverse engineering.

pub(crate) mod func;
pub(crate) mod layout;
pub mod walk;

use xur_runtime::registry::{RawSig, XurType};
use xur_runtime::{Context, Registry, RunResult, RuntimeError, TypeDesc, Value};

use crate::option;

pub(crate) fn register(registry: &Registry) {
    registry.lazy_module("std::reflect", |module| {
        module
            .raw_function_sig(
                "type_name",
                RawSig::new()
                    .param("value", TypeDesc::ANY)
                    .returns(TypeDesc::of::<String>()),
                |cx, args| {
                    let [value] = args else {
                        return arity("type_name", "value");
                    };
                    Ok(Value::str(&type_name(cx, value)))
                },
            )
            .raw_function_sig(
                "fields",
                RawSig::new()
                    .param("value", TypeDesc::ANY)
                    .returns(TypeDesc::list(TypeDesc::STR))
                    .lsp(XurType::list::<String>()),
                |cx, args| {
                    let [value] = args else {
                        return arity("fields", "value");
                    };
                    Ok(names(fields(cx, value)))
                },
            )
            .raw_function_sig(
                "has_field",
                RawSig::new()
                    .param("value", TypeDesc::ANY)
                    .param("name", TypeDesc::STR)
                    .returns(TypeDesc::of::<bool>()),
                |cx, args| {
                    let [value, Value::Str(name)] = args else {
                        return arity("has_field", "value, name");
                    };
                    Ok(Value::Bool(fields(cx, value).iter().any(|f| f == &**name)))
                },
            )
            .raw_function_sig(
                "get",
                RawSig::new()
                    .param("value", TypeDesc::ANY)
                    .param("name", TypeDesc::STR)
                    .returns(TypeDesc::ANY),
                |cx, args| {
                    let [value, Value::Str(name)] = args else {
                        return arity("get", "value, name");
                    };
                    cx.field(value, name)
                },
            )
            .raw_function_sig(
                "try_get",
                RawSig::new()
                    .param("value", TypeDesc::ANY)
                    .param("name", TypeDesc::STR)
                    .returns(TypeDesc::option(TypeDesc::ANY)),
                |cx, args| {
                    let [value, Value::Str(name)] = args else {
                        return arity("try_get", "value, name");
                    };
                    let found = match fields(cx, value).iter().any(|f| f == &**name) {
                        true => Some(cx.field(value, name)?),
                        false => None,
                    };
                    Ok(option(cx, found))
                },
            )
            .raw_function_sig(
                "set",
                RawSig::new()
                    .param("value", TypeDesc::T)
                    .param("name", TypeDesc::STR)
                    .param("new_value", TypeDesc::ANY)
                    .returns(TypeDesc::T),
                |cx, args| {
                    let [value, Value::Str(name), new] = args else {
                        return arity("set", "value, name, new_value");
                    };
                    cx.set_field(value, name, new.clone())
                },
            )
            .raw_function_sig(
                "variant",
                RawSig::new()
                    .param("value", TypeDesc::ANY)
                    .returns(TypeDesc::option(TypeDesc::STR)),
                |cx, args| {
                    let [value] = args else {
                        return arity("variant", "value");
                    };
                    Ok(option(cx, variant(cx, value).map(|name| Value::str(&name))))
                },
            )
            .raw_function_sig(
                "methods",
                RawSig::new()
                    .param("value", TypeDesc::ANY)
                    .returns(TypeDesc::list(TypeDesc::STR))
                    .lsp(XurType::list::<String>()),
                |cx, args| {
                    let [value] = args else {
                        return arity("methods", "value");
                    };
                    Ok(names(cx.methods(value)))
                },
            )
            .raw_function_sig(
                "has_method",
                RawSig::new()
                    .param("value", TypeDesc::ANY)
                    .param("name", TypeDesc::STR)
                    .returns(TypeDesc::of::<bool>()),
                |cx, args| {
                    let [value, Value::Str(name)] = args else {
                        return arity("has_method", "value, name");
                    };
                    Ok(Value::Bool(cx.methods(value).iter().any(|m| m == &**name)))
                },
            )
            .raw_function_sig(
                "call",
                RawSig::new()
                    .param("value", TypeDesc::ANY)
                    .param("name", TypeDesc::STR)
                    .param("args", TypeDesc::list(TypeDesc::ANY))
                    .returns(TypeDesc::ANY),
                |cx, args| {
                    let [receiver, Value::Str(name), Value::List(call_args)] = args else {
                        return arity("call", "value, name, [args]");
                    };
                    let call_args = xur_runtime::lock(call_args).clone();
                    cx.call_method(receiver.clone(), name, &call_args)
                },
            );
        func::register(module);
        layout::register(module);
    });
}

/// The type of `value` by name: `Point`, `Shape::Circle`, `list`.
fn type_name(cx: &dyn Context, value: &Value) -> String {
    match value {
        Value::Adt(adt) => match cx.adt_info(adt.ctor) {
            Some(info) => info.name,
            None => cx.describe_type(value).trim_matches('`').to_owned(),
        },
        other => cx.describe_type(other).trim_matches('`').to_owned(),
    }
}

/// The variant of an enum value: `Circle` for `Shape::Circle(1.0)`.
fn variant(cx: &dyn Context, value: &Value) -> Option<String> {
    match value {
        Value::Record(record) => record.variant.map(|variant| variant.to_string()),
        Value::NativeEnum(ne) => Some(ne.variant.to_string()),
        Value::Adt(adt) => {
            let info = cx.adt_info(adt.ctor).filter(|info| info.is_variant)?;
            let (_, variant) = info.name.rsplit_once("::")?;
            Some(variant.to_owned())
        }
        _ => None,
    }
}

/// The names of the fields of `value`; numbers for tuples and tuple
/// structs.
fn fields(cx: &dyn Context, value: &Value) -> Vec<String> {
    match value {
        Value::Adt(adt) => cx
            .adt_info(adt.ctor)
            .map(|info| info.field_names())
            .unwrap_or_default(),
        Value::Record(record) => record
            .fields
            .iter()
            .map(|(name, _)| name.to_string())
            .collect(),
        Value::Tuple(items) => (0..items.len()).map(|i| i.to_string()).collect(),
        Value::Native(object) => cx.registry().type_fields(object.ty),
        Value::NativeEnum(ne) => ne.fields.iter().map(|(name, _)| name.to_string()).collect(),
        _ => Vec::new(),
    }
}

fn names(names: Vec<String>) -> Value {
    Value::list(names.iter().map(|name| Value::str(name)).collect())
}

fn arity(name: &str, params: &str) -> RunResult<Value> {
    Err(RuntimeError::new(format!(
        "`reflect::{name}` takes ({params})"
    )))
}
