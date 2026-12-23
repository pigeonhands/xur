//! Script values as the native values hao takes and gives, for one managed
//! type: the C type it is stored as and what it is to managed code. Fields,
//! invoke arguments and invoke results all go through here.

use hao_il2cpp_runtime::NativeKind;
use hooking::native::{StructValue, Type, Value as NativeValue};
use xur_runtime::convert::{ConvertCx, into_value};
use xur_runtime::{FloatValue, RuntimeError, Value};

use super::types::XurUnityObject;

/// How many of a struct's bytes a script reads and writes, as an integer.
const STRUCT_BYTES_READ: usize = size_of::<i32>();
/// How many of a struct argument's bytes a script gives, as an integer.
const STRUCT_BYTES_PASSED: usize = size_of::<u64>();

/// The script value of `value`, which is a `kind`. A struct is its first 32
/// bits, or all of a smaller one, as an integer.
pub(super) fn to_script(
    cx: &dyn ConvertCx,
    value: &NativeValue,
    kind: NativeKind,
) -> Result<Value, RuntimeError> {
    match (kind, value) {
        (NativeKind::Object, NativeValue::Ptr(address)) => {
            into_value(cx, XurUnityObject::at(*address as usize))
        }
        _ => number_to_script(value, kind),
    }
}

/// [`to_script`] for anything but an object.
fn number_to_script(value: &NativeValue, kind: NativeKind) -> Result<Value, RuntimeError> {
    Ok(match value {
        NativeValue::Void => Value::Unit,
        NativeValue::F32(number) => Value::Float(FloatValue::F32(*number)),
        NativeValue::F64(number) => Value::Float(FloatValue::F64(*number)),
        NativeValue::Struct(value) => Value::Int(first_bits(value.bytes()).into()),
        NativeValue::I8(_)
        | NativeValue::U8(_)
        | NativeValue::I16(_)
        | NativeValue::U16(_)
        | NativeValue::I32(_)
        | NativeValue::U32(_)
        | NativeValue::I64(_)
        | NativeValue::Ptr(_)
            if kind == NativeKind::Boolean =>
        {
            Value::Bool(value.as_i64() != Some(0))
        }
        NativeValue::U64(number) => Value::Int((*number).into()),
        NativeValue::Ptr(address) => Value::Int((*address as u64).into()),
        NativeValue::I8(number) => Value::Int((*number).into()),
        NativeValue::U8(number) => Value::Int((*number).into()),
        NativeValue::I16(number) => Value::Int((*number).into()),
        NativeValue::U16(number) => Value::Int((*number).into()),
        NativeValue::I32(number) => Value::Int((*number).into()),
        NativeValue::U32(number) => Value::Int((*number).into()),
        NativeValue::I64(number) => Value::Int((*number).into()),
        // `Value` may gain types; none it has now is left out above.
        other => {
            return Err(RuntimeError::new(format!(
                "a script has no value for a {:?}",
                other.ty()
            )));
        }
    })
}

/// The first 32 bits of `bytes`, or all of fewer.
pub(super) fn first_bits(bytes: &[u8]) -> i32 {
    let mut first = [0; STRUCT_BYTES_READ];
    for (to, from) in first.iter_mut().zip(bytes) {
        *to = *from;
    }
    i32::from_le_bytes(first)
}

