//! Script functions as native function pointers: [`Callback`].
//!
//! A runtime error in the script function can't unwind through the native
//! code that called it. The callback returns zero and the error is kept for
//! the [`NativeCall`] the thread is in, which raises it once the native
//! function has returned. A callback called outside of one, such as on a
//! thread native code started, has its error reported by the host.

use std::cell::RefCell;
use std::sync::Arc;

use facet::Facet;
use xur_resolve::{IntKind, PrimTy, RtType};
use xur_runtime::convert::ConvertCx;
use xur_runtime::marshal::{FromValue, IntoXurValue, XurCallback};
use xur_runtime::registry::ModuleBuilder;
use xur_runtime::{
    FloatValue, IntValue, OptionalArg, Pointee, Pointer, RunResult, RuntimeError, Value,
};

use super::marshal::rt_to_native_type;
use super::structs::{FieldInput, StructValue};
use super::{FnSig, Signature, ffi};

/// A native function pointer that runs a script function. The pointer is
/// valid while a clone of this is alive.
#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct Callback(Arc<ffi::Callback>);

impl std::fmt::Display for Callback {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Callback {}", self.0.signature())
    }
}

impl Callback {
    /// The function pointer.
    pub(super) fn pointer(&self) -> *mut std::ffi::c_void {
        self.0.as_ptr().cast_mut()
    }
}

thread_local! {
    /// The native calls the thread is in, innermost last, each with the
    /// error a callback raised during it.
    static CALLS: RefCell<Vec<Option<RuntimeError>>> = const { RefCell::new(Vec::new()) };
}

/// A call into native code from a script, which raises the error of a
/// callback run during it.
pub(super) struct NativeCall(());

impl NativeCall {
    pub(super) fn enter() -> Self {
        CALLS.with_borrow_mut(|calls| calls.push(None));
        Self(())
    }

