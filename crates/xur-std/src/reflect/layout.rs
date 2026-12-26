//! `std::reflect::Layout`: where the fields of a struct live in memory, for
//! reading and writing binary data.
//!
//! A layout comes from a Xur struct's attributes, `reflect::layout::<T>()`:
//!
//! ```text
//! #[repr(C)]              // C's alignment and padding (also the default)
//! #[repr(packed)]         // no padding, alignment 1
//! #[repr(align(8))]       // at least this alignment
//! #[endian(Big)]          // byte order of the fields (`Little` by default)
//! struct Header {
//!     magic: u32
//!     #[field(offset = 8)] len: u16   // placed at this offset
//!     #[field(size = 16)] name: bytes // a fixed number of raw bytes
//!     inner: Other                    // another struct, laid out inside
//!     next: *Header                   // a pointer, 8 bytes
//! }
//! ```
//!
//! or is built at runtime, each method returning a new layout:
//!
//! ```text
//! Layout::new("Header").field("magic", "u32").field_at("len", "u16", 8).big_endian()
//! ```

use xur_runtime::convert::into_value;
use xur_runtime::desc::ListOf;
use xur_runtime::layout::{FieldKind, Layout};
use xur_runtime::registry::RawSig;
use xur_runtime::{
    Context, Dyn, IntValue, Record, Res, RunResult, RuntimeError, TypeDesc, Value, XurBytes, lock,
};
use xur_span::Symbol;

use crate::describe::Record as RecordDesc;

