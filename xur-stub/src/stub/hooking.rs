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

use std::ffi::CString;
use std::sync::Mutex;

use facet::Facet;
use hooking::HookTarget;
use hooking::native::CallConv;
use xur_runtime::marshal::Raise;
use xur_runtime::{OneOf, OptionalArg, Registry, RuntimeError, XurCallback, one_of};
use xur_std::native::{Builder, FnSig, Func, builder_at_addr, func_at_addr};

use super::native_hook;
use super::native_hook::applied::{self, AlreadyHooked, HookFailure};
use super::native_hook::declared::{DeclaredHook, InstalledHook, Mode};

mod places;
mod slots;

#[derive(Facet, Clone)]
#[facet(opaque)]
pub(crate) struct XurSkip;

impl std::fmt::Display for XurSkip {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Skip")
    }
}

/// A script's hook: a plain detour to an address, or a hook that owns its
/// xur function detour.
///
/// Like a plain hook, an applied function hook keeps running after the
/// script drops its `Hook` value. The hook's code and its detour stay
/// allocated then, applied or not: a call may still be running them.
enum HeldHook {
    Detour(hooking::Hook<'static>),
    Function(InstalledHook),
    /// A function pointer swapped for another: an import of a module, an
    /// entry of a table of functions. With the address it is swapped for.
    Slot(hooking::SlotHook, usize),
}

impl HeldHook {
    /// What applying the hook writes: the jump over the start of the
    /// target, or the pointer put in the slot.
    fn patch_bytes(&self) -> Vec<u8> {
        match self {
            HeldHook::Detour(hook) => hook.patch_bytes().to_vec(),
            HeldHook::Function(hook) => hook.patch_bytes().to_vec(),
            HeldHook::Slot(_, detour) => detour.to_ne_bytes().to_vec(),
        }
    }

    /// What removing the hook writes back: the target's own bytes, or the
    /// pointer the slot held.
    fn original_bytes(&self) -> Vec<u8> {
        match self {
            HeldHook::Detour(hook) => hook.original_bytes().to_vec(),
            HeldHook::Function(hook) => hook.original_bytes().to_vec(),
            HeldHook::Slot(hook, _) => (hook.original_function().as_ptr() as usize)
                .to_ne_bytes()
                .to_vec(),
        }
    }

    /// This hook, just made, unless what it would change is hooked already.
    fn on_a_free_target(self) -> Result<XurHook, HookError> {
        applied::check_free(self.target().as_ptr() as usize)?;
        Ok(XurHook(std::sync::Arc::new(Mutex::new(self))))
    }

    fn apply(&mut self) -> Result<(), HookError> {
        let (patch, original) = (self.patch_bytes(), self.original_bytes());
        // SAFETY: the script vouched for the target and the detour when it
        // made the hook.
        unsafe { applied::apply(&mut **self, patch, original) }.map_err(|failure| match failure {
            HookFailure::AlreadyHooked(hooked) => hooked.into(),
            HookFailure::Other(why) => HookError::ApplyFailed(why),
        })
    }

    fn remove(&mut self) -> hooking::Result<()> {
        // SAFETY: as for `apply`.
        unsafe { applied::remove(&mut **self) }
    }

    /// The code the patch jumps to on the way to the detour, when the hook
    /// placed any.
    fn trampoline(&self) -> Option<usize> {
        match self {
            HeldHook::Detour(hook) => Some(hook.trampoline().as_ptr() as usize),
            HeldHook::Function(hook) => hook.trampoline().map(|code| code.as_ptr() as usize),
            HeldHook::Slot(..) => None,
        }
    }

    /// Whether the original, when the detour lets a call through, runs with
    /// nothing of the hook on the stack. A detour that is an address is
    /// jumped to, and whatever it does is its own.
    fn is_frameless(&self) -> bool {
        match self {
            HeldHook::Detour(_) | HeldHook::Slot(..) => true,
            HeldHook::Function(hook) => hook.is_frameless(),
        }
    }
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
            HeldHook::Function(hook) => &**hook,
            HeldHook::Slot(hook, _) => hook,
        }
    }
}

impl std::ops::DerefMut for HeldHook {
    fn deref_mut(&mut self) -> &mut Self::Target {
        match self {
            HeldHook::Detour(hook) => hook,
            HeldHook::Function(hook) => &mut **hook,
            HeldHook::Slot(hook, _) => hook,
        }
    }
}

