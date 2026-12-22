//! `std::stub::coreclr` — CoreCLR runtime types for calling and hooking
//! managed methods from xur scripts.
//!
//! Provides `Runtime`, `MethodPtr`, `ManagedObject`, and `CapturedRef` types
//! for resolving, calling, and hooking .NET methods. The runtime is attached
//! by an engine-specific module (e.g. `std::stub::godot`).
//!
//! The backend-agnostic machinery (the shared `RUNTIME` handle, pointer
//! validation, argument marshalling, native calls, managed-string decode) lives
//! in [`super::managed`]; this module owns the CoreCLR-named types and wires
//! their methods to those helpers.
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
//! ```

use std::sync::atomic::{AtomicUsize, Ordering};

use facet::Facet;

use xur_runtime::convert::into_value;
use xur_runtime::registry::{ModuleBuilder, RawSig};
use xur_runtime::{FromValue, Raise, Registry, RuntimeError, TypeDesc, Value, XurCallback, XurStr};

use super::managed::{
    self, Error, ObjAddr, PtrVal, call_sig, extract_ptr, marshal_int_args, read_managed_string,
};
use super::native_hook;
use xur_std::native::FnSig;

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

unsafe impl Send for MethodPtr {}
unsafe impl Sync for MethodPtr {}

impl PtrVal for MethodPtr {
    fn ptr(&self) -> usize {
        self.address
    }
}

impl std::fmt::Display for MethodPtr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "MethodPtr(0x{:x})", self.address)
    }
}

#[derive(Facet, Clone, Copy)]
#[facet(opaque)]
#[repr(transparent)]
pub(crate) struct ManagedObject(pub(crate) usize);

// SAFETY: a ManagedObject is a transparent object address.
unsafe impl hooking::native::NativeType for ManagedObject {
    fn native_type() -> hooking::native::Type {
        hooking::native::Type::Pointer
    }
}

unsafe impl Send for ManagedObject {}
unsafe impl Sync for ManagedObject {}

impl ObjAddr for ManagedObject {
    fn addr(&self) -> usize {
        self.0
    }
}

impl std::fmt::Display for ManagedObject {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.0 == 0 {
            write!(f, "ManagedObject(null)")
        } else {
            write!(f, "ManagedObject(0x{:x})", self.0)
        }
    }
}

#[derive(Facet, Clone)]
#[facet(opaque)]
struct CapturedRef(&'static AtomicUsize);

unsafe impl Send for CapturedRef {}
unsafe impl Sync for CapturedRef {}

impl std::fmt::Display for CapturedRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let val = self.0.load(Ordering::Relaxed);
        if val == 0 {
            write!(f, "CapturedRef(null)")
        } else {
            write!(f, "CapturedRef(0x{val:x})")
        }
    }
}

// ---------------------------------------------------------------------------
// Registration
// ---------------------------------------------------------------------------

pub(crate) fn register(registry: &Registry) {
    registry.lazy_module("std::stub::coreclr", |m| {
        m.ty::<Error>();
        m.function("null", || -> ManagedObject { ManagedObject(0) });

        m.named_function("from_address", &["addr"], |addr: i64| -> ManagedObject {
            ManagedObject(addr as usize)
        });

        // Materializes any managed `IEnumerable` (lazy iterators, LINQ chains,
        // dictionary views — whose layout pointer math cannot read) into a list
        // of its elements, via the CLR's own `foreach` in Hao.Loader. Must run
        // on the cooperative (game) thread, and the runtime must have warmed
        // Enumerate off that thread first (see `warm_enumerate`).
        m.named_function(
            "enumerate",
            &["obj"],
            |obj: ManagedObject| -> Result<Vec<ManagedObject>, Error> {
                if obj.0 == 0 {
                    return Ok(Vec::new());
                }
                let rt = RUNTIME.get().ok_or(Error::NotInitialized)?;
                // SAFETY: the script vouches that `obj` is a live managed
                // object implementing `IEnumerable`; null was handled above.
                let items =
                    unsafe { rt.enumerate(obj.0) }.map_err(|e| Error::Clr(e.to_string()))?;
                Ok(items.into_iter().map(ManagedObject).collect())
            },
        );

        // JIT-compiles and caches the Enumerate helper. Call once off the game
        // thread (at init) before any `enumerate` call on the game thread.
        m.named_function("warm_enumerate", &[], || -> Result<(), Error> {
            let rt = RUNTIME.get().ok_or(Error::NotInitialized)?;
            rt.warm_enumerate().map_err(|e| Error::Clr(e.to_string()))
        });

        // JIT-compiles the managed try/catch wrappers that method-pointer calls
        // go through, so a call made on a thread already running managed code (a
        // hook) turns a throw into an error rather than aborting the game. Call
        // once off that thread, at init. Idempotent.
        m.named_function("warm_try_call", &[], || -> Result<(), Error> {
            let rt = RUNTIME.get().ok_or(Error::NotInitialized)?;
            rt.warm_try_call().map_err(|e| Error::Clr(e.to_string()))
        });

        // Injects a dynamically-created .NET assembly from its raw bytes (e.g.
        // read from a file or built elsewhere) into the running CLR. `name` is
        // the assembly name (used for identity on Mono; cosmetic on CoreCLR).
        m.named_function(
            "load_library",
            &["name", "bytes"],
            |name: String, bytes: Vec<u8>| -> Result<(), Error> {
                let rt = RUNTIME.get().ok_or(Error::NotInitialized)?;
                rt.load_assembly_bytes(&name, &bytes)
                    .map_err(|e| Error::Clr(e.to_string()))
            },
        );

        register_runtime(m);
        register_method_ptr(m);
        register_managed_object(m);
        register_captured_ref(m);
    });
}