pub(super) fn register(module: &mut xur_runtime::registry::ModuleBuilder<'_>) {
    module
        .raw_function_sig(
            "layout",
            RawSig::new().returns(TypeDesc::of::<Layout>()),
            |cx, args| {
                let ([ty], []) = (cx.type_args(), args) else {
                    return Err(RuntimeError::new(
                        "`layout` takes a type argument: `layout::<T>()`",
                    ));
                };
                let Some(def) = ty.def else {
                    return Err(RuntimeError::new(format!("`{}` has no layout", ty.name)));
                };
                let layout = Layout::of_struct(cx, def)?;
                into_value(cx, layout)
            },
        )
        .raw_function_sig(
            "layout_of",
            RawSig::new()
                .param("value", TypeDesc::ANY)
                .returns(TypeDesc::of::<Layout>()),
            |cx, args| {
                let [Value::Adt(adt)] = args else {
                    return Err(RuntimeError::new("`layout_of` takes a struct value"));
                };
                let layout = Layout::of_struct(cx, adt.ctor)?;
                into_value(cx, layout)
            },
        );
    module
        .ty::<Layout>()
        .named_function("new", &["name"], |name: String| Layout::new(name))
        .method("name", |l: &Layout| l.name().to_owned())
        .method("size", |l: &Layout| l.size())
        .method("align", |l: &Layout| l.align())
        .method("is_big_endian", |l: &Layout| l.is_big_endian())
        .method("to_string", |l: &Layout| l.to_string())
        .method("fields", |l: &Layout| -> Dyn<ListOf<RecordDesc>> {
            Dyn::new(field_records(l))
        })
        .raw_method_sig(
            "offset_of",
            RawSig::new()
                .param("name", TypeDesc::STR)
                .returns(TypeDesc::of::<i64>()),
            |_, args| {
                let [_, Value::Str(name)] = args else {
                    return Err(RuntimeError::new("`offset_of` takes a field name"));
                };
                Ok(Value::int(layout_arg(args)?.field(name)?.offset() as i64))
            },
        )
        .raw_method_sig(
            "field",
            RawSig::new()
                .param("name", TypeDesc::STR)
                .param("ty", TypeDesc::union([TypeDesc::TYPE, TypeDesc::STR]))
                .returns(TypeDesc::of::<Layout>()),
            |_, args| {
                let (name, kind) = match args {
                    [_, Value::Str(name), Value::Type(ty)] => {
                        let kind = FieldKind::from_rt_type(ty).ok_or_else(|| {
                            RuntimeError::new(format!("`{ty}` is not a primitive type"))
                        })?;
                        (name, kind)
                    }
                    [_, Value::Str(name), Value::Str(ty)] => {
                        let kind = FieldKind::named(ty).ok_or_else(|| {
                            RuntimeError::new(format!("`{ty}` is not a primitive type"))
                        })?;
                        (name, kind)
                    }
                    _ => {
                        return Err(RuntimeError::new(
                            "`field` takes a name and a type: `field(\"len\", u16)`",
                        ));
                    }
                };
                add_field(args, name, kind, None)
            },
        )
        .raw_method_sig(
            "field_at",
            RawSig::new()
                .param("name", TypeDesc::STR)
                .param("ty", TypeDesc::union([TypeDesc::TYPE, TypeDesc::STR]))
                .param("offset", TypeDesc::of::<usize>())
                .returns(TypeDesc::of::<Layout>()),
            |_, args| {
                let (name, kind, at) = match args {
                    [_, Value::Str(name), Value::Type(ty), Value::Int(at)] => {
                        let kind = FieldKind::from_rt_type(ty).ok_or_else(|| {
                            RuntimeError::new(format!("`{ty}` is not a primitive type"))
                        })?;
                        (name, kind, *at)
                    }
                    [_, Value::Str(name), Value::Str(ty), Value::Int(at)] => {
                        let kind = FieldKind::named(ty).ok_or_else(|| {
                            RuntimeError::new(format!("`{ty}` is not a primitive type"))
                        })?;
                        (name, kind, *at)
                    }
                    _ => {
                        return Err(RuntimeError::new(
                            "`field_at` takes a name, a type and an offset",
                        ));
                    }
                };
                add_field(args, name, kind, Some(usize_arg(at)?))
            },
        )
        .raw_method_sig(
            "bytes",
            RawSig::new()
                .param("name", TypeDesc::STR)
                .param("len", TypeDesc::of::<usize>())
                .returns(TypeDesc::of::<Layout>()),
            |_, args| {
                let [_, Value::Str(name), Value::Int(len)] = args else {
                    return Err(RuntimeError::new("`bytes` takes a name and a length"));
                };
                add_field(args, name, FieldKind::Bytes(usize_arg(*len)?), None)
            },
        )
        .raw_method_sig(
            "nested",
            RawSig::new()
                .param("name", TypeDesc::STR)
                .param("inner", TypeDesc::of::<Layout>())
                .returns(TypeDesc::of::<Layout>()),
            |_, args| {
                let [_, Value::Str(name), inner] = args else {
                    return Err(RuntimeError::new("`nested` takes a name and a layout"));
                };
                let inner = layout_arg(std::slice::from_ref(inner))?;
                add_field(args, name, FieldKind::Struct(inner), None)
            },
        )
        .raw_method_sig(
            "packed",
            RawSig::new().returns(TypeDesc::of::<Layout>()),
            |_, args| options(args, |layout| layout.with_packed(true)),
        )
        .raw_method_sig(
            "big_endian",
            RawSig::new().returns(TypeDesc::of::<Layout>()),
            |_, args| options(args, |layout| layout.with_big_endian(true)),
        )
        .raw_method_sig(
            "little_endian",
            RawSig::new().returns(TypeDesc::of::<Layout>()),
            |_, args| options(args, |layout| layout.with_big_endian(false)),
        )
        .raw_method_sig(
            "aligned",
            RawSig::new()
                .param("align", TypeDesc::of::<usize>())
                .returns(TypeDesc::of::<Layout>()),
            |_, args| {
                let [_, Value::Int(align)] = args else {
                    return Err(RuntimeError::new("`aligned` takes an alignment"));
                };
                let align = usize_arg(*align)?;
                options(args, |layout| layout.with_min_align(align))
            },
        )
        // Reading untrusted bytes is recoverable (a bad offset/length is a
        // normal parse failure), so return a Result rather than a fatal raise.
        .named_method(
            "read",
            &["data", "offset"],
            |l: &Layout, data: XurBytes, offset: usize| -> Res<Value> {
                Res(l.read(&lock(&data.0), offset).map_err(|e| e.to_string()))
            },
        )
        .named_method(
            "from_bytes",
            &["data"],
            |l: &Layout, data: XurBytes| -> Res<Value> {
                Res(l.read(&lock(&data.0), 0).map_err(|e| e.to_string()))
            },
        )
        .raw_method_sig(
            "write",
            RawSig::new()
                .param("data", TypeDesc::BYTES)
                .param("offset", TypeDesc::of::<usize>())
                .param("value", TypeDesc::ANY),
            |cx, args| {
                let [_, Value::Bytes(data), Value::Int(offset), value] = args else {
                    return Err(RuntimeError::new(
                        "`write` takes bytes, an offset and a value",
                    ));
                };
                let layout = layout_arg(args)?;
                // Write into a copy, so the value's fields can be read while
                // the buffer is not locked, and a failed write changes nothing.
                let mut buffer = lock(data).clone();
                layout.write(cx, &mut buffer, usize_arg(*offset)?, value)?;
                *lock(data) = buffer;
                Ok(Value::Unit)
            },
        )
        .raw_method_sig(
            "to_bytes",
            RawSig::new()
                .param("value", TypeDesc::ANY)
                .returns(TypeDesc::of::<Vec<u8>>()),
            |cx, args| {
                let [_, value] = args else {
                    return Err(RuntimeError::new("`to_bytes` takes a value"));
                };
                let layout = layout_arg(args)?;
                let mut buffer = Vec::new();
                buffer.try_reserve_exact(layout.size()).map_err(|_| {
                    RuntimeError::new(format!(
                        "not enough memory for the {} byte(s) of `{}`",
                        layout.size(),
                        layout.name()
                    ))
                })?;
                buffer.resize(layout.size(), 0);
                layout.write(cx, &mut buffer, 0, value)?;
                Ok(Value::bytes(buffer))
            },
        );
}

