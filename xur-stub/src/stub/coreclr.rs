//! `std::stub::coreclr` — CoreCLR runtime types for calling and hooking
//! managed methods from xur scripts.
//!
//! Provides `Runtime`, `MethodPtr`, `ManagedObject`, and `CapturedRef` types
//! for resolving, calling, and hooking .NET methods. The runtime is attached
//! by an engine-specific module (e.g. `std::stub::godot`), or taken from the
//! embedder that started it with `coreclr::attach()`.
//!
//! A `ManagedObject` is a GC handle, not an address: the object stays alive
//! for as long as a script holds the value, and the value keeps naming it
//! wherever the collector moves it. The backend-agnostic machinery (the
//! shared `RUNTIME` handle, the handles, argument marshalling, calls,
//! managed-string decode) lives in [`super::managed`]; this module owns the
//! CoreCLR-named types and wires their methods to those helpers.
//!
//! ```text
//! use std::stub::godot;
//! use std::stub::coreclr;
//!
//! let rt = godot::init(9)?;
//! let method = rt.method("sts2", "Some.Type", "get_Value")?;
//! let val = method.call(obj);
//!
//! // Overloads: pick by parameter count, and by first parameter type when
//! // several overloads share a count.
//! let draw = rt.find_method("sts2", "Some.Cmd", "Draw", 2)?;
//! let attack = rt.find_method_typed("sts2", "Some.Cmd", "Attack", 1, "System.Decimal")?;
//!
//! // Fields: resolve the offset once, then read/write it on an object.
//! let visited = rt.field_offset("sts2", "Some.Type", "visited")?;
//! let n = obj.read_i32(visited)?;
//!
//! // An object a hook was called with can be kept past the hook.
//! let seen = cell::new(coreclr::null());
//! method.hook(|this: coreclr::ManagedObject| { seen.set(this); None });
//! ```

use std::sync::{Arc, Mutex};

use facet::Facet;

use xur_runtime::registry::ModuleBuilder;
use xur_runtime::{Registry, XurStr};

use super::managed::object::ObjectValue;
use super::managed::rooted::Rooted;
use super::managed::{self, Error, PtrVal, method_ptr::MethodPointer};
use super::native_hook;
#[cfg(target_arch = "x86_64")]
use super::native_hook::applied::{self, HookFailure};

// Re-exported for `godot::init`, which attaches CoreCLR and returns the handle.
pub(crate) use super::managed::RUNTIME;

// ---------------------------------------------------------------------------
// Opaque wrappers (CoreCLR-named; logic delegates to `managed`)
// ---------------------------------------------------------------------------

#[derive(Facet, Clone)]
#[facet(opaque)]
pub(crate) struct CoreClrRuntime;

impl std::fmt::Display for CoreClrRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Runtime")
    }
}

/// A method's native entry point, and the method itself when the script
/// resolved it by name, from whose metadata `hook` reads its signature.
#[derive(Facet, Clone, Copy)]
#[facet(opaque)]
struct MethodPtr {
    address: usize,
    method: Option<&'static native_hook::metadata::ManagedMethod>,
}

impl MethodPtr {
    /// The method `method` of `type_name` in `assembly`, at `address`.
    fn resolved(
        address: usize,
        assembly: &str,
        type_name: &str,
        method: &str,
        param_count: Option<usize>,
    ) -> Self {
        let method = native_hook::metadata::ManagedMethod {
            assembly: assembly.to_owned(),
            type_name: type_name.to_owned(),
            method: method.to_owned(),
            param_count,
        };
        Self {
            address,
            method: Some(method.intern()),
        }
    }
}

impl PtrVal for MethodPtr {
    fn ptr(&self) -> usize {
        self.address
    }
}

impl MethodPointer for MethodPtr {
    type Object = ManagedObject;

    fn method(&self) -> Option<&'static native_hook::metadata::ManagedMethod> {
        self.method
    }

    fn entered_from() -> native_hook::EnteredFrom {
        entered_from_a_method()
    }
}

/// How a method of the attached runtime enters a hook's detour: a CoreCLR
/// method is JIT-compiled code that jumps to the detour in cooperative mode.
pub(crate) fn entered_from_a_method() -> native_hook::EnteredFrom {
    match RUNTIME.get().map(hao_runtime::Runtime::backend) {
        Some(hao_runtime::Backend::CoreClr) => native_hook::EnteredFrom::CoreClrManaged,
        Some(hao_runtime::Backend::Mono) | None => native_hook::EnteredFrom::Native,
    }
}

impl std::fmt::Display for MethodPtr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "MethodPtr(0x{:x})", self.address)
    }
}

managed::object::object_value! {
    /// A script's `ManagedObject`: a CoreCLR object rooted in a GC handle its
    /// copies share, or null.
    pub(crate) struct ManagedObject, shown as "ManagedObject"
}

