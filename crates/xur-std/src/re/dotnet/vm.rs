//! `std::re::dotnet::vm`: statically evaluate .NET IL with
//! [hao-vm](https://docs.rs/hao-vm) — a sandboxed interpreter with no runtime,
//! for cracking obfuscator string/constant decoders.
//!
//! ```text
//! let m = std::re::dotnet::open("Protected.dll")?;
//! let decode = m.find_method("Decoder", "Get")?;
//! let v = vm::run_method(decode, [vm::i32(1337)]);   // Option<Value>
//! match v { Some(v) => io::println("{}", v.as_str()), None => {} }
//! ```
//!
//! `hao_vm::Value` is interpreter-local (`Rc`-based, single-threaded), so the
//! binding never holds one across the VM boundary: a result is projected into an
//! owned, thread-safe [`VmValue`], and arguments are `VmValue`s (build them with
//! `vm::i32`/`vm::str`/… ) lifted back into a `hao_vm::Value` inside the call.
//! Array results are reported by `kind` only. An object argument is built the
//! same way: `vm::object(ty).field(name, value)` records a thread-safe spec, and
//! the real `hao_vm` object is materialized (via `ObjectBuilder`) inside the call
//! that consumes it.

use facet::Facet;
use hao_vm::{ObjectBuilder, Value};
use xur_runtime::registry::ModuleBuilder;
use xur_runtime::{Registry, XurStr};

/// A thread-safe object spec: a type and its set fields. `hao_vm::Value::Object`
/// is `Rc`-based, so the binding never holds one across the VM boundary — it
/// carries this spec and builds the real object inside the interpreter call.
#[derive(Clone)]
struct ObjSpec {
    ty: super::DotnetTypeDef,
    fields: Vec<(String, VmVal)>,
}

/// An owned, thread-safe projection of a `hao_vm::Value`. Known scalars and
/// strings carry their value; an `Object` carries a spec to build; everything
/// else (arrays, streams) is kept only as its [`kind`](VmValue).
#[derive(Clone)]
enum VmVal {
    Unknown,
    Null,
    I32(i32),
    I64(i64),
    F64(f64),
    Str(String),
    Object(ObjSpec),
    /// A value the binding doesn't marshal (array/stream/…), by kind.
    Other(&'static str),
}

/// A statically-evaluated IL value: a known scalar/string, `null`/`unknown`, or
/// a non-scalar reported by [`kind`](VmValue).
#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct VmValue(VmVal);

impl std::fmt::Display for VmValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.0 {
            VmVal::Unknown => f.write_str("<unknown>"),
            VmVal::Null => f.write_str("null"),
            VmVal::I32(v) => write!(f, "{v}"),
            VmVal::I64(v) => write!(f, "{v}"),
            VmVal::F64(v) => write!(f, "{v}"),
            VmVal::Str(s) => write!(f, "{s:?}"),
            VmVal::Object(_) => f.write_str("<object>"),
            VmVal::Other(k) => write!(f, "<{k}>"),
        }
    }
}

fn kind_of(v: &Value) -> &'static str {
    match v {
        Value::Unknown => "unknown",
        Value::Null => "null",
        Value::I32(_) => "i32",
        Value::I64(_) => "i64",
        Value::F64(_) => "f64",
        Value::Str(_) => "str",
        Value::Array(_) => "array",
        Value::Encoding(_) => "encoding",
        Value::ElemRef(_, _) => "elem_ref",
        Value::LocalRef(_) => "local_ref",
        Value::Native(_) => "native",
        Value::Object(_) => "object",
        Value::FieldRef(_, _) => "field_ref",
    }
}

/// Builds a real object from a spec, or `None` if a named field isn't on the
/// type (the consuming `field_named` would have swallowed the builder).
fn build_object(spec: &ObjSpec) -> Option<Value> {
    let mut b = ObjectBuilder::new(spec.ty.0.clone());
    for (name, fv) in &spec.fields {
        b = b.field_named(name, value_of(fv))?;
    }
    Some(b.build())
}

fn project(v: Value) -> VmValue {
    VmValue(match v {
        Value::Unknown => VmVal::Unknown,
        Value::Null => VmVal::Null,
        Value::I32(n) => VmVal::I32(n),
        Value::I64(n) => VmVal::I64(n),
        Value::F64(x) => VmVal::F64(x),
        Value::Str(s) => VmVal::Str(s),
        ref other => VmVal::Other(kind_of(other)),
    })
}

fn value_of(vv: &VmVal) -> Value {
    match vv {
        VmVal::Unknown | VmVal::Other(_) => Value::Unknown,
        VmVal::Null => Value::Null,
        VmVal::I32(n) => Value::I32(*n),
        VmVal::I64(n) => Value::I64(*n),
        VmVal::F64(x) => Value::F64(*x),
        VmVal::Str(s) => Value::Str(s.clone()),
        VmVal::Object(spec) => build_object(spec).unwrap_or(Value::Unknown),
    }
}

