//! A generic, typed view of a managed field, so scripts read and write it as
//!
//! ```text
//! let hp = Field::<f32>::new(body, max_health_off);  // or mono::field::<f32>(..)
//! hp.set(9999.0);        // instead of body.write_f32(max_health_off, 9999.0)
//! let cur = hp.get();    // a f32, type-checked, no hand-picked width
//! ```
//!
//! Construct one either way: the associated `Field::<T>::new(object, offset)`
//! (the Rust spelling) or the freestanding `mono::field::<T>(object, offset)`.
//! Both share one builder.
//!
//! A [`FieldOf<T>`](FieldOf) is the *object-independent* half: a class field's
//! byte offset and width, resolved once (e.g. from `Runtime.field_offset`) and
//! reused across every instance. Bind it to a live object to get a `Field<T>`:
//!
//! ```text
//! let attack_speed = mono::field_of::<f32>(off);   // resolved once, per class
//! attack_speed.bind(body).set(9.0);                // per instance; body varies
//! ```
//!
//! This is what `#[mono_field]` proxy entries become, so scripts never pick a
//! raw width or call `write_f32(off, …)` by hand.
//!
//! Modeled on [`std::cell::Cell<T>`](../../../../xur_std/cell/index.html): one
//! opaque [`Field`] type carries the element type as a type argument at the Xur
//! level (so the type is written `Field<f32>`), while the precise width lives in
//! the value as a [`Kind`] — `BuiltinType` only distinguishes int/float/bool,
//! which is too coarse to read raw memory. The width comes from the turbofish
//! (`cx.type_args()`), whose [`TypeRef`](xur_runtime::reflect::TypeRef) names it
//! `"f32"`, `"u32"`, ….

use facet::Facet;
use xur_runtime::registry::{ModuleBuilder, RawSig};
use xur_runtime::{BuiltinType, Context, NativeObject, RunResult, RuntimeError, Value};

use super::MonoObject;
use super::managed::{self, Error};
use xur_runtime::{Raise, TypeDesc};

/// The precise element width of a [`Field`], taken from the turbofish type
/// argument. `BuiltinType` is too coarse (int/float/bool only) to read memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    I8,
    U8,
    I16,
    U16,
    I32,
    U32,
    I64,
    U64,
    Usize,
    Isize,
    F32,
    F64,
    Bool,
}

impl Kind {
    /// Maps a resolved type name (`TypeRef::name`, e.g. `"f32"`) to a width.
    fn from_name(name: &str) -> Option<Kind> {
        Some(match name {
            "i8" => Kind::I8,
            "u8" => Kind::U8,
            "i16" => Kind::I16,
            "u16" => Kind::U16,
            "i32" => Kind::I32,
            "u32" => Kind::U32,
            "i64" => Kind::I64,
            "u64" => Kind::U64,
            "usize" => Kind::Usize,
            "isize" => Kind::Isize,
            "f32" => Kind::F32,
            "f64" => Kind::F64,
            "bool" => Kind::Bool,
            _ => return None,
        })
    }

    /// The coarse Xur builtin, for the `Field<T>` type argument's display.
    fn builtin(self) -> BuiltinType {
        match self {
            Kind::F32 | Kind::F64 => BuiltinType::Float,
            Kind::Bool => BuiltinType::Bool,
            Kind::I8
            | Kind::U8
            | Kind::I16
            | Kind::U16
            | Kind::I32
            | Kind::U32
            | Kind::I64
            | Kind::U64
            | Kind::Usize
            | Kind::Isize => BuiltinType::Int,
        }
    }
}