/// The `this` a `capture_this` hook last saw, rooted for as long as it is
/// the captured one. Shared by the hook (for the life of the process) and
/// the script's `CapturedRef` values.
#[derive(Default)]
pub(crate) struct CapturedObject(Mutex<Option<Arc<Rooted>>>);

impl CapturedObject {
    /// The captured object, `None` before the method's first call.
    pub(crate) fn get(&self) -> Option<Arc<Rooted>> {
        xur_runtime::lock(&self.0).clone()
    }

    /// Captures the object at `address`, a hooked call's `this`. A call on
    /// the object already captured keeps its handle.
    ///
    /// # Safety
    /// The calling thread read `address` as an object reference and the
    /// collector has not been able to move the object since: it is in a
    /// hook's detour.
    pub(crate) unsafe fn capture(&self, address: usize) -> Result<(), Error> {
        // No call into the runtime is made with the slot locked.
        if let Some(captured) = self.get()
            && captured.address()? == address
        {
            return Ok(());
        }
        // SAFETY: the caller's contract is `from_address`'s.
        let rooted = unsafe { Rooted::from_address(address) }?;
        *xur_runtime::lock(&self.0) = rooted;
        Ok(())
    }
}

#[derive(Facet, Clone)]
#[facet(opaque)]
struct CapturedRef(&'static CapturedObject);

impl std::fmt::Display for CapturedRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        managed::object::show(f, "CapturedRef", self.0.get().as_ref())
    }
}

// ---------------------------------------------------------------------------
// Registration
// ---------------------------------------------------------------------------

pub(crate) fn register(registry: &Registry) {
    registry.lazy_module("std::stub::coreclr", |m| {
        m.ty::<Error>();
        managed::object::register_object_functions::<ManagedObject>(m);

        // JIT-compiles the managed try/catch wrappers that method-pointer calls
        // go through, so a call made on a thread already running managed code (a
        // hook) turns a throw into an error rather than aborting the game. Call
        // once off that thread, at init. Idempotent.
        m.named_function("warm_try_call", &[], managed::warm_try_call);

        // The CoreCLR the process's embedder registered as its shared
        // runtime, for a host that is not one of the engines with a module
        // of its own. A runtime attached earlier stays the one in use.
        m.named_function("attach", &[], || -> Result<CoreClrRuntime, Error> {
            if RUNTIME.get().is_none() {
                let runtime = hao_runtime::runtime().map_err(Error::from)?;
                if runtime.backend() != hao_runtime::Backend::CoreClr {
                    return Err(Error::Clr(
                        "the process's shared runtime is not a CoreCLR".to_owned(),
                    ));
                }
                RUNTIME.set(runtime.clone()).ok();
            }
            Ok(CoreClrRuntime)
        });

        // Injects a dynamically-created .NET assembly from its raw bytes (e.g.
        // read from a file or built elsewhere) into the running CLR. `name` is
        // the assembly name (used for identity on Mono; cosmetic on CoreCLR).
        m.named_function(
            "load_library",
            &["name", "bytes"],
            |name: String, bytes: Vec<u8>| -> Result<(), Error> {
                let rt = RUNTIME.get().ok_or(Error::NotInitialized)?;
                rt.load_assembly_bytes(&name, &bytes).map_err(Error::from)
            },
        );

        register_runtime(m);
        register_method_ptr(m);
        register_managed_object(m);
        register_captured_ref(m);
    });
}