/// `value` as a number of the type `native_type`, which is a `kind`. An
/// integer wraps to the type's width; a float type takes an integer too, and
/// `bool` a non-zero integer. Any other kind of value is an error.
pub(super) fn number(
    value: &Value,
    native_type: &Type,
    kind: NativeKind,
) -> Result<NativeValue, RuntimeError> {
    let converted = match (kind, value) {
        (NativeKind::Boolean, Value::Bool(flag)) => {
            NativeValue::from_int(native_type, i128::from(*flag))
        }
        (NativeKind::Boolean, Value::Int(number)) => {
            NativeValue::from_int(native_type, i128::from(!number.is_zero()))
        }
        (NativeKind::Float, Value::Float(number)) => {
            NativeValue::from_float(native_type, number.as_f64())
        }
        (NativeKind::Float, Value::Int(number)) => {
            NativeValue::from_float(native_type, number.as_f64())
        }
        (NativeKind::Integer | NativeKind::Address, Value::Int(number)) => {
            NativeValue::from_int(native_type, number.to_i128())
        }
        (NativeKind::Integer | NativeKind::Address, Value::Bool(flag)) => {
            NativeValue::from_int(native_type, i128::from(*flag))
        }
        (
            NativeKind::Boolean
            | NativeKind::Float
            | NativeKind::Integer
            | NativeKind::Address
            | NativeKind::Nothing
            | NativeKind::Object
            | NativeKind::Struct,
            _,
        ) => None,
    };
    converted.ok_or_else(|| {
        RuntimeError::new(format!(
            "a {} value cannot be stored as `{native_type}`",
            value_kind(value)
        ))
    })
}

/// The struct `stored` with the 32 bits a script gives as `value` in place
/// of its first ones, and the rest as it was.
pub(super) fn with_first_bits(
    stored: &StructValue,
    value: &Value,
) -> Result<NativeValue, RuntimeError> {
    let bits = number(value, &Type::I32, NativeKind::Integer)?;
    let bits = bits.as_i64().unwrap_or_default().to_le_bytes();
    struct_starting_with(stored, &bits[..STRUCT_BYTES_READ])
}

/// The struct argument a script gives as an integer: its first 64 bits, with
/// zeros after them.
pub(super) fn struct_argument(
    value: &Value,
    native_type: &Type,
) -> Result<NativeValue, RuntimeError> {
    let bits = number(value, &Type::U64, NativeKind::Integer)?;
    let bits = bits.as_i64().unwrap_or_default().to_le_bytes();
    let Type::Struct(struct_type) = native_type else {
        return Err(RuntimeError::new(format!("`{native_type}` is no struct")));
    };
    let zeroed = StructValue::zeroed(struct_type.clone());
    struct_starting_with(&zeroed, &bits[..STRUCT_BYTES_PASSED])
}