/// Reads a value of width `kind` at `addr`, as the Xur value matching it.
fn read_kind(addr: usize, kind: Kind) -> Result<Value, Error> {
    let mem = |e: hao_runtime::Error| Error::Memory(e.to_string());
    // SAFETY: the read is checked to be of readable memory; the caller gives
    // the address of a field of this width.
    Ok(unsafe {
        match kind {
            Kind::I8 => Value::int(hao_runtime::memory::read_at::<i8>(addr).map_err(mem)? as i64),
            Kind::U8 => Value::int(hao_runtime::memory::read_at::<u8>(addr).map_err(mem)? as i64),
            Kind::I16 => Value::int(hao_runtime::memory::read_at::<i16>(addr).map_err(mem)? as i64),
            Kind::U16 => Value::int(hao_runtime::memory::read_at::<u16>(addr).map_err(mem)? as i64),
            Kind::I32 => Value::int(hao_runtime::memory::read_at::<i32>(addr).map_err(mem)? as i64),
            Kind::U32 => Value::int(hao_runtime::memory::read_at::<u32>(addr).map_err(mem)? as i64),
            Kind::I64 => Value::int(hao_runtime::memory::read_at::<i64>(addr).map_err(mem)?),
            Kind::U64 => Value::int(hao_runtime::memory::read_at::<u64>(addr).map_err(mem)? as i64),
            Kind::Usize => {
                Value::int(hao_runtime::memory::read_at::<usize>(addr).map_err(mem)? as i64)
            }
            Kind::Isize => {
                Value::int(hao_runtime::memory::read_at::<isize>(addr).map_err(mem)? as i64)
            }
            Kind::F32 => {
                Value::float(hao_runtime::memory::read_at::<f32>(addr).map_err(mem)? as f64)
            }
            Kind::F64 => Value::float(hao_runtime::memory::read_at::<f64>(addr).map_err(mem)?),
            Kind::Bool => Value::Bool(hao_runtime::memory::read_at::<u8>(addr).map_err(mem)? != 0),
        }
    })
}

/// Writes `value` at `addr`, coercing it to the width `kind`.
fn write_kind(addr: usize, kind: Kind, value: &Value) -> Result<(), Error> {
    let mem = |e: hao_runtime::Error| Error::Memory(e.to_string());
    let as_i64 = || -> Result<i64, Error> {
        match value {
            Value::Int(i) => i
                .to_i64()
                .ok_or_else(|| Error::Clr("integer out of range".into())),
            Value::Bool(b) => Ok(*b as i64),
            Value::Float(f) => Ok(f.as_f64() as i64),
            _ => Err(Error::Clr("expected an integer".into())),
        }
    };
    let as_f64 = || -> Result<f64, Error> {
        match value {
            Value::Float(f) => Ok(f.as_f64()),
            Value::Int(i) => Ok(i.to_i64().unwrap_or(0) as f64),
            _ => Err(Error::Clr("expected a number".into())),
        }
    };
    // SAFETY: as in `read_kind`, for a checked write.
    unsafe {
        match kind {
            Kind::I8 => hao_runtime::memory::write_at::<i8>(addr, as_i64()? as i8).map_err(mem),
            Kind::U8 => hao_runtime::memory::write_at::<u8>(addr, as_i64()? as u8).map_err(mem),
            Kind::I16 => hao_runtime::memory::write_at::<i16>(addr, as_i64()? as i16).map_err(mem),
            Kind::U16 => hao_runtime::memory::write_at::<u16>(addr, as_i64()? as u16).map_err(mem),
            Kind::I32 => hao_runtime::memory::write_at::<i32>(addr, as_i64()? as i32).map_err(mem),
            Kind::U32 => hao_runtime::memory::write_at::<u32>(addr, as_i64()? as u32).map_err(mem),
            Kind::I64 => hao_runtime::memory::write_at::<i64>(addr, as_i64()?).map_err(mem),
            Kind::U64 => hao_runtime::memory::write_at::<u64>(addr, as_i64()? as u64).map_err(mem),
            Kind::Usize => {
                hao_runtime::memory::write_at::<usize>(addr, as_i64()? as usize).map_err(mem)
            }
            Kind::Isize => {
                hao_runtime::memory::write_at::<isize>(addr, as_i64()? as isize).map_err(mem)
            }
            Kind::F32 => hao_runtime::memory::write_at::<f32>(addr, as_f64()? as f32).map_err(mem),
            Kind::F64 => hao_runtime::memory::write_at::<f64>(addr, as_f64()?).map_err(mem),
            Kind::Bool => {
                hao_runtime::memory::write_at::<u8>(addr, (as_i64()? != 0) as u8).map_err(mem)
            }
        }
    }
}

