//! Shared native save-registers hook dispatch, used by both `std::stub::coreclr`
//! (managed-method hooks) and `std::stub::hooking` (arbitrary-address / symbol
//! hooks with a xur function as the detour).
//!
//! Each hook is a `hooking` signature-aware save-registers hook
//! (`HookBuilder::detour_save_registers_call`) that owns its [`HookEntry`]. The
//! entry's [`ArgKind`]s, resolved from the xur callback's own declared
//! parameter types ([`classify_params`]), become the hook's `Signature`, so
//! hooking places every argument in its register for the platform and the
//! callback is called with typed values.
//!
//! A hook whose arguments don't all fit in registers (a struct by value, an
//! argument on the stack, an x86 convention) declares the hooked function's
//! signature instead, and is a native hook: see [`declared`].

// Not yet what makes a hook: only its tests use it.
#[allow(dead_code)]
mod callback_signature;
#[cfg(test)]
mod callback_tests;
pub(crate) mod declared;
mod entered_from;
#[cfg(any(feature = "hao-runtime", feature = "mono"))]
pub(crate) mod metadata;
#[cfg(target_arch = "x86_64")]
#[allow(dead_code)]
mod registers;
#[cfg(test)]
pub(crate) mod test_scripts;
mod value_types;

use std::ffi::c_void;
use std::ptr::NonNull;

use xur_runtime::convert::ConvertCx;
use xur_runtime::{Value, XurCallback};

pub(crate) use entered_from::EnteredFrom;

// Managed-object and System.Decimal marshalling is only meaningful for the
// managed-method hooks (`hao-runtime` and `mono` features); the generic
// address/symbol hooks used under `hooking` alone need only the
// integer/float ABI classes.
#[cfg(feature = "hao-runtime")]
use super::coreclr::{CapturedObject, ManagedObject};
#[cfg(any(feature = "hao-runtime", feature = "mono"))]
use super::managed::object::{self, ObjectValue};
#[cfg(feature = "mono")]
use super::mono::MonoObject;
#[cfg(any(feature = "hao-runtime", feature = "mono"))]
use facet::Facet;
#[cfg(any(feature = "hao-runtime", feature = "mono"))]
use xur_runtime::convert::{from_value, into_value};
#[cfg(all(feature = "hao-runtime", feature = "xur-decimal"))]
use xur_std::decimal::XurDecimal;

// `RewriteArgs` is made by the managed frontends only.
#[cfg_attr(not(any(feature = "hao-runtime", feature = "mono")), allow(dead_code))]
#[derive(Clone)]
pub(crate) enum HookEntry {
    /// Keeps the first argument (`this`) of each call, rooted, in the slot.
    #[cfg(feature = "hao-runtime")]
    Capture(&'static CapturedObject),
    Callback {
        callback: XurCallback,
        arg_kinds: Vec<ArgKind>,
    },
    // Argument-rewriting hook. The callback's declared parameter types drive
    // marshalling: each argument is read from its ABI slot into a typed xur value,
    // passed to the callback, and the (possibly modified) values it returns are
    // written back before the original runs. `arg_kinds[i]` is how parameter i
    // maps to the ABI. Fully generic: any arg rewrite lives in the callback.
    RewriteArgs {
        callback: XurCallback,
        arg_kinds: Vec<ArgKind>,
    },
}

/// A hooked call's object argument at `address`, rooted in a handle for the
/// callback (and for as long as the script keeps the value). An object that
/// can't be rooted is logged, and the callback gets a null one.
#[cfg(any(feature = "hao-runtime", feature = "mono"))]
pub(crate) fn object_argument<O: ObjectValue>(cx: &dyn ConvertCx, address: usize) -> Value {
    // SAFETY: the detour read the address from the hooked call's arguments
    // on this thread, which is the hooked method's: on CoreCLR it has been
    // in cooperative mode since, and on Mono it is attached and holds the
    // call's arguments on its stack.
    let rooted = unsafe { object::at_address::<O>(address) }.unwrap_or_else(|error| {
        crate::log_error(format_args!(
            "hook: an object argument could not be rooted ({error}); the callback gets null"
        ));
        object::null()
    });
    into_value(cx, rooted).unwrap_or(Value::Unit)
}

/// The address, right now, of the object a callback returned as `value`, to
/// write back as an argument or a result; `None` if the value is not an `O`
/// or its address can't be read.
#[cfg(any(feature = "hao-runtime", feature = "mono"))]
pub(crate) fn object_address<O: ObjectValue>(cx: &dyn ConvertCx, value: &Value) -> Option<usize> {
    let returned = from_value::<O>(cx, value).ok()?;
    object::address(&returned).ok()
}

impl HookEntry {
    /// A detour hook: `callback` gets the arguments, read by its declared
    /// parameter types, and its `Option` result overrides the return value.
    pub(crate) fn callback(callback: XurCallback) -> Result<Self, String> {
        let arg_kinds = classify_params(&callback)?;
        Ok(HookEntry::Callback {
            callback,
            arg_kinds,
        })
    }

