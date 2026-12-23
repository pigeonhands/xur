//! A hook's call of the method it is on, made from inside its callback so
//! that what the method throws is caught.
//!
//! A callback that calls the original has the hook's native frames between
//! the method and its caller, and neither runtime takes an exception across
//! them. So the call is made the way a script's own call of a method is
//! (see [`call`](super::call)): through the runtime's helper that catches,
//! which is itself beneath the hook's frames and stops the exception before
//! it reaches them. The script gets the exception as an error.
//!
//! On CoreCLR the helper calls the hook's way back to the method's code. On
//! Mono only the runtime's invoke of the method catches, and that enters
//! the hooked code again: the hook lets that one entry
//! [through](pass_through) to the method.

use std::cell::Cell;

use hao_runtime::Backend;
use xur_runtime::convert::{ConvertCx, into_value};
use xur_runtime::{RuntimeError, Value};

use super::call::Arguments;
use super::object::ObjectValue;
use crate::stub::native_hook::metadata::ManagedMethod;

/// What the original's result is read as.
#[derive(Clone, Copy)]
pub(crate) enum Wanted {
    /// An integer or pointer, or nothing.
    Integer,
    /// A `double`.
    Float64,
    /// An object reference.
    Object,
}

/// What the original returned.
pub(crate) enum Got {
    Integer(u64),
    Float64(f64),
    /// The frontend's object, as a script value.
    Object(Value),
}

thread_local! {
    /// The hook whose next entry on this thread is the call of its own
    /// original, made by the runtime's invoke: 0 for none.
    static PASSING: Cell<usize> = const { Cell::new(0) };
}

/// Whether this entry of the hook `hook` (any value that is the hook's own)
/// is the call [`call`] is making of the hook's original. Only the first
/// entry after the call starts is: a call the method makes of itself is a
/// call like any other.
pub(crate) fn pass_through(hook: usize) -> bool {
    PASSING.with(|passing| {
        if passing.get() == hook {
            passing.set(0);
            true
        } else {
            false
        }
    })
}

/// Puts back what was passing when a call ends, however it ends.
#[cfg(feature = "mono")]
struct Passing(usize);

#[cfg(feature = "mono")]
impl Drop for Passing {
    fn drop(&mut self) {
        PASSING.with(|passing| passing.set(self.0));
    }
}

/// The most arguments CoreCLR's catching call of an address passes: those
/// the integer registers hold.
const CORECLR_ARGUMENTS: usize = 6;

/// Whether [`call`] can make the call for a hook on `method` (`None` for a
/// hook on an address alone) taking `argument_count` arguments, so that the
/// runtime catches what it throws.
pub(crate) fn catches(method: Option<&'static ManagedMethod>, argument_count: usize) -> bool {
    let Some(runtime) = super::RUNTIME.get() else {
        return false;
    };
    match runtime.backend() {
        Backend::CoreClr => cfg!(feature = "hao-runtime") && argument_count <= CORECLR_ARGUMENTS,
        #[cfg(feature = "mono")]
        Backend::Mono => method.is_some_and(|method| super::call::is_invoked(runtime, method)),
        #[cfg(not(feature = "mono"))]
        Backend::Mono => {
            let _ = method;
            false
        }
    }
}

/// Calls the original of the hook `hook` with `values` (integers, bools
/// and the frontend's objects), reading the result as `wanted`. `code` is
/// the hook's way to the method's own code, and `method` the method, if
/// the hook is on one found by name. `None` when no route of the attached
/// runtime catches for this hook, and the call is the caller's to make.
pub(crate) fn call(
    cx: &dyn ConvertCx,
    hook: usize,
    code: usize,
    method: Option<&'static ManagedMethod>,
    values: &[Value],
    wanted: Wanted,
) -> Option<Result<Got, RuntimeError>> {
    if !catches(method, values.len()) {
        return None;
    }
    match super::RUNTIME.get()?.backend() {
        #[cfg(feature = "hao-runtime")]
        Backend::CoreClr => {
            let _ = hook;
            Some(call_as::<crate::stub::coreclr::ManagedObject>(
                cx, code, None, values, wanted,
            ))
        }
        #[cfg(not(feature = "hao-runtime"))]
        Backend::CoreClr => None,
        #[cfg(feature = "mono")]
        Backend::Mono => {
            let _passing = Passing(PASSING.with(|passing| passing.replace(hook)));
            Some(call_as::<crate::stub::mono::MonoObject>(
                cx, code, method, values, wanted,
            ))
        }
        #[cfg(not(feature = "mono"))]
        Backend::Mono => None,
    }
}

fn call_as<O: ObjectValue>(
    cx: &dyn ConvertCx,
    code: usize,
    method: Option<&'static ManagedMethod>,
    values: &[Value],
    wanted: Wanted,
) -> Result<Got, RuntimeError> {
    let arguments = Arguments::marshal::<O>(values)?.of_method(method);
    Ok(match wanted {
        Wanted::Integer => Got::Integer(arguments.call_integer(code)?),
        Wanted::Float64 => Got::Float64(arguments.call_float(code)?),
        Wanted::Object => {
            let object = O::from_rooted(arguments.call_object(code)?);
            Got::Object(into_value(cx, object)?)
        }
    })
}