/// A typed view of a managed field: the object (kept alive by the field),
/// a byte offset, and the element width. Build one with
/// `mono::field::<T>(object, offset)`.
#[derive(Facet, Clone)]
#[facet(opaque)]
pub(super) struct Field {
    object: MonoObject,
    offset: i64,
    kind: Kind,
}

impl Field {
    /// Where the field is right now: the object's address plus the offset.
    fn addr(&self) -> Result<usize, Error> {
        let base = managed::object::address(&self.object)?;
        Ok(base.wrapping_add_signed(self.offset as isize))
    }

    /// Read the field, as the Xur value matching its width.
    fn read_value(&self) -> Result<Value, Error> {
        managed::object::at_its_address(&self.object, |base| {
            read_kind(base.wrapping_add_signed(self.offset as isize), self.kind)
        })
    }

    /// Write `value` to the field, coercing it to the field's width.
    fn write_value(&self, value: &Value) -> Result<(), Error> {
        managed::object::at_its_address(&self.object, |base| {
            write_kind(
                base.wrapping_add_signed(self.offset as isize),
                self.kind,
                value,
            )
        })
    }
}

/// A typed field offset not yet bound to an object: the byte offset and width
/// of a class field, resolved once (e.g. via `Runtime.field_offset`). Combine it
/// with a live object through `.bind(object)` to get a [`Field`]. Build one with
/// `mono::field_of::<T>(offset)` or `FieldOf::<T>::new(offset)`. Mirrors the
/// class-level/instance-level split of hao-mono-unity's `FieldOf<T>`.
#[derive(Facet, Clone)]
#[facet(opaque)]
pub(super) struct FieldOf {
    offset: i64,
    kind: Kind,
}

/// The element width from the call's turbofish (`cx.type_args()`), e.g. `f32`.
fn kind_from_turbofish(cx: &dyn Context) -> RunResult<Kind> {
    cx.type_args()
        .first()
        .and_then(|t| Kind::from_name(&t.name))
        .ok_or_else(|| {
            RuntimeError::new(
                "needs a concrete element type, e.g. `field::<f32>(obj, off)` or `Field::<f32>::new(obj, off)`",
            )
        })
}

/// The managed object (`Object`) a field is of.
fn object_of(value: &Value) -> RunResult<MonoObject> {
    let Value::Native(object) = value else {
        return Err(RuntimeError::new("expected an Object"));
    };
    object
        .with(|o: &MonoObject| o.clone())
        .ok_or_else(|| RuntimeError::new("expected an Object"))
}

/// An `i64` argument named `what`, for error messages.
fn int_arg(value: &Value, what: &str) -> RunResult<i64> {
    match value {
        Value::Int(i) => i
            .to_i64()
            .ok_or_else(|| RuntimeError::new(format!("{what} out of range"))),
        _ => Err(RuntimeError::new(format!("{what} must be an integer"))),
    }
}

impl FieldOf {
    /// Binds this resolved offset+width to a live object.
    fn bind_to(&self, object: MonoObject) -> Field {
        Field {
            object,
            offset: self.offset,
            kind: self.kind,
        }
    }
}

/// Boxes a bound [`Field`] as a `Field<T>` Xur value, tagged with its width.
fn field_value(cx: &mut dyn Context, field: Field) -> RunResult<Value> {
    let kind = field.kind;
    let ty = cx
        .registry()
        .type_of_shape(Field::SHAPE)
        .ok_or_else(|| RuntimeError::new("Field type not registered"))?;
    Ok(Value::Native(
        NativeObject::with_type_args(ty, field, vec![kind.builtin()]).into(),
    ))
}