    /// An argument-rewriting hook: `callback` returns the (possibly changed)
    /// arguments, which are written back before the original runs.
    #[cfg(any(feature = "hao-runtime", feature = "mono"))]
    pub(crate) fn rewrite_args(callback: XurCallback) -> Result<Self, String> {
        let arg_kinds = classify_params(&callback)?;
        Ok(HookEntry::RewriteArgs {
            callback,
            arg_kinds,
        })
    }
}

/// How one hooked-method parameter is passed and converted, picked from the
/// callback parameter's declared xur type. Each maps to a `hooking::ArgClass`,
/// which places it in its register for the platform; a `Decimal` is a 16-byte
/// value (two integer registers on System V, by reference on Windows x64).
#[derive(Clone, Copy)]
pub(crate) enum ArgKind {
    Int,     // int reg  <-> xur int / bool / pointer
    Float32, // SSE reg  <-> xur f32
    Float64, // SSE reg  <-> xur f64
    #[cfg(feature = "hao-runtime")]
    Managed, // int reg  <-> coreclr::ManagedObject (rooted in a handle)
    #[cfg(feature = "mono")]
    MonoObject, // int reg  <-> mono::Object (rooted in a handle)
    #[cfg(all(feature = "hao-runtime", feature = "xur-decimal"))]
    Decimal, // 2 int regs <-> std::decimal (System.Decimal, by value)
}

/// Maps each declared parameter of `callback` to its ABI slot, from the xur type
/// the parameter was written as. Native types are matched by registry id (robust
/// vs the type's def-path string). Shared by `hook` and `hook_args`.
///
/// A parameter of a type these hooks can't pass (a struct other than
/// `Decimal`, a list, …) fails, naming it: such a hook declares the hooked
/// function's signature instead.
fn classify_params(callback: &XurCallback) -> Result<Vec<ArgKind>, String> {
    // Resolve by the Rust shape, not a display name: a name match fails open
    // (a rename or a same-named type in another module → wrong id or None → the
    // arg silently classifies as `Int`), whereas the shape is the type's identity.
    #[cfg(feature = "hao-runtime")]
    let managed_id = callback.cx().registry().type_of_shape(ManagedObject::SHAPE);
    #[cfg(feature = "mono")]
    let mono_object_id = callback.cx().registry().type_of_shape(MonoObject::SHAPE);
    #[cfg(all(feature = "hao-runtime", feature = "xur-decimal"))]
    let decimal_id = callback.cx().registry().type_of_shape(XurDecimal::SHAPE);
    callback
        .param_types()
        .map(|types| {
            types
                .iter()
                .enumerate()
                .map(|(i, t)| match t {
                    Some(xur_vm::RtType::Prim(p)) => Ok(match p {
                        xur_vm::PrimTy::Float(xur_vm::FloatKind::F32) => ArgKind::Float32,
                        xur_vm::PrimTy::Float(xur_vm::FloatKind::F64) => ArgKind::Float64,
                        // Everything else arrives in an integer register. Listed
                        // exhaustively (no `_`) so a new primitive forces a choice.
                        xur_vm::PrimTy::Bool
                        | xur_vm::PrimTy::Str
                        | xur_vm::PrimTy::Bytes
                        | xur_vm::PrimTy::Int(_)
                        | xur_vm::PrimTy::Map
                        | xur_vm::PrimTy::Record
                        | xur_vm::PrimTy::Type => ArgKind::Int,
                    }),
                    #[cfg(feature = "hao-runtime")]
                    Some(xur_vm::RtType::Native { id, .. }) if Some(*id) == managed_id => {
                        Ok(ArgKind::Managed)
                    }
                    #[cfg(feature = "mono")]
                    Some(xur_vm::RtType::Native { id, .. }) if Some(*id) == mono_object_id => {
                        Ok(ArgKind::MonoObject)
                    }
                    #[cfg(all(feature = "hao-runtime", feature = "xur-decimal"))]
                    Some(xur_vm::RtType::Native { id, .. }) if Some(*id) == decimal_id => {
                        Ok(ArgKind::Decimal)
                    }
                    // Undeclared, `Any` or a pointer: an integer register.
                    None | Some(xur_vm::RtType::Any | xur_vm::RtType::Ptr) => Ok(ArgKind::Int),
                    Some(
                        other @ (xur_vm::RtType::Native { .. }
                        | xur_vm::RtType::Unit
                        | xur_vm::RtType::Tuple(_)
                        | xur_vm::RtType::List(_)
                        | xur_vm::RtType::Adt { .. }
                        | xur_vm::RtType::Fn { .. }),
                    ) => Err(format!(
                        "parameter {i} is a `{other}`, which this hook can't read from a register: \
                         declare the hooked function's signature with `hook_as::<fn(..) -> R>`"
                    )),
                })
                .collect()
        })
        .unwrap_or_else(|| Ok(Vec::new()))
}

impl ArgKind {
    /// How hooking passes a parameter of this kind.
    #[cfg(target_arch = "x86_64")]
    fn arg_class(self) -> hooking::ArgClass {
        match self {
            ArgKind::Int => hooking::ArgClass::Int,
            ArgKind::Float32 => hooking::ArgClass::F32,
            ArgKind::Float64 => hooking::ArgClass::F64,
            #[cfg(feature = "hao-runtime")]
            ArgKind::Managed => hooking::ArgClass::Ptr,
            #[cfg(feature = "mono")]
            ArgKind::MonoObject => hooking::ArgClass::Ptr,
            #[cfg(all(feature = "hao-runtime", feature = "xur-decimal"))]
            ArgKind::Decimal => hooking::ArgClass::IntPair,
        }
    }
}

impl HookEntry {
    /// The signature hooking reads each call through. The return class is
    /// `Int`: these detours never call the original, and an override's
    /// register comes from the value returned (see [`to_outcome`]).
    #[cfg(target_arch = "x86_64")]
    fn signature(&self) -> hooking::Signature {
        let args: Vec<hooking::ArgClass> = match self {
            #[cfg(feature = "hao-runtime")]
            HookEntry::Capture(_) => vec![hooking::ArgClass::Ptr],
            HookEntry::Callback { arg_kinds, .. } | HookEntry::RewriteArgs { arg_kinds, .. } => {
                arg_kinds.iter().map(|k| k.arg_class()).collect()
            }
        };
        hooking::Signature::new(args, hooking::ReturnClass::Int)
    }
}

/// Reads each hooked argument into a typed xur value. An argument passed on
/// the stack (past the saved registers) reads as zero.
#[cfg(target_arch = "x86_64")]
#[cfg_attr(
    not(any(feature = "hao-runtime", feature = "mono")),
    allow(unused_variables)
)]
fn marshal_in(arg_kinds: &[ArgKind], call: &hooking::Call<'_>, cx: &dyn ConvertCx) -> Vec<Value> {
    use hooking::ArgValue;
    arg_kinds
        .iter()
        .enumerate()
        .map(|(i, &kind)| match (kind, call.arg(i)) {
            (ArgKind::Int, Some(ArgValue::Int(n))) => Value::int(n as i64),
            (ArgKind::Int, _) => Value::int(0),
            (ArgKind::Float32, Some(ArgValue::F32(f))) => Value::float(f as f64),
            (ArgKind::Float64, Some(ArgValue::F64(f))) => Value::float(f),
            (ArgKind::Float32 | ArgKind::Float64, _) => Value::float(0.0),
            #[cfg(feature = "hao-runtime")]
            (ArgKind::Managed, arg) => object_argument::<ManagedObject>(cx, pointer_argument(arg)),
            #[cfg(feature = "mono")]
            (ArgKind::MonoObject, arg) => object_argument::<MonoObject>(cx, pointer_argument(arg)),
            #[cfg(all(feature = "hao-runtime", feature = "xur-decimal"))]
            (ArgKind::Decimal, arg) => {
                let regs = match arg {
                    Some(ArgValue::IntPair(r)) => r,
                    _ => [0, 0],
                };
                into_value(cx, XurDecimal::from_dotnet_regs(regs)).unwrap_or(Value::Unit)
            }
        })
        .collect()
}

