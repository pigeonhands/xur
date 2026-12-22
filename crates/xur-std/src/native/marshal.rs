//! Marshalling between xur values and native ones, and the call itself.

use std::ffi::CString;
use std::os::raw::c_void;

use xur_resolve::RtType;
use xur_runtime::{FloatValue, IntValue, RunResult, RuntimeError, Value};

use super::{Func, ffi};

/// Clones the `ffi::Function` out of a `Func` receiver value.
fn func_of(v: &Value) -> Option<ffi::Function> {
    match v {
        Value::Native(o) => o.with::<Func, _>(|f| f.0.clone()),
        _ => None,
    }
}

/// Marshals one xur argument into a native [`Value`](ffi::Value) of the wanted
/// type (when the signature fixes one), keeping any C buffer alive in `keep`.
fn to_native(
    arg: &Value,
    want: Option<&ffi::Type>,
    keep: &mut Vec<CString>,
    bufs: &mut Vec<Vec<u8>>,
) -> Result<ffi::Value, RuntimeError> {
    // A string (or a pointer-typed slot given a string) becomes a C buffer.
    if let Value::Str(s) = arg {
        let c = CString::new(s.as_bytes())
            .map_err(|_| RuntimeError::new("a string argument has an interior NUL byte"))?;
        let ptr = c.as_ptr() as *mut c_void;
        keep.push(c);
        return Ok(ffi::Value::Ptr(ptr));
    }
    Ok(match arg {
        Value::Unit => ffi::Value::Void,
        Value::Bool(b) => ffi::Value::I32(*b as i32),
        Value::Float(x) => match want {
            Some(ffi::Type::F32) => ffi::Value::F32(x.as_f32()),
            _ => ffi::Value::F64(x.as_f64()),
        },
        Value::Int(i) => {
            let v = i.to_i128();
            match want {
                Some(ffi::Type::I8) => ffi::Value::I8(v as i8),
                Some(ffi::Type::U8) => ffi::Value::U8(v as u8),
                Some(ffi::Type::I16) => ffi::Value::I16(v as i16),
                Some(ffi::Type::U16) => ffi::Value::U16(v as u16),
                Some(ffi::Type::I32) => ffi::Value::I32(v as i32),
                Some(ffi::Type::U32) => ffi::Value::U32(v as u32),
                Some(ffi::Type::U64) => ffi::Value::U64(v as u64),
                Some(ffi::Type::F32) => ffi::Value::F32(v as f32),
                Some(ffi::Type::F64) => ffi::Value::F64(v as f64),
                Some(ffi::Type::Pointer) => ffi::Value::Ptr(v as usize as *mut c_void),
                _ => ffi::Value::I64(v as i64),
            }
        }
        Value::Bytes(b) => {
            let bytes = b.lock().unwrap().clone();
            let ptr = bytes.as_ptr() as *mut c_void;
            bufs.push(bytes);
            ffi::Value::Ptr(ptr)
        }
        Value::Ptr(p) => ffi::Value::Ptr(*p as usize as *mut c_void),
        other => {
            return Err(RuntimeError::new(format!(
                "cannot pass a {} to a native function",
                other.kind()
            )));
        }
    })
}

/// Marshals a native return [`Value`](ffi::Value) back into a xur value.
fn from_native(v: ffi::Value) -> Result<Value, String> {
    Ok(match v {
        ffi::Value::Void => Value::Unit,
        ffi::Value::I8(n) => Value::Int(IntValue::from(n as i64)),
        ffi::Value::I16(n) => Value::Int(IntValue::from(n as i64)),
        ffi::Value::I32(n) => Value::Int(IntValue::from(n as i64)),
        ffi::Value::I64(n) => Value::Int(IntValue::from(n)),
        ffi::Value::U8(n) => Value::Int(IntValue::from(n as u64)),
        ffi::Value::U16(n) => Value::Int(IntValue::from(n as u64)),
        ffi::Value::U32(n) => Value::Int(IntValue::from(n as u64)),
        ffi::Value::U64(n) => Value::Int(IntValue::from(n)),
        ffi::Value::F32(x) => Value::Float(FloatValue::from(x as f64)),
        ffi::Value::F64(x) => Value::Float(FloatValue::from(x)),
        ffi::Value::Ptr(p) => Value::Ptr(p as usize as u64),
        ffi::Value::Struct(_) => Value::Unit,
        other => return Err(format!("native return value {other:?} has no xur form")),
    })
}

/// Maps a xur [`RtType`] (from a `bind::<fn(..) -> ..>` turbofish) to the native
/// C [`Type`](ffi::Type) it marshals as, mirroring [`to_native`]/[`from_native`]
/// (a `str`/`bytes`/`*T` is passed as a pointer, a `bool` as an `i32`).
pub(super) fn rt_to_native_type(ty: &RtType) -> Result<ffi::Type, RuntimeError> {
    use xur_resolve::{FloatKind, IntKind, PrimTy};
    Ok(match ty {
        RtType::Unit => ffi::Type::Void,
        RtType::Ptr => ffi::Type::Pointer,
        RtType::Prim(p) => match p {
            PrimTy::Bool => ffi::Type::I32,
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

/// Shared body of `call` / `call_variadic`: marshal the trailing args against
/// the function's fixed parameter types and invoke it.
pub(super) fn do_call(args: &[Value], variadic: bool) -> RunResult<Value> {
    let func = func_of(&args[0])
        .ok_or_else(|| RuntimeError::new("the receiver is not a native Function"))?;
    let params = func.signature().args().to_vec();
    let mut keep: Vec<CString> = Vec::new();
    let mut bufs: Vec<Vec<u8>> = Vec::new();
    let mut natives = Vec::with_capacity(args.len() - 1);
    for (i, arg) in args[1..].iter().enumerate() {
        natives.push(to_native(arg, params.get(i), &mut keep, &mut bufs)?);
    }
    // Safety: the signature was declared by the script; the buffers backing any
    // pointer argument outlive the call (dropped at the end of this function).
    let ret = unsafe {
        if variadic {
            func.call_variadic(&natives)
        } else {
            func.call_values(&natives)
        }
    }
    .map_err(|e| RuntimeError::new(e.to_string()))?;
    from_native(ret).map_err(RuntimeError::new)
}