    /// Ends the call: the first error a callback raised during it, if any.
    pub(super) fn finish(self) -> RunResult<()> {
        std::mem::forget(self);
        match CALLS.with_borrow_mut(Vec::pop).flatten() {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    /// Whether a callback already failed during the thread's innermost call.
    fn has_failed() -> bool {
        CALLS.with_borrow(|calls| matches!(calls.last(), Some(Some(_))))
    }

    /// Keeps `error` for the thread's innermost call, or gives it back if
    /// the thread is in none.
    fn fail(error: RuntimeError) -> Result<(), RuntimeError> {
        CALLS.with_borrow_mut(|calls| match calls.last_mut() {
            Some(kept) => {
                *kept = Some(error);
                Ok(())
            }
            None => Err(error),
        })
    }
}

impl Drop for NativeCall {
    fn drop(&mut self) {
        CALLS.with_borrow_mut(Vec::pop);
    }
}

/// How a native argument is shown to the script function.
#[derive(Clone, Copy)]
enum Shown {
    /// By its native type, at that type's width.
    AsPassed,
    /// An integer of this kind: `usize` and `u64` are the same native type.
    Int(IntKind),
    Bool,
    /// A pointer to this.
    Pointer(Pointee),
}

/// `argument` as the script function sees it.
fn to_script(cx: &dyn ConvertCx, argument: ffi::Value, shown: Shown) -> RunResult<Value> {
    let integer = argument.as_i128();
    match (shown, integer) {
        (Shown::Bool, Some(number)) => return Ok(Value::Bool(number != 0)),
        (Shown::Int(kind), Some(number)) => {
            if let Some(number) = IntValue::as_type(number, kind) {
                return Ok(Value::Int(number));
            }
        }
        _ => {}
    }
    Ok(match argument {
        ffi::Value::Void => Value::Unit,
        ffi::Value::I8(number) => Value::Int(IntValue::I8(number)),
        ffi::Value::U8(number) => Value::Int(IntValue::U8(number)),
        ffi::Value::I16(number) => Value::Int(IntValue::I16(number)),
        ffi::Value::U16(number) => Value::Int(IntValue::U16(number)),
        ffi::Value::I32(number) => Value::Int(IntValue::I32(number)),
        ffi::Value::U32(number) => Value::Int(IntValue::U32(number)),
        ffi::Value::I64(number) => Value::Int(IntValue::I64(number)),
        ffi::Value::U64(number) => Value::Int(IntValue::U64(number)),
        ffi::Value::F32(number) => Value::Float(FloatValue::from(number)),
        ffi::Value::F64(number) => Value::Float(FloatValue::from(number)),
        ffi::Value::Ptr(pointer) => {
            let pointer = Pointer::untyped(pointer as usize as u64);
            Value::Ptr(match shown {
                Shown::Pointer(pointee) => pointer.typed(pointee),
                Shown::AsPassed | Shown::Int(_) | Shown::Bool => pointer,
            })
        }
        ffi::Value::Struct(value) => StructValue(value).into_xur_value(cx)?,
        other => {
            return Err(RuntimeError::new(format!(
                "a native `{}` argument has no xur form",
                other.ty()
            )));
        }
    })
}

/// What the script function returned as a native `ty`. A callback that
/// returns nothing to native code may return anything, and `Ok(value)` is
/// its value, so that the function can use `?`.
fn to_native(cx: &dyn ConvertCx, returned: &Value, ty: &ffi::Type) -> RunResult<ffi::Value> {
    if *ty == ffi::Type::Void {
        return Ok(ffi::Value::Void);
    }
    let returned = match returned {
        Value::Adt(result) if result.ctor == cx.lang().ok => {
            result.fields.first().unwrap_or(&Value::Unit)
        }
        other => other,
    };
    let value = FieldInput::from_value(cx, returned)?
        .into_checked_native(ty)
        .ok()
        // A struct of another type.
        .filter(|value| value.ty() == *ty);
    value.ok_or_else(|| {
        let shown = match returned {
            Value::Int(number) => number.to_string(),
            other => format!("a {}", other.kind()),
        };
        RuntimeError::new(format!(
            "the callback returned {shown}, which is not a native `{ty}`"
        ))
    })
}

/// A value of all zero bytes, for native code when there is no result.
fn zero(ty: &ffi::Type) -> ffi::Value {
    match ty {
        ffi::Type::Struct(ty) => ffi::Value::Struct(ffi::StructValue::zeroed(ty.clone())),
        ty => ffi::Value::from_int(ty, 0).unwrap_or(ffi::Value::Void),
    }
}

/// Runs `function` with the native `arguments`.
fn run(
    function: &XurCallback,
    shown: &[Shown],
    arguments: &ffi::CallbackArgs<'_>,
) -> RunResult<ffi::Value> {
    let values = (0..arguments.len())
        .map(|index| {
            let shown = shown.get(index).copied().unwrap_or(Shown::AsPassed);
            to_script(function.cx(), arguments.value(index), shown)
        })
        .collect::<RunResult<Vec<_>>>()?;
    let returned = function.call_raising_err(&values)?;
    to_native(function.cx(), &returned, arguments.signature().ret())
}

/// A callback of `signature` that runs `function`, its arguments shown as
/// `shown` says and as they are passed past its end.
fn build(
    signature: ffi::Signature,
    flavor: ffi::abi::Flavor,
    shown: Vec<Shown>,
    function: XurCallback,
) -> Result<Callback, String> {
    let handler = move |arguments: &ffi::CallbackArgs<'_>| {
        let nothing = || zero(arguments.signature().ret());
        if NativeCall::has_failed() {
            return nothing();
        }
        run(&function, &shown, arguments).unwrap_or_else(|error| {
            if let Err(error) = NativeCall::fail(error) {
                function.report_error(&error);
            }
            nothing()
        })
    };
    ffi::Callback::builder()
        .signature(signature)
        .flavor(flavor)
        .build(handler)
        .map(|callback| Callback(Arc::new(callback)))
        .map_err(|error| error.to_string())
}

/// The native type of `ty` in a callback's signature, and how an argument of
/// it is shown.
fn declared(ty: &RtType) -> Result<(ffi::Type, Shown), String> {
    let shown = match ty {
        RtType::Prim(prim @ (PrimTy::Str | PrimTy::Bytes)) => {
            return Err(format!(
                "native code passes a callback a pointer, not a `{}`: declare it `*u8`",
                prim.name()
            ));
        }
        RtType::Prim(PrimTy::Bool) => Shown::Bool,
        RtType::Prim(PrimTy::Int(kind)) => Shown::Int(*kind),
        RtType::Ptr(pointee) => Shown::Pointer(Pointee::of(pointee)),
        _ => Shown::AsPassed,
    };
    let native = rt_to_native_type(ty).map_err(|error| error.to_string())?;
    Ok((native, shown))
}

/// A callback whose signature is a `fn(A, ..) -> R` turbofish.
fn typed(
    signature: &FnSig,
    conv: Option<ffi::CallConv>,
    function: XurCallback,
) -> Result<Callback, String> {
    let (types, shown): (Vec<_>, Vec<_>) = signature
        .params
        .iter()
        .map(declared)
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .unzip();
    let native = ffi::Signature::builder()
        .args(types)
        .ret(declared(&signature.ret)?.0)
        .conv(conv.unwrap_or_default())
        .build()
        .map_err(|error| error.to_string())?;
    build(native, ffi::abi::Flavor::host(), shown, function)
}

pub(super) fn register(native: &mut ModuleBuilder<'_>) {
    native
        .ty::<Callback>()
        // A callback of a signature built at runtime, called by code of
        // `flavor`'s compiler: this process's own when not given.
        .named_function(
            "new",
            &["signature", "function", "flavor"],
            |signature: Signature,
             function: XurCallback,
             flavor: OptionalArg<ffi::abi::Flavor>|
             -> Result<Callback, String> {
                let flavor = flavor.0.unwrap_or(ffi::abi::Flavor::host());
                build(signature.0, flavor, Vec::new(), function)
            },
        )
        // The function pointer, valid while the callback is alive.
        .method("address", |callback: &Callback| -> u64 {
            callback.pointer() as usize as u64
        })
        // The function pointer, valid for the rest of the process.
        .method("leak", |callback: &Callback| -> u64 {
            std::mem::forget(callback.clone());
            callback.pointer() as usize as u64
        })
        .method("signature", |callback: &Callback| -> Signature {
            Signature(callback.0.signature().clone())
        })
        .method("flavor", |callback: &Callback| -> ffi::abi::Flavor {
            callback.0.flavor()
        });
    // The typed form: the signature is the `fn(..) -> ..` turbofish, as for
    // `Lib.bind`.
    native.named_function(
        "callback",
        &["function", "conv", "signature"],
        |function: XurCallback,
         conv: OptionalArg<ffi::CallConv>,
         signature: FnSig|
         -> Result<Callback, String> { typed(&signature, conv.0, function) },
    );
}