/// A pointer argument's address; 0 for one past the saved registers.
#[cfg(all(target_arch = "x86_64", any(feature = "hao-runtime", feature = "mono")))]
fn pointer_argument(argument: Option<hooking::ArgValue>) -> usize {
    match argument {
        Some(hooking::ArgValue::Ptr(address)) => address,
        _ => 0,
    }
}

/// Writes the callback's returned values back as the call's arguments.
/// Only arguments the callback actually CHANGED are written; an argument returned
/// unchanged (the same value it was given) is left untouched, so its register
/// keeps its exact original bits rather than being round-tripped through a xur
/// type (which can be lossy, e.g. a Decimal) and corrupting the original call.
#[cfg(target_arch = "x86_64")]
#[cfg_attr(
    not(any(feature = "hao-runtime", feature = "mono")),
    allow(unused_variables)
)]
fn marshal_out(
    arg_kinds: &[ArgKind],
    inputs: &[Value],
    rets: &[Value],
    call: &hooking::Call<'_>,
    cx: &dyn ConvertCx,
) {
    use hooking::ArgValue;
    for (i, &kind) in arg_kinds.iter().enumerate() {
        // Unchanged (callback returned the same value it received) -> leave the
        // register alone. Native values (objects, Decimal) compare by Arc
        // identity, so an untouched arg is recognised and preserved exactly.
        let Some(rv) = rets.get(i) else { continue };
        if inputs.get(i) == Some(rv) {
            continue;
        }
        let value = match (kind, rv) {
            (ArgKind::Int, Value::Int(n)) => ArgValue::Int(n.to_i128() as u64),
            (ArgKind::Float32, Value::Float(f)) => ArgValue::F32(f.as_f32()),
            (ArgKind::Float64, Value::Float(f)) => ArgValue::F64(f.as_f64()),
            // An object the callback put in place of the argument is passed
            // by its address of this moment, read as the detour returns.
            #[cfg(feature = "hao-runtime")]
            (ArgKind::Managed, v) => match object_address::<ManagedObject>(cx, v) {
                Some(address) => ArgValue::Ptr(address),
                None => continue,
            },
            #[cfg(feature = "mono")]
            (ArgKind::MonoObject, v) => match object_address::<MonoObject>(cx, v) {
                Some(address) => ArgValue::Ptr(address),
                None => continue,
            },
            #[cfg(all(feature = "hao-runtime", feature = "xur-decimal"))]
            (ArgKind::Decimal, v) => match from_value::<XurDecimal>(cx, v) {
                Ok(d) => ArgValue::IntPair(d.to_dotnet_regs()),
                Err(_) => continue,
            },
            // A value of another type than the parameter's is left unwritten.
            (ArgKind::Int | ArgKind::Float32 | ArgKind::Float64, _) => continue,
        };
        // An argument on the stack can't be rewritten; the original gets it as is.
        let _ = call.set_arg(i, value);
    }
}