fn register_runtime(m: &mut ModuleBuilder<'_>) {
    let mut ty = m.ty_named::<CoreClrRuntime>("Runtime");
    managed::string::register_string::<CoreClrRuntime, ManagedObject>(&mut ty);
    ty.named_method(
        "method",
        &["assembly", "type_name", "method"],
        |_this: &CoreClrRuntime,
         assembly: XurStr,
         type_name: XurStr,
         method: XurStr|
         -> Result<MethodPtr, Error> {
            let rt = RUNTIME.get().ok_or(Error::NotInitialized)?;
            rt.method_pointer_from_loaded(&assembly, &type_name, &method)
                .or_else(|_| rt.method_pointer(&assembly, &type_name, &method))
                .map(|ptr| MethodPtr::resolved(ptr as usize, &assembly, &type_name, &method, None))
                .map_err(Error::from)
        },
    )
    .named_method(
        "find_method",
        &["assembly", "type_name", "method", "param_count"],
        |_this: &CoreClrRuntime,
         assembly: XurStr,
         type_name: XurStr,
         method: XurStr,
         param_count: i64|
         -> Result<MethodPtr, Error> {
            let rt = RUNTIME.get().ok_or(Error::NotInitialized)?;
            let pc = i32::try_from(param_count)
                .map_err(|_| Error::Clr("param_count out of range".to_string()))?;
            rt.find_method_from_loaded(&assembly, &type_name, &method, pc)
                .map(|ptr| {
                    MethodPtr::resolved(
                        ptr as usize,
                        &assembly,
                        &type_name,
                        &method,
                        usize::try_from(pc).ok(),
                    )
                })
                .map_err(Error::from)
        },
    )
    // Like `find_method`, but also requires the first parameter's type (by
    // full name, e.g. "System.Decimal"), to tell apart overloads with the
    // same parameter count.
    .named_method(
        "find_method_typed",
        &[
            "assembly",
            "type_name",
            "method",
            "param_count",
            "first_param",
        ],
        |_this: &CoreClrRuntime,
         assembly: XurStr,
         type_name: XurStr,
         method: XurStr,
         param_count: i64,
         first_param: XurStr|
         -> Result<MethodPtr, Error> {
            let rt = RUNTIME.get().ok_or(Error::NotInitialized)?;
            let pc = i32::try_from(param_count)
                .map_err(|_| Error::Clr("param_count out of range".to_string()))?;
            rt.find_method_from_loaded_typed(&assembly, &type_name, &method, pc, &first_param)
                .map(|ptr| {
                    MethodPtr::resolved(
                        ptr as usize,
                        &assembly,
                        &type_name,
                        &method,
                        usize::try_from(pc).ok(),
                    )
                })
                .map_err(Error::from)
        },
    )
    // Picks the overload by its full parameter list: each entry of
    // `param_types` is a parameter type's full name.
    .named_method(
        "find_method_sig",
        &["assembly", "type_name", "method", "param_types"],
        |_this: &CoreClrRuntime,
         assembly: XurStr,
         type_name: XurStr,
         method: XurStr,
         param_types: Vec<String>|
         -> Result<MethodPtr, Error> {
            let rt = RUNTIME.get().ok_or(Error::NotInitialized)?;
            let params: Vec<&str> = param_types.iter().map(String::as_str).collect();
            rt.find_method_from_loaded_sig(&assembly, &type_name, &method, &params)
                .map(|ptr| {
                    MethodPtr::resolved(
                        ptr as usize,
                        &assembly,
                        &type_name,
                        &method,
                        Some(params.len()),
                    )
                })
                .map_err(Error::from)
        },
    )
    // The .NET major version the runtime was started or attached with.
    .method(
        "dotnet_major",
        |_this: &CoreClrRuntime| -> Result<Option<i64>, Error> {
            let rt = RUNTIME.get().ok_or(Error::NotInitialized)?;
            Ok(rt.dotnet_major().map(i64::from))
        },
    )
    // The byte offset of an instance field within a type, for reading or
    // writing it on an object with `obj.read_i32(off)` / `obj.write_i32(off, v)`.
    // The field is looked up on the named type itself: name the declaring
    // class for an inherited field.
    .named_method(
        "field_offset",
        &["assembly", "type_name", "field"],
        |_this: &CoreClrRuntime,
         assembly: XurStr,
         type_name: XurStr,
         field: XurStr|
         -> Result<i64, Error> {
            let rt = RUNTIME.get().ok_or(Error::NotInitialized)?;
            rt.field_offset(&assembly, &type_name, &field)
                .map(|off| off as i64)
                .map_err(Error::from)
        },
    )
    .named_method(
        "load_assembly",
        &["path"],
        |_this: &CoreClrRuntime, path: XurStr| -> Result<(), Error> {
            let rt = RUNTIME.get().ok_or(Error::NotInitialized)?;
            rt.load_assembly(&*path).map_err(Error::from)
        },
    )
    .named_method(
        "type_names",
        &["assembly"],
        |_this: &CoreClrRuntime, assembly: XurStr| -> Result<Vec<String>, Error> {
            let rt = RUNTIME.get().ok_or(Error::NotInitialized)?;
            rt.type_names(&assembly).map_err(Error::from)
        },
    )
    .named_method(
        "method_names",
        &["assembly", "type_name"],
        |_this: &CoreClrRuntime,
         assembly: XurStr,
         type_name: XurStr|
         -> Result<Vec<String>, Error> {
            let rt = RUNTIME.get().ok_or(Error::NotInitialized)?;
            rt.method_names(&assembly, &type_name).map_err(Error::from)
        },
    );
}

