//! `std::stub::coreclr` — CoreCLR runtime types for calling and hooking
//! managed methods from xur scripts.
//!
//! Provides `Runtime`, `MethodPtr`, `ManagedObject`, and `CapturedRef` types
//! for resolving, calling, and hooking .NET methods. The runtime is attached
//! by an engine-specific module (e.g. `std::stub::godot`).
//!
//! ```text
//! use std::stub::godot;
//! use std::stub::coreclr;
//!
//! let rt = godot::init(9)?;
//! let method = rt.method("sts2", "Some.Type", "get_Value")?;
//! let val = method.call(obj);
//! ```

use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use facet::Facet;

use xur_runtime::convert::into_value;
use xur_runtime::registry::{ModuleBuilder, RawSig};
use xur_runtime::{Raise, Registry, RuntimeError, TypeDesc, Value, XurStr};

use super::native_hook::{self, classify_params};

pub(crate) static RUNTIME: OnceLock<hao_runtime::Runtime> = OnceLock::new();

// ---------------------------------------------------------------------------
// Game-thread dispatch — managed calls must run on the CLR-registered thread
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Memory probe — validate pointers before dereferencing
// ---------------------------------------------------------------------------

#[cfg(unix)]
static PROBE_FD: OnceLock<i32> = OnceLock::new();

#[cfg(unix)]
fn init_probe() {
    let fd = unsafe { libc::open(c"/dev/null".as_ptr(), libc::O_WRONLY) };
    if fd >= 0 {
        PROBE_FD.set(fd).ok();
    }
}

#[cfg(not(unix))]
fn init_probe() {}

fn probe_readable(addr: usize, len: usize) -> bool {
    if addr < 0x1000 {
        return false;
    }
    #[cfg(unix)]
    {
        if let Some(&fd) = PROBE_FD.get() {
            return unsafe { libc::write(fd, addr as *const libc::c_void, len) } == len as isize;
        }
    }
    true
}

/// A recoverable CoreCLR error. Match it as `Err(coreclr::Error::NotInitialized)`.
#[derive(Clone, facet::Facet)]
#[repr(C)]
pub enum Error {
    /// The CoreCLR runtime was not initialized.
    NotInitialized,
    /// A null MethodPtr, or a JIT resolution that returned null.
    NullPointer,
    /// An operation is only supported on x86_64.
    Unsupported,
    /// An underlying CoreCLR operation failed, with its message.
    Clr(String),
    /// A memory access failed (unreadable address), with its message.
    Memory(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::NotInitialized => f.write_str("CoreCLR runtime not initialized"),
            Error::NullPointer => f.write_str("null pointer"),
            Error::Unsupported => f.write_str("only supported on x86_64"),
            Error::Clr(m) | Error::Memory(m) => f.write_str(m),
        }
    }
}

fn check_readable(addr: usize, len: usize) -> Result<(), String> {
    if addr == 0 {
        return Err("null pointer".into());
    }
    if !probe_readable(addr, len) {
        return Err(format!("stale reference at 0x{addr:x} ({len} bytes)"));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Opaque wrappers
// ---------------------------------------------------------------------------

#[derive(Facet, Clone)]
#[facet(opaque)]
pub(crate) struct CoreClrRuntime;

impl std::fmt::Display for CoreClrRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Runtime")
    }
}

#[derive(Facet, Clone, Copy)]
#[facet(opaque)]
struct MethodPtr(usize);

unsafe impl Send for MethodPtr {}
unsafe impl Sync for MethodPtr {}

impl std::fmt::Display for MethodPtr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "MethodPtr(0x{:x})", self.0)
    }
}

#[derive(Facet, Clone, Copy)]
#[facet(opaque)]
pub(crate) struct ManagedObject(pub(crate) usize);

unsafe impl Send for ManagedObject {}
unsafe impl Sync for ManagedObject {}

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
// Calling helpers
// ---------------------------------------------------------------------------

