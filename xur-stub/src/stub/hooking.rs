//! `stub::hooking` — inline function hooking via [hooking-rs](https://docs.rs/hooking).
//!
//! `create`/`by_name`/`in_module` take a detour that is either a raw address
//! (`usize`) or a **xur function**, and return `Result<Hook, HookError>`. For a function detour, the hooked function's arguments are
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
//! })?;
//! hook.apply()?;
//! hook.remove()?;
//! ```

use std::ffi::CString;
use std::sync::Mutex;

use facet::Facet;
use xur_runtime::registry::{Context, RawSig};
use xur_runtime::{OneOf, Registry, RuntimeError, TypeDesc, Value, XurCallback, one_of};
use xur_std::native::{Builder, Func, builder_at_addr, func_at_addr};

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

// A hook is pointers to its patched target and placed code, which any thread
// may apply or remove; the script's handle serializes that through its Mutex.
unsafe impl Send for HeldHook {}
unsafe impl Sync for HeldHook {}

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

/// A script's `Hook`. Clones are handles to the same hook; what happens when
/// the last one is dropped is [`HeldHook`]'s.
#[derive(Facet, Clone)]
#[facet(opaque)]
struct XurHook(std::sync::Arc<Mutex<HeldHook>>);

/// A script's `HookGuard`: the hook it guards, applied, and removed when the
/// last handle to the guard is dropped (unless removed or unguarded first).
#[derive(Facet, Clone)]
#[facet(opaque)]
struct XurHookGuard {
    hook: XurHook,
    guard: std::sync::Arc<Mutex<Option<hooking::HookGuard<XurHook>>>>,
}

impl std::fmt::Display for XurHookGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "HookGuard")
    }
}

impl XurHook {
    /// Applies the hook and guards it.
    fn guard(&self) -> Result<XurHookGuard, HookError> {
        // The guard holds its own handle, applying and removing through it.
        let guard = unsafe {
            hooking::HookGuard::apply_with(
                self.clone(),
                |hook| xur_runtime::lock(&hook.0).apply_hook(),
                |hook| xur_runtime::lock(&hook.0).remove_hook(),
            )
        }
        .map_err(|e| HookError::ApplyFailed(e.to_string()))?;
        Ok(XurHookGuard {
            hook: self.clone(),
            guard: std::sync::Arc::new(Mutex::new(Some(guard))),
        })
    }
}

impl std::fmt::Display for XurHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Hook")
    }
}

/// Why creating or changing a hook failed.
// The messages are read by scripts, through reflection, not by Rust.
#[derive(Facet, Clone)]
#[repr(C)]
#[allow(dead_code)]
enum HookError {
    LockPoisoned,
    /// The target couldn't be hooked: the symbol wasn't found, or its code
    /// couldn't be patched.
    CreateFailed(String),
    ApplyFailed(String),
    RemoveFailed(String),
}

one_of! {
    /// A hook's detour: the address of a replacement function, or a xur
    /// function whose declared parameters are read from the hooked function's
    /// argument registers and whose `Option` result overrides its return.
    enum Detour as "Detour" {
        Address(usize),
        Function(XurCallback),
    }
}

/// Creates a hook with `detour`: a plain detour to an address through
/// `to_address`, or a save-registers hook running a xur function through
/// `to_function`.
fn create_hook(
    detour: Detour,
    to_address: impl FnOnce(*mut u8) -> hooking::error::Result<hooking::Hook<'static>>,
    to_function: impl FnOnce(native_hook::HookEntry) -> Result<HeldHook, String>,
) -> Result<XurHook, HookError> {
    let hook = match detour {
        Detour::Address(address) => to_address(address as *mut u8)
            .map(HeldHook::Detour)
            .map_err(|e| e.to_string()),
        Detour::Function(callback) => to_function(native_hook::HookEntry::callback(callback)),
    };
    hook.map(|hook| XurHook(std::sync::Arc::new(Mutex::new(hook))))
        .map_err(HookError::CreateFailed)
}

#[cfg(target_arch = "x86_64")]
fn function_hook(
    install: Result<hooking::SavedRegisterHook<'static>, String>,
) -> Result<HeldHook, String> {
    install.map(|hook| HeldHook::Function(std::mem::ManuallyDrop::new(hook)))
}

#[cfg(not(target_arch = "x86_64"))]
fn function_hook(_install: std::convert::Infallible) -> Result<HeldHook, String> {
    Err("function detours are only supported on x86_64".to_owned())
}

fn c_string(text: &str) -> Result<CString, HookError> {
    CString::new(text).map_err(|e| HookError::CreateFailed(e.to_string()))
}

/// Hooks the exported `symbol`, in `module` or (when `None`) any loaded one.
fn hook_symbol(module: Option<&str>, symbol: &str, detour: Detour) -> Result<XurHook, HookError> {
    let name = match module {
        Some(module) => format!("{module}!{symbol}"),
        None => symbol.to_owned(),
    };
    let module = module.map(c_string).transpose()?;
    let symbol = c_string(symbol)?;
    let hook = create_hook(
        detour,
        |address| unsafe { hooking::Hook::by_name(module.as_deref(), &symbol, address) },
        |entry| {
            #[cfg(target_arch = "x86_64")]
            return function_hook(native_hook::install_by_name(
                module.as_deref(),
                &symbol,
                entry,
            ));
            #[cfg(not(target_arch = "x86_64"))]
            {
                let _ = entry;
                function_hook(unreachable!())
            }
        },
    );
    // Name the symbol: the lookup's own error doesn't.
    hook.map_err(|e| match e {
        HookError::CreateFailed(why) => HookError::CreateFailed(format!("{name}: {why}")),
        other => other,
    })
}

