//! Hooks on CoreCLR's compiled methods.
//!
//! A method patched to jump straight into native code leaves a frame the
//! collector can't see past: a collection the callback causes misses every
//! reference the method's callers hold. So the method jumps to a managed one
//! that hao-runtime makes for the hook
//! ([`managed_detour`](hao_runtime::hook::managed_detour)), of the signature
//! the runtime says the method has, and that calls the callback as a P/Invoke
//! does. The callback then runs outside managed code, where it may call
//! anything and take its time.
//!
//! The runtime also keeps the objects the call passes in place meanwhile, and
//! runs the original once the callback's frames are gone. An object a script
//! returns or puts in an argument goes back in its handle, never as an
//! address, which could be out of date by the time it is written.
//!
//! The runtime gives no signature for a generic method and some methods of
//! generic types. A hook on one jumps straight to native code, and
//! [`warn_of_unseen_frames`] says so.

use std::collections::BTreeSet;
use std::ffi::c_void;
use std::sync::Mutex;

use hao_runtime::hook::{CallOutcome, HookedCall};
use hao_runtime::{OriginalArgument, OriginalOutcome, OriginalResult};
use hooking::native::{Type, Value};
use hooking::{Hook, HookTarget};
use xur_runtime::Value as XurValue;
use xur_runtime::convert::ConvertCx;

use super::declared::{Conversion, DeclaredHook, Mode, Param, overriding};
use crate::stub::managed::hooked_original::{Ended, Returned, handle_of, object};

/// The ways back to their methods' own code of these hooks.
static ORIGINALS: Mutex<BTreeSet<usize>> = Mutex::new(BTreeSet::new());

/// Whether `original` is the way back of one of these hooks. Its callback is
/// outside managed code, and code of the runtime's that is jumped to from
/// there, and not called through the runtime, runs unknown to the collector.
pub(super) fn is_original(original: usize) -> bool {
    xur_runtime::lock(&ORIGINALS).contains(&original)
}

/// The signature of the CoreCLR method with code at `code`: `None` when no
/// CoreCLR is attached or the address isn't in a method's code, and why there
/// is none for a method.
pub(super) fn signature_at(code: usize) -> Option<Result<hooking::native::Signature, String>> {
    let runtime = crate::stub::managed::runtime().ok()?;
    if runtime.backend() != hao_runtime::Backend::CoreClr {
        return None;
    }
    match runtime.native_signature(code) {
        Ok(signature) => Some(Ok(signature)),
        Err(hao_runtime::Error::NotFound(_)) => None,
        Err(error) => Some(Err(error.to_string())),
    }
}

/// Says that the callback of a hook on `what` must not cause a collection:
/// the runtime gives no signature for it, for the reason `why`.
pub(super) fn warn_of_unseen_frames(what: &str, why: &str) {
    crate::log_warning(format_args!(
        "hook on {what}: its callback must not call game code that allocates, which can corrupt \
         the method's callers ({why})"
    ));
}

/// Makes `hook`, with its types as the runtime passes them and returning
/// `ret`, on the method with code at `target`.
pub(super) fn install(
    target: HookTarget,
    hook: DeclaredHook,
    ret: Param,
) -> Result<Hook<'static>, String> {
    let runtime = crate::stub::managed::runtime().map_err(|error| error.to_string())?;
    let shape = (hook.mode == Mode::CallObject).then(|| hook.shape_of_managed_calls(&ret));
    let detour = runtime
        .managed_detour(target.address(), move |call| match &shape {
            Some(shape) => super::call_object::dispatch_managed(shape, &hook.callback, call),
            None => dispatch(&hook, &ret, call),
        })
        .map_err(|error| error.to_string())?;
    // SAFETY: the detour was made for the method with the target's code.
    unsafe {
        let hook = hooking::HookBuilder::at(target)
            .with_writer(super::hook_writer())
            .detour_raw(detour.entry())
            .map_err(|error| error.to_string())?;
        let original = hook.original_function();
        xur_runtime::lock(&ORIGINALS).insert(original.as_ptr() as usize);
        detour.set_original(original);
        Ok(hook)
    }
}

/// Runs the callback of `hook` for one call.
fn dispatch(hook: &DeclaredHook, ret: &Param, call: &mut HookedCall<'_>) -> CallOutcome {
    let cx = hook.callback.cx();
    let inputs = arguments(&hook.params, cx, call);
    let result = match hook.callback.call(&inputs) {
        Ok(result) => result,
        Err(error) => {
            crate::log_error(format_args!("hook callback error: {}", error.message()));
            return CallOutcome::Resume;
        }
    };
    match hook.mode {
        // Not reached for `CallObject`, which has a shape.
        Mode::Detour | Mode::CallObject => overriding(cx, result)
            .and_then(|value| returning(ret, cx, call, &value))
            .unwrap_or(CallOutcome::Resume),
        Mode::RewriteArgs => {
            // The callback returns a tuple of the arguments, or the one
            // argument itself.
            let outputs: &[XurValue] = match &result {
                XurValue::Tuple(items) => items,
                other => std::slice::from_ref(other),
            };
            for (index, (param, output)) in hook.params.iter().zip(outputs).enumerate() {
                // One returned unchanged is left as it is, bit for bit, and
                // so is one of another type than the method's.
                if inputs.get(index) == Some(output) {
                    continue;
                }
                if let Err(why) = set_argument(param, cx, call, index, output) {
                    crate::log_error(format_args!("hook_args: {why}"));
                }
            }
            CallOutcome::Resume
        }
    }
}