/// `value` with `first` written over its first bytes, as many as it has.
fn struct_starting_with(value: &StructValue, first: &[u8]) -> Result<NativeValue, RuntimeError> {
    let mut bytes = value.bytes().to_vec();
    for (to, from) in bytes.iter_mut().zip(first) {
        *to = *from;
    }
    StructValue::new(value.ty().clone(), bytes)
        .map(NativeValue::Struct)
        .map_err(|error| RuntimeError::new(error.to_string()))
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

#[cfg(test)]
mod tests {
    use hooking::native::Struct;

    use super::*;

    fn integer(value: &Value) -> i128 {
        match value {
            Value::Int(number) => number.to_i128(),
            other => panic!("not an integer: {}", other.kind()),
        }
    }

    #[test]
    fn every_number_reads_back_what_it_was_stored_as() {
        for native_type in [
            Type::I8,
            Type::U8,
            Type::I16,
            Type::U16,
            Type::I32,
            Type::U32,
            Type::I64,
            Type::U64,
        ] {
            let kind = NativeKind::Integer;
            let stored = number(&Value::int(100), &native_type, kind).unwrap();
            assert_eq!(stored.ty(), native_type);
            assert_eq!(integer(&number_to_script(&stored, kind).unwrap()), 100);
        }
        for native_type in [Type::F32, Type::F64] {
            let kind = NativeKind::Float;
            let stored = number(&Value::float(1.5), &native_type, kind).unwrap();
            assert_eq!(stored.ty(), native_type);
            match number_to_script(&stored, kind).unwrap() {
                Value::Float(read) => assert_eq!(read.as_f64(), 1.5),
                other => panic!("not a float: {}", other.kind()),
            }
        }
        let address = number(&Value::int(0x1000), &Type::Pointer, NativeKind::Address).unwrap();
        let read = number_to_script(&address, NativeKind::Address).unwrap();
        assert_eq!(integer(&read), 0x1000);
    }

    #[test]
    fn a_bool_is_a_byte_that_is_0_or_1() {
        let stored = |value| number(&value, &Type::U8, NativeKind::Boolean).unwrap();
        assert_eq!(stored(Value::Bool(true)), NativeValue::U8(1));
        assert_eq!(stored(Value::int(256)), NativeValue::U8(1));
        assert_eq!(stored(Value::int(0)), NativeValue::U8(0));
        let read = |byte| number_to_script(&NativeValue::U8(byte), NativeKind::Boolean).unwrap();
        assert!(matches!(read(2), Value::Bool(true)));
        assert!(matches!(read(0), Value::Bool(false)));
    }

    #[test]
    fn an_integer_wraps_to_its_type() {
        let stored = |value, ty| number(&Value::int(value), &ty, NativeKind::Integer).unwrap();
        assert_eq!(stored(0x1_02, Type::U8), NativeValue::U8(2));
        assert_eq!(stored(-1, Type::I16), NativeValue::I16(-1));
        assert_eq!(stored(-1, Type::U64), NativeValue::U64(u64::MAX));
        let read = number_to_script(&NativeValue::U64(u64::MAX), NativeKind::Integer).unwrap();
        assert_eq!(integer(&read), i128::from(u64::MAX));
    }

    #[test]
    fn a_float_takes_an_integer_too() {
        let stored = number(&Value::int(3), &Type::F64, NativeKind::Float).unwrap();
        assert_eq!(stored, NativeValue::F64(3.0));
    }

    #[test]
    fn a_value_of_the_wrong_kind_is_an_error() {
        for (value, native_type, kind) in [
            (Value::str("7"), Type::I32, NativeKind::Integer),
            (Value::Bool(true), Type::F32, NativeKind::Float),
            (Value::float(1.0), Type::U8, NativeKind::Boolean),
            (Value::Unit, Type::I64, NativeKind::Integer),
        ] {
            let error = number(&value, &native_type, kind).unwrap_err();
            assert!(error.message().contains("cannot be stored as"));
        }
    }

    #[test]
    fn a_struct_argument_is_the_integers_64_bits_and_then_zeros() {
        let bytes_of = |size: usize| {
            let fields = vec![Type::U8; size];
            let ty = Type::from(Struct::builder().fields(fields).build());
            match struct_argument(&Value::int(-2), &ty).unwrap() {
                NativeValue::Struct(value) => value.bytes().to_vec(),
                other => panic!("{other:?}"),
            }
        };
        assert_eq!(bytes_of(3), [0xfe, 0xff, 0xff]);
        let mut whole = [0u8; 20];
        whole[0] = 0xfe;
        whole[1..8].fill(0xff);
        assert_eq!(bytes_of(20), whole);
    }

    #[test]
    fn a_struct_is_its_first_32_bits_to_a_script() {
        let pair = Struct::builder().fields([Type::U32, Type::U32]).build();
        let stored = StructValue::new(pair, vec![1, 0, 0, 0, 9, 9, 9, 9]).unwrap();
        let read =
            |value: &NativeValue| integer(&number_to_script(value, NativeKind::Struct).unwrap());
        assert_eq!(read(&NativeValue::Struct(stored.clone())), 1);
        let written = with_first_bits(&stored, &Value::int(-7)).unwrap();
        assert_eq!(read(&written), -7);
        let NativeValue::Struct(written) = written else {
            panic!("not a struct");
        };
        assert_eq!(written.bytes()[4..], [9; 4]);
        // A struct smaller than that is all of it.
        let byte = Struct::builder().field(Type::U8).build();
        let byte = StructValue::new(byte, vec![0xff]).unwrap();
        assert_eq!(read(&NativeValue::Struct(byte)), 255);
    }
}
