//! How a managed scalar is stored: its width, and its conversion to and from
//! a script value. Field reads and writes, invoke arguments and invoke
//! results all go through this one table, so a value is never stored with a
//! width other than the one it is read with.

use std::ffi::c_void;

use hao_il2cpp_runtime::{self as rt, ElementType};
use xur_runtime::{FloatValue, RuntimeError, Value};

/// A managed type whose value is a number or a `bool` stored inline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Scalar {
    Bool,
    I8,
    U8,
    I16,
    U16,
    I32,
    U32,
    I64,
    U64,
    F32,
    F64,
}

impl Scalar {
    /// The scalar an element type is stored as; `None` for references,
    /// structs and the types with no storage of their own.
    pub(super) fn of(element: ElementType) -> Option<Self> {
        match element {
            ElementType::Boolean => Some(Self::Bool),
            ElementType::I1 => Some(Self::I8),
            ElementType::U1 => Some(Self::U8),
            ElementType::I2 => Some(Self::I16),
            ElementType::U2 | ElementType::Char => Some(Self::U16),
            ElementType::I4 => Some(Self::I32),
            ElementType::U4 => Some(Self::U32),
            ElementType::I8 | ElementType::I => Some(Self::I64),
            ElementType::U8 | ElementType::U | ElementType::Ptr => Some(Self::U64),
            ElementType::R4 => Some(Self::F32),
            ElementType::R8 => Some(Self::F64),
            ElementType::Void
            | ElementType::String
            | ElementType::ValueType
            | ElementType::Class
            | ElementType::Var
            | ElementType::Array
            | ElementType::GenericInst
            | ElementType::Object
            | ElementType::SzArray
            | ElementType::MVar
            | ElementType::Unknown(_) => None,
        }
    }

    /// The number of bytes the value occupies.
    pub(super) fn width(self) -> usize {
        match self {
            Self::Bool | Self::I8 | Self::U8 => 1,
            Self::I16 | Self::U16 => 2,
            Self::I32 | Self::U32 | Self::F32 => 4,
            Self::I64 | Self::U64 | Self::F64 => 8,
        }
    }

    /// The value's bytes, little-endian in the low [`width`](Self::width)
    /// bytes of the result. An integer wraps to the scalar's width; a float
    /// scalar takes an integer too, and `bool` a non-zero integer. Any other
    /// kind of value is an error.
    pub(super) fn encode(self, value: &Value) -> Result<u64, RuntimeError> {
        let mismatch = || {
            RuntimeError::new(format!(
                "a {} value cannot be stored as {self:?}",
                value_kind(value)
            ))
        };
        match (self, value) {
            (Self::Bool, Value::Bool(flag)) => Ok(u64::from(*flag)),
            (Self::Bool, Value::Int(number)) => Ok(u64::from(!number.is_zero())),
            (Self::F32, Value::Float(number)) => Ok(u64::from(number.as_f32().to_bits())),
            (Self::F32, Value::Int(number)) => Ok(u64::from((number.as_f64() as f32).to_bits())),
            (Self::F64, Value::Float(number)) => Ok(number.as_f64().to_bits()),
            (Self::F64, Value::Int(number)) => Ok(number.as_f64().to_bits()),
            (Self::Bool | Self::F32 | Self::F64, _) => Err(mismatch()),
            (_, Value::Int(number)) => Ok(self.truncate(number.to_i128() as u64)),
            (_, Value::Bool(flag)) => Ok(u64::from(*flag)),
            _ => Err(mismatch()),
        }
    }

    /// The script value of the bytes [`encode`](Self::encode) describes;
    /// bytes past the scalar's width are ignored.
    pub(super) fn decode(self, bits: u64) -> Value {
        match self {
            Self::Bool => Value::Bool(bits as u8 != 0),
            Self::I8 => Value::Int((bits as i8).into()),
            Self::U8 => Value::Int((bits as u8).into()),
            Self::I16 => Value::Int((bits as i16).into()),
            Self::U16 => Value::Int((bits as u16).into()),
            Self::I32 => Value::Int((bits as i32).into()),
            Self::U32 => Value::Int((bits as u32).into()),
            Self::I64 => Value::Int((bits as i64).into()),
            Self::U64 => Value::Int(bits.into()),
            Self::F32 => Value::Float(FloatValue::F32(f32::from_bits(bits as u32))),
            Self::F64 => Value::Float(FloatValue::F64(f64::from_bits(bits))),
        }
    }