pub(crate) fn register(registry: &Registry) {
    registry.lazy_module("std::stub::hooking", |m| {
        m.ty_named::<XurSkip>("Skip");
        m.ty::<HookError>();

        m.function("Skip", || -> XurSkip { XurSkip });

        m.named_function(
            "create",
            &["target", "detour"],
            |target: usize, detour: OneOf<Detour>| -> Result<XurHook, HookError> {
                create_hook(
                    detour.0,
                    |address| unsafe { hooking::Hook::create(target as *mut u8, address) },
                    |entry| {
                        #[cfg(target_arch = "x86_64")]
                        return function_hook(native_hook::install(target as *mut u8, entry));
                        #[cfg(not(target_arch = "x86_64"))]
                        {
                            let _ = entry;
                            function_hook(unreachable!())
                        }
                    },
                )
            },
        );

        m.named_function(
            "by_name",
            &["symbol", "detour"],
            |symbol: String, detour: OneOf<Detour>| -> Result<XurHook, HookError> {
                hook_symbol(None, &symbol, detour.0)
            },
        );

        m.named_function(
            "in_module",
            &["module", "symbol", "detour"],
            |module: String, symbol: String, detour: OneOf<Detour>| -> Result<XurHook, HookError> {
                hook_symbol(Some(&module), &symbol, detour.0)
            },
        );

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

        // `guard()`: apply the hook, and remove it when the guard goes away.
        ty.method("guard", |h: &XurHook| -> Result<XurHookGuard, HookError> {
            h.guard()
        });

        // Build a caller for the *original* (un-hooked) function from this hook's
        // own trampoline, so a detour can run the original and then act on the
        // result. Two forms, mirroring `std::native`: typed (the signature is a
        // `fn(..) -> ..` turbofish) and dynamic (a `Builder` to describe the
        // signature at runtime). The trampoline lives in the stub's static hook
        // arena, so the returned caller stays valid even after the Hook is dropped.
        ty.raw_method_sig(
            "original_fn",
            RawSig::new().returns(TypeDesc::of::<Func>()),
            |cx: &mut dyn Context, args: &[Value]| -> Result<Value, RuntimeError> {
                let [this] = args else {
                    return Err(RuntimeError::new("`original_fn` takes no arguments"));
                };
                let addr = hook_original_addr(this)?;
                let (params, ret) = cx
                    .type_args()
                    .first()
                    .and_then(|t| t.fn_signature())
                    .ok_or_else(|| {
                        RuntimeError::new(
                            "original_fn::<fn(A, ..) -> R>(): needs a function-type turbofish",
                        )
                    })?;
                let func = func_at_addr(addr, params, ret).map_err(RuntimeError::new)?;
                xur_runtime::convert::into_value(cx, func)
            },
        )
        .method(
            "original_builder",
            |h: &XurHook| -> Result<Builder, HookError> {
                let addr = {
                    let guard = h.0.lock().map_err(|_| HookError::LockPoisoned)?;
                    guard.original_function().as_ptr() as usize
                };
                Ok(builder_at_addr(addr))
            },
        );

        let mut guard_ty = m.ty_named::<XurHookGuard>("HookGuard");

        guard_ty.method("hook", |g: &XurHookGuard| -> XurHook { g.hook.clone() });

        // Remove the hook now, reporting a failure (dropping can't). Removing
        // a guard already removed or unguarded does nothing.
        guard_ty.method("remove", |g: &XurHookGuard| -> Result<(), HookError> {
            match xur_runtime::lock(&g.guard).take() {
                Some(guard) => unsafe { guard.remove() }
                    .map(drop)
                    .map_err(|e| HookError::RemoveFailed(e.to_string())),
                None => Ok(()),
            }
        });

        // Stop guarding: the hook stays applied, and is returned.
        guard_ty.method("unguard", |g: &XurHookGuard| -> XurHook {
            if let Some(guard) = xur_runtime::lock(&g.guard).take() {
                drop(guard.unguard());
            }
            g.hook.clone()
        });
    });
}

/// The trampoline (original-function) address of the `XurHook` in `v`, for the
/// `original_fn`/`original_builder` methods (which take their receiver raw).
fn hook_original_addr(v: &Value) -> Result<usize, RuntimeError> {
    let Value::Native(o) = v else {
        return Err(RuntimeError::new("the receiver is not a Hook"));
    };
    o.with::<XurHook, _>(|h| {
        h.0.lock()
            .map(|g| g.original_function().as_ptr() as usize)
            .map_err(|_| RuntimeError::new("hook lock poisoned"))
    })
    .ok_or_else(|| RuntimeError::new("the receiver is not a Hook"))?
}