/// The layout of a function's one type argument, which takes no other
/// arguments than `args`.
pub(crate) fn type_arg_layout(cx: &dyn Context, args: &[Value], name: &str) -> RunResult<Layout> {
    let ([ty], []) = (cx.type_args(), args) else {
        return Err(RuntimeError::new(format!(
            "`{name}` takes a type argument: `{name}::<T>()`"
        )));
    };
    let Some(def) = ty.def else {
        return Err(RuntimeError::new(format!("`{}` has no layout", ty.name)));
    };
    Layout::of_struct(cx, def)
}

fn layout_arg(args: &[Value]) -> RunResult<Layout> {
    match args.first() {
        Some(Value::Native(object)) => object.with(|layout: &Layout| layout.clone()),
        _ => None,
    }
    .ok_or_else(|| RuntimeError::new("expected a `Layout`"))
}

fn usize_arg(i: IntValue) -> RunResult<usize> {
    i.to_usize()
        .ok_or_else(|| RuntimeError::new(format!("{i} is not a valid size or offset")))
}

/// A copy of the layout with `name` added.
fn add_field(args: &[Value], name: &str, kind: FieldKind, at: Option<usize>) -> RunResult<Value> {
    options(args, |layout| layout.with_field(name, kind, at))
}

/// The layout, changed.
fn options(args: &[Value], change: impl FnOnce(&Layout) -> RunResult<Layout>) -> RunResult<Value> {
    native(&args[0], change(&layout_arg(args)?)?)
}

/// A new native object of the same type as `like`.
fn native(like: &Value, layout: Layout) -> RunResult<Value> {
    let Value::Native(object) = like else {
        return Err(RuntimeError::new("expected a `Layout`"));
    };
    Ok(Value::native(xur_runtime::NativeObject::new(
        object.ty, layout,
    )))
}

/// The fields as records: `{ name, ty, offset, size }`.
fn field_records(layout: &Layout) -> Value {
    let fields = layout
        .fields()
        .iter()
        .map(|field| {
            let entries = [
                ("name", Value::str(field.name())),
                ("ty", Value::ty(field.kind().to_rt_type())),
                ("offset", Value::int(field.offset() as i64)),
                ("size", Value::int(field.kind().size() as i64)),
            ];
            let fields = entries
                .into_iter()
                .map(|(name, value)| (Symbol::intern(name), value))
                .collect();
            Value::Record(Record::new(fields).into())
        })
        .collect();
    Value::list(fields)
}