    /// `bits` with everything past the scalar's width cleared.
    fn truncate(self, bits: u64) -> u64 {
        match self.width() {
            1 => bits & 0xff,
            2 => bits & 0xffff,
            4 => bits & 0xffff_ffff,
            _ => bits,
        }
    }

    /// Reads a scalar of this width from `address`.
    ///
    /// # Safety
    /// `address` must be readable for [`width`](Self::width) bytes.
    pub(super) unsafe fn read_from(self, address: *const c_void) -> u64 {
        let mut bytes = [0u8; 8];
        // SAFETY: the caller vouches for `width` readable bytes at `address`;
        // `bytes` holds at least that many.
        unsafe {
            std::ptr::copy_nonoverlapping(address.cast::<u8>(), bytes.as_mut_ptr(), self.width());
        }
        u64::from_le_bytes(bytes)
    }
}

/// What a script calls the kind of `value`, for error messages.
fn value_kind(value: &Value) -> &'static str {
    match value {
        Value::Unit => "unit",
        Value::Bool(_) => "bool",
        Value::Int(_) => "integer",
        Value::Float(_) => "float",
        Value::Str(_) => "string",
        Value::Native(_) => "native",
        _ => "non-scalar",
    }
}

/// How a value of a managed type is held where it is stored or passed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Storage {
    /// A number or `bool`, inline.
    Scalar(Scalar),
    /// A pointer to an object (a string, class, array, ...).
    Reference,
    /// A struct that is not an enum, inline.
    Struct,
    /// Nothing: `void`.
    Void,
}

