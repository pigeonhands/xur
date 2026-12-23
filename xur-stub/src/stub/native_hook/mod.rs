//! Hooks whose detour is a xur function, used by `std::stub::hooking`
//! (hooks on an address or a symbol) and by the managed runtimes' method
//! pointers.
//!
//! Every hook is a [`DeclaredHook`](declared::DeclaredHook): the hooked
//! function's parameters, each with its native type and its conversion to a
//! xur value. The types come from a signature the script declared, from a
//! method's metadata ([`metadata`]), or from the callback's own parameter
//! types ([`callback_signature`]). The native signature made of them says
//! where the platform's convention puts each argument, so one path reads
//! integers, floats, objects and structs by value, in registers or on the
//! stack.
//!
//! A hook that knows what the function returns is a `hooking` native hook
//! ([`declared`]); one that doesn't reads the saved argument registers
//! ([`registers`]).

mod callback_signature;
#[cfg(test)]
mod callback_tests;
pub(crate) mod declared;
mod entered_from;
#[cfg(any(feature = "hao-runtime", feature = "mono"))]
pub(crate) mod metadata;
pub(crate) mod original_under_hook;
pub(crate) mod place;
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
