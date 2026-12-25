//! Struct types and struct values, for functions that take or return a
//! struct by value.

use facet::Facet;
use xur_runtime::marshal::Raise;
use xur_runtime::registry::ModuleBuilder;
use xur_runtime::{OptionalArg, RunResult, RuntimeError, Value, XurList, lock};

use super::ffi;

/// A struct type under construction: `native::struct_type(fields)`, then
/// `pack`/`align`/`field_at`, then `build`. Each step returns a new builder.
#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct StructBuilder(ffi::StructBuilder);

impl std::fmt::Display for StructBuilder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("StructBuilder")
    }
}

/// A struct held by value: what a function declared to return a struct
/// returns, and what one declared to take a struct is given.
#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct StructValue(pub(super) ffi::StructValue);

impl std::fmt::Display for StructValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", ffi::Type::from(self.0.ty().clone()))
    }
}

/// What `Type::Struct(..)` holds, as a script reads it: the struct type as
/// it was described. Two struct types described alike are equal.
#[derive(Facet)]
struct StructDescription {
    /// The field types, in order.
    fields: Vec<ffi::Type>,
    /// The offset each field was given, for those given one.
    offsets: Vec<Option<u64>>,
    /// The most any field is aligned to, when the struct is packed.
    pack: Option<u64>,
    /// The least the struct is aligned to, when it is over-aligned.
    align: Option<u64>,
}

/// Converts the struct type behind `peek` to its [`StructDescription`].
pub(super) fn struct_description(
    cx: &dyn xur_runtime::convert::ConvertCx,
    peek: facet::Peek<'_, 'static>,
) -> RunResult<Value> {
    let ty: &ffi::Struct = peek.get().map_err(xur_runtime::convert::reflect_error)?;
    let bytes = |bytes: usize| bytes as u64;
    xur_runtime::convert::to_value(
        cx,
        &StructDescription {
            fields: ty.fields().to_vec(),
            offsets: (0..ty.fields().len())
                .map(|index| ty.explicit_offset(index).map(bytes))
                .collect(),
            pack: ty.pack().map(bytes),
            align: ty.min_align().map(bytes),
        },
    )
}

/// A power of two no larger than a page, as the packing and alignment of a
/// struct must be.
fn power_of_two(what: &str, bytes: i64) -> RunResult<usize> {
    match usize::try_from(bytes) {
        Ok(bytes) if bytes.is_power_of_two() && bytes <= 4096 => Ok(bytes),
        _ => Err(RuntimeError::new(format!(
            "{what}: {bytes} is not a power of two up to 4096"
        ))),
    }
}

/// The struct type behind `ty`, or an error naming what was given.
pub(super) fn struct_of(ty: ffi::Type) -> RunResult<ffi::Struct> {
    match ty {
        ffi::Type::Struct(ty) => Ok(ty),
        other => Err(RuntimeError::new(format!("`{other}` is not a struct type"))),
    }
}

/// A field index as native counts them.
fn field_index(index: i64) -> RunResult<usize> {
    usize::try_from(index).map_err(|_| RuntimeError::new(format!("{index} is not a field index")))
}

/// A field's value as xur shows it: a number, a pointer, or a nested struct.
pub(super) fn field_value(value: ffi::Value) -> FieldValue {
    match value {
        ffi::Value::Ptr(pointer) => FieldValue::Pointer(pointer as usize as u64),
        ffi::Value::Struct(value) => FieldValue::Struct(StructValue(value)),
        ffi::Value::U64(number) => FieldValue::Unsigned(number),
        scalar => match (scalar.as_i64(), scalar.as_f64()) {
            (Some(number), _) => FieldValue::Signed(number),
            (None, Some(number)) => FieldValue::Float(number),
            (None, None) => FieldValue::Signed(0),
        },
    }
}

/// What `StructValue.field` returns, before it becomes a xur value.
pub(super) enum FieldValue {
    Signed(i64),
    Unsigned(u64),
    Float(f64),
    Pointer(u64),
    Struct(StructValue),
}

impl xur_runtime::marshal::IntoXurValue for FieldValue {
    fn type_desc() -> xur_runtime::TypeDesc {
        xur_runtime::TypeDesc::union([
            xur_runtime::TypeDesc::INT,
            xur_runtime::TypeDesc::FLOAT,
            xur_runtime::TypeDesc::PTR,
            xur_runtime::TypeDesc::Shape(<StructValue as facet::Facet>::SHAPE),
        ])
    }
    fn into_xur_value(self, cx: &dyn xur_runtime::convert::ConvertCx) -> RunResult<Value> {
        Ok(match self {
            FieldValue::Signed(number) => Value::Int(number.into()),
            FieldValue::Unsigned(number) => Value::Int(number.into()),
            FieldValue::Float(number) => Value::Float(number.into()),
            FieldValue::Pointer(address) => Value::ptr(address),
            FieldValue::Struct(value) => value.into_xur_value(cx)?,
        })
    }
}

