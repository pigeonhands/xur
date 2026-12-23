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
//! let hook = hooking::by_name("getenv", |name: usize| -> Option<usize> {
//!     None // inspect `name`, then let the original run
//! })?;
//! hook.apply()?;
//! hook.remove()?;
//! ```
//!
//! `create_as`/`by_name_as`/`in_module_as` take the hooked function's
//! signature as a `fn(..) -> R` turbofish, and an optional calling
//! convention, instead: for a struct by value, arguments on the stack, any
//! return type, or another convention (x86 `stdcall`, `thiscall`, …).
//!
//! ```text
//! use std::native;
//! use std::stub::hooking;
//!
//! let hook = hooking::create_as::<fn(i32, i32) -> i32>(add, |a, b| Some(a * b),
//!     native::CallConv::Stdcall)?;
//! hook.apply()?;
//! ```

use std::ffi::{CString, c_void};
use std::ptr::NonNull;
use std::sync::Mutex;

use facet::Facet;
use hooking::native::CallConv;
use xur_runtime::marshal::Raise;
use xur_runtime::{OneOf, OptionalArg, Registry, RuntimeError, XurCallback, one_of};
use xur_std::native::{Builder, FnSig, Func, builder_at_addr, func_at_addr};

use super::native_hook;
use super::native_hook::declared::{DeclaredHook, DeclaredTarget, Mode};

#[derive(Facet, Clone)]
#[facet(opaque)]
pub(crate) struct XurSkip;

impl std::fmt::Display for XurSkip {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Skip")
    }
}