/// How a value of the `Il2CppType*` `il2cpp_type` is stored. An enum is its
/// underlying integer. `Err` names an element type with no storage known
/// here (a generic parameter, an unknown element).
pub(super) fn storage_of(
    il2cpp: &rt::Il2Cpp,
    il2cpp_type: *mut c_void,
) -> Result<Storage, RuntimeError> {
    let api = il2cpp.api();
    // SAFETY: `il2cpp_type` is an `Il2CppType*` the runtime gave for a field,
    // parameter or return type; those live as long as the runtime.
    let element = ElementType::from(unsafe { (api.il2cpp_type_get_type)(il2cpp_type) });
    if let Some(scalar) = Scalar::of(element) {
        return Ok(Storage::Scalar(scalar));
    }
    match element {
        ElementType::Void => Ok(Storage::Void),
        ElementType::String
        | ElementType::Class
        | ElementType::Object
        | ElementType::Array
        | ElementType::SzArray => Ok(Storage::Reference),
        ElementType::ValueType | ElementType::GenericInst => {
            // SAFETY: as above; the class of a type is valid or null.
            let class = unsafe { (api.il2cpp_type_get_class_or_element_class)(il2cpp_type) };
            if class.is_null() {
                return Ok(if element == ElementType::GenericInst {
                    Storage::Reference
                } else {
                    Storage::Struct
                });
            }
            // SAFETY: `class` is a non-null `Il2CppClass*` from the runtime.
            if unsafe { (api.il2cpp_class_is_enum)(class) } {
                // SAFETY: an enum class has an underlying type.
                let underlying = unsafe { (api.il2cpp_class_enum_basetype)(class) };
                // SAFETY: `underlying` is that `Il2CppType*`.
                let underlying =
                    ElementType::from(unsafe { (api.il2cpp_type_get_type)(underlying) });
                return Ok(Storage::Scalar(
                    Scalar::of(underlying).unwrap_or(Scalar::I32),
                ));
            }
            // SAFETY: `class` is a non-null `Il2CppClass*` from the runtime.
            if unsafe { (api.il2cpp_class_is_valuetype)(class) } {
                Ok(Storage::Struct)
            } else {
                Ok(Storage::Reference)
            }
        }
        ElementType::Var | ElementType::MVar | ElementType::Unknown(_) => Err(RuntimeError::new(
            format!("unsupported type (element {element})"),
        )),
        // The scalars were handled above.
        ElementType::Boolean
        | ElementType::Char
        | ElementType::I1
        | ElementType::U1
        | ElementType::I2
        | ElementType::U2
        | ElementType::I4
        | ElementType::U4
        | ElementType::I8
        | ElementType::U8
        | ElementType::R4
        | ElementType::R8
        | ElementType::Ptr
        | ElementType::I
        | ElementType::U => unreachable!("scalar element types return early"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [Scalar; 11] = [
        Scalar::Bool,
        Scalar::I8,
        Scalar::U8,
        Scalar::I16,
        Scalar::U16,
        Scalar::I32,
        Scalar::U32,
        Scalar::I64,
        Scalar::U64,
        Scalar::F32,
        Scalar::F64,
    ];

    #[test]
    fn every_scalar_reads_back_what_it_stored_at_its_own_width() {
        for scalar in ALL {
            let value = match scalar {
                Scalar::Bool => Value::Bool(true),
                Scalar::F32 | Scalar::F64 => Value::float(1.5),
                _ => Value::int(100),
            };
            let bits = scalar.encode(&value).unwrap();
            // Nothing is stored past the scalar's width.
            if scalar.width() < 8 {
                assert_eq!(bits >> (8 * scalar.width()), 0, "{scalar:?}");
            }
            let bytes = bits.to_le_bytes();
            // SAFETY: `bytes` is eight readable bytes.
            let read = unsafe { scalar.read_from(bytes.as_ptr().cast()) };
            assert_eq!(read, bits, "{scalar:?}");
            match (scalar.decode(read), value) {
                (Value::Bool(a), Value::Bool(b)) => assert_eq!(a, b),
                (Value::Int(a), Value::Int(b)) => assert_eq!(a.to_i128(), b.to_i128()),
                (Value::Float(a), Value::Float(b)) => assert_eq!(a.as_f64(), b.as_f64()),
                _ => panic!("{scalar:?} changed the kind of its value"),
            }
        }
    }

    #[test]
    fn a_narrow_integer_is_stored_in_its_own_bytes_only() {
        // A one-byte enum must not have its three neighbours overwritten.
        assert_eq!(Scalar::U8.encode(&Value::int(0x1_02)).unwrap(), 0x02);
        assert_eq!(Scalar::I16.encode(&Value::int(-1)).unwrap(), 0xffff);
        assert_eq!(Scalar::I16.width(), 2);
        let Value::Int(read) = Scalar::I16.decode(0xffff) else {
            panic!("not an integer");
        };
        assert_eq!(read.to_i128(), -1);
    }

    #[test]
    fn a_float_parameter_holds_float_bits_of_its_width() {
        let bits = Scalar::F32.encode(&Value::float(2.5)).unwrap();
        assert_eq!(bits, u64::from(2.5f32.to_bits()));
        assert_eq!(
            Scalar::F64.encode(&Value::int(3)).unwrap(),
            3.0f64.to_bits()
        );
    }

    #[test]
    fn a_value_of_the_wrong_kind_is_an_error() {
        assert!(Scalar::I32.encode(&Value::str("7")).is_err());
        assert!(Scalar::F32.encode(&Value::Bool(true)).is_err());
        assert!(Scalar::Bool.encode(&Value::float(1.0)).is_err());
        assert!(Scalar::I64.encode(&Value::Unit).is_err());
    }

    #[test]
    fn element_types_map_to_their_storage_width() {
        assert_eq!(Scalar::of(ElementType::Char), Some(Scalar::U16));
        assert_eq!(Scalar::of(ElementType::I), Some(Scalar::I64));
        assert_eq!(Scalar::of(ElementType::String), None);
        assert_eq!(Scalar::of(ElementType::ValueType), None);
    }
}