/// Builds a `Field<T>` from `(object, offset)`, taking the width `T` from the
/// turbofish (`cx.type_args()`) — a `Field` has no value argument to infer it
/// from, unlike `cell::new`. Shared by the freestanding `mono::field` and the
/// associated `Field::new`, so `field::<f32>(o, n)` and `Field::<f32>::new(o, n)`
/// construct identically.
fn make_field(cx: &mut dyn Context, args: &[Value]) -> RunResult<Value> {
    let kind = kind_from_turbofish(cx)?;
    let [object, offset] = args else {
        return Err(RuntimeError::new("`Field::new` takes (object, offset)"));
    };
    let object = object_of(object)?;
    let offset = int_arg(offset, "offset")?;
    field_value(
        cx,
        Field {
            object,
            offset,
            kind,
        },
    )
}

/// Boxes a [`FieldOf`] as a `FieldOf<T>` Xur value, tagged with its width.
fn field_of_value(cx: &mut dyn Context, offset: i64, kind: Kind) -> RunResult<Value> {
    let field_of = FieldOf { offset, kind };
    let ty = cx
        .registry()
        .type_of_shape(FieldOf::SHAPE)
        .ok_or_else(|| RuntimeError::new("FieldOf type not registered"))?;
    Ok(Value::Native(
        NativeObject::with_type_args(ty, field_of, vec![kind.builtin()]).into(),
    ))
}

/// Builds a `FieldOf<T>` from an offset; width from the turbofish. Shared by the
/// freestanding `mono::field_of` and the associated `FieldOf::new`.
fn make_field_of(cx: &mut dyn Context, args: &[Value]) -> RunResult<Value> {
    let kind = kind_from_turbofish(cx)?;
    let [offset] = args else {
        return Err(RuntimeError::new("`FieldOf::new` takes (offset)"));
    };
    let offset = int_arg(offset, "offset")?;
    field_of_value(cx, offset, kind)
}

/// Registers `mono::field` + the `Field<T>` type (`get`/`set`/`offset`/`address`)
/// and `mono::field_of` + the `FieldOf<T>` type (`offset`/`bind`).
pub(super) fn register_field(m: &mut ModuleBuilder<'_>) {
    let field_sig = || {
        RawSig::new()
            .param("object", TypeDesc::of::<MonoObject>())
            .param("offset", TypeDesc::of::<i64>())
            .returns(TypeDesc::of::<Field>().with_args([TypeDesc::T]))
    };
    m.raw_function_sig("field", field_sig(), make_field);

    let field_of_sig = || {
        RawSig::new()
            .param("offset", TypeDesc::of::<i64>())
            .returns(TypeDesc::of::<FieldOf>().with_args([TypeDesc::T]))
    };
    m.raw_function_sig("field_of", field_of_sig(), make_field_of);
    m.ty_named::<FieldOf>("FieldOf")
        // `FieldOf::<T>::new(offset)`, the same as `mono::field_of`.
        .raw_function_sig("new", field_of_sig(), make_field_of)
        .method("offset", |f: &FieldOf| -> i64 { f.offset })
        // `bind` combines the resolved offset with a live object to yield a
        // `Field<T>`; the width comes from the `FieldOf`, not a turbofish.
        .raw_method_sig(
            "bind",
            RawSig::new()
                .param("object", TypeDesc::of::<MonoObject>())
                .returns(TypeDesc::of::<Field>().with_args([TypeDesc::T])),
            |cx, args| {
                let [Value::Native(field_of), object] = args else {
                    return Err(RuntimeError::new("`bind` takes one argument (the object)"));
                };
                let field_of = field_of
                    .with(|f: &FieldOf| f.clone())
                    .ok_or_else(|| RuntimeError::new("expected a `FieldOf`"))?;
                let object = object_of(object)?;
                field_value(cx, field_of.bind_to(object))
            },
        );

    m.ty_named::<Field>("Field")
        // `Field::<T>::new(object, offset)`, the same as `mono::field`.
        .raw_function_sig("new", field_sig(), make_field)
        .method("offset", |f: &Field| -> i64 { f.offset })
        // Where the field is right now: an identity to log, not an
        // address to keep.
        .method("address", |f: &Field| -> Raise<i64> {
            Raise(
                f.addr()
                    .map(|address| address as i64)
                    .map_err(|error| RuntimeError::new(format!("address: {error}"))),
            )
        })
        // `get`/`set` are raw so they can return the width-correct value
        // dynamically (`T`) and surface a read/write fault as a raise.
        .raw_method_sig("get", RawSig::new().returns(TypeDesc::T), |_cx, args| {
            let [Value::Native(object)] = args else {
                return Err(RuntimeError::new("`get` takes no arguments"));
            };
            let field = object
                .with(|f: &Field| f.clone())
                .ok_or_else(|| RuntimeError::new("expected a `Field`"))?;
            field
                .read_value()
                .map_err(|e| RuntimeError::new(e.to_string()))
        })
        .raw_method_sig(
            "set",
            RawSig::new().param("value", TypeDesc::T),
            |_cx, args| {
                let [Value::Native(object), value] = args else {
                    return Err(RuntimeError::new("`set` takes one argument"));
                };
                let field = object
                    .with(|f: &Field| f.clone())
                    .ok_or_else(|| RuntimeError::new("expected a `Field`"))?;
                field
                    .write_value(value)
                    .map_err(|e| RuntimeError::new(e.to_string()))?;
                Ok(Value::Unit)
            },
        );
}