fn marshal_int_args(args: &[Value]) -> Result<Vec<u64>, RuntimeError> {
    let mut out = Vec::with_capacity(args.len());
    for v in args {
        match v {
            Value::Int(i) => out.push(i.to_i128() as u64),
            Value::Bool(b) => out.push(*b as u64),
            Value::Float(f) => out.push(f.as_f64() as u64),
            Value::Native(n) => {
                #[cfg(feature = "xur-decimal")]
                if let Some(regs) = n.with(|d: &xur_std::decimal::XurDecimal| d.to_dotnet_regs()) {
                    out.extend_from_slice(&regs);
                    continue;
                }
                let addr = n.with(|o: &ManagedObject| o.0 as u64).unwrap_or(0);
                if addr != 0 {
                    check_readable(addr as usize, 8)
                        .map_err(|e| RuntimeError::new(format!("call arg: {e}")))?;
                }
                out.push(addr);
            }
            Value::Unit => out.push(0),
            _ => return Err(RuntimeError::new("unsupported argument type for call")),
        }
    }
    Ok(out)
}

#[cfg(target_arch = "x86_64")]
use hao_runtime::jit::{call_native, call_native_float};

#[cfg(target_arch = "x86_64")]
fn safe_call_native(ptr: usize, args: &[u64]) -> Result<u64, RuntimeError> {
    // TODO: route through rt.invoke() once the SuppressGCTransition calli
    // is confirmed working.  Currently the [UnmanagedCallersOnly] trampoline
    // triggers SIGABRT on unregistered threads.
    Ok(unsafe { call_native(ptr, args) })
}

#[cfg(target_arch = "x86_64")]
fn safe_call_native_float(ptr: usize, args: &[u64]) -> Result<f64, RuntimeError> {
    Ok(unsafe { call_native_float(ptr, args) })
}

// ---------------------------------------------------------------------------
// Registration
// ---------------------------------------------------------------------------