/// How a hook on a method of the attached runtime is entered: a CoreCLR
/// method is JIT-compiled code that jumps to the detour in cooperative mode.
fn method_entered_from() -> native_hook::EnteredFrom {
    match RUNTIME.get().map(hao_runtime::Runtime::backend) {
        Some(hao_runtime::Backend::CoreClr) => native_hook::EnteredFrom::CoreClrManaged,
        Some(hao_runtime::Backend::Mono) | None => native_hook::EnteredFrom::Native,
    }
}

/// Hooks the method at `method` with its declared `signature`, for good.
fn hook_method_as(
    method: usize,
    signature: FnSig,
    callback: XurCallback,
    mode: native_hook::declared::Mode,
) -> Result<(), Error> {
    if method == 0 {
        return Err(Error::NullPointer);
    }
    native_hook::declared::hook_method_for_good(
        method as *mut u8,
        callback,
        mode,
        &signature,
        method_entered_from(),
    )
    .map_err(|e| Error::Clr(format!("hook failed: {e}")))
}

fn register_runtime(m: &mut ModuleBuilder<'_>) {
    m.ty_named::<CoreClrRuntime>("Runtime")
        .named_method(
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
                    .map(|ptr| {
                        MethodPtr::resolved(ptr as usize, &assembly, &type_name, &method, None)
                    })
                    .map_err(|e| Error::Clr(e.to_string()))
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
                    .map_err(|e| Error::Clr(e.to_string()))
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
                    .map_err(|e| Error::Clr(e.to_string()))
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
                    .map_err(|e| Error::Clr(e.to_string()))
            },
        )
        .named_method(
            "load_assembly",
            &["path"],
            |_this: &CoreClrRuntime, path: XurStr| -> Result<(), Error> {
                let rt = RUNTIME.get().ok_or(Error::NotInitialized)?;
                rt.load_assembly(&*path)
                    .map_err(|e| Error::Clr(e.to_string()))
            },
        )
        .named_method(
            "type_names",
            &["assembly"],
            |_this: &CoreClrRuntime, assembly: XurStr| -> Result<Vec<String>, Error> {
                let rt = RUNTIME.get().ok_or(Error::NotInitialized)?;
                rt.type_names(&assembly)
                    .map_err(|e| Error::Clr(e.to_string()))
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
                rt.method_names(&assembly, &type_name)
                    .map_err(|e| Error::Clr(e.to_string()))
            },
        );
}