/// The writer every stub hook is made with: it patches the target's own
/// pages in place, so all the stub's hooks on a function go through one
/// patcher.
pub(crate) fn hook_writer() -> hooking::HookWriter<'static> {
    hooking::HookWriter::in_place()
}

/// `address` as a hook's target or detour, which can't be null.
pub(crate) fn code_address(address: *mut u8) -> Result<NonNull<c_void>, String> {
    NonNull::new(address.cast::<c_void>()).ok_or_else(|| "null address".to_owned())
}

/// Runs `entry` for one call. A panic in the argument marshalling or the xur VM
/// is caught and logged here (hooking would otherwise pass through silently),
/// and the call passes through to the original.
#[cfg(target_arch = "x86_64")]
fn dispatch(entry: &HookEntry, call: &hooking::Call<'_>) -> hooking::Outcome {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| dispatch_inner(entry, call)))
        .unwrap_or_else(|e| {
            let msg = e
                .downcast_ref::<&str>()
                .map(|s| (*s).to_string())
                .or_else(|| e.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "<non-string panic>".to_string());
            crate::log_error(format_args!(
                "hook dispatch panicked ({msg}); passing through"
            ));
            hooking::Outcome::Passthrough
        })
}

#[cfg(target_arch = "x86_64")]
fn dispatch_inner(entry: &HookEntry, call: &hooking::Call<'_>) -> hooking::Outcome {
    match entry {
        #[cfg(feature = "hao-runtime")]
        HookEntry::Capture(slot) => {
            if let Some(hooking::ArgValue::Ptr(this)) = call.arg(0) {
                // SAFETY: `this` was read from the hooked call's arguments
                // on the hooked method's own thread, in this detour.
                if let Err(error) = unsafe { slot.capture(this) } {
                    crate::log_error(format_args!("capture_this: {error}"));
                }
            }
            hooking::Outcome::Passthrough
        }
        HookEntry::Callback {
            callback,
            arg_kinds,
        } => {
            let args = marshal_in(arg_kinds, call, callback.cx());
            match callback.call(&args) {
                Ok(val) => to_outcome(val, callback.cx().lang()),
                Err(e) => {
                    crate::log_error(format_args!("hook callback error: {}", e.message()));
                    hooking::Outcome::Passthrough
                }
            }
        }
        HookEntry::RewriteArgs {
            callback,
            arg_kinds,
        } => {
            let call_args = marshal_in(arg_kinds, call, callback.cx());
            match callback.call(&call_args) {
                Ok(ret) => {
                    // The callback returns the (possibly modified) values: a tuple
                    // for several params, or a single value for one.
                    let rets: &[Value] = match &ret {
                        Value::Tuple(items) => items,
                        other => std::slice::from_ref(other),
                    };
                    marshal_out(arg_kinds, &call_args, rets, call, callback.cx());
                }
                Err(e) => {
                    crate::log_error(format_args!("hook_args callback error: {}", e.message()))
                }
            }
            hooking::Outcome::Passthrough
        }
    }
}

