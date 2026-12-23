//! `hooking::import_slot`, `hooking::vtable_slot` and `hooking::pointer_slot`:
//! hooks that swap a function pointer where it is stored, and leave the
//! function's code alone.

use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::{Arc, Mutex};

use xur_runtime::registry::ModuleBuilder;

use super::{HeldHook, HookError, XurHook, c_string};
use crate::stub::native_hook;

/// The script's handle to `hook`, or why there is none.
fn held(
    hook: hooking::Result<hooking::SlotHook>,
    detour: NonNull<c_void>,
    what: &str,
) -> Result<XurHook, HookError> {
    let detour = detour.as_ptr() as usize;
    hook.map(|hook| XurHook(Arc::new(Mutex::new(HeldHook::Slot(hook, detour)))))
        .map_err(|error| HookError::CreateFailed(format!("{what}: {error}")))
}

fn code(address: usize, what: &str) -> Result<NonNull<c_void>, HookError> {
    native_hook::code_address(address as *mut u8)
        .map_err(|why| HookError::CreateFailed(format!("{what}: {why}")))
}

pub(super) fn register(m: &mut ModuleBuilder<'_>) {
    // A hook on `module`'s import of `symbol` ("" for the main program's),
    // from the module `imported_from` ("" for whichever provides it): calls
    // `module` makes go to `detour`, an address; calls from anywhere else
    // are not touched.
    m.named_function(
        "import_slot",
        &["module", "imported_from", "symbol", "detour"],
        |module: String,
         imported_from: String,
         symbol: String,
         detour: usize|
         -> Result<XurHook, HookError> {
            let importer = if module.is_empty() {
                "the main program"
            } else {
                &module
            };
            let what = format!("import of {symbol} by {importer}");
            let detour = code(detour, &what)?;
            let named = |name: &str| (!name.is_empty()).then(|| c_string(name)).transpose();
            let (module, imported_from) = (named(&module)?, named(&imported_from)?);
            let symbol = c_string(&symbol)?;
            // SAFETY: the script vouches that `detour` is a function of the
            // symbol's signature and convention.
            let hook = unsafe {
                hooking::SlotHook::import(
                    module.as_deref(),
                    imported_from.as_deref(),
                    &symbol,
                    detour,
                )
            };
            held(hook, detour, &what)
        },
    );
    // A hook on entry `index` of the table of functions `object` starts with
    // a pointer to: every object sharing the table is hooked.
    m.named_function(
        "vtable_slot",
        &["object", "index", "detour"],
        |object: usize, index: usize, detour: usize| -> Result<XurHook, HookError> {
            let what = format!("entry {index} of the table of the object at {object:#x}");
            let (object, detour) = (code(object, &what)?, code(detour, &what)?);
            // SAFETY: the script vouches that `object` starts with a pointer
            // to a table of more than `index` functions, and that `detour`
            // is a function of that entry's signature and convention.
            held(
                unsafe { hooking::SlotHook::vtable(object, index, detour) },
                detour,
                &what,
            )
        },
    );
    // A hook on the function pointer stored at `slot`: an entry of a table
    // whose address the script has.
    m.named_function(
        "pointer_slot",
        &["slot", "detour"],
        |slot: usize, detour: usize| -> Result<XurHook, HookError> {
            let what = format!("the function pointer at {slot:#x}");
            let detour = code(detour, &what)?;
            let slot = NonNull::new(slot as *mut *const c_void)
                .ok_or_else(|| HookError::CreateFailed(format!("{what}: null address")))?;
            // SAFETY: the script vouches that `slot` holds a function
            // pointer that stays mapped, and that `detour` is a function of
            // its signature and convention.
            held(
                unsafe { hooking::SlotHook::create(slot, detour) },
                detour,
                &what,
            )
        },
    );
}