fn register_method_ptr(m: &mut ModuleBuilder<'_>) {
    m.ty::<MethodPtr>()
        .raw_method_sig("call", call_sig(TypeDesc::of::<i64>()), |_cx, args| {
            if args.is_empty() {
                return Err(RuntimeError::new("`call` takes at least self"));
            }
            let ptr = extract_ptr::<MethodPtr>(&args[0])?;
            let call_args = marshal_int_args::<ManagedObject>(&args[1..])?;
            #[cfg(target_arch = "x86_64")]
            {
                let result = managed::safe_call_native(ptr.address, &call_args)?;
                Ok(Value::int(result as i64))
            }
            #[cfg(not(target_arch = "x86_64"))]
            Err(RuntimeError::new("call only supported on x86_64"))
        })
        .raw_method_sig(
            "call_ptr",
            call_sig(TypeDesc::of::<ManagedObject>()),
            |cx, args| {
                if args.is_empty() {
                    return Err(RuntimeError::new("`call_ptr` takes at least self"));
                }
                let ptr = extract_ptr::<MethodPtr>(&args[0])?;
                let call_args = marshal_int_args::<ManagedObject>(&args[1..])?;
                #[cfg(target_arch = "x86_64")]
                {
                    let result = managed::safe_call_native(ptr.address, &call_args)?;
                    into_value(cx, ManagedObject(result as usize))
                }
                #[cfg(not(target_arch = "x86_64"))]
                Err(RuntimeError::new("call_ptr only supported on x86_64"))
            },
        )
        .raw_method_sig(
            "call_float",
            call_sig(TypeDesc::of::<f64>()),
            |_cx, args| {
                if args.is_empty() {
                    return Err(RuntimeError::new("`call_float` takes at least self"));
                }
                let ptr = extract_ptr::<MethodPtr>(&args[0])?;
                let call_args = marshal_int_args::<ManagedObject>(&args[1..])?;
                #[cfg(target_arch = "x86_64")]
                {
                    let result = managed::safe_call_native_float(ptr.address, &call_args)?;
                    Ok(Value::float(result))
                }
                #[cfg(not(target_arch = "x86_64"))]
                Err(RuntimeError::new("call_float only supported on x86_64"))
            },
        )
        .method(
            "capture_this",
            |p: &MethodPtr| -> Result<CapturedRef, Error> {
                if p.address == 0 {
                    return Err(Error::NullPointer);
                }
                #[cfg(target_arch = "x86_64")]
                {
                    let slot: &'static AtomicUsize = Box::leak(Box::new(AtomicUsize::new(0)));
                    let mut hook = native_hook::install(
                        p.address as *mut u8,
                        native_hook::HookEntry::Capture(slot),
                        method_entered_from(),
                    )
                    .map_err(|e| Error::Clr(format!("hook failed: {e}")))?;
                    unsafe { hook.apply_hook() }
                        .map_err(|e| Error::Clr(format!("apply hook failed: {e:?}")))?;
                    hook.leak();
                    Ok(CapturedRef(slot))
                }
                #[cfg(not(target_arch = "x86_64"))]
                Err(Error::Unsupported)
            },
        )
        .raw_method_sig(
            "hook",
            RawSig::new().param(
                "callback",
                TypeDesc::callback(TypeDesc::option(TypeDesc::of::<i64>())),
            ),
            |cx, args| {
                let [this, callback] = args else {
                    return Err(RuntimeError::new("`hook` takes a callback closure"));
                };
                let ptr = extract_ptr::<MethodPtr>(this)?;
                let callback = <XurCallback as FromValue>::from_value(cx, callback)?;

                match native_hook::metadata::hook_for_good(
                    ptr.address,
                    ptr.method,
                    &callback,
                    native_hook::declared::Mode::Detour,
                    method_entered_from(),
                ) {
                    Ok(native_hook::metadata::FromMetadata::Hooked) => return Ok(Value::Unit),
                    Ok(native_hook::metadata::FromMetadata::NoSignature) => {}
                    Err(e) => return Err(RuntimeError::new(format!("hook failed: {e}"))),
                }
                #[cfg(target_arch = "x86_64")]
                {
                    let entry = native_hook::HookEntry::callback(callback)
                        .map_err(|e| RuntimeError::new(format!("hook failed: {e}")))?;
                    let mut hook =
                        native_hook::install(ptr.address as *mut u8, entry, method_entered_from())
                            .map_err(|e| RuntimeError::new(format!("hook failed: {e}")))?;
                    unsafe { hook.apply_hook() }
                        .map_err(|e| RuntimeError::new(format!("apply hook failed: {e:?}")))?;
                    hook.leak();
                    Ok(Value::Unit)
                }
                #[cfg(not(target_arch = "x86_64"))]
                Err(RuntimeError::new("hook only supported on x86_64"))
            },
        )
        // Argument-rewriting hook. The callback receives the integer argument
        // registers as a list `[rdi, rsi, rdx, rcx, r8, r9]` and returns the
        // (possibly modified) list; the modified registers are written back before
        // the original runs. Unlike `hook` (which overrides the RETURN value),
        // this rewrites ARGUMENTS and lets the original run normally — so the
        // method still returns a valid result. (A game can use it to e.g. zero a
        // damage argument for godmode.)
        .raw_method_sig(
            "hook_args",
            RawSig::new().param("callback", TypeDesc::callback(TypeDesc::ARGS)),
            |cx, args| {
                let [this, callback] = args else {
                    return Err(RuntimeError::new("`hook_args` takes a callback closure"));
                };
                let ptr = extract_ptr::<MethodPtr>(this)?;
                let callback = <XurCallback as FromValue>::from_value(cx, callback)?;

                match native_hook::metadata::hook_for_good(
                    ptr.address,
                    ptr.method,
                    &callback,
                    native_hook::declared::Mode::RewriteArgs,
                    method_entered_from(),
                ) {
                    Ok(native_hook::metadata::FromMetadata::Hooked) => return Ok(Value::Unit),
                    Ok(native_hook::metadata::FromMetadata::NoSignature) => {}
                    Err(e) => return Err(RuntimeError::new(format!("hook failed: {e}"))),
                }
                #[cfg(target_arch = "x86_64")]
                {
                    let entry = native_hook::HookEntry::rewrite_args(callback)
                        .map_err(|e| RuntimeError::new(format!("hook failed: {e}")))?;
                    let mut hook =
                        native_hook::install(ptr.address as *mut u8, entry, method_entered_from())
                            .map_err(|e| RuntimeError::new(format!("hook failed: {e}")))?;
                    unsafe { hook.apply_hook() }
                        .map_err(|e| RuntimeError::new(format!("apply hook failed: {e:?}")))?;
                    hook.leak();
                    Ok(Value::Unit)
                }
                #[cfg(not(target_arch = "x86_64"))]
                Err(RuntimeError::new("hook_args only supported on x86_64"))
            },
        )
        // Hooks with the method's signature declared as a turbofish,
        // `hook_as::<fn(this: ManagedObject, A, ..) -> R>`: for a struct by
        // value (`unity::Vector3`, …), an argument past the registers, or a
        // return type of its own. Like `hook` and `hook_args` otherwise.
        .named_method(
            "hook_as",
            &["callback", "signature"],
            |p: &MethodPtr, callback: XurCallback, signature: FnSig| -> Result<(), Error> {
                hook_method_as(
                    p.address,
                    signature,
                    callback,
                    native_hook::declared::Mode::Detour,
                )
            },
        )
        .named_method(
            "hook_args_as",
            &["callback", "signature"],
            |p: &MethodPtr, callback: XurCallback, signature: FnSig| -> Result<(), Error> {
                hook_method_as(
                    p.address,
                    signature,
                    callback,
                    native_hook::declared::Mode::RewriteArgs,
                )
            },
        )
        .method("address", |p: &MethodPtr| -> i64 { p.address as i64 })
        // True when the code at this address looks like a real JIT'd method body
        // (a normal prologue), not a precode or a shared CLR fixup thunk for a
        // method that hasn't been compiled yet. Those start with a jump/call
        // (e9/eb/e8/ff) or int3 padding (cc); hooking them is unsafe because the
        // thunk is shared and fires for unrelated methods. Use this to gate hook
        // installation until a method's JIT body actually exists.
        .method("looks_jitted", |p: &MethodPtr| -> bool {
            if p.address == 0 {
                return false;
            }
            let b = unsafe { *(p.address as *const u8) };
            !matches!(b, 0xe9 | 0xeb | 0xe8 | 0xff | 0xcc)
        })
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
                let r = unsafe { hao_runtime::jit::resolve_jit(p.address) };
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
                let r = unsafe { hao_runtime::jit::resolve_jit_body(p.address) };
                (r != 0).then_some(MethodPtr {
                    address: r,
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
                    unsafe {
                        hao_runtime::jit::patch_precode_target(p.address, new_target.address)
                    }
                    .map_err(|e| Error::Clr(e.to_string()))?;
                    Ok(())
                }
                #[cfg(not(target_arch = "x86_64"))]
                Err(Error::Unsupported)
            },
        )
        .raw_method_sig("call_string", call_sig(TypeDesc::STR), |_cx, args| {
            if args.is_empty() {
                return Err(RuntimeError::new("`call_string` takes at least self"));
            }
            let ptr = extract_ptr::<MethodPtr>(&args[0])?;
            let call_args = marshal_int_args::<ManagedObject>(&args[1..])?;
            #[cfg(target_arch = "x86_64")]
            {
                let result = managed::safe_call_native(ptr.address, &call_args)?;
                let s = read_managed_string(result as usize)
                    .map_err(|e| RuntimeError::new(format!("call_string: {e}")))?;
                Ok(Value::str(&s))
            }
            #[cfg(not(target_arch = "x86_64"))]
            Err(RuntimeError::new("call_string only supported on x86_64"))
        })
        .named_method(
            "peek_bytes",
            &["count"],
            |p: &MethodPtr, count: i64| -> Result<String, Error> {
                if p.address == 0 {
                    return Err(Error::NullPointer);
                }
                let n = count.max(0) as usize;
                Ok(unsafe { hao_runtime::jit::peek_bytes(p.address, n) })
            },
        )
        .named_method(
            "read_bytes",
            &["count"],
            |p: &MethodPtr, count: i64| -> Result<Vec<u8>, Error> {
                if p.address == 0 {
                    return Err(Error::NullPointer);
                }
                let n = count.max(0) as usize;
                Ok(unsafe { std::slice::from_raw_parts(p.address as *const u8, n).to_vec() })
            },
        );
}

