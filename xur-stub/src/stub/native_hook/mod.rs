//! Hooks whose detour is a xur function, used by `std::stub::hooking`
//! (hooks on an address or a symbol) and by the managed runtimes' method
//! pointers.
//!
//! Every hook is a [`DeclaredHook`](declared::DeclaredHook): the hooked
//! function's parameters, each with its native type and its conversion to a
//! xur value. The types come from a signature the script declared, from
//! what the runtime says of a method ([`managed_method`]), or from the callback's own parameter
//! types ([`callback_signature`]). The native signature made of them says
//! where the platform's convention puts each argument, so one path reads
//! integers, floats, objects and structs by value, in registers or on the
//! stack.
//!
//! A hook that knows what the function returns is a `hooking` native hook
//! ([`declared`]); one that doesn't reads the saved argument registers
//! ([`registers`]). One on a method CoreCLR compiled goes through a managed
//! method, whatever its types ([`managed_detour`]).

pub(crate) mod applied;
pub(crate) mod call_object;
#[cfg(test)]
mod call_object_tests;
mod callback_signature;
#[cfg(test)]
mod callback_tests;
pub(crate) mod declared;
mod entered_from;
#[cfg(all(feature = "hao-runtime", target_arch = "x86_64"))]
mod managed_detour;
#[cfg(any(feature = "hao-runtime", feature = "mono"))]
pub(crate) mod managed_method;
pub(crate) mod original_under_hook;
#[cfg(target_arch = "x86_64")]
pub(crate) mod registers;
#[cfg(test)]
pub(crate) mod test_scripts;
pub(crate) mod value_types;

use std::ffi::c_void;
use std::ptr::NonNull;

#[cfg(any(feature = "hao-runtime", feature = "mono"))]
use xur_runtime::Value;
#[cfg(any(feature = "hao-runtime", feature = "mono"))]
use xur_runtime::convert::ConvertCx;

pub(crate) use entered_from::EnteredFrom;

#[cfg(any(feature = "hao-runtime", feature = "mono"))]
use super::managed::object::{self, ObjectValue};
#[cfg(any(feature = "hao-runtime", feature = "mono"))]
use xur_runtime::convert::{from_value, into_value};

/// A hooked call's object argument at `address`, rooted in a handle for the
/// callback (and for as long as the script keeps the value). An object that
/// can't be rooted is logged, and the callback gets a null one.
#[cfg(any(feature = "hao-runtime", feature = "mono"))]
pub(crate) fn object_argument<O: ObjectValue>(cx: &dyn ConvertCx, address: usize) -> Value {
    // SAFETY: the detour read the address from the hooked call's arguments
    // on this thread, which is the hooked method's. On CoreCLR a managed
    // detour keeps the object in place until the callback returns, and a
    // detour jumped to directly has been in cooperative mode since; on Mono
    // the thread is attached and holds the call's arguments on its stack.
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

/// The ways back to their methods' own code of the hooks on managed
/// methods, and whether a script has been told what calling one risks.
#[cfg(any(feature = "hao-runtime", feature = "mono"))]
static MANAGED_ORIGINALS: std::sync::Mutex<Vec<(usize, bool)>> = std::sync::Mutex::new(Vec::new());

/// Records that `original` is a hook's way to a managed method's own code.
#[cfg(any(feature = "hao-runtime", feature = "mono"))]
pub(crate) fn note_managed_original(original: usize) {
    xur_runtime::lock(&MANAGED_ORIGINALS).push((original, false));
}

/// Fails for the `original` of a hook on a method CoreCLR compiled, which a
/// native call can't enter from the hook's callback.
pub(crate) fn check_native_call_of(original: usize) -> Result<(), String> {
    #[cfg(all(feature = "hao-runtime", target_arch = "x86_64"))]
    if managed_detour::is_original(original) {
        return Err(
            "the original of a .NET method can't be called as a native function: take the \
             `hooking::Call` in the callback and use `call.original(..)`"
                .to_owned(),
        );
    }
    let _ = original;
    Ok(())
}

/// Says, the first time a script asks for `original` to call it itself,
/// what a call of a managed method's original from a hook's callback risks.
pub(crate) fn warn_if_managed_original(original: usize) {
    #[cfg(any(feature = "hao-runtime", feature = "mono"))]
    {
        let mut originals = xur_runtime::lock(&MANAGED_ORIGINALS);
        let Some(told) = originals
            .iter_mut()
            .find(|(address, told)| *address == original && !*told)
        else {
            return;
        };
        told.1 = true;
        crate::log_error(format_args!(
            "hook on a managed method: its original, called from the hook's callback, runs \
             beneath the hook, and an exception the method throws there ends the process; a \
             callback that takes a `hooking::Call` runs it with `call.original(..)`, which \
             the runtime catches for"
        ));
    }
    #[cfg(not(any(feature = "hao-runtime", feature = "mono")))]
    let _ = original;
}

/// The writer every stub hook is made with: it patches the target's own
/// pages in place, so all the stub's hooks on a function go through one
/// patcher.
pub(crate) fn hook_writer() -> hooking::HookWriter<'static> {
    hooking::HookWriter::in_place()
}

/// The error of a callback that replaces an argument of a call whose
/// original it has already run: nothing would be called with it.
pub(crate) fn set_after_the_original() -> xur_runtime::RuntimeError {
    xur_runtime::RuntimeError::new(
        "`set_arg` after the original has run for this call: \
         an argument has to be replaced before the original runs",
    )
}

/// `address` as a hook's target or detour, which can't be null.
pub(crate) fn code_address(address: *mut u8) -> Result<NonNull<c_void>, String> {
    NonNull::new(address.cast::<c_void>()).ok_or_else(|| "null address".to_owned())
}
