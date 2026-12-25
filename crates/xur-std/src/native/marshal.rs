//! Marshalling between xur values and native ones, and the call itself.

use std::ffi::CString;
use std::os::raw::c_void;
use std::sync::{Arc, Mutex, MutexGuard};

use xur_resolve::RtType;
use xur_runtime::convert::ConvertCx;
use xur_runtime::marshal::IntoXurValue;
use xur_runtime::{FloatValue, IntValue, RunResult, RuntimeError, Value, lock};

use super::callback::{Callback, NativeCall};
use super::structs::StructValue;
use super::{Func, ffi};

/// Copies the `Func` out of a receiver value.
fn func_of(receiver: &Value) -> Option<Func> {
    match receiver {
        Value::Native(object) => object.with::<Func, _>(Func::clone),
        _ => None,
    }
}

/// A `bytes` argument's buffer, locked for the call.
type LockedBytes<'call> = (&'call Arc<Mutex<Vec<u8>>>, MutexGuard<'call, Vec<u8>>);

/// What the pointer arguments of one call point into, kept until the call
/// returns.
#[derive(Default)]
struct CallBuffers<'call> {
    /// The NUL-terminated copy of each `str` argument.
    strings: Vec<CString>,
    /// Each `bytes` argument's buffer, locked so the function reads and
    /// writes the script's own bytes. A buffer passed twice is locked once.
    locked: Vec<LockedBytes<'call>>,
}

impl<'call> CallBuffers<'call> {
    /// The address of `buffer`'s bytes, which stay put while it is locked.
    fn bytes_pointer(&mut self, buffer: &'call Arc<Mutex<Vec<u8>>>) -> *mut c_void {
        let position = self
            .locked
            .iter()
            .position(|(seen, _)| Arc::ptr_eq(seen, buffer));
        let index = position.unwrap_or_else(|| {
            self.locked.push((buffer, lock(buffer)));
            self.locked.len() - 1
        });
        self.locked[index].1.as_mut_ptr().cast()
    }
}

/// The integer `value` as a value of native type `ty`. It must fit the
/// type's width, read as signed or unsigned: `-1` and `255` both fill a
/// `uint8_t`, `256` does not.
pub(super) fn int_to_native(value: i128, ty: &ffi::Type) -> RunResult<ffi::Value> {
    let bits = match ty {
        ffi::Type::I8 | ffi::Type::U8 => 8,
        ffi::Type::I16 | ffi::Type::U16 => 16,
        ffi::Type::I32 | ffi::Type::U32 => 32,
        ffi::Type::I64 | ffi::Type::U64 => 64,
        ffi::Type::Pointer => usize::BITS,
        // An integer given for a float parameter is converted. `Void`,
        // structs, and any type the non-exhaustive enum gains later have no
        // width to check: `from_int` below says whether an integer can
        // stand for them at all.
        _ => 0,
    };
    if bits != 0 {
        let lowest = -(1i128 << (bits - 1));
        let highest = (1i128 << bits) - 1;
        if !(lowest..=highest).contains(&value) {
            return Err(RuntimeError::new(format!(
                "{value} does not fit the native `{ty}` argument"
            )));
        }
    }
    ffi::Value::from_int(ty, value)
        .ok_or_else(|| RuntimeError::new(format!("cannot pass an integer as a native `{ty}`")))
}

/// Marshals one xur argument into a native value of the type the signature
/// fixes for it (`None` for the extra arguments of a variadic call, which
/// take C's default promotions).
fn to_native<'call>(
    argument: &'call Value,
    declared: Option<&ffi::Type>,
    buffers: &mut CallBuffers<'call>,
) -> RunResult<ffi::Value> {
    Ok(match argument {
        Value::Unit => ffi::Value::Void,
        // A string becomes a C buffer that lives for the call.
        Value::Str(text) => {
            let text = CString::new(text.as_bytes())
                .map_err(|_| RuntimeError::new("a string argument has an interior NUL byte"))?;
            let pointer = text.as_ptr() as *mut c_void;
            buffers.strings.push(text);
            ffi::Value::Ptr(pointer)
        }
        Value::Bool(flag) => match declared {
            Some(ty) => int_to_native(i128::from(*flag), ty)?,
            None => ffi::Value::I32(i32::from(*flag)),
        },
        Value::Float(number) => {
            let converted = declared.and_then(|ty| match ty {
                ffi::Type::F32 | ffi::Type::F64 => ffi::Value::from_float(ty, number.as_f64()),
                // Left as a double: the call reports the mismatch.
                _ => None,
            });
            converted.unwrap_or(ffi::Value::F64(number.as_f64()))
        }
        Value::Int(number) => int_to_native(number.to_i128(), declared.unwrap_or(&ffi::Type::I64))?,
        Value::Bytes(buffer) => ffi::Value::Ptr(buffers.bytes_pointer(buffer)),
        Value::Ptr(pointer) => ffi::Value::Ptr(pointer.address as usize as *mut c_void),
        Value::Native(object) => {
            let structure = object.with(|value: &StructValue| ffi::Value::Struct(value.0.clone()));
            // The caller holds the callback in its arguments for the call.
            let callback = || object.with(|value: &Callback| ffi::Value::Ptr(value.pointer()));
            structure
                .or_else(callback)
                .ok_or_else(|| RuntimeError::new("cannot pass this object to a native function"))?
        }
        other => {
            return Err(RuntimeError::new(format!(
                "cannot pass a {} to a native function",
                other.kind()
            )));
        }
    })
}