/// A script's `Hook`. Clones are handles to the same hook; what happens when
/// the last one is dropped is [`HeldHook`]'s.
#[derive(Facet, Clone)]
#[facet(opaque)]
pub(crate) struct XurHook(std::sync::Arc<Mutex<HeldHook>>);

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
    /// The script's handle to a hook that runs a xur function.
    #[cfg(any(feature = "hao-runtime", feature = "mono"))]
    pub(crate) fn of_function(hook: InstalledHook) -> Self {
        Self(std::sync::Arc::new(Mutex::new(HeldHook::Function(hook))))
    }

    /// Applies the hook and guards it.
    fn guard(&self) -> Result<XurHookGuard, HookError> {
        xur_runtime::lock(&self.0).apply()?;
        // The guard holds its own handle, removing through it.
        // SAFETY: the hook is applied, and removed as `Hook.remove` does.
        let guard = unsafe {
            hooking::HookGuard::apply_with(
                self.clone(),
                |_applied| Ok(()),
                |hook| xur_runtime::lock(&hook.0).remove(),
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
    /// What the hook would change, at this address, is hooked already, by a
    /// hook that is still applied.
    AlreadyHooked(usize),
    ApplyFailed(String),
    RemoveFailed(String),
}

impl From<AlreadyHooked> for HookError {
    fn from(hooked: AlreadyHooked) -> Self {
        HookError::AlreadyHooked(hooked.0)
    }
}

one_of! {
    /// A hook's detour: the address of a replacement function, or a xur
    /// function whose declared parameters are the hooked function's
    /// arguments and whose `Option` result overrides its return.
    enum Detour as "Detour" {
        Address(usize),
        Function(XurCallback),
    }
}

impl HookError {
    /// This error, saying it is of `what`: a failure to make a hook doesn't
    /// itself name what was to be hooked.
    fn naming(self, what: &str) -> Self {
        match self {
            HookError::CreateFailed(why) => HookError::CreateFailed(format!("{what}: {why}")),
            other => other,
        }
    }
}

/// Creates a hook on `target` with `detour`: a plain detour to an address,
/// or a hook running a xur function, for a function of the signature the
/// function's own types describe.
fn create_hook(detour: Detour, target: HookTarget) -> Result<XurHook, HookError> {
    applied::check_free(target.address())?;
    let hook = match detour {
        Detour::Address(address) => {
            native_hook::code_address(address as *mut u8).and_then(|detour| {
                // SAFETY: the script vouches that the target is the start of
                // a function and that the detour address is one of the same
                // signature.
                unsafe {
                    hooking::HookBuilder::at(target)
                        .with_writer(native_hook::hook_writer())
                        .detour_raw(detour)
                }
                .map(HeldHook::Detour)
                .map_err(|e| e.to_string())
            })
        }
        Detour::Function(callback) => DeclaredHook::from_callback(callback, Mode::Detour)
            .and_then(|hook| native_hook::declared::install(target, hook))
            .map(HeldHook::Function),
    };
    hook.map_err(HookError::CreateFailed)?.on_a_free_target()
}

/// Creates a native hook on `target`, running `detour` for a function of the
/// declared `signature`, called with `conv` (the platform's by default).
fn declared_hook(
    target: HookTarget,
    signature: FnSig,
    detour: XurCallback,
    conv: Option<CallConv>,
) -> Result<XurHook, HookError> {
    applied::check_free(target.address())?;
    let hook = DeclaredHook::new(
        detour,
        Mode::Detour,
        &signature.params,
        &signature.ret,
        conv.unwrap_or_default(),
    )
    .and_then(|hook| native_hook::declared::install(target, hook))
    .map_err(HookError::CreateFailed)?;
    HeldHook::Function(hook).on_a_free_target()
}

fn c_string(text: &str) -> Result<CString, HookError> {
    CString::new(text).map_err(|e| HookError::CreateFailed(e.to_string()))
}

/// The function at `address`, to hook.
fn address_target(address: usize) -> Result<HookTarget, HookError> {
    native_hook::code_address(address as *mut u8)
        .map(HookTarget::from)
        .map_err(HookError::CreateFailed)
}

/// Makes a hook on the exported `symbol`, in `module` or (when `None`) any
/// loaded one, with `hook`. An error names the symbol.
fn hook_symbol(
    module: Option<&str>,
    symbol: &str,
    hook: impl FnOnce(HookTarget) -> Result<XurHook, HookError>,
) -> Result<XurHook, HookError> {
    let target = || {
        let module = module.map(c_string).transpose()?;
        HookTarget::symbol(module.as_deref(), &c_string(symbol)?)
            .map_err(|e| HookError::CreateFailed(e.to_string()))
    };
    target().and_then(hook).map_err(|error| match module {
        Some(module) => error.naming(&format!("{module}!{symbol}")),
        None => error.naming(symbol),
    })
}

pub(crate) fn register(registry: &Registry) {
    // Registered at once, not when a script first looks inside the module:
    // a method pointer's hooks give this module's `Hook` to scripts that
    // never name the module, and a type nobody registered has no methods.
    let mut module = registry.module("std::stub::hooking");
    let m = &mut module;
    {
        m.ty_named::<XurSkip>("Skip");
        m.ty::<HookError>();

        m.function("Skip", || -> XurSkip { XurSkip });

        m.named_function(
            "create",
            &["target", "detour"],
            |target: usize, detour: OneOf<Detour>| -> Result<XurHook, HookError> {
                create_hook(detour.0, address_target(target)?)
            },
        );

        m.named_function(
            "by_name",
            &["symbol", "detour"],
            |symbol: String, detour: OneOf<Detour>| -> Result<XurHook, HookError> {
                hook_symbol(None, &symbol, |target| create_hook(detour.0, target))
            },
        );

        m.named_function(
            "in_module",
            &["module", "symbol", "detour"],
            |module: String, symbol: String, detour: OneOf<Detour>| -> Result<XurHook, HookError> {
                hook_symbol(Some(&module), &symbol, |target| {
                    create_hook(detour.0, target)
                })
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
                declared_hook(address_target(target)?, signature, detour, conv.0)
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
                hook_symbol(None, &symbol, |target| {
                    declared_hook(target, signature, detour, conv.0)
                })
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
                hook_symbol(Some(&module), &symbol, |target| {
                    declared_hook(target, signature, detour, conv.0)
                })
            },
        );

        native_hook::call_object::register(m);
        places::register(m);
        slots::register(m);

        let mut ty = m.ty_named::<XurHook>("Hook");

        ty.method("apply", |h: &XurHook| -> Result<(), HookError> {
            let mut guard = h.0.lock().map_err(|_| HookError::LockPoisoned)?;
            guard.apply()
        });

        ty.method("remove", |h: &XurHook| -> Result<(), HookError> {
            let mut guard = h.0.lock().map_err(|_| HookError::LockPoisoned)?;
            guard
                .remove()
                .map_err(|e| HookError::RemoveFailed(e.to_string()))
        });

        ty.method("original", |h: &XurHook| -> Result<usize, HookError> {
            let guard = h.0.lock().map_err(|_| HookError::LockPoisoned)?;
            let original = guard.original_function().as_ptr() as usize;
            native_hook::warn_if_managed_original(original);
            Ok(original)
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

        // What applying the hook writes over the target (the jump), or
        // into the slot (the pointer).
        ty.method("patch_bytes", |h: &XurHook| -> Result<Vec<u8>, HookError> {
            let guard = h.0.lock().map_err(|_| HookError::LockPoisoned)?;
            Ok(guard.patch_bytes())
        });

        // What removing the hook writes back: the target's own bytes, or
        // the pointer the slot held.
        ty.method(
            "original_bytes",
            |h: &XurHook| -> Result<Vec<u8>, HookError> {
                let guard = h.0.lock().map_err(|_| HookError::LockPoisoned)?;
                Ok(guard.original_bytes())
            },
        );

        // The code the patch jumps to on the way to the detour; None for a
        // hook that placed none (a slot hook, a detour in reach of the
        // patch's own jump).
        ty.method(
            "trampoline",
            |h: &XurHook| -> Result<Option<usize>, HookError> {
                let guard = h.0.lock().map_err(|_| HookError::LockPoisoned)?;
                Ok(guard.trampoline())
            },
        );

        // Whether the original, when the detour lets a call through, runs
        // with nothing of the hook on the stack: what an exception a
        // managed original throws needs to reach its caller.
        ty.method("is_frameless", |h: &XurHook| -> Result<bool, HookError> {
            let guard = h.0.lock().map_err(|_| HookError::LockPoisoned)?;
            Ok(guard.is_frameless())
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
                native_hook::warn_if_managed_original(addr);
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
    }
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

    #[inline(never)]
    extern "C" fn negated(value: i64) -> i64 {
        black_box(-value)
    }

    #[test]
    fn a_second_hook_on_a_hooked_function_is_an_error_until_the_first_is_removed() {
        let target = negated as *const () as usize;
        let detour = tripled as *const () as usize;
        let vm = load(&format!(
            r#"
use std::stub::hooking;

fn refused(result: Result<hooking::Hook, hooking::HookError>) -> bool {{
    match result {{
        Err(hooking::HookError::AlreadyHooked(address)) => address == {target},
        Err(_) => false,
        Ok(_) => false,
    }}
}}

fn main() -> (bool, bool, bool, bool) {{
    let hook = hooking::create({target}, {detour}).unwrap();
    hook.apply().unwrap();
    let by_address = refused(hooking::create({target}, {detour}));
    let declared = refused(hooking::create_as::<fn(i64) -> i64>({target}, |value| None));
    // The hook itself is applied already, which is no error.
    let again = hook.apply().is_ok();
    hook.remove().unwrap();
    let next = hooking::create({target}, {detour}).unwrap();
    next.apply().unwrap();
    next.remove().unwrap();
    (by_address, declared, again, next.is_applied().unwrap())
}}
"#
        ));
        let xur_runtime::Value::Tuple(outcomes) = run_main(&vm) else {
            panic!("main returns a tuple");
        };
        assert_eq!(outcomes[0], xur_runtime::Value::Bool(true));
        assert_eq!(outcomes[1], xur_runtime::Value::Bool(true));
        assert_eq!(outcomes[2], xur_runtime::Value::Bool(true));
        assert_eq!(outcomes[3], xur_runtime::Value::Bool(false));
        let call: extern "C" fn(i64) -> i64 = black_box(negated);
        assert_eq!(call(black_box(7)), -7);
    }

    #[inline(never)]
    extern "C" fn quartered(value: i64) -> i64 {
        black_box(value / 4)
    }

    fn integer(value: &xur_runtime::Value) -> i64 {
        match value {
            xur_runtime::Value::Int(integer) => integer.to_i64().unwrap(),
            other => panic!("{}", other.kind()),
        }
    }

    #[test]
    fn a_hook_gives_the_bytes_it_writes_and_restores_and_says_it_is_frameless() {
        let target = quartered as *const () as usize;
        let before = unsafe { std::slice::from_raw_parts(target as *const u8, 5) }.to_vec();
        let vm = load(&format!(
            r#"
use std::stub::hooking;

fn main() -> (i64, i64, i64, bool, bool, bool) {{
    let hook = hooking::create({target}, |value: i64| None).unwrap();
    let patch = hook.patch_bytes().unwrap();
    let original = hook.original_bytes().unwrap();
    let length = hook.patch_len().unwrap();
    (
        patch.len() - length,
        original.len() - length,
        original[0],
        patch[0] != original[0],
        hook.trampoline().unwrap().is_some(),
        hook.is_frameless().unwrap(),
    )
}}
"#
        ));
        let xur_runtime::Value::Tuple(seen) = run_main(&vm) else {
            panic!("main returns a tuple");
        };
        assert_eq!(integer(&seen[0]), 0);
        assert_eq!(integer(&seen[1]), 0);
        assert_eq!(integer(&seen[2]), i64::from(before[0]));
        assert_eq!(seen[3], xur_runtime::Value::Bool(true));
        assert_eq!(seen[4], xur_runtime::Value::Bool(true));
        assert_eq!(seen[5], xur_runtime::Value::Bool(true));
    }

    /// A function whose code is found by its bytes: it starts with a
    /// constant no other code holds.
    #[inline(never)]
    extern "C" fn marked(value: i64) -> i64 {
        black_box(value ^ 0x5eed_c0de_1234_5678)
    }

    /// As `marked`, for the test that hooks it by its offset.
    #[inline(never)]
    extern "C" fn marked_by_offset(value: i64) -> i64 {
        black_box(black_box(value) ^ 0x5eed_c0de_1234_5678)
    }

    /// Calls `marked` through a `call` of its own, for a pattern to find.
    #[inline(never)]
    extern "C" fn calls_marked(value: i64) -> i64 {
        black_box(marked(black_box(value))) + 1
    }

    /// The offset of `address` from the base of the test binary.
    #[cfg(all(unix, any(feature = "hao-runtime", feature = "mono")))]
    fn offset_in_this_program(address: usize) -> usize {
        let mut info: libc::Dl_info = unsafe { std::mem::zeroed() };
        // SAFETY: `info` is a valid place for the answer.
        assert_ne!(unsafe { libc::dladdr(address as *const _, &mut info) }, 0);
        address - info.dli_fbase as usize
    }

    #[cfg(all(unix, any(feature = "hao-runtime", feature = "mono")))]
    #[test]
    fn a_function_is_hooked_by_its_offset_in_its_module() {
        let offset = offset_in_this_program(marked_by_offset as *const () as usize);
        let vm = load(&format!(
            r#"
use std::stub::hooking;

fn main() -> fn() {{
    let hook = hooking::at_offset("", {offset}).unwrap()
        .hook_as::<fn(i64) -> i64>(|value| if value == 7 {{ Some(70) }} else {{ None }})
        .unwrap();
    hook.apply().unwrap();
    || hook.remove().unwrap()
}}
"#
        ));
        let remove = super::native_hook::test_scripts::callback_from_main(&vm);
        let call: extern "C" fn(i64) -> i64 = black_box(marked_by_offset);
        assert_eq!(call(black_box(7)), 70);
        assert_eq!(call(black_box(1)), 1 ^ 0x5eed_c0de_1234_5678);
        remove.call(&[]).unwrap();
        assert_eq!(call(black_box(7)), 7 ^ 0x5eed_c0de_1234_5678);
    }

    #[test]
    fn a_pattern_that_matches_nowhere_names_itself_and_its_module() {
        let vm = load(
            r#"
use std::fmt;
use std::stub::hooking;

fn main() -> str {
    match hooking::at_pattern("", "de ad be ef 00 11 22 33 44 55 66 77 88 99 aa bb cc dd fe ed") {
        Ok(_) => "found",
        Err(error) => fmt::format("{}", error),
    }
}
"#,
        );
        let xur_runtime::Value::Str(error) = run_main(&vm) else {
            panic!("main returns text");
        };
        assert!(error.contains("de ad be ef"), "{error}");
        assert!(error.contains("the main program"), "{error}");
    }

    #[test]
    fn what_a_target_is_made_from_is_named_when_there_is_none() {
        let vm = load(
            r#"
use std::fmt;
use std::stub::hooking;

fn why(target: Result<hooking::Target, hooking::HookError>) -> str {
    match target {
        Ok(target) => fmt::format("found {}", target),
        Err(error) => fmt::format("{}", error),
    }
}

fn main() -> str {
    let start = hooking::at_offset("", 0).unwrap();
    // No address is readable this far below a module.
    let nothing = start.offset(-0x7fff_ffff_ffff_0000);
    fmt::format("{}\n{}\n{}\n{}",
        why(hooking::at_offset("", 0x7fff_ffff_ffff)),
        why(hooking::at_offset("no_such_module", 16)),
        why(hooking::at_pattern("", "4 bytes")),
        why(nothing.follow_call()))
}
"#,
        );
        let errors = super::native_hook::test_scripts::run_main_text(&vm);
        let errors: Vec<&str> = errors.lines().collect();
        for (error, named) in errors.iter().zip([
            &["offset 0x7fffffffffff", "the main program"][..],
            &["offset 0x10", "no_such_module"],
            &["4 bytes", "the main program"],
            &["no call to follow", "can't be read"],
        ]) {
            for named in named {
                assert!(error.contains(named), "{error}: no {named}");
            }
        }
    }

    #[test]
    fn a_call_found_by_a_pattern_is_followed_to_the_function_it_calls() {
        // The `call rel32` in `calls_marked` that goes to `marked`, with
        // enough of the code before it to match nowhere else.
        let caller = calls_marked as *const () as usize;
        let callee = marked as *const () as usize;
        // SAFETY: the function is at least this long: it calls and adds.
        let code = unsafe { std::slice::from_raw_parts(caller as *const u8, 64) };
        let call_at = (0..code.len() - 5)
            .find(|&at| {
                code[at] == 0xe8 && {
                    let operand = i32::from_le_bytes(code[at + 1..at + 5].try_into().unwrap());
                    (caller + at + 5).wrapping_add_signed(operand as isize) == callee
                }
            })
            .expect("calls_marked calls marked");
        let pattern: Vec<String> = code[..call_at + 1]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .chain((0..4).map(|_| "??".to_owned()))
            .collect();
        let (pattern, back) = (pattern.join(" "), call_at);
        let vm = load(&format!(
            r#"
use std::stub::hooking;

fn main() -> hooking::Hook {{
    let hook = hooking::at_pattern("", "{pattern}").unwrap()
        .offset({back}).follow_call().unwrap()
        .hook(|value: i64| if value == 9 {{ Some(90) }} else {{ None }})
        .unwrap();
    hook.apply().unwrap();
    hook
}}
"#
        ));
        let _hook = run_main(&vm);
        let call: extern "C" fn(i64) -> i64 = black_box(calls_marked);
        assert_eq!(call(black_box(9)), 91);
        assert_eq!(call(black_box(2)), (2 ^ 0x5eed_c0de_1234_5678) + 1);
    }

    #[inline(never)]
    extern "C" fn plus_one(value: i64) -> i64 {
        black_box(value + 1)
    }

    #[inline(never)]
    extern "C" fn plus_hundred(value: i64) -> i64 {
        black_box(value + 100)
    }

    #[test]
    fn a_slot_hook_swaps_a_table_entry_and_gives_the_pointer_it_held() {
        // An object that starts with a pointer to its table of functions.
        let table: &'static mut [usize; 2] =
            Box::leak(Box::new([0, plus_one as *const () as usize]));
        let object: &'static mut usize = Box::leak(Box::new(table.as_ptr() as usize));
        let (object, entry) = (object as *mut usize as usize, &raw const table[1]);
        let detour = plus_hundred as *const () as usize;
        let vm = load(&format!(
            r#"
use std::stub::hooking;

fn main() -> (i64, bool, i64, bool) {{
    let hook = hooking::vtable_slot({object}, 1, {detour}).unwrap();
    hook.apply().unwrap();
    let applied = hook.is_applied().unwrap();
    let original = hook.original().unwrap();
    hook.remove().unwrap();
    let again = hooking::pointer_slot(hook.target().unwrap(), {detour}).unwrap();
    again.apply().unwrap();
    (original, applied, again.target().unwrap(), again.trampoline().unwrap().is_none())
}}
"#
        ));
        let xur_runtime::Value::Tuple(seen) = run_main(&vm) else {
            panic!("main returns a tuple");
        };
        assert_eq!(integer(&seen[0]) as usize, plus_one as *const () as usize);
        assert_eq!(seen[1], xur_runtime::Value::Bool(true));
        assert_eq!(integer(&seen[2]) as usize, entry as usize);
        assert_eq!(seen[3], xur_runtime::Value::Bool(true));
        // SAFETY: the entry holds one of the two functions, of this type.
        let through_the_table: extern "C" fn(i64) -> i64 =
            unsafe { std::mem::transmute(entry.read_volatile()) };
        assert_eq!(through_the_table(1), 101);
    }
    extern "C" fn no_parent() -> libc::pid_t {
        -77
    }

    #[cfg(unix)]
    #[test]
    fn an_import_slot_hook_redirects_the_calls_of_the_importing_module_only() {
        let detour = no_parent as *const () as usize;
        let vm = load(&format!(
            r#"
use std::fmt;
use std::stub::hooking;

fn main() -> str {{
    let missing = match hooking::import_slot("", "", "no_such_symbol_is_imported", {detour}) {{
        Ok(_) => "hooked",
        Err(error) => fmt::format("{{}}", error),
    }};
    let hook = hooking::import_slot("", "", "getppid", {detour}).unwrap();
    hook.apply().unwrap();
    missing
}}
"#
        ));
        let xur_runtime::Value::Str(missing) = run_main(&vm) else {
            panic!("main returns text");
        };
        assert!(
            missing.contains("no_such_symbol_is_imported") && missing.contains("the main program"),
            "{missing}"
        );
        // The hook stays: nothing else here asks for the parent process.
        // SAFETY: `getppid` only reads; the call goes through this
        // program's import of it.
        assert_eq!(black_box(unsafe { libc::getppid() }), -77);
    }
}