pub(crate) fn register(registry: &Registry) {
    init_probe();
    registry.lazy_module("std::stub::coreclr", |m| {
        m.ty::<Error>("Error");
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
                let items = rt.enumerate(obj.0).map_err(|e| Error::Clr(e.to_string()))?;
                Ok(items.into_iter().map(ManagedObject).collect())
            },
        );

        // JIT-compiles and caches the Enumerate helper. Call once off the game
        // thread (at init) before any `enumerate` call on the game thread.
        m.named_function("warm_enumerate", &[], || -> Result<(), Error> {
            let rt = RUNTIME.get().ok_or(Error::NotInitialized)?;
            rt.warm_enumerate().map_err(|e| Error::Clr(e.to_string()))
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

fn register_runtime(m: &mut ModuleBuilder<'_>) {
    m.ty::<CoreClrRuntime>("Runtime")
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
                    .map(|ptr| MethodPtr(ptr as usize))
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
                    .map(|ptr| MethodPtr(ptr as usize))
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
    m.ty::<MethodPtr>("MethodPtr")
        .raw_method_sig("call", call_sig("i64"), |_cx, args| {
            if args.is_empty() {
                return Err(RuntimeError::new("`call` takes at least self"));
            }
            let ptr = extract_ptr(&args[0])?;
            let call_args = marshal_int_args(&args[1..])?;
            #[cfg(target_arch = "x86_64")]
            {
                let result = safe_call_native(ptr.0, &call_args)?;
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
                let ptr = extract_ptr(&args[0])?;
                let call_args = marshal_int_args(&args[1..])?;
                #[cfg(target_arch = "x86_64")]
                {
                    let result = safe_call_native(ptr.0, &call_args)?;
                    into_value(cx, ManagedObject(result as usize))
                }
                #[cfg(not(target_arch = "x86_64"))]
                Err(RuntimeError::new("call_ptr only supported on x86_64"))
            },
        )
        .raw_method_sig("call_float", call_sig("f64"), |_cx, args| {
            if args.is_empty() {
                return Err(RuntimeError::new("`call_float` takes at least self"));
            }
            let ptr = extract_ptr(&args[0])?;
            let call_args = marshal_int_args(&args[1..])?;
            #[cfg(target_arch = "x86_64")]
            {
                let result = safe_call_native_float(ptr.0, &call_args)?;
                Ok(Value::float(result))
            }
            #[cfg(not(target_arch = "x86_64"))]
            Err(RuntimeError::new("call_float only supported on x86_64"))
        })
        .method(
            "capture_this",
            |p: &MethodPtr| -> Result<CapturedRef, Error> {
                if p.0 == 0 {
                    return Err(Error::NullPointer);
                }
                #[cfg(target_arch = "x86_64")]
                {
                    let slot: &'static AtomicUsize = Box::leak(Box::new(AtomicUsize::new(0)));
                    let mut hook =
                        native_hook::install(p.0 as *mut u8, native_hook::HookEntry::Capture(slot))
                            .map_err(|e| Error::Clr(format!("hook failed: {e}")))?;
                    unsafe { hook.apply_hook() }
                        .map_err(|e| Error::Clr(format!("apply hook failed: {e:?}")))?;
                    std::mem::forget(hook);
                    Ok(CapturedRef(slot))
                }
                #[cfg(not(target_arch = "x86_64"))]
                Err(Error::Unsupported)
            },
        )
        .raw_method_sig(
            "hook",
            RawSig::new().param("callback", "fn(..) -> Option<i64>"),
            |cx, args| {
                let [this, callback] = args else {
                    return Err(RuntimeError::new("`hook` takes a callback closure"));
                };
                let ptr = extract_ptr(this)?;
                let callback = callback.clone();

                let handle: Box<xur_vm::SharedHandle> = cx
                    .shared_handle()
                    .and_then(|h| h.downcast().ok())
                    .ok_or_else(|| RuntimeError::new("hook requires VM support"))?;
                let handle = *handle;
                let arg_kinds = classify_params(&handle, &callback);

                #[cfg(target_arch = "x86_64")]
                {
                    let mut hook = native_hook::install(
                        ptr.0 as *mut u8,
                        native_hook::HookEntry::Callback {
                            closure: callback,
                            handle,
                            arg_kinds,
                        },
                    )
                    .map_err(|e| RuntimeError::new(format!("hook failed: {e}")))?;
                    unsafe { hook.apply_hook() }
                        .map_err(|e| RuntimeError::new(format!("apply hook failed: {e:?}")))?;
                    std::mem::forget(hook);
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
            RawSig::new().param("callback", "fn(..) -> (..)"),
            |cx, args| {
                let [this, callback] = args else {
                    return Err(RuntimeError::new("`hook_args` takes a callback closure"));
                };
                let ptr = extract_ptr(this)?;
                let callback = callback.clone();

                let handle: Box<xur_vm::SharedHandle> = cx
                    .shared_handle()
                    .and_then(|h| h.downcast().ok())
                    .ok_or_else(|| RuntimeError::new("hook requires VM support"))?;
                let handle = *handle;
                let arg_kinds = classify_params(&handle, &callback);

                #[cfg(target_arch = "x86_64")]
                {
                    let mut hook = native_hook::install(
                        ptr.0 as *mut u8,
                        native_hook::HookEntry::RewriteArgs {
                            closure: callback,
                            handle,
                            arg_kinds,
                        },
                    )
                    .map_err(|e| RuntimeError::new(format!("hook failed: {e}")))?;
                    unsafe { hook.apply_hook() }
                        .map_err(|e| RuntimeError::new(format!("apply hook failed: {e:?}")))?;
                    std::mem::forget(hook);
                    Ok(Value::Unit)
                }
                #[cfg(not(target_arch = "x86_64"))]
                Err(RuntimeError::new("hook_args only supported on x86_64"))
            },
        )
        .method("address", |p: &MethodPtr| -> i64 { p.0 as i64 })
        // True when the code at this address looks like a real JIT'd method body
        // (a normal prologue), not a precode or a shared CLR fixup thunk for a
        // method that hasn't been compiled yet. Those start with a jump/call
        // (e9/eb/e8/ff) or int3 padding (cc); hooking them is unsafe because the
        // thunk is shared and fires for unrelated methods. Use this to gate hook
        // installation until a method's JIT body actually exists.
        .method("looks_jitted", |p: &MethodPtr| -> bool {
            if p.0 == 0 {
                return false;
            }
            let b = unsafe { *(p.0 as *const u8) };
            !matches!(b, 0xe9 | 0xeb | 0xe8 | 0xff | 0xcc)
        })
        // `Option<MethodPtr>` — `None` when the pointer is null or doesn't resolve
        // to code, so callers get a compiler-checked Option instead of a null
        // sentinel to remember to test. A not-yet-JIT'd method still resolves to a
        // thunk (`Some`); gate that with `.looks_jitted()`.
        .method("resolve_jit", |p: &MethodPtr| -> Option<MethodPtr> {
            if p.0 == 0 {
                return None;
            }
            #[cfg(target_arch = "x86_64")]
            {
                let r = unsafe { hao_runtime::jit::resolve_jit(p.0) };
                (r != 0).then_some(MethodPtr(r))
            }
            #[cfg(not(target_arch = "x86_64"))]
            None
        })
        // Like `resolve_jit`, but sees through a tiered-compilation
        // CallCountingStub to the method's current native body. Hook this to get
        // the real code instead of the Tier0 call counter.
        .method("resolve_jit_body", |p: &MethodPtr| -> Option<MethodPtr> {
            if p.0 == 0 {
                return None;
            }
            #[cfg(target_arch = "x86_64")]
            {
                let r = unsafe { hao_runtime::jit::resolve_jit_body(p.0) };
                (r != 0).then_some(MethodPtr(r))
            }
            #[cfg(not(target_arch = "x86_64"))]
            None
        })
        .named_method(
            "patch_precode_target",
            &["new_target"],
            |p: &MethodPtr, new_target: MethodPtr| -> Result<(), Error> {
                if p.0 == 0 {
                    return Err(Error::NullPointer);
                }
                #[cfg(target_arch = "x86_64")]
                {
                    unsafe { hao_runtime::jit::patch_precode_target(p.0, new_target.0) }
                        .map_err(|e| Error::Clr(e.to_string()))?;
                    Ok(())
                }
                #[cfg(not(target_arch = "x86_64"))]
                Err(Error::Unsupported)
            },
        )
        .raw_method_sig("call_string", call_sig("str"), |_cx, args| {
            if args.is_empty() {
                return Err(RuntimeError::new("`call_string` takes at least self"));
            }
            let ptr = extract_ptr(&args[0])?;
            let call_args = marshal_int_args(&args[1..])?;
            #[cfg(target_arch = "x86_64")]
            {
                let result = safe_call_native(ptr.0, &call_args)?;
                let s = read_clr_string(result as usize)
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
                if p.0 == 0 {
                    return Err(Error::NullPointer);
                }
                let n = count.max(0) as usize;
                Ok(unsafe { hao_runtime::jit::peek_bytes(p.0, n) })
            },
        )
        .named_method(
            "read_bytes",
            &["count"],
            |p: &MethodPtr, count: i64| -> Result<Vec<u8>, Error> {
                if p.0 == 0 {
                    return Err(Error::NullPointer);
                }
                let n = count.max(0) as usize;
                Ok(unsafe { std::slice::from_raw_parts(p.0 as *const u8, n).to_vec() })
            },
        );
}

/// A `MethodPtr` call: its arguments, each passed as a 64-bit integer (see
/// `marshal_int_args`), and what the result is read as.
fn call_sig(ret: impl Into<TypeDesc>) -> RawSig {
    RawSig::new()
        .rest("args", "i64 | bool | f64 | ManagedObject | Decimal | ()")
        .returns(ret)
}

fn register_managed_object(m: &mut ModuleBuilder<'_>) {
    m.ty::<ManagedObject>("ManagedObject")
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
                let addr = (o.0 as isize + offset as isize) as usize;
                check_readable(addr, 8).map_err(Error::Memory)?;
                Ok(unsafe { std::ptr::read_unaligned(addr as *const i64) })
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
                Raise((|| {
                    let addr = (o.0 as isize + offset as isize) as usize;
                    check_readable(addr, 8)
                        .map_err(|e| RuntimeError::new(format!("deref: {e}")))?;
                    let val = unsafe { std::ptr::read_unaligned(addr as *const usize) };
                    Ok(ManagedObject(val))
                })())
            },
        )
        .named_method(
            "read_u8",
            &["offset"],
            |o: &ManagedObject, offset: i64| -> Result<i64, Error> {
                let addr = (o.0 as isize + offset as isize) as usize;
                check_readable(addr, 1).map_err(Error::Memory)?;
                Ok(unsafe { std::ptr::read(addr as *const u8) } as i64)
            },
        )
        .named_method(
            "read_i32",
            &["offset"],
            |o: &ManagedObject, offset: i64| -> Result<i64, Error> {
                let addr = (o.0 as isize + offset as isize) as usize;
                check_readable(addr, 4).map_err(Error::Memory)?;
                Ok(unsafe { std::ptr::read_unaligned(addr as *const i32) } as i64)
            },
        )
        .named_method(
            "write_i32",
            &["offset", "value"],
            |o: &ManagedObject, offset: i64, value: i64| -> Result<(), Error> {
                let addr = (o.0 as isize + offset as isize) as usize;
                check_readable(addr, 4).map_err(Error::Memory)?;
                unsafe { std::ptr::write(addr as *mut i32, value as i32) };
                Ok(())
            },
        )
        .method(
            "read_string",
            |o: &ManagedObject| -> Result<String, Error> {
                read_clr_string(o.0).map_err(Error::Memory)
            },
        )
        .named_method(
            "read_bytes",
            &["offset", "count"],
            |o: &ManagedObject, offset: i64, count: i64| -> Result<Vec<u8>, Error> {
                let n = count.max(0) as usize;
                let addr = (o.0 as isize + offset as isize) as usize;
                check_readable(addr, n.max(1)).map_err(Error::Memory)?;
                Ok(unsafe { std::slice::from_raw_parts(addr as *const u8, n).to_vec() })
            },
        );
}

fn register_captured_ref(m: &mut ModuleBuilder<'_>) {
    m.ty::<CapturedRef>("CapturedRef")
        .method("get", |c: &CapturedRef| -> ManagedObject {
            ManagedObject(c.0.load(Ordering::Relaxed))
        });
}

// ---------------------------------------------------------------------------
// Extractors
// ---------------------------------------------------------------------------

/// Reads a CoreCLR System.String object: `[MethodTable:8][length:i32][UTF-16 chars...]`
pub(crate) fn read_clr_string(addr: usize) -> Result<String, String> {
    if addr == 0 {
        return Err("read_string on null".into());
    }
    check_readable(addr + 8, 4)?;
    let len = unsafe { std::ptr::read_unaligned((addr + 8) as *const i32) };
    if len <= 0 || len > 1_000_000 {
        return Ok(String::new());
    }
    let chars_addr = addr + 12;
    let byte_len = len as usize * 2;
    check_readable(chars_addr, byte_len)?;
    let slice = unsafe { std::slice::from_raw_parts(chars_addr as *const u16, len as usize) };
    Ok(String::from_utf16_lossy(slice))
}

fn extract_ptr(val: &Value) -> Result<MethodPtr, RuntimeError> {
    let Value::Native(obj) = val else {
        return Err(RuntimeError::new("expected a MethodPtr"));
    };
    let ptr = obj
        .with(|p: &MethodPtr| *p)
        .ok_or_else(|| RuntimeError::new("expected a MethodPtr"))?;
    if ptr.0 == 0 {
        return Err(RuntimeError::new("null MethodPtr"));
    }
    Ok(ptr)
}