/// Marshals a native return value back into a xur value. `as_bool` is set
/// for a function declared to return `bool`.
fn from_native(cx: &dyn ConvertCx, value: ffi::Value, as_bool: bool) -> RunResult<Value> {
    if as_bool {
        return match value.as_i64() {
            Some(number) => Ok(Value::Bool(number != 0)),
            None => Err(RuntimeError::new(format!(
                "a native `{}` return value is not a bool",
                value.ty()
            ))),
        };
    }
    Ok(match value {
        ffi::Value::Void => Value::Unit,
        ffi::Value::Ptr(pointer) => Value::ptr(pointer as usize as u64),
        // Kept unsigned: `as_i64` would show the top half as negative.
        ffi::Value::U64(number) => Value::Int(IntValue::from(number)),
        ffi::Value::Struct(value) => StructValue(value).into_xur_value(cx)?,
        scalar => match (scalar.as_i64(), scalar.as_f64()) {
            (Some(number), _) if scalar.ty().is_signed() => Value::Int(IntValue::from(number)),
            (Some(number), _) => Value::Int(IntValue::from(number as u64)),
            (None, Some(number)) => Value::Float(FloatValue::from(number)),
            (None, None) => {
                return Err(RuntimeError::new(format!(
                    "a native `{}` return value has no xur form",
                    scalar.ty()
                )));
            }
        },
    })
}

/// Maps a xur [`RtType`] (from a `bind::<fn(..) -> ..>` turbofish) to the
/// native C type it marshals as: a `str`, `bytes` or `*T` is passed as a
/// pointer, a `bool` as C's one-byte `bool`.
pub(super) fn rt_to_native_type(ty: &RtType) -> Result<ffi::Type, RuntimeError> {
    use xur_resolve::{FloatKind, IntKind, PrimTy};
    Ok(match ty {
        RtType::Unit => ffi::Type::Void,
        RtType::Ptr(_) => ffi::Type::Pointer,
        RtType::Prim(p) => match p {
            PrimTy::Bool => ffi::Type::U8,
            PrimTy::Str | PrimTy::Bytes => ffi::Type::Pointer,
            PrimTy::Int(k) => match k {
                IntKind::I8 => ffi::Type::I8,
                IntKind::I16 => ffi::Type::I16,
                IntKind::I32 => ffi::Type::I32,
                IntKind::I64 => ffi::Type::I64,
                IntKind::Isize => ffi::Type::isize(),
                IntKind::U8 => ffi::Type::U8,
                IntKind::U16 => ffi::Type::U16,
                IntKind::U32 => ffi::Type::U32,
                IntKind::U64 => ffi::Type::U64,
                IntKind::Usize => ffi::Type::usize(),
            },
            PrimTy::Float(FloatKind::F32) => ffi::Type::F32,
            PrimTy::Float(FloatKind::F64) => ffi::Type::F64,
            PrimTy::Map | PrimTy::Record | PrimTy::Type => {
                return Err(RuntimeError::new(format!(
                    "`{}` has no native-FFI representation",
                    p.name()
                )));
            }
        },
        other => {
            return Err(RuntimeError::new(format!(
                "`{other:?}` has no native-FFI representation (use a scalar, str, bytes or *T)"
            )));
        }
    })
}

/// Whether a turbofish return type is `bool`, which comes back from the
/// call as a byte.
pub(super) fn is_bool(ty: &RtType) -> bool {
    matches!(ty, RtType::Prim(xur_resolve::PrimTy::Bool))
}

/// Shared body of `call` / `call_variadic`: marshal the trailing args against
/// the function's fixed parameter types and invoke it. An error raised in a
/// [`Callback`] it ran is the call's.
pub(super) fn do_call(cx: &dyn ConvertCx, args: &[Value], variadic: bool) -> RunResult<Value> {
    let func = args
        .first()
        .and_then(func_of)
        .ok_or_else(|| RuntimeError::new("the receiver is not a native Function"))?;
    let declared = func.function.signature().args();
    let mut buffers = CallBuffers::default();
    let mut natives = Vec::with_capacity(args.len() - 1);
    for (index, argument) in args[1..].iter().enumerate() {
        natives.push(to_native(argument, declared.get(index), &mut buffers)?);
    }
    let call = NativeCall::enter();
    // SAFETY: the script declared the signature and vouches for it, as the
    // module's contract says. Every pointer argument made here points into
    // `buffers`, which lives (and keeps each `bytes` buffer locked, so it is
    // neither moved nor touched by another thread) until after the call.
    let returned = unsafe {
        if variadic {
            func.function.call_variadic(&natives)
        } else {
            func.function.call_values(&natives)
        }
    };
    drop(buffers);
    call.finish()?;
    let returned = returned.map_err(|error| RuntimeError::new(error.to_string()))?;
    from_native(cx, returned, func.returns_bool)
}