/// A xur value given for a field of native type `ty`.
pub(super) struct FieldInput(Value);

impl xur_runtime::marshal::FromValue for FieldInput {
    fn type_desc() -> xur_runtime::TypeDesc {
        <FieldValue as xur_runtime::marshal::IntoXurValue>::type_desc()
    }
    fn from_value(_cx: &dyn xur_runtime::convert::ConvertCx, value: &Value) -> RunResult<Self> {
        Ok(FieldInput(value.clone()))
    }
}

impl FieldInput {
    /// [`into_native`](Self::into_native), with an integer required to fit
    /// the width of `ty` as a call's integer arguments are.
    pub(super) fn into_checked_native(self, ty: &ffi::Type) -> RunResult<ffi::Value> {
        match &self.0 {
            Value::Int(number) => super::marshal::int_to_native(number.to_i128(), ty),
            _ => self.into_native(ty),
        }
    }

    pub(super) fn into_native(self, ty: &ffi::Type) -> RunResult<ffi::Value> {
        let mismatch = || RuntimeError::new(format!("this value is not a native `{ty}`"));
        match &self.0 {
            Value::Int(number) => ffi::Value::from_int(ty, number.to_i128()).ok_or_else(mismatch),
            Value::Bool(flag) => ffi::Value::from_int(ty, i128::from(*flag)).ok_or_else(mismatch),
            Value::Float(number) => match ty {
                ffi::Type::F32 | ffi::Type::F64 => {
                    ffi::Value::from_float(ty, number.as_f64()).ok_or_else(mismatch)
                }
                _ => Err(mismatch()),
            },
            Value::Ptr(pointer) => match ty {
                ffi::Type::Pointer => Ok(ffi::Value::Ptr(pointer.address as usize as *mut _)),
                _ => Err(mismatch()),
            },
            Value::Native(object) => object
                .with::<StructValue, _>(|value| ffi::Value::Struct(value.0.clone()))
                .ok_or_else(mismatch),
            _ => Err(mismatch()),
        }
    }
}

