//! Rust values to Xur values, read through a [`Peek`].

use facet::{
    Def, Facet, Peek, ScalarType, Shape, ShapeLayout, StructKind, StructType, Type, UserType,
};
use xur_span::Symbol;

use super::pointer::pointee_to_value;
use super::{ConvertCx, reflect_error, type_error, unsupported};
use crate::registry::ShapeEntry;
use crate::value::{FloatValue, IntValue, Record};
use crate::{RunResult, Value};

/// Converts the value `peek` looks at, as [`to_value`](super::to_value) does.
pub fn peek_to_value(cx: &dyn ConvertCx, peek: Peek<'_, 'static>) -> RunResult<Value> {
    let entry = cx.registry().shape_entry(peek.shape());
    peek_entry_to_value(cx, peek, entry)
}

/// [`peek_to_value`] with what the registry holds for the value's shape
/// already looked up, so each conversion searches the registry once.
pub(super) fn peek_entry_to_value(
    cx: &dyn ConvertCx,
    peek: Peek<'_, 'static>,
    entry: ShapeEntry,
) -> RunResult<Value> {
    let shape = peek.shape();
    let registry = cx.registry();
    if let Some(ty) = entry.native {
        if let Some(object) = registry.object_from_peek(ty, peek) {
            if is_enum_shape(shape) {
                let (variant, fields) = peek_enum_fields(cx, peek)?;
                return Ok(Value::native_enum(crate::value::NativeEnum {
                    object: object.into(),
                    variant,
                    fields,
                }));
            }
            return Ok(Value::native(object));
        }
        // Registered native, but the value can't be held as one: a borrowing
        // type has no record form (an error), while a merely non-`Clone` type
        // falls through to the record representation below (still tagged with
        // this type, so it stays nominally typed).
        if registry.is_borrowing(ty) {
            return Err(unsupported(shape));
        }
    }
    if let Some(convert) = entry.converter {
        return convert(cx, peek);
    }
    if let Some(scalar) = peek.scalar_type() {
        return scalar_to_value(peek, scalar);
    }
    if shape == <Vec<u8>>::SHAPE {
        let bytes: &Vec<u8> = peek.get().map_err(reflect_error)?;
        return Ok(Value::bytes(bytes.clone()));
    }
    if let Some(bytes) = peek.as_bytes() {
        return Ok(Value::bytes(bytes.to_vec()));
    }
    if let Def::Pointer(pointer) = &shape.def
        && let Some(pointee) = pointee_to_value(cx, peek, pointer)
    {
        return pointee;
    }
    let lang = cx.lang();
    match shape.def {
        Def::Option(_) => {
            return Ok(match peek.into_option().map_err(reflect_error)?.value() {
                Some(inner) => Value::adt(lang.some, vec![peek_to_value(cx, inner)?]),
                None => Value::adt(lang.none, Vec::new()),
            });
        }
        Def::Result(_) => {
            let result = peek.into_result().map_err(reflect_error)?;
            return Ok(match (result.ok(), result.err()) {
                (Some(ok), _) => Value::adt(lang.ok, vec![peek_to_value(cx, ok)?]),
                (_, Some(err)) => Value::adt(lang.err, vec![peek_to_value(cx, err)?]),
                (None, None) => unreachable!("a result is either ok or err"),
            });
        }
        Def::List(_) | Def::Array(_) | Def::Slice(_) => {
            let items = peek.into_list_like().map_err(reflect_error)?;
            if let Some(bytes) = items.as_bytes() {
                return Ok(Value::bytes(bytes.to_vec()));
            }
            let items = items
                .iter()
                .map(|item| peek_to_value(cx, item))
                .collect::<RunResult<_>>()?;
            return Ok(Value::list(items));
        }
        _ => {}
    }
    let ty = entry.native;
    let record = |variant: Option<&str>, fields: &[facet::Field], values: Vec<Value>| {
        let fields = fields
            .iter()
            .map(|field| Symbol::intern(field.name))
            .zip(values)
            .collect();
        Value::record(Record {
            ty,
            variant: variant.map(Symbol::intern),
            fields,
        })
    };
    match shape.ty {
        Type::User(UserType::Struct(StructType { kind, fields, .. })) => {
            let peek = peek.into_struct().map_err(reflect_error)?;
            let values = (0..fields.len())
                .map(|i| peek_to_value(cx, peek.field(i).map_err(reflect_error)?))
                .collect::<RunResult<Vec<_>>>()?;
            Ok(match kind {
                StructKind::Tuple => Value::tuple(values),
                StructKind::Unit | StructKind::Struct | StructKind::TupleStruct => {
                    record(None, fields, values)
                }
            })
        }
        Type::User(UserType::Enum(_)) => {
            let peek = peek.into_enum().map_err(reflect_error)?;
            let variant = peek.active_variant().map_err(reflect_error)?;
            let fields = variant.data.fields;
            let values = (0..fields.len())
                .map(|i| match peek.field(i).map_err(reflect_error)? {
                    Some(field) => peek_to_value(cx, field),
                    None => Err(unsupported(shape)),
                })
                .collect::<RunResult<Vec<_>>>()?;
            Ok(record(Some(variant.name), fields, values))
        }
        Type::User(UserType::Opaque) => opaque_bits(peek).ok_or_else(|| unsupported(shape)),
        _ => Err(unsupported(shape)),
    }
}