fn args_to_values(args: Vec<VmValue>) -> Vec<Value> {
    args.iter().map(|v| value_of(&v.0)).collect()
}

pub(super) fn register(_registry: &Registry, dotnet: &mut ModuleBuilder<'_>) {
    let mut vm = dotnet.submodule("vm");

    vm.named_function(
        "run_method",
        &["method", "args"],
        |method: super::DotnetMethodEntry, args: Vec<VmValue>| -> Option<VmValue> {
            hao_vm::run_method(&method.0, &args_to_values(args)).map(project)
        },
    )
    .named_function(
        "run_method_explained",
        &["method", "args"],
        |method: super::DotnetMethodEntry, args: Vec<VmValue>| -> Result<VmValue, String> {
            hao_vm::run_method_explained(&method.0, &args_to_values(args))
                .map(project)
                .map_err(|e| e.to_string())
        },
    )
    .named_function(
        "eval",
        &["body", "args"],
        |body: super::DotnetMethodBody, args: Vec<VmValue>| -> Option<VmValue> {
            hao_vm::eval(&body.0, &args_to_values(args)).map(project)
        },
    )
    .named_function(
        "eval_with_budget",
        &["body", "args", "budget"],
        |body: super::DotnetMethodBody, args: Vec<VmValue>, budget: usize| -> Option<VmValue> {
            hao_vm::eval_with_budget(&body.0, &args_to_values(args), budget).map(project)
        },
    )
    .named_function(
        "is_interpretable",
        &["body"],
        |body: super::DotnetMethodBody| -> bool { hao_vm::is_interpretable(&body.0) },
    )
    .named_function("i32", &["n"], |n: i64| -> VmValue {
        VmValue(VmVal::I32(n as i32))
    })
    .named_function("i64", &["n"], |n: i64| -> VmValue {
        VmValue(VmVal::I64(n))
    })
    .named_function("f64", &["x"], |x: f64| -> VmValue {
        VmValue(VmVal::F64(x))
    })
    .named_function("str", &["s"], |s: XurStr| -> VmValue {
        VmValue(VmVal::Str(s.to_string()))
    })
    .named_function("null", &[], || -> VmValue { VmValue(VmVal::Null) })
    .named_function("unknown", &[], || -> VmValue { VmValue(VmVal::Unknown) })
    .named_function("object", &["ty"], |ty: super::DotnetTypeDef| -> VmValue {
        VmValue(VmVal::Object(ObjSpec {
            ty,
            fields: Vec::new(),
        }))
    });

    vm.ty_named::<VmValue>("Value")
        .method("as_i32", |v: &VmValue| -> Option<i32> {
            match v.0 {
                VmVal::I32(n) => Some(n),
                VmVal::I64(n) => i32::try_from(n).ok(),
                _ => None,
            }
        })
        .method("as_i64", |v: &VmValue| -> Option<i64> {
            match v.0 {
                VmVal::I32(n) => Some(n as i64),
                VmVal::I64(n) => Some(n),
                _ => None,
            }
        })
        .method("as_str", |v: &VmValue| -> Option<String> {
            match &v.0 {
                VmVal::Str(s) => Some(s.clone()),
                _ => None,
            }
        })
        .method("as_bool", |v: &VmValue| -> Option<bool> {
            match v.0 {
                VmVal::I32(n) => Some(n != 0),
                VmVal::I64(n) => Some(n != 0),
                _ => None,
            }
        })
        .method("is_known", |v: &VmValue| -> bool {
            !matches!(v.0, VmVal::Unknown)
        })
        .method("is_null", |v: &VmValue| -> bool {
            matches!(v.0, VmVal::Null)
        })
        .method("kind", |v: &VmValue| -> String {
            match &v.0 {
                VmVal::Unknown => "unknown",
                VmVal::Null => "null",
                VmVal::I32(_) => "i32",
                VmVal::I64(_) => "i64",
                VmVal::F64(_) => "f64",
                VmVal::Str(_) => "str",
                VmVal::Object(_) => "object",
                VmVal::Other(k) => k,
            }
            .to_owned()
        })
        // Set a field on an object value (from `vm::object(ty)`), returning the
        // updated object. Built into a real object inside `run_method`/`eval`.
        .named_method(
            "field",
            &["name", "value"],
            |v: &VmValue, name: XurStr, value: VmValue| -> VmValue {
                match &v.0 {
                    VmVal::Object(spec) => {
                        let mut spec = spec.clone();
                        spec.fields.push((name.to_string(), value.0));
                        VmValue(VmVal::Object(spec))
                    }
                    _ => v.clone(),
                }
            },
        );
}
