//! Xur values to Rust values, built through a [`Partial`].

use facet::{Def, Facet, Partial, ScalarType, Shape, StructKind, Type, UserType};

use super::pointer::build_pointer;
use super::{ConvertCx, mismatch, reflect_error, type_error};
use crate::value::{Adt, lock};
use crate::{RunResult, Value};
use xur_span::Symbol;

/// A value of some Rust type under construction.
pub(crate) type Builder = Partial<'static, false>;

/// Fills in the value under construction in `partial` from `value`.
pub(crate) fn build(cx: &dyn ConvertCx, partial: Builder, value: &Value) -> RunResult<Builder> {
    let shape = partial.shape();
    let registry = cx.registry();
    if let Some(ty) = registry.type_of_shape(shape) {
        match value {
            Value::Native(object) if object.ty == ty => {
                return registry.set_object(partial, object);
            }
            Value::NativeEnum(ne) if ne.object.ty == ty => {
                return registry.set_object(partial, &ne.object);
            }
            // A record fallback of this very type (a non-`Clone` shape kept as a
            // record): build it structurally from its fields, below.
            Value::Record(record) if record.ty == Some(ty) => {}
            _ => return Err(mismatch(shape, value)),
        }
    }
    if let Some(scalar) = ScalarType::try_from_shape(shape) {
        return set_scalar(cx, partial, scalar, value);
    }
    // A `Vec<u8>` takes bytes, or a list of byte values.
    if shape == <Vec<u8>>::SHAPE {
        let bytes = match value {
            Value::Bytes(bytes) => lock(bytes).clone(),
            Value::List(items) => lock(items)
                .iter()
                .map(|item| match item {
                    Value::Int(i) => u8::try_from(i.to_i128())
                        .map_err(|_| type_error(format!("{i} does not fit in `u8`"))),
                    other => Err(mismatch(u8::SHAPE, other)),
                })
                .collect::<RunResult<_>>()?,
            _ => return Err(mismatch(shape, value)),
        };
        return partial.set(bytes).map_err(reflect_error);
    }
    let partial = match &shape.def {
        Def::Pointer(pointer) => match build_pointer(cx, partial, pointer, value) {
            Ok(built) => return built,
            Err(partial) => partial,
        },
        _ => partial,
    };
    let lang = cx.lang();
    match (&shape.def, value) {
        (Def::Option(_), Value::Adt(adt)) if adt.ctor == lang.some => {
            return build_inner(cx, partial.begin_some(), adt);
        }
        (Def::Option(_), Value::Adt(adt)) if adt.ctor == lang.none => {
            return partial.set_default().map_err(reflect_error);
        }
        (Def::Result(_), Value::Adt(adt)) if adt.ctor == lang.ok => {
            return build_inner(cx, partial.begin_ok(), adt);
        }
        (Def::Result(_), Value::Adt(adt)) if adt.ctor == lang.err => {
            return build_inner(cx, partial.begin_err(), adt);
        }
        (Def::Option(_) | Def::Result(_), _) => return Err(mismatch(shape, value)),
        (Def::List(_), Value::List(items)) => {
            let mut partial = partial.init_list().map_err(reflect_error)?;
            for item in lock(items).iter() {
                let element = partial.begin_list_item().map_err(reflect_error)?;
                partial = build(cx, element, item)?.end().map_err(reflect_error)?;
            }
            return Ok(partial);
        }
        (Def::List(_), _) => return Err(mismatch(shape, value)),
        _ => {}
    }
    match (shape.ty, value) {
        (Type::User(UserType::Struct(st)), Value::Tuple(items)) if st.kind == StructKind::Tuple => {
            if items.len() != st.fields.len() {
                return Err(mismatch(shape, value));
            }
            build_fields(cx, partial, items.iter())
        }
        (Type::User(UserType::Enum(_)), Value::Record(record)) => {
            let Some(variant) = record.variant else {
                return Err(mismatch(shape, value));
            };
            // A value of another registered enum doesn't convert just because
            // it has a variant of the same name (`ArrayListMethod::New` isn't a
            // `StringBuilderMethod::New`).
            if let (Some(have), Some(want)) = (record.ty, registry.type_of_shape(shape))
                && have != want
            {
                return Err(mismatch(shape, value));
            }
            let mut partial = partial
                .select_variant_named(variant.as_str())
                .map_err(reflect_error)?;
            let fields = partial
                .selected_variant()
                .map(|variant| variant.data.fields)
                .unwrap_or_default();
            for (i, field) in fields.iter().enumerate() {
                let value = record.field(Symbol::intern(field.name)).ok_or_else(|| {
                    type_error(format!("missing field `{}` for `{shape}`", field.name))
                })?;
                let inner = partial.begin_nth_field(i).map_err(reflect_error)?;
                partial = build(cx, inner, value)?.end().map_err(reflect_error)?;
            }
            Ok(partial)
        }
        (Type::User(UserType::Struct(st)), Value::Record(record))
            if st.kind != StructKind::Tuple =>
        {
            let values = st
                .fields
                .iter()
                .map(|field| {
                    record.field(Symbol::intern(field.name)).ok_or_else(|| {
                        type_error(format!("missing field `{}` for `{shape}`", field.name))
                    })
                })
                .collect::<RunResult<Vec<_>>>()?;
            build_fields(cx, partial, values.into_iter())
        }
        _ => Err(mismatch(shape, value)),
    }
}