fn register_method_ptr(m: &mut ModuleBuilder<'_>) {
    let mut ty = m.ty::<MethodPtr>();
    managed::method_ptr::register_method_ptr(&mut ty);
    ty.method(
        "capture_this",
        |p: &MethodPtr| -> Result<CapturedRef, Error> {
            if p.address == 0 {
                return Err(Error::NullPointer);
            }
            #[cfg(target_arch = "x86_64")]
            {
                // The hook roots `this` from the hooked method's own thread.
                managed::warm_try_call()?;
                applied::check_free(p.address).map_err(|hooked| Error::AlreadyHooked(hooked.0))?;
                let slot: &'static CapturedObject = Box::leak(Box::default());
                let mut hook = native_hook::registers::install_first_argument_observer(
                    p.address as *mut u8,
                    MethodPtr::entered_from(),
                    move |this| {
                        // SAFETY: `this` was read from the hooked call's
                        // arguments on the hooked method's own thread, in
                        // the hook's detour.
                        if let Err(error) = unsafe { slot.capture(this) } {
                            crate::log_error(format_args!("capture_this: {error}"));
                        }
                    },
                )
                .map_err(|e| Error::Clr(format!("hook failed: {e}")))?;
                let (patch, original) =
                    (hook.patch_bytes().to_vec(), hook.original_bytes().to_vec());
                // SAFETY: the script vouches the pointer is the start of a
                // method, whose first argument the hook only reads. The hook
                // is leaked below, applied.
                unsafe { applied::apply_for_good(&mut hook, patch, original) }.map_err(
                    |failure| match failure {
                        HookFailure::AlreadyHooked(hooked) => Error::AlreadyHooked(hooked.0),
                        HookFailure::Other(why) => Error::Clr(format!("apply hook failed: {why}")),
                    },
                )?;
                hook.leak();
                Ok(CapturedRef(slot))
            }
            #[cfg(not(target_arch = "x86_64"))]
            Err(Error::Unsupported)
        },
    )
    // `Option<MethodPtr>` — `None` when the pointer is null or doesn't resolve
    // to code, so callers get a compiler-checked Option instead of a null
    // sentinel to remember to test. A not-yet-JIT'd method still resolves to a
    // thunk (`Some`); gate that with `.looks_jitted()`.
    .method("resolve_jit", |p: &MethodPtr| -> Option<MethodPtr> {
        if p.address == 0 {
            return None;
        }
        #[cfg(target_arch = "x86_64")]
        {
            // SAFETY: the script vouches the pointer is a method's entry
            // point (its code, or a stub the runtime made for it).
            let r = unsafe { managed::resolve::one_stub(p.address) };
            (r != 0).then_some(MethodPtr {
                address: r,
                method: p.method,
            })
        }
        #[cfg(not(target_arch = "x86_64"))]
        None
    })
    // Like `resolve_jit`, but sees through a tiered-compilation
    // CallCountingStub to the method's current native body. Hook this to get
    // the real code instead of the Tier0 call counter.
    .method("resolve_jit_body", |p: &MethodPtr| -> Option<MethodPtr> {
        if p.address == 0 {
            return None;
        }
        #[cfg(target_arch = "x86_64")]
        {
            // SAFETY: as for `resolve_jit`.
            // Every stub on the way is followed; `None` when the chain of
            // stubs does not end in code.
            let body = unsafe { managed::resolve::body(p.address) }?;
            (body != 0).then_some(MethodPtr {
                address: body,
                method: p.method,
            })
        }
        #[cfg(not(target_arch = "x86_64"))]
        None
    })
    .named_method(
        "patch_precode_target",
        &["new_target"],
        |p: &MethodPtr, new_target: MethodPtr| -> Result<(), Error> {
            if p.address == 0 {
                return Err(Error::NullPointer);
            }
            #[cfg(target_arch = "x86_64")]
            {
                // SAFETY: the script vouches the pointer is a precode stub
                // and `new_target` code of the same signature.
                unsafe { hao_runtime::jit::patch_precode_target(p.address, new_target.address) }
                    .map_err(|e| Error::Clr(e.to_string()))?;
                Ok(())
            }
            #[cfg(not(target_arch = "x86_64"))]
            Err(Error::Unsupported)
        },
    )
    .named_method(
        "peek_bytes",
        &["count"],
        |p: &MethodPtr, count: i64| -> Result<String, Error> {
            if p.address == 0 {
                return Err(Error::NullPointer);
            }
            // `peek_bytes` shows at most 64 bytes.
            let shown = managed::byte_count(count)?.min(64);
            if !managed::readable(p.address, shown.max(1)) {
                return Err(Error::Memory(format!(
                    "{shown} bytes at {:#x} are not readable",
                    p.address
                )));
            }
            // SAFETY: the bytes it reads were just checked to be readable.
            Ok(unsafe { hao_runtime::jit::peek_bytes(p.address, shown) })
        },
    );
}

fn register_managed_object(m: &mut ModuleBuilder<'_>) {
    managed::object::register_object(&mut m.ty::<ManagedObject>());
}

fn register_captured_ref(m: &mut ModuleBuilder<'_>) {
    m.ty::<CapturedRef>()
        .method("get", |c: &CapturedRef| -> ManagedObject {
            ManagedObject::from_rooted(c.0.get())
        });
}