pub(super) fn is_enum_shape(shape: &'static Shape) -> bool {
    matches!(shape.ty, Type::User(UserType::Enum(_)))
}

pub(super) fn peek_enum_fields(
    cx: &dyn ConvertCx,
    peek: Peek<'_, 'static>,
) -> RunResult<(Symbol, Vec<(Symbol, Value)>)> {
    let peek = peek.into_enum().map_err(reflect_error)?;
    let variant = peek.active_variant().map_err(reflect_error)?;
    let fields: Vec<(Symbol, Value)> = (0..variant.data.fields.len())
        .map(|i| {
            let field_name = Symbol::intern(variant.data.fields[i].name);
            match peek.field(i).map_err(reflect_error)? {
                Some(field) => Ok((field_name, peek_to_value(cx, field)?)),
                None => Err(unsupported(peek.shape())),
            }
        })
        .collect::<RunResult<_>>()?;
    Ok((Symbol::intern(variant.name), fields))
}

/// The bits of a small opaque value, such as a set of bitflags, which is
/// all of it that can be shown.
///
/// Only a value as large as its alignment is read (1, 2, 4 or 8 bytes): that
/// leaves no room for padding between or after fields, so every byte of it
/// was written. A type marked plain old data is read whatever its alignment.
/// Anything else, a `(u8, u16)` pair for one, has bytes that may never have
/// been written and is not converted.
fn opaque_bits(peek: Peek<'_, 'static>) -> Option<Value> {
    let shape = peek.shape();
    let ShapeLayout::Sized(layout) = shape.layout else {
        return None;
    };
    let size = layout.size();
    if !matches!(size, 1 | 2 | 4 | 8) || (size != layout.align() && !shape.is_pod()) {
        return None;
    }
    let mut bits = [0u8; 8];
    // SAFETY: the value is `size` bytes long, and all of them are
    // initialised: its size equals its alignment, which rules out padding,
    // or the type declares itself plain old data.
    let raw = unsafe { std::slice::from_raw_parts(peek.data().as_byte_ptr(), size) };
    bits[..raw.len()].copy_from_slice(raw);
    let int = match size {
        1 => IntValue::U8(bits[0]),
        2 => IntValue::U16(u16::from_ne_bytes([bits[0], bits[1]])),
        4 => IntValue::U32(u32::from_ne_bytes([bits[0], bits[1], bits[2], bits[3]])),
        8 => IntValue::U64(u64::from_ne_bytes(bits)),
        _ => return None,
    };
    Some(Value::Int(int))
}

fn scalar_to_value(peek: Peek<'_, 'static>, scalar: ScalarType) -> RunResult<Value> {
    fn get<T: Facet<'static> + Copy>(peek: Peek<'_, 'static>) -> RunResult<T> {
        peek.get::<T>().copied().map_err(reflect_error)
    }
    Ok(match scalar {
        ScalarType::Unit => Value::Unit,
        ScalarType::Bool => Value::Bool(get(peek)?),
        ScalarType::Char => Value::str(get::<char>(peek)?.encode_utf8(&mut [0; 4])),
        ScalarType::Str | ScalarType::String | ScalarType::CowStr => {
            Value::str(peek.as_str().ok_or_else(|| unsupported(peek.shape()))?)
        }
        ScalarType::F32 => Value::Float(FloatValue::F32(get(peek)?)),
        ScalarType::F64 => Value::Float(FloatValue::F64(get(peek)?)),
        ScalarType::U8 => Value::Int(IntValue::U8(get(peek)?)),
        ScalarType::U16 => Value::Int(IntValue::U16(get(peek)?)),
        ScalarType::U32 => Value::Int(IntValue::U32(get(peek)?)),
        ScalarType::U64 => Value::Int(IntValue::U64(get(peek)?)),
        ScalarType::U128 => {
            let v = get::<u128>(peek)?;
            let v = u64::try_from(v)
                .map_err(|_| type_error(format!("{v} does not fit in a Xur integer")))?;
            Value::Int(IntValue::U64(v))
        }
        ScalarType::USize => Value::Int(IntValue::Usize(get::<usize>(peek)?)),
        ScalarType::I8 => Value::Int(IntValue::I8(get(peek)?)),
        ScalarType::I16 => Value::Int(IntValue::I16(get(peek)?)),
        ScalarType::I32 => Value::Int(IntValue::I32(get(peek)?)),
        ScalarType::I64 => Value::Int(IntValue::I64(get(peek)?)),
        ScalarType::I128 => {
            let v = get::<i128>(peek)?;
            let v = i64::try_from(v)
                .map_err(|_| type_error(format!("{v} does not fit in a Xur integer")))?;
            Value::Int(IntValue::I64(v))
        }
        ScalarType::ISize => Value::Int(IntValue::Isize(get::<isize>(peek)?)),
        _ => return Err(unsupported(peek.shape())),
    })
}