/// Builds the single field of a `Some`, `Ok` or `Err`, entered with `begin`.
fn build_inner(
    cx: &dyn ConvertCx,
    begin: Result<Builder, facet::ReflectError>,
    adt: &Adt,
) -> RunResult<Builder> {
    let inner = begin.map_err(reflect_error)?;
    build(cx, inner, &adt.fields[0])?
        .end()
        .map_err(reflect_error)
}

fn build_fields<'v>(
    cx: &dyn ConvertCx,
    mut partial: Builder,
    values: impl Iterator<Item = &'v Value>,
) -> RunResult<Builder> {
    for (i, value) in values.enumerate() {
        let field = partial.begin_nth_field(i).map_err(reflect_error)?;
        partial = build(cx, field, value)?.end().map_err(reflect_error)?;
    }
    Ok(partial)
}

fn set_scalar(
    cx: &dyn ConvertCx,
    partial: Builder,
    scalar: ScalarType,
    value: &Value,
) -> RunResult<Builder> {
    let shape = partial.shape();
    convert_scalar(cx, partial, shape, scalar, value)
}

/// Where [`convert_scalar`] puts the Rust value it converts a Xur value to.
pub(super) trait ScalarSink {
    type Out;
    fn put<V: Facet<'static>>(self, value: V) -> RunResult<Self::Out>;
}

impl ScalarSink for Builder {
    type Out = Builder;
    fn put<V: Facet<'static>>(self, value: V) -> RunResult<Builder> {
        self.set(value).map_err(reflect_error)
    }
}

/// A sink that stores the converted value straight into a `T`. It is left
/// `None` when the value converted is not a `T`, which happens only if
/// `ScalarType` reports a shape as a scalar it is not; the caller then takes
/// the general path.
pub(super) struct Direct<'a, T>(pub(super) &'a mut Option<T>);

impl<T: 'static> ScalarSink for Direct<'_, T> {
    type Out = ();
    fn put<V: Facet<'static>>(self, value: V) -> RunResult<()> {
        let mut value = Some(value);
        if let Some(slot) = (&mut value as &mut dyn std::any::Any).downcast_mut::<Option<T>>() {
            *self.0 = slot.take();
        }
        Ok(())
    }
}

/// Converts `value` to the Rust scalar `scalar` (of shape `shape`) and puts it
/// in `sink`: the one table both [`build`] and [`from_value`] convert scalars by.
///
/// An integer takes an integer, a pointer, or a variant of a
/// `#[repr(inttype)]` enum, which stands for its value: `Flags::A` converts
/// as `Flags::A | Flags::B` (already an integer) does.
pub(super) fn convert_scalar<S: ScalarSink>(
    cx: &dyn ConvertCx,
    sink: S,
    shape: &Shape,
    scalar: ScalarType,
    value: &Value,
) -> RunResult<S::Out> {
    macro_rules! int {
        ($ty:ty) => {{
            let wide = match value {
                Value::Int(i) => i.to_i128(),
                Value::Ptr(p) => p.address as i128,
                Value::Adt(adt) if adt.fields.is_empty() => match cx.repr_value(adt.ctor) {
                    Some(repr) => i128::from(repr),
                    None => return Err(mismatch(shape, value)),
                },
                _ => return Err(mismatch(shape, value)),
            };
            let int = <$ty>::try_from(wide)
                .map_err(|_| type_error(format!("{wide} does not fit in `{}`", stringify!($ty))))?;
            sink.put(int)
        }};
    }
    match (scalar, value) {
        (ScalarType::Unit, Value::Unit) => sink.put(()),
        (ScalarType::Bool, &Value::Bool(b)) => sink.put(b),
        (ScalarType::String, Value::Str(s)) => sink.put(s.to_string()),
        (ScalarType::Char, Value::Str(s)) if s.chars().count() == 1 => {
            sink.put(s.chars().next().expect("one char"))
        }
        (ScalarType::F64, Value::Float(f)) => sink.put(f.as_f64()),
        (ScalarType::F32, Value::Float(f)) => sink.put(f.as_f32()),
        (ScalarType::U8, _) => int!(u8),
        (ScalarType::U16, _) => int!(u16),
        (ScalarType::U32, _) => int!(u32),
        (ScalarType::U64, _) => int!(u64),
        (ScalarType::U128, _) => int!(u128),
        (ScalarType::USize, _) => int!(usize),
        (ScalarType::I8, _) => int!(i8),
        (ScalarType::I16, _) => int!(i16),
        (ScalarType::I32, _) => int!(i32),
        (ScalarType::I64, _) => int!(i64),
        (ScalarType::I128, _) => int!(i128),
        (ScalarType::ISize, _) => int!(isize),
        _ => Err(mismatch(shape, value)),
    }
}
