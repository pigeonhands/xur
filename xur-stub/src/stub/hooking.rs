//! `stub::hooking` — inline function hooking via [hooking-rs](https://docs.rs/hooking).
//!
//! `create`/`by_name` take a detour that is either a raw address (`usize`) or a
//! **xur function**. For a function detour, the hooked function's arguments are
//! read from the saved registers into the detour's declared parameters (no
//! separate type list), and the detour's `Option` return overrides the result
//! (`None` → run the original, `Some(v)` → return `v`).
//!
//! ```text
//! use std::stub::hooking;
//!
//! // Detour an exported function with a xur function:
//! let hook = hooking::by_name("getenv", fn(name: usize) -> Option<usize> {
//!     None // inspect `name`, then let the original run
//! });
//! hook.apply();
//! hook.remove();
//! ```

use std::ffi::CString;
use std::sync::Mutex;

use facet::Facet;
use xur_runtime::registry::{Context, RawSig};
use xur_runtime::{Registry, RuntimeError, TypeDesc, Value};

use super::native_hook;

#[derive(Facet, Clone)]
#[facet(opaque)]
pub(crate) struct XurSkip;

impl std::fmt::Display for XurSkip {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Skip")
    }
}

/// A script's hook: a plain detour to an address, or (on x86-64) a
/// save-registers hook that owns its xur function detour.
///
/// Like a plain hook, an applied function hook keeps running after the
/// script drops its `Hook` value: the hook (and its detour) are leaked then,
/// and freed only if the script removed the hook first.
enum HeldHook {
    Detour(hooking::Hook<'static>),
    #[cfg(target_arch = "x86_64")]
    Function(std::mem::ManuallyDrop<hooking::SavedRegisterHook<'static>>),
}

impl Drop for HeldHook {
    fn drop(&mut self) {
        #[cfg(target_arch = "x86_64")]
        if let HeldHook::Function(hook) = self
            && !hook.is_applied()
        {
            // SAFETY: dropped once, here; the value isn't used after.
            unsafe { std::mem::ManuallyDrop::drop(hook) }
        }
    }
}

impl std::ops::Deref for HeldHook {
    type Target = hooking::Hook<'static>;

    fn deref(&self) -> &Self::Target {
        match self {
            HeldHook::Detour(hook) => hook,
            #[cfg(target_arch = "x86_64")]
            HeldHook::Function(hook) => hook,
        }
    }
}

impl std::ops::DerefMut for HeldHook {
    fn deref_mut(&mut self) -> &mut Self::Target {
        match self {
            HeldHook::Detour(hook) => hook,
            #[cfg(target_arch = "x86_64")]
            HeldHook::Function(hook) => hook,
        }
    }
}

#[derive(Facet)]
#[facet(opaque)]
struct XurHook(Mutex<HeldHook>);

unsafe impl Send for XurHook {}
unsafe impl Sync for XurHook {}

impl std::fmt::Display for XurHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Hook")
    }
}

impl Clone for XurHook {
    fn clone(&self) -> Self {
        unreachable!("hooks are not cloneable")
    }
}

#[derive(Facet, Clone)]
#[repr(C)]
#[allow(dead_code)]
enum HookError {
    LockPoisoned,
    CreateFailed(String),
    ApplyFailed(String),
    RemoveFailed(String),
}

/// Builds a save-registers [`HookEntry`](native_hook::HookEntry) whose detour is
/// the xur function `detour`: its declared parameter types drive how the hooked
/// arguments are read from the registers.
#[cfg(target_arch = "x86_64")]
fn callback_entry(
    cx: &dyn Context,
    detour: &Value,
) -> Result<native_hook::HookEntry, RuntimeError> {
    let handle: Box<xur_vm::SharedHandle> = cx
        .shared_handle()
        .and_then(|h| h.downcast().ok())
        .ok_or_else(|| RuntimeError::new("a function detour requires VM support"))?;
    let handle = *handle;
    let detour = detour.clone();
    let arg_kinds = native_hook::classify_params(&handle, &detour);
    Ok(native_hook::HookEntry::Callback {
        closure: detour,
        handle,
        arg_kinds,
    })
}

#[cfg(not(target_arch = "x86_64"))]
fn callback_entry(
    _cx: &dyn Context,
    _detour: &Value,
) -> Result<native_hook::HookEntry, RuntimeError> {
    Err(RuntimeError::new(
        "function detours are only supported on x86_64",
    ))
}

/// Installs a function detour (built by [`callback_entry`]).
#[cfg(target_arch = "x86_64")]
fn install_function(
    install: impl FnOnce() -> Result<hooking::SavedRegisterHook<'static>, String>,
) -> Result<HeldHook, RuntimeError> {
    install()
        .map(|hook| HeldHook::Function(std::mem::ManuallyDrop::new(hook)))
        .map_err(RuntimeError::new)
}