pub(super) fn register(native: &mut ModuleBuilder<'_>) {
    native
        .named_function("struct_type", &["fields"], |fields: Vec<ffi::Type>| {
            StructBuilder(ffi::Struct::builder().fields(fields))
        })
        // The size in bytes of a value of `ty` in this process.
        .named_function("size_of", &["ty"], |ty: ffi::Type| -> u64 {
            ty.size() as u64
        })
        // Where each field of the struct type `ty` goes, and the struct's
        // size and alignment, under `model` (this process's when not given).
        .named_function(
            "struct_layout",
            &["ty", "model"],
            |ty: ffi::Type, model: OptionalArg<ffi::DataModel>| -> Raise<ffi::StructLayout> {
                Raise(struct_of(ty).map(|ty| ty.layout(model.0.unwrap_or(ffi::DataModel::host()))))
            },
        )
        // The struct's scalars with nested structs flattened: each one's
        // offset from the start and its type.
        .named_function(
            "struct_scalars",
            &["ty", "model"],
            |ty: ffi::Type, model: OptionalArg<ffi::DataModel>| -> Raise<Vec<(u64, ffi::Type)>> {
                Raise(struct_of(ty).map(|ty| {
                    ty.scalars(model.0.unwrap_or(ffi::DataModel::host()))
                        .into_iter()
                        .map(|(offset, scalar)| (offset as u64, scalar))
                        .collect()
                }))
            },
        )
        // A struct of type `ty` holding `data`, which must be its size.
        .named_function(
            "struct_from_bytes",
            &["ty", "data"],
            |ty: ffi::Type, data: Vec<u8>| -> Raise<StructValue> {
                Raise(struct_of(ty).and_then(|ty| {
                    ffi::StructValue::new(ty, data)
                        .map(StructValue)
                        .map_err(|error| RuntimeError::new(error.to_string()))
                }))
            },
        )
        // A struct of type `ty` with its fields set, in order, to `fields`.
        .named_function(
            "struct_value",
            &["ty", "fields"],
            |ty: ffi::Type, fields: XurList| -> Raise<StructValue> {
                Raise(struct_of(ty).and_then(|ty| {
                    let fields: Vec<FieldInput> = lock(&fields.0)
                        .items
                        .iter()
                        .cloned()
                        .map(FieldInput)
                        .collect();
                    let types = ty.fields().to_vec();
                    if fields.len() != types.len() {
                        return Err(RuntimeError::new(format!(
                            "the struct has {} field(s), not {}",
                            types.len(),
                            fields.len()
                        )));
                    }
                    let mut value = ffi::StructValue::zeroed(ty);
                    for (index, (field, ty)) in fields.into_iter().zip(&types).enumerate() {
                        value
                            .set_field(index, field.into_native(ty)?)
                            .map_err(|error| RuntimeError::new(error.to_string()))?;
                    }
                    Ok(StructValue(value))
                }))
            },
        )
        // A struct of type `ty` with every byte zero.
        .named_function(
            "struct_zeroed",
            &["ty"],
            |ty: ffi::Type| -> Raise<StructValue> {
                Raise(struct_of(ty).map(|ty| StructValue(ffi::StructValue::zeroed(ty))))
            },
        );

    native.ty::<ffi::StructLayout>();
    native
        .ty::<StructBuilder>()
        // One more field, after those there are.
        .named_method(
            "field",
            &["ty"],
            |builder: &StructBuilder, ty: ffi::Type| -> StructBuilder {
                StructBuilder(builder.0.clone().field(ty))
            },
        )
        .named_method(
            "fields",
            &["types"],
            |builder: &StructBuilder, types: Vec<ffi::Type>| -> StructBuilder {
                StructBuilder(builder.0.clone().fields(types))
            },
        )
        // No padding between fields: `pack(1)`.
        .method("packed", |builder: &StructBuilder| -> StructBuilder {
            StructBuilder(builder.0.clone().packed())
        })
        .named_method(
            "pack",
            &["bytes"],
            |builder: &StructBuilder, bytes: i64| -> Raise<StructBuilder> {
                Raise(
                    power_of_two("pack", bytes)
                        .map(|bytes| StructBuilder(builder.0.clone().pack(bytes))),
                )
            },
        )
        .named_method(
            "align",
            &["bytes"],
            |builder: &StructBuilder, bytes: i64| -> Raise<StructBuilder> {
                Raise(
                    power_of_two("align", bytes)
                        .map(|bytes| StructBuilder(builder.0.clone().align(bytes))),
                )
            },
        )
        .named_method(
            "field_at",
            &["offset", "ty"],
            |builder: &StructBuilder, offset: i64, ty: ffi::Type| -> Raise<StructBuilder> {
                Raise(
                    usize::try_from(offset)
                        .ok()
                        .filter(|offset| *offset <= MAX_FIELD_OFFSET)
                        .ok_or_else(|| {
                            RuntimeError::new(format!("field_at: {offset} is not a field offset"))
                        })
                        .map(|offset| StructBuilder(builder.0.clone().field_at(offset, ty))),
                )
            },
        )
        .method("build", |builder: &StructBuilder| -> ffi::Type {
            ffi::Type::Struct(builder.0.clone().build())
        });

    native
        .ty::<StructValue>()
        .method("ty", |value: &StructValue| -> ffi::Type {
            ffi::Type::Struct(value.0.ty().clone())
        })
        .method("bytes", |value: &StructValue| -> Vec<u8> {
            value.0.bytes().to_vec()
        })
        .named_method(
            "field",
            &["index"],
            |value: &StructValue, index: i64| -> Raise<FieldValue> {
                Raise(field_index(index).and_then(|index| {
                    value
                        .0
                        .field(index)
                        .map(field_value)
                        .map_err(|error| RuntimeError::new(error.to_string()))
                }))
            },
        )
        .named_method_mut(
            "set_field",
            &["index", "value"],
            |value: &mut StructValue, index: i64, field: FieldInput| -> Raise<()> {
                Raise(field_index(index).and_then(|index| {
                    let fields = value.0.ty().fields();
                    let ty = fields.get(index).cloned().ok_or_else(|| {
                        RuntimeError::new(format!(
                            "the struct has {} field(s), not a field {index}",
                            fields.len()
                        ))
                    })?;
                    let field = field.into_native(&ty)?;
                    value
                        .0
                        .set_field(index, field)
                        .map_err(|error| RuntimeError::new(error.to_string()))
                }))
            },
        );
}

/// The furthest a field may be placed: keeps a struct's size, which is
/// allocated per value, within reason.
const MAX_FIELD_OFFSET: usize = 1 << 20;
