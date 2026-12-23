//! Managed strings made from script text.
//!
//! A script's `str` is not a managed object. Where a call takes one (a
//! `System.String` parameter), the text is copied into a string the runtime
//! allocates, and that string is rooted in a handle like any other object a
//! script holds: [`rooted_string`]. A call's argument keeps its handle until
//! the call has returned; `Runtime.string(text)` hands the script the object
//! to keep and pass again, which costs later calls no allocation.

use std::sync::{Arc, OnceLock};

use hao_runtime::{Backend, Runtime};
use xur_runtime::registry::TypeBuilder;
use xur_runtime::{Raise, RuntimeError, XurStr};

use super::object::ObjectValue;
use super::rooted::Rooted;
use super::{Error, RUNTIME, release};

/// CoreCLR's `Marshal.PtrToStringUni(IntPtr, int)`, once resolved: the
/// runtime's own copy of UTF-16 text into a new `System.String`.
static STRING_FROM_UTF16: OnceLock<usize> = OnceLock::new();

/// Resolves what [`rooted_string`] calls on CoreCLR, which a thread in
/// cooperative mode (a hook's detour) can't do for itself. Nothing to do on
/// Mono.
pub(crate) fn warm(runtime: &Runtime) -> Result<(), Error> {
    match runtime.backend() {
        Backend::CoreClr => string_from_utf16(runtime).map(|_| ()),
        Backend::Mono => Ok(()),
    }
}

fn string_from_utf16(runtime: &Runtime) -> Result<usize, Error> {
    if let Some(pointer) = STRING_FROM_UTF16.get() {
        return Ok(*pointer);
    }
    if hao_runtime::gc_mode::is_cooperative() {
        return Err(Error::Clr(
            "a managed string can't be made on this thread yet: call warm_try_call() off it first"
                .to_owned(),
        ));
    }
    let pointer = runtime.find_method_from_loaded_sig(
        "System.Private.CoreLib",
        "System.Runtime.InteropServices.Marshal",
        "PtrToStringUni",
        &["System.IntPtr", "System.Int32"],
    )? as usize;
    Ok(*STRING_FROM_UTF16.get_or_init(|| pointer))
}

/// A new managed `System.String` holding `text`, rooted in a handle.
pub(crate) fn rooted_string(text: &str) -> Result<Arc<Rooted>, Error> {
    let runtime = RUNTIME.get().ok_or(Error::NotInitialized)?;
    let rooted = match runtime.backend() {
        Backend::CoreClr => {
            let from_utf16 = string_from_utf16(runtime)?;
            // One unit more than the text, so the pointer is to real memory
            // for empty text too.
            let units: Vec<u16> = text.encode_utf16().chain([0]).collect();
            let length = i32::try_from(units.len() - 1).map_err(|_| too_long())?;
            // SAFETY: `string Marshal.PtrToStringUni(IntPtr, int)` is static
            // and reads `length` UTF-16 units at the pointer, which `units`
            // holds until the call has returned. The new string is rooted
            // before the thread leaves managed code.
            let handle = unsafe {
                runtime.call_returning_handle(
                    from_utf16,
                    &[units.as_ptr() as u64, u64::from(length as u32)],
                )
            }?;
            Rooted::from_handle(handle)
        }
        Backend::Mono => {
            super::held_addresses::with_addresses_held(runtime, || {
                let string = runtime.new_managed_string(text)?;
                // SAFETY: the runtime just returned the string's address, and
                // the collector waits for this thread until it is rooted.
                unsafe { Rooted::from_address(string.addr()) }
            })??
        }
    };
    rooted.ok_or_else(|| Error::Clr("the runtime made no string".to_owned()))
}

fn too_long() -> Error {
    Error::Clr("the text is too long for a System.String".to_owned())
}

/// Registers `Runtime.string(text)` on a frontend's runtime type `R`, whose
/// objects are `O`.
pub(crate) fn register_string<R, O: ObjectValue>(ty: &mut TypeBuilder<'_, R>)
where
    R: facet::Facet<'static> + Clone + Send + Sync + 'static,
{
    // A managed string holding `text`, for a script to make once and pass
    // to many calls: passing a `str` itself makes a new string each time.
    ty.named_method("string", &["text"], |_this: &R, text: XurStr| -> Raise<O> {
        release::free_pending_here();
        Raise(
            rooted_string(&text)
                .map(|rooted| O::from_rooted(Some(rooted)))
                .map_err(|error| RuntimeError::new(format!("string: {error}"))),
        )
    });
}