/// The call's arguments as script values.
pub(super) fn arguments(
    params: &[Param],
    cx: &dyn ConvertCx,
    call: &HookedCall<'_>,
) -> Vec<XurValue> {
    params
        .iter()
        .enumerate()
        .map(|(index, param)| param.to_xur(cx, &passed_as(&param.native, call.argument(index))))
        .collect()
}

/// `value` as one of the type `ty`: a struct of one integer is that integer
/// to a script, and the other way round.
fn passed_as(ty: &Type, value: Value) -> Value {
    if value.ty() == *ty || value.ty().size() != ty.size() {
        return value;
    }
    let mut bytes = vec![0u128; ty.size().div_ceil(size_of::<u128>()).max(1)];
    // SAFETY: there is room for the value, and a value of `ty` is as long.
    unsafe {
        value.write_to(bytes.as_mut_ptr().cast());
        Value::read(ty, bytes.as_ptr().cast::<c_void>())
    }
}

/// Whether the script has the value as the runtime's object.
fn is_object(param: &Param) -> bool {
    matches!(param.conversion, Conversion::Value(value_type) if value_type.passed_by.is_some())
}

/// `value` as argument `index`, or that it isn't one.
fn native_argument(
    param: &Param,
    cx: &dyn ConvertCx,
    index: usize,
    value: &XurValue,
) -> Result<Value, String> {
    param
        .to_native(cx, value)
        .filter(|native| native.ty() == param.native)
        .ok_or_else(|| format!("argument {index} is not of the function's type for it"))
}

/// Whether `value` is the `()` a script has for a struct of no type xur
/// knows: the one the function was called with.
fn is_unknown_struct(param: &Param, value: &XurValue) -> bool {
    matches!(
        (param.conversion, value),
        (Conversion::Opaque, XurValue::Unit)
    )
}

/// Puts `value` in the call's argument `index`, or says why it can't go
/// there. `()` for a struct of no type xur knows leaves it as it is.
pub(super) fn set_argument(
    param: &Param,
    cx: &dyn ConvertCx,
    call: &mut HookedCall<'_>,
    index: usize,
    value: &XurValue,
) -> Result<(), String> {
    if is_unknown_struct(param, value) {
        return Ok(());
    }
    let native = native_argument(param, cx, index, value)?;
    let result = match handle_of(value) {
        Some(handle) if is_object(param) && call.is_object(index) => {
            call.set_argument(index, &OriginalArgument::Object(&handle))
        }
        _ => {
            let native = passed_as(&call.signature().args()[index], native);
            call.set_argument(index, &OriginalArgument::Value(native))
        }
    };
    result.map_err(|error| error.to_string())
}

/// The outcome of a callback that gives `value` as the method's result, or
/// `None` (which is logged) when it isn't one.
pub(super) fn returning(
    ret: &Param,
    cx: &dyn ConvertCx,
    call: &HookedCall<'_>,
    value: &XurValue,
) -> Option<CallOutcome> {
    let refused = |why: &str| {
        crate::log_error(format_args!(
            "hook callback returned a value not of the declared return type{why}"
        ));
        None
    };
    // The method's result is an object whether or not the callback says so.
    if call.returns_object()
        && let Some(handle) = handle_of(value)
    {
        return match handle.try_clone() {
            Ok(handle) => Some(CallOutcome::ReturnObject(handle)),
            Err(error) => refused(&format!(": {error}")),
        };
    }
    let Some(native) = ret.to_native(cx, value) else {
        return refused("");
    };
    Some(CallOutcome::Return(passed_as(
        call.signature().ret(),
        native,
    )))
}

/// Runs the original with `values`.
pub(super) fn run_original(
    params: &[Param],
    ret: &Param,
    cx: &dyn ConvertCx,
    call: &mut HookedCall<'_>,
    values: &[XurValue],
) -> Result<Ended, String> {
    let arguments = || params.iter().zip(values).enumerate();
    // All before any: a call that isn't made changes nothing.
    for (index, (param, value)) in arguments() {
        if !is_unknown_struct(param, value) {
            native_argument(param, cx, index, value)?;
        }
    }
    for (index, (param, value)) in arguments() {
        set_argument(param, cx, call, index, value)?;
    }
    Ok(
        match call.call_original().map_err(|error| error.to_string())? {
            OriginalOutcome::Threw(caught) => Ended::Threw(caught),
            OriginalOutcome::Returned(OriginalResult::Value(value)) => {
                Ended::Returned(Returned::Native(passed_as(&ret.native, value)))
            }
            OriginalOutcome::Returned(OriginalResult::Object(handle)) if is_object(ret) => {
                Ended::Returned(Returned::Object(object(
                    cx,
                    hao_runtime::Backend::CoreClr,
                    handle,
                )?))
            }
            // The script has the result as an address, which is right while
            // the detour holds the object: until the callback returns.
            OriginalOutcome::Returned(OriginalResult::Object(handle)) => {
                let address = if handle.is_null() {
                    0
                } else {
                    handle
                        .with_pinned_address(|address| address)
                        .map_err(|error| error.to_string())?
                };
                Ended::Returned(Returned::Native(passed_as(
                    &ret.native,
                    Value::Ptr(address as *mut c_void),
                )))
            }
        },
    )
}