#[cfg(test)]
mod tests {
    use super::*;

    // `Error` is Display-only (no Debug), so unwrap via its message.
    fn ok<U>(r: Result<U, Error>) -> U {
        r.unwrap_or_else(|e| panic!("{e}"))
    }

    // The width dispatch and the memory round-trip, on a local buffer: a
    // field's reads and writes are these, at its object's address.
    #[test]
    fn f32_round_trips_at_an_offset() {
        let buf = [0u8; 32];
        let field = buf.as_ptr() as usize + 8;
        ok(write_kind(field, Kind::F32, &Value::float(1.5)));
        assert_eq!(ok(read_kind(field, Kind::F32)), Value::float(1.5));
    }

    #[test]
    fn integer_widths_truncate_and_sign_extend() {
        let buf = [0u8; 32];
        let base = buf.as_ptr() as usize;
        ok(write_kind(base, Kind::I32, &Value::int(-5)));
        assert_eq!(ok(read_kind(base, Kind::I32)), Value::int(-5));
        // A negative i32 lives in the low 4 bytes; the u8 at the same base is
        // the least-significant byte (0xfb) — the widths are independent.
        assert_eq!(ok(read_kind(base, Kind::U8)), Value::int(0xfb));
    }

    #[test]
    fn bool_reads_nonzero() {
        let buf = [0u8; 32];
        let field = buf.as_ptr() as usize + 4;
        ok(write_kind(field, Kind::Bool, &Value::Bool(true)));
        assert_eq!(ok(read_kind(field, Kind::Bool)), Value::Bool(true));
        ok(write_kind(field, Kind::Bool, &Value::Bool(false)));
        assert_eq!(ok(read_kind(field, Kind::Bool)), Value::Bool(false));
    }

    #[test]
    fn a_field_of_a_null_object_is_an_error_to_read_or_write() {
        let field_of = FieldOf {
            offset: 8,
            kind: Kind::F32,
        };
        let field = field_of.bind_to(managed::object::null());
        assert!(field.read_value().is_err());
        assert!(field.write_value(&Value::float(2.5)).is_err());
        // A null object has no address for the field to be at.
        assert_eq!(ok(field.addr()), 8);
    }

    #[test]
    fn kind_names_cover_the_primitives() {
        assert_eq!(Kind::from_name("f32"), Some(Kind::F32));
        assert_eq!(Kind::from_name("u64"), Some(Kind::U64));
        assert_eq!(Kind::from_name("bool"), Some(Kind::Bool));
        assert_eq!(Kind::from_name("Point"), None);
        assert_eq!(Kind::F32.builtin(), BuiltinType::Float);
        assert_eq!(Kind::I32.builtin(), BuiltinType::Int);
        assert_eq!(Kind::Bool.builtin(), BuiltinType::Bool);
    }
}