/// A script's hook: a plain detour to an address, a native hook with a
/// declared signature, or (on x86-64) a save-registers hook; the last two own
/// their xur function detour.
///
/// Like a plain hook, an applied function hook keeps running after the
/// script drops its `Hook` value. The hook's code and its detour stay
/// allocated then, applied or not: a call may still be running them.
enum HeldHook {
    Detour(hooking::Hook<'static>),
    Declared(native_hook::declared::InstalledHook),
    #[cfg(target_arch = "x86_64")]
    Function(hooking::SavedRegisterHook<'static>),
}

// A hook is pointers to its patched target and placed code, which any thread
// may apply or remove; the script's handle serializes that through its Mutex.
unsafe impl Send for HeldHook {}
unsafe impl Sync for HeldHook {}

impl std::ops::Deref for HeldHook {
    type Target = dyn hooking::HookKind;

    fn deref(&self) -> &Self::Target {
        match self {
            HeldHook::Detour(hook) => hook,
            HeldHook::Declared(hook) => &**hook,
            #[cfg(target_arch = "x86_64")]
            HeldHook::Function(hook) => hook,
        }
    }
}

impl std::ops::DerefMut for HeldHook {
    fn deref_mut(&mut self) -> &mut Self::Target {
        match self {
            HeldHook::Detour(hook) => hook,
            HeldHook::Declared(hook) => &mut **hook,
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
// A script reads the variants and what they carry, through reflection.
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
    to_address: impl FnOnce(NonNull<c_void>) -> Result<hooking::Hook<'static>, String>,
    to_function: impl FnOnce(native_hook::HookEntry) -> Result<HeldHook, String>,
) -> Result<XurHook, HookError> {
    let hook = match detour {
        Detour::Address(address) => native_hook::code_address(address as *mut u8)
            .and_then(to_address)
            .map(HeldHook::Detour),
        Detour::Function(callback) => {
            native_hook::HookEntry::callback(callback).and_then(to_function)
        }
    };
    hook.map(|hook| XurHook(std::sync::Arc::new(Mutex::new(hook))))
        .map_err(HookError::CreateFailed)
}

#[cfg(target_arch = "x86_64")]
fn function_hook(
    install: Result<hooking::SavedRegisterHook<'static>, String>,
) -> Result<HeldHook, String> {
    install.map(HeldHook::Function)
}

#[cfg(not(target_arch = "x86_64"))]
fn function_hook(_install: std::convert::Infallible) -> Result<HeldHook, String> {
    Err("function detours are only supported on x86_64".to_owned())
}

/// Creates a native hook at `target`, running `detour` for a function of the
/// declared `signature`, called with `conv` (the platform's by default).
fn declared_hook(
    target: DeclaredTarget<'_>,
    signature: FnSig,
    detour: XurCallback,
    conv: Option<CallConv>,
) -> Result<XurHook, HookError> {
    let hook = DeclaredHook::new(
        detour,
        Mode::Detour,
        &signature.params,
        &signature.ret,
        conv.unwrap_or_default(),
    )
    .and_then(|hook| native_hook::declared::install(target, hook))
    .map_err(HookError::CreateFailed)?;
    Ok(XurHook(std::sync::Arc::new(Mutex::new(
        HeldHook::Declared(hook),
    ))))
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
        |address| {
            // SAFETY: the script vouches that the symbol names a function
            // and that the detour address is one of the same signature.
            unsafe {
                hooking::HookBuilder::symbol(module.as_deref(), &symbol)
                    .with_writer(native_hook::hook_writer())
                    .detour_raw(address)
            }
            .map_err(|e| e.to_string())
        },
        |entry| {
            #[cfg(target_arch = "x86_64")]
            return function_hook(native_hook::install_by_name(
                module.as_deref(),
                &symbol,
                entry,
                native_hook::EnteredFrom::Native,
            ));
            #[cfg(not(target_arch = "x86_64"))]
            {
                let _ = entry;
                function_hook(unreachable!())
            }
        },
    );
    hook.map_err(|e| name_symbol(&name, e))
}

/// `error`, naming the symbol `name`: the lookup's own error doesn't.
fn name_symbol(name: &str, error: HookError) -> HookError {
    match error {
        HookError::CreateFailed(why) => HookError::CreateFailed(format!("{name}: {why}")),
        other => other,
    }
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
                    |address| {
                        let target = native_hook::code_address(target as *mut u8)?;
                        // SAFETY: the script vouches that `target` is the
                        // start of a function and that the detour address
                        // is one of the same signature.
                        unsafe {
                            hooking::HookBuilder::at(target)
                                .with_writer(native_hook::hook_writer())
                                .detour_raw(address)
                        }
                        .map_err(|e| e.to_string())
                    },
                    |entry| {
                        #[cfg(target_arch = "x86_64")]
                        return function_hook(native_hook::install(
                            target as *mut u8,
                            entry,
                            native_hook::EnteredFrom::Native,
                        ));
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

        // The same, with the hooked function's signature declared as a
        // `fn(..) -> R` turbofish and an optional calling convention: a native
        // hook, which reads structs, stack arguments and any return type.
        // The turbofish is read last: it takes no argument of its own.
        m.named_function(
            "create_as",
            &["target", "detour", "conv", "signature"],
            |target: usize,
             detour: XurCallback,
             conv: OptionalArg<CallConv>,
             signature: FnSig|
             -> Result<XurHook, HookError> {
                declared_hook(
                    DeclaredTarget::Address(target as *mut u8),
                    signature,
                    detour,
                    conv.0,
                )
            },
        );

        m.named_function(
            "by_name_as",
            &["symbol", "detour", "conv", "signature"],
            |symbol: String,
             detour: XurCallback,
             conv: OptionalArg<CallConv>,
             signature: FnSig|
             -> Result<XurHook, HookError> {
                let symbol_name = c_string(&symbol)?;
                let target = DeclaredTarget::Symbol {
                    module: None,
                    symbol: &symbol_name,
                };
                declared_hook(target, signature, detour, conv.0)
                    .map_err(|e| name_symbol(&symbol, e))
            },
        );

        m.named_function(
            "in_module_as",
            &["module", "symbol", "detour", "conv", "signature"],
            |module: String,
             symbol: String,
             detour: XurCallback,
             conv: OptionalArg<CallConv>,
             signature: FnSig|
             -> Result<XurHook, HookError> {
                let module_name = c_string(&module)?;
                let symbol_name = c_string(&symbol)?;
                let target = DeclaredTarget::Symbol {
                    module: Some(&module_name),
                    symbol: &symbol_name,
                };
                declared_hook(target, signature, detour, conv.0)
                    .map_err(|e| name_symbol(&format!("{module}!{symbol}"), e))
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
            Ok(guard.target().as_ptr() as usize)
        });

        ty.method("is_applied", |h: &XurHook| -> Result<bool, HookError> {
            let guard = h.0.lock().map_err(|_| HookError::LockPoisoned)?;
            Ok(guard.is_applied())
        });

        // How many bytes of the target's code applying the hook overwrites.
        ty.method("patch_len", |h: &XurHook| -> Result<usize, HookError> {
            let guard = h.0.lock().map_err(|_| HookError::LockPoisoned)?;
            Ok(guard.patch_len())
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
        // arena and `Hook` has no revert-on-drop, so the returned caller stays
        // valid even after the `Hook` handle is dropped.
        ty.named_method(
            "original_fn",
            &["signature"],
            |h: &XurHook, sig: FnSig| -> Raise<Func> {
                let addr = match h.0.lock() {
                    Ok(g) => g.original_function().as_ptr() as usize,
                    Err(_) => return Raise(Err(RuntimeError::new("hook lock poisoned"))),
                };
                Raise(func_at_addr(addr, &sig.params, &sig.ret).map_err(RuntimeError::new))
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
                    .map_err(|(error, _hook)| HookError::RemoveFailed(error.to_string())),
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

#[cfg(test)]
mod tests {
    use super::native_hook::test_scripts::{load, run_main};
    use std::hint::black_box;

    #[inline(never)]
    extern "C" fn doubled(value: i64) -> i64 {
        black_box(value.wrapping_mul(2).wrapping_add(black_box(0)))
    }

    #[inline(never)]
    extern "C" fn tripled(value: i64) -> i64 {
        black_box(value.wrapping_mul(3).wrapping_add(black_box(0)))
    }

    #[inline(never)]
    extern "C" fn halved(value: i64) -> i64 {
        black_box(value.wrapping_div(2).wrapping_add(black_box(0)))
    }

    #[test]
    fn a_hook_says_whether_it_is_applied_and_how_much_code_it_overwrites() {
        let target = halved as *const () as usize;
        let detour = tripled as *const () as usize;
        let vm = load(&format!(
            r#"
use std::stub::hooking;

fn main() -> (bool, bool, bool, i64) {{
    let hook = hooking::create({target}, {detour}).unwrap();
    let before = hook.is_applied().unwrap();
    hook.apply().unwrap();
    let applied = hook.is_applied().unwrap();
    hook.remove().unwrap();
    (before, applied, hook.is_applied().unwrap(), hook.patch_len().unwrap())
}}
"#
        ));
        let xur_runtime::Value::Tuple(states) = run_main(&vm) else {
            panic!("main returns a tuple");
        };
        assert_eq!(states[0], xur_runtime::Value::Bool(false));
        assert_eq!(states[1], xur_runtime::Value::Bool(true));
        assert_eq!(states[2], xur_runtime::Value::Bool(false));
        // A jump over the start of the function: at least a rel32 one.
        let xur_runtime::Value::Int(length) = &states[3] else {
            panic!("patch_len is an integer");
        };
        assert!(
            length
                .to_i64()
                .is_some_and(|length| (5..=32).contains(&length))
        );
        let call: extern "C" fn(i64) -> i64 = black_box(halved);
        assert_eq!(call(black_box(8)), 4);
    }

    #[test]
    fn a_detour_to_an_address_is_applied_and_outlives_its_handle() {
        let target = doubled as *const () as usize;
        let detour = tripled as *const () as usize;
        let vm = load(&format!(
            r#"
use std::stub::hooking;

fn main() -> hooking::Hook {{
    let hook = hooking::create({target}, {detour}).unwrap();
    hook.apply().unwrap();
    hook
}}
"#
        ));
        let call: extern "C" fn(i64) -> i64 = black_box(doubled);
        assert_eq!(call(black_box(7)), 14);
        let hook = run_main(&vm);
        assert_eq!(call(black_box(7)), 21);
        // The script's handle going away leaves the hook applied.
        drop(hook);
        assert_eq!(call(black_box(7)), 21);
    }
}