/// A detour's `Option` result as hooking's [`Outcome`](hooking::Outcome):
/// `None` runs the original; `Some(v)` returns `v` instead — a float in `xmm0`
/// (at its own width), an int or bool in `rax`. Any other value returns 0.
#[cfg(target_arch = "x86_64")]
fn to_outcome(result: Value, lang: &xur_resolve::LangItems) -> hooking::Outcome {
    use hooking::{Outcome, ReturnValue};
    let Value::Adt(ref adt) = result else {
        return Outcome::Passthrough;
    };
    if adt.ctor != lang.some {
        return Outcome::Passthrough;
    }
    Outcome::Return(match adt.fields.first() {
        Some(Value::Int(v)) => ReturnValue::Int(v.to_i128() as u64),
        Some(Value::Bool(b)) => ReturnValue::Int(*b as u64),
        Some(Value::Float(xur_runtime::FloatValue::F32(f))) => ReturnValue::F32(*f),
        Some(Value::Float(xur_runtime::FloatValue::F64(f))) => ReturnValue::F64(*f),
        _ => ReturnValue::Int(0),
    })
}

/// Installs a signature-aware save-registers hook on `target`, running `entry`
/// for every call, which `entered_from` says how to enter. The returned hook
/// owns the entry; it must be applied with `apply_hook()` and kept alive (or
/// leaked, to keep it for good).
#[cfg(target_arch = "x86_64")]
pub(crate) fn install(
    target: *mut u8,
    entry: HookEntry,
    entered_from: EnteredFrom,
) -> Result<hooking::SavedRegisterHook<'static>, String> {
    let signature = entry.signature();
    let target = code_address(target)?;
    // SAFETY: the caller vouches that `target` is the start of a function
    // whose arguments are the entry's, all in registers.
    unsafe {
        hooking::HookBuilder::at(target)
            .with_writer(hook_writer())
            .detour_save_registers_call(signature, move |call| {
                entered_from.run(|| dispatch(&entry, call))
            })
    }
    .map_err(|e| format!("{e}"))
}

/// Like [`install`], but resolves the target by exported symbol name instead of
/// by address (optionally within `module`).
#[cfg(target_arch = "x86_64")]
pub(crate) fn install_by_name(
    module: Option<&std::ffi::CStr>,
    symbol: &std::ffi::CStr,
    entry: HookEntry,
    entered_from: EnteredFrom,
) -> Result<hooking::SavedRegisterHook<'static>, String> {
    let signature = entry.signature();
    // SAFETY: the caller vouches that `symbol` names a function whose
    // arguments are the entry's, all in registers.
    unsafe {
        hooking::HookBuilder::symbol(module, symbol)
            .with_writer(hook_writer())
            .detour_save_registers_call(signature, move |call| {
                entered_from.run(|| dispatch(&entry, call))
            })
    }
    .map_err(|e| format!("{e}"))
}