fn register_managed_object(m: &mut ModuleBuilder<'_>) {
    m.ty::<ManagedObject>()
        .method("address", |o: &ManagedObject| -> i64 { o.0 as i64 })
        .method("is_null", |o: &ManagedObject| -> bool { o.0 == 0 })
        // Null-safe accessor: `Some(obj)` when the pointer is non-null, `None`
        // otherwise. Prefer this over returning a null ManagedObject sentinel so
        // callers get a compiler-checked `Option` instead of an easy-to-forget
        // `.is_null()` check.
        .method("non_null", |o: &ManagedObject| -> Option<ManagedObject> {
            if o.0 == 0 { None } else { Some(*o) }
        })
        .named_method(
            "read_i64",
            &["offset"],
            |o: &ManagedObject, offset: i64| -> Result<i64, Error> {
                managed::read_i64_at(o.0, offset)
            },
        )
        // Bare `ManagedObject` via `Raise`, not `Result`: pointer-chasing reads a
        // pointer that may legitimately be null (the caller checks `.is_null()`)
        // and chains (`x.deref(8).deref(16)`); only genuinely unreadable memory is
        // a fault worth raising, which the draw-error handler reports with its span.
        .named_method(
            "deref",
            &["offset"],
            |o: &ManagedObject, offset: i64| -> Raise<ManagedObject> {
                Raise(managed::deref_at(o.0, offset).map(ManagedObject))
            },
        )
        .named_method(
            "read_u8",
            &["offset"],
            |o: &ManagedObject, offset: i64| -> Result<i64, Error> {
                managed::read_u8_at(o.0, offset)
            },
        )
        .named_method(
            "read_i32",
            &["offset"],
            |o: &ManagedObject, offset: i64| -> Result<i64, Error> {
                managed::read_i32_at(o.0, offset)
            },
        )
        .named_method(
            "write_i32",
            &["offset", "value"],
            |o: &ManagedObject, offset: i64, value: i64| -> Result<(), Error> {
                managed::write_i32_at(o.0, offset, value)
            },
        )
        .method(
            "read_string",
            |o: &ManagedObject| -> Result<String, Error> {
                read_managed_string(o.0).map_err(Error::Memory)
            },
        )
        .named_method(
            "read_bytes",
            &["offset", "count"],
            |o: &ManagedObject, offset: i64, count: i64| -> Result<Vec<u8>, Error> {
                managed::read_bytes_at(o.0, offset, count)
            },
        );
}

fn register_captured_ref(m: &mut ModuleBuilder<'_>) {
    m.ty::<CapturedRef>()
        .method("get", |c: &CapturedRef| -> ManagedObject {
            ManagedObject(c.0.load(Ordering::Relaxed))
        });
}