pub(crate) fn register(registry: &Registry) {
    registry.lazy_module("std::stub::hooking", |m| {
        m.ty_named::<XurSkip>("Skip");
        m.ty::<HookError>();

        m.function("Skip", || -> XurSkip { XurSkip });

        // `create(target, detour)`: `detour` is an address (usize) or a xur
        // function whose declared parameters are read from the argument
        // registers, returning an `Option<usize>` to override the result.
        let create = RawSig::new()
            .param("target", TypeDesc::of::<usize>())
            .param(
                "detour",
                TypeDesc::union([
                    TypeDesc::of::<usize>(),
                    TypeDesc::callback(TypeDesc::option(TypeDesc::of::<usize>())),
                ]),
            )
            .returns(TypeDesc::of::<XurHook>());
        m.raw_function_sig("create", create, |cx, args| {
            let [Value::Int(target), detour] = args else {
                return Err(RuntimeError::new("`create` takes (target, detour)"));
            };
            let target = target
                .to_usize()
                .ok_or_else(|| RuntimeError::new("target out of range"))?
                as *mut u8;
            let hook = match detour {
                Value::Int(dest) => {
                    let dest = dest
                        .to_usize()
                        .ok_or_else(|| RuntimeError::new("dest out of range"))?
                        as *mut u8;
                    HeldHook::Detour(
                        unsafe { hooking::Hook::create(target, dest) }
                            .map_err(|e| RuntimeError::new(format!("{e}")))?,
                    )
                }
                Value::Fn(_) | Value::Closure(_) => {
                    let entry = callback_entry(cx, detour)?;
                    install_function(|| native_hook::install(target, entry))?
                }
                _ => {
                    return Err(RuntimeError::new(
                        "detour must be an address (usize) or a function",
                    ));
                }
            };
            xur_runtime::convert::into_value(cx, XurHook(Mutex::new(hook)))
        });

        // `by_name(symbol, detour)` or `by_name(module, symbol, detour)`.
        let by_name = RawSig::new()
            .param("module_or_symbol", TypeDesc::STR)
            .param(
                "symbol_or_detour",
                TypeDesc::union([
                    TypeDesc::STR,
                    TypeDesc::of::<usize>(),
                    TypeDesc::callback(TypeDesc::option(TypeDesc::of::<usize>())),
                ]),
            )
            .optional(
                "detour",
                TypeDesc::union([
                    TypeDesc::of::<usize>(),
                    TypeDesc::callback(TypeDesc::option(TypeDesc::of::<usize>())),
                ]),
            )
            .returns(TypeDesc::of::<XurHook>());
        m.raw_function_sig("by_name", by_name, |cx, args| {
            let (module, symbol, detour) = match args {
                [Value::Str(symbol), detour] => (None, symbol.clone(), detour),
                [Value::Str(module), Value::Str(symbol), detour] => {
                    (Some(module.clone()), symbol.clone(), detour)
                }
                _ => {
                    return Err(RuntimeError::new(
                        "`by_name` takes (symbol, detour) or (module, symbol, detour)",
                    ));
                }
            };
            let module_cstr = module
                .as_deref()
                .map(|s| CString::new(s).map_err(|e| RuntimeError::new(format!("{e}"))))
                .transpose()?;
            let symbol_cstr =
                CString::new(symbol.as_ref()).map_err(|e| RuntimeError::new(format!("{e}")))?;
            let hook = match detour {
                Value::Int(dest) => {
                    let dest = dest
                        .to_usize()
                        .ok_or_else(|| RuntimeError::new("dest out of range"))?
                        as *mut u8;
                    HeldHook::Detour(
                        unsafe {
                            hooking::Hook::by_name(module_cstr.as_deref(), &symbol_cstr, dest)
                        }
                        .map_err(|e| RuntimeError::new(format!("{e}")))?,
                    )
                }
                Value::Fn(_) | Value::Closure(_) => {
                    let entry = callback_entry(cx, detour)?;
                    install_function(|| {
                        native_hook::install_by_name(module_cstr.as_deref(), &symbol_cstr, entry)
                    })?
                }
                _ => {
                    return Err(RuntimeError::new(
                        "detour must be an address (usize) or a function",
                    ));
                }
            };
            xur_runtime::convert::into_value(cx, XurHook(Mutex::new(hook)))
        });

        let mut ty = m.ty_named::<XurHook>("Hook");

        ty.method("apply", |h: &XurHook| -> Result<(), HookError> {
            let mut guard = h.0.lock().map_err(|_| HookError::LockPoisoned)?;
            unsafe { guard.apply_hook() }.map_err(|e| HookError::ApplyFailed(format!("{e}")))
        });

        ty.method("remove", |h: &XurHook| -> Result<(), HookError> {
            let mut guard = h.0.lock().map_err(|_| HookError::LockPoisoned)?;
            unsafe { guard.remove_hook() }.map_err(|e| HookError::RemoveFailed(format!("{e}")))
        });

        ty.method("original", |h: &XurHook| -> Result<usize, HookError> {
            let guard = h.0.lock().map_err(|_| HookError::LockPoisoned)?;
            Ok(guard.original_function().as_ptr() as usize)
        });

        ty.method("target", |h: &XurHook| -> Result<usize, HookError> {
            let guard = h.0.lock().map_err(|_| HookError::LockPoisoned)?;
            Ok(guard.data.symbol_address.as_ptr() as usize)
        });
    });
}
