//! `std::stub::mono` — Unity (embedded Mono) runtime types for calling and
//! hooking managed methods from xur scripts.
//!
//! The sibling of [`super::coreclr`] for games that embed **Mono** rather than
//! CoreCLR (most Unity games that aren't IL2CPP — e.g. Risk of Rain 2). It
//! reuses the backend-agnostic machinery in [`super::managed`] and adds the
//! Mono-specific attach plus field-offset resolution.
//!
//! ```text
//! use std::stub::mono;
//!
//! let rt = mono::attach()?;                       // attach to the game's Mono
//! let hp = rt.field_offset("Assembly-CSharp", "RoR2.HealthComponent", "health")?;
//! let take_damage = rt.find_method("Assembly-CSharp", "RoR2.HealthComponent", "TakeDamage", 2)?;
//! ```

use facet::Facet;

mod dispatch;
mod field;
mod proxy;
pub(crate) mod unity;

use xur_runtime::convert::{from_value, into_value};
use xur_runtime::registry::{Context, ModuleBuilder, RawSig};
use xur_runtime::{
    FromValue, OptionalArg, Raise, Registry, RuntimeError, TypeDesc, Value, XurCallback, XurStr,
};

use hao_runtime::{MonoOptions, Runtime};

use super::managed::{
    self, Error, ObjAddr, PtrVal, RUNTIME, call_sig, extract_ptr, marshal_int_args,
    read_managed_string,
};
use super::native_hook;
use xur_std::native::FnSig;

/// The embedded-Mono library names to try when a script calls `attach()` with
/// no explicit path. Opening by bare name returns the instance Unity already
/// loaded into the process rather than a fresh copy. `bdwgc` is the
/// Boehm-GC build Unity ships; `sgen` covers the generational-GC variant.
const MONO_LIBRARY_NAMES: &[&str] = &[
    "libmonobdwgc-2.0.so",
    "libmonosgen-2.0.so",
    "mono-2.0-bdwgc.dll",
    "mono-2.0-sgen.dll",
];

// ---------------------------------------------------------------------------
// Opaque wrappers (Mono-named; logic delegates to `managed`)
// ---------------------------------------------------------------------------

#[derive(Facet, Clone)]
#[facet(opaque)]
struct MonoRuntime;

impl std::fmt::Display for MonoRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Runtime")
    }
}

/// A method's native entry point, and the method itself when the script
/// resolved it by name, from whose metadata `hook` reads its signature.
#[derive(Facet, Clone, Copy)]
#[facet(opaque)]
struct MonoMethodPtr {
    address: usize,
    method: Option<&'static native_hook::metadata::ManagedMethod>,
}

impl MonoMethodPtr {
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

unsafe impl Send for MonoMethodPtr {}
unsafe impl Sync for MonoMethodPtr {}

impl PtrVal for MonoMethodPtr {
    fn ptr(&self) -> usize {
        self.address
    }
}

impl std::fmt::Display for MonoMethodPtr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "MethodPtr(0x{:x})", self.address)
    }
}

#[derive(Facet, Clone, Copy)]
#[facet(opaque)]
#[repr(transparent)]
pub(crate) struct MonoObject(usize);

// SAFETY: a MonoObject is a transparent object address.
unsafe impl hooking::native::NativeType for MonoObject {
    fn native_type() -> hooking::native::Type {
        hooking::native::Type::Pointer
    }
}

unsafe impl Send for MonoObject {}
unsafe impl Sync for MonoObject {}

impl ObjAddr for MonoObject {
    fn addr(&self) -> usize {
        self.0
    }
}

impl std::fmt::Display for MonoObject {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.0 == 0 {
            write!(f, "Object(null)")
        } else {
            write!(f, "Object(0x{:x})", self.0)
        }
    }
}

// ---------------------------------------------------------------------------
// Attach
// ---------------------------------------------------------------------------

/// Attaches to the Mono runtime already running in this process (set the shared
/// [`RUNTIME`]), returning the handle. `library` optionally overrides which Mono
/// shared library to bind — by default the common Unity names are tried in turn
/// (opening by bare name returns the already-loaded instance).
fn attach(library: Option<String>) -> Result<MonoRuntime, Error> {
    if RUNTIME.get().is_some() {
        return Ok(MonoRuntime);
    }
    let candidates: Vec<String> = match library {
        Some(lib) => vec![lib],
        None => MONO_LIBRARY_NAMES.iter().map(|s| s.to_string()).collect(),
    };
    let mut last_err = Error::Clr("no Mono library candidate attached".to_string());
    for name in candidates {
        let options = MonoOptions {
            library: Some(name.into()),
            ..Default::default()
        };
        match Runtime::mono_attach(&options) {
            Ok(rt) => {
                // Another module may have raced us; keep whichever landed first.
                RUNTIME.set(rt).ok();
                return Ok(MonoRuntime);
            }
            Err(e) => last_err = Error::Clr(e.to_string()),
        }
    }
    Err(last_err)
}

// ---------------------------------------------------------------------------
// Registration
// ---------------------------------------------------------------------------

pub(crate) fn register(registry: &Registry) {
    registry.lazy_module("std::stub::mono", |m| {
        m.ty::<Error>();

        // `#[mono_proxy]` / `#[mono_field]` / `#[mono_method]` — resolve a
        // struct's fields to offsets and methods to pointers in a generated
        // `from_runtime` constructor.
        m.register_macro("mono_proxy", proxy::MonoProxyExpander);

        // Main-thread dispatch: `dispatch(cb)` enqueues, `drain()` runs the
        // queue from a main-thread hook (see the module docs).
        dispatch::register(m);

        m.named_function(
            "attach",
            &["library"],
            |library: OptionalArg<XurStr>| -> Result<MonoRuntime, Error> {
                attach(library.0.map(|s| s.to_string()))
            },
        );

        m.function("null", || -> MonoObject { MonoObject(0) });
        m.named_function("from_address", &["addr"], |addr: i64| -> MonoObject {
            MonoObject(addr as usize)
        });

        // Materializes any managed `IEnumerable` into the addresses of its
        // elements by driving the enumerator through Mono's embedding API.
        m.named_function(
            "enumerate",
            &["obj"],
            |obj: MonoObject| -> Result<Vec<MonoObject>, Error> {
                if obj.0 == 0 {
                    return Ok(Vec::new());
                }
                let rt = RUNTIME.get().ok_or(Error::NotInitialized)?;
                // SAFETY: the script vouches that `obj` is a live managed
                // object implementing `IEnumerable`; null was handled above.
                let items =
                    unsafe { rt.enumerate(obj.0) }.map_err(|e| Error::Clr(e.to_string()))?;
                Ok(items.into_iter().map(MonoObject).collect())
            },
        );
        m.named_function("warm_enumerate", &[], || -> Result<(), Error> {
            let rt = RUNTIME.get().ok_or(Error::NotInitialized)?;
            rt.warm_enumerate().map_err(|e| Error::Clr(e.to_string()))
        });

        register_runtime(m);
        register_method_ptr(m);
        register_object(m);
        field::register_field(m);
    });
    // The common `UnityEngine` wrappers live in the nested `std::stub::mono::unity`.
    unity::register_unity(registry);
}

fn register_runtime(m: &mut ModuleBuilder<'_>) {
    m.ty_named::<MonoRuntime>("Runtime")
        .named_method(
            "method",
            &["assembly", "type_name", "method"],
            |_this: &MonoRuntime,
             assembly: XurStr,
             type_name: XurStr,
             method: XurStr|
             -> Result<MonoMethodPtr, Error> {
                let rt = RUNTIME.get().ok_or(Error::NotInitialized)?;
                rt.method_pointer_from_loaded(&assembly, &type_name, &method)
                    .map(|ptr| {
                        MonoMethodPtr::resolved(ptr as usize, &assembly, &type_name, &method, None)
                    })
                    .map_err(|e| Error::Clr(e.to_string()))
            },
        )
        .named_method(
            "find_method",
            &["assembly", "type_name", "method", "param_count"],
            |_this: &MonoRuntime,
             assembly: XurStr,
             type_name: XurStr,
             method: XurStr,
             param_count: i64|
             -> Result<MonoMethodPtr, Error> {
                let rt = RUNTIME.get().ok_or(Error::NotInitialized)?;
                let pc = i32::try_from(param_count)
                    .map_err(|_| Error::Clr("param_count out of range".to_string()))?;
                rt.find_method_from_loaded(&assembly, &type_name, &method, pc)
                    .map(|ptr| {
                        MonoMethodPtr::resolved(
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
        // Overloads that share a parameter count, picked by parameter types:
        // `rt.find_method_sig("RoR2", "RoR2.PickupCatalog", "FindPickupIndex",
        // ["RoR2.ItemIndex"])`.
        .named_method(
            "find_method_sig",
            &["assembly", "type_name", "method", "param_types"],
            |_this: &MonoRuntime,
             assembly: XurStr,
             type_name: XurStr,
             method: XurStr,
             param_types: Vec<String>|
             -> Result<MonoMethodPtr, Error> {
                let rt = RUNTIME.get().ok_or(Error::NotInitialized)?;
                let params: Vec<&str> = param_types.iter().map(String::as_str).collect();
                // Metadata picks the overload by its parameter count only: one
                // sharing it with another is hooked through the registers.
                rt.find_method_from_loaded_sig(&assembly, &type_name, &method, &params)
                    .map(|ptr| {
                        MonoMethodPtr::resolved(
                            ptr as usize,
                            &assembly,
                            &type_name,
                            &method,
                            Some(params.len()),
                        )
                    })
                    .map_err(|e| Error::Clr(e.to_string()))
            },
        )
        // The byte offset of an instance field within a type, for reading or
        // writing it on an object with `obj.read_i32(off)` / `obj.write_i32(off, v)`.
        .named_method(
            "field_offset",
            &["assembly", "type_name", "field"],
            |_this: &MonoRuntime,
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
            |_this: &MonoRuntime, path: XurStr| -> Result<(), Error> {
                let rt = RUNTIME.get().ok_or(Error::NotInitialized)?;
                rt.load_assembly(&*path)
                    .map_err(|e| Error::Clr(e.to_string()))
            },
        )
        .named_method(
            "type_names",
            &["assembly"],
            |_this: &MonoRuntime, assembly: XurStr| -> Result<Vec<String>, Error> {
                let rt = RUNTIME.get().ok_or(Error::NotInitialized)?;
                rt.type_names(&assembly)
                    .map_err(|e| Error::Clr(e.to_string()))
            },
        )
        .named_method(
            "method_names",
            &["assembly", "type_name"],
            |_this: &MonoRuntime,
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
    m.ty_named::<MonoMethodPtr>("MethodPtr")
        .raw_method_sig("call", call_sig(TypeDesc::of::<i64>()), |_cx, args| {
            if args.is_empty() {
                return Err(RuntimeError::new("`call` takes at least self"));
            }
            let ptr = extract_ptr::<MonoMethodPtr>(&args[0])?;
            let call_args = marshal_int_args::<MonoObject>(&args[1..])?;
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
            call_sig(TypeDesc::of::<MonoObject>()),
            |cx, args| {
                if args.is_empty() {
                    return Err(RuntimeError::new("`call_ptr` takes at least self"));
                }
                let ptr = extract_ptr::<MonoMethodPtr>(&args[0])?;
                let call_args = marshal_int_args::<MonoObject>(&args[1..])?;
                #[cfg(target_arch = "x86_64")]
                {
                    let result = managed::safe_call_native(ptr.address, &call_args)?;
                    into_value(cx, MonoObject(result as usize))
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
                let ptr = extract_ptr::<MonoMethodPtr>(&args[0])?;
                let call_args = marshal_int_args::<MonoObject>(&args[1..])?;
                #[cfg(target_arch = "x86_64")]
                {
                    let result = managed::safe_call_native_float(ptr.address, &call_args)?;
                    Ok(Value::float(result))
                }
                #[cfg(not(target_arch = "x86_64"))]
                Err(RuntimeError::new("call_float only supported on x86_64"))
            },
        )
        .raw_method_sig("call_string", call_sig(TypeDesc::STR), |_cx, args| {
            if args.is_empty() {
                return Err(RuntimeError::new("`call_string` takes at least self"));
            }
            let ptr = extract_ptr::<MonoMethodPtr>(&args[0])?;
            let call_args = marshal_int_args::<MonoObject>(&args[1..])?;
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
        // Calls a void method whose LAST argument is a float, placing it in the
        // SSE register the C ABI expects (the integer `call`/`call_ptr` paths
        // truncate a float into a GPR, which no float-taking method accepts).
        // Preceding arguments (e.g. a `this` receiver) marshal as integers.
        // Used for property setters like `Time.set_timeScale(float)`.
        .raw_method_sig(
            "call_void_f",
            RawSig::new().rest(
                "args",
                TypeDesc::union([
                    TypeDesc::of::<i64>(),
                    TypeDesc::of::<bool>(),
                    TypeDesc::of::<f64>(),
                    TypeDesc::of::<crate::stub::coreclr::ManagedObject>(),
                    TypeDesc::UNIT,
                ]),
            ),
            |_cx, args| {
                if args.len() < 2 {
                    return Err(RuntimeError::new(
                        "`call_void_f` takes self and at least the float value",
                    ));
                }
                let ptr = extract_ptr::<MonoMethodPtr>(&args[0])?;
                let last = args.len() - 1;
                let Value::Float(fv) = &args[last] else {
                    return Err(RuntimeError::new(
                        "`call_void_f`: the last argument must be the float value",
                    ));
                };
                let value = fv.as_f64() as f32;
                #[cfg(target_arch = "x86_64")]
                {
                    let int_args = marshal_int_args::<MonoObject>(&args[1..last])?;
                    managed::safe_call_native_void_f32(ptr.address, &int_args, value)?;
                    Ok(Value::Unit)
                }
                #[cfg(not(target_arch = "x86_64"))]
                {
                    let _ = value;
                    Err(RuntimeError::new("call_void_f only supported on x86_64"))
                }
            },
        )
        // Overrides the method's RETURN value: the callback returns `Some(v)` to
        // force the result (and skip the body) or `None` to run it unchanged.
        .raw_method_sig(
            "hook",
            RawSig::new().param(
                "callback",
                TypeDesc::callback(TypeDesc::option(TypeDesc::of::<i64>())),
            ),
            |cx, args| install_hook(cx, args, false),
        )
        // Rewrites ARGUMENTS and lets the original run: the callback gets the
        // integer argument registers `[rdi, rsi, rdx, rcx, r8, r9]` and returns
        // the (possibly modified) list, written back before the body runs.
        .raw_method_sig(
            "hook_args",
            RawSig::new().param("callback", TypeDesc::callback(TypeDesc::ARGS)),
            |cx, args| install_hook(cx, args, true),
        )
        // Hooks with the method's signature declared as a turbofish,
        // `hook_as::<fn(A, ..) -> R>`: for a struct by value
        // (`unity::Vector3`, …), an argument past the registers, or a return
        // type of its own. Like `hook` and `hook_args` otherwise.
        .named_method(
            "hook_as",
            &["callback", "signature"],
            |p: &MonoMethodPtr, callback: XurCallback, signature: FnSig| -> Result<(), Error> {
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
            |p: &MonoMethodPtr, callback: XurCallback, signature: FnSig| -> Result<(), Error> {
                hook_method_as(
                    p.address,
                    signature,
                    callback,
                    native_hook::declared::Mode::RewriteArgs,
                )
            },
        )
        .method("address", |p: &MonoMethodPtr| -> i64 { p.address as i64 })
        .method("looks_jitted", |p: &MonoMethodPtr| -> bool {
            if p.address == 0 {
                return false;
            }
            let b = unsafe { *(p.address as *const u8) };
            !matches!(b, 0xe9 | 0xeb | 0xe8 | 0xff | 0xcc)
        })
        .named_method(
            "read_bytes",
            &["count"],
            |p: &MonoMethodPtr, count: i64| -> Result<Vec<u8>, Error> {
                if p.address == 0 {
                    return Err(Error::NullPointer);
                }
                let n = count.max(0) as usize;
                Ok(unsafe { std::slice::from_raw_parts(p.address as *const u8, n).to_vec() })
            },
        );
}

/// Installs a return-override (`rewrite_args = false`) or argument-rewriting
/// (`true`) native hook on the method pointer in `args[0]`, shared by `hook`
/// and `hook_args` (mirrors the CoreCLR binding).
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
        native_hook::EnteredFrom::Native,
    )
    .map_err(|e| Error::Clr(format!("hook failed: {e}")))
}

fn install_hook(
    cx: &mut dyn Context,
    args: &[Value],
    rewrite_args: bool,
) -> Result<Value, RuntimeError> {
    let [this, callback] = args else {
        return Err(RuntimeError::new("hook takes a callback closure"));
    };
    let ptr = extract_ptr::<MonoMethodPtr>(this)?;
    let callback = <XurCallback as FromValue>::from_value(cx, callback)?;

    let mode = if rewrite_args {
        native_hook::declared::Mode::RewriteArgs
    } else {
        native_hook::declared::Mode::Detour
    };
    match native_hook::metadata::hook_for_good(
        ptr.address,
        ptr.method,
        &callback,
        mode,
        native_hook::EnteredFrom::Native,
    ) {
        Ok(native_hook::metadata::FromMetadata::Hooked) => return Ok(Value::Unit),
        Ok(native_hook::metadata::FromMetadata::NoSignature) => {}
        Err(e) => return Err(RuntimeError::new(format!("hook failed: {e}"))),
    }
    #[cfg(target_arch = "x86_64")]
    {
        let entry = if rewrite_args {
            native_hook::HookEntry::rewrite_args(callback)
        } else {
            native_hook::HookEntry::callback(callback)
        }
        .map_err(|e| RuntimeError::new(format!("hook failed: {e}")))?;
        let mut hook = native_hook::install(
            ptr.address as *mut u8,
            entry,
            native_hook::EnteredFrom::Native,
        )
        .map_err(|e| RuntimeError::new(format!("hook failed: {e}")))?;
        unsafe { hook.apply_hook() }
            .map_err(|e| RuntimeError::new(format!("apply hook failed: {e:?}")))?;
        hook.leak();
        Ok(Value::Unit)
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = (ptr, callback, rewrite_args);
        Err(RuntimeError::new("hook only supported on x86_64"))
    }
}

fn register_object(m: &mut ModuleBuilder<'_>) {
    m.ty_named::<MonoObject>("Object")
        .method("address", |o: &MonoObject| -> i64 { o.0 as i64 })
        .method("is_null", |o: &MonoObject| -> bool { o.0 == 0 })
        .method("non_null", |o: &MonoObject| -> Option<MonoObject> {
            if o.0 == 0 { None } else { Some(*o) }
        })
        .named_method(
            "read_i64",
            &["offset"],
            |o: &MonoObject, offset: i64| -> Result<i64, Error> {
                managed::read_i64_at(o.0, offset)
            },
        )
        .named_method(
            "deref",
            &["offset"],
            |o: &MonoObject, offset: i64| -> Raise<MonoObject> {
                Raise(managed::deref_at(o.0, offset).map(MonoObject))
            },
        )
        .named_method(
            "read_u8",
            &["offset"],
            |o: &MonoObject, offset: i64| -> Result<i64, Error> {
                managed::read_u8_at(o.0, offset)
            },
        )
        .named_method(
            "read_i32",
            &["offset"],
            |o: &MonoObject, offset: i64| -> Result<i64, Error> {
                managed::read_i32_at(o.0, offset)
            },
        )
        .named_method(
            "write_i32",
            &["offset", "value"],
            |o: &MonoObject, offset: i64, value: i64| -> Result<(), Error> {
                managed::write_i32_at(o.0, offset, value)
            },
        )
        .named_method(
            "read_f32",
            &["offset"],
            |o: &MonoObject, offset: i64| -> Result<f64, Error> {
                managed::read_f32_at(o.0, offset)
            },
        )
        .named_method(
            "write_f32",
            &["offset", "value"],
            |o: &MonoObject, offset: i64, value: f64| -> Result<(), Error> {
                managed::write_f32_at(o.0, offset, value)
            },
        )
        .method("read_string", |o: &MonoObject| -> Result<String, Error> {
            read_managed_string(o.0).map_err(Error::Memory)
        })
        .named_method(
            "read_bytes",
            &["offset", "count"],
            |o: &MonoObject, offset: i64, count: i64| -> Result<Vec<u8>, Error> {
                managed::read_bytes_at(o.0, offset, count)
            },
        )
        // Calls `method` on this object's runtime class (or a base class)
        // through Mono's reflective invoke; see `invoke_on`. Raw because the
        // trailing arguments are a mixed-type list read from `Value`s.
        .raw_method_sig("invoke", invoke_sig(), |cx, args| {
            let [this, method, rest @ ..] = args else {
                return Err(RuntimeError::new("`invoke` takes a method name"));
            };
            let this = from_value::<MonoObject>(cx, this)?;
            let method = from_value::<String>(cx, method)?;
            let packed = invoke_args(rest)?;
            into_value(cx, invoke_on(this.0, &method, &packed))
        });
}

/// `Object.invoke(method: str, ...args) -> Result<Object>`.
fn invoke_sig() -> RawSig {
    RawSig::new()
        .param("method", TypeDesc::of::<String>())
        .rest(
            "args",
            TypeDesc::union([
                TypeDesc::of::<i64>(),
                TypeDesc::of::<bool>(),
                TypeDesc::of::<f64>(),
                TypeDesc::of::<MonoObject>(),
                TypeDesc::UNIT,
            ]),
        )
        .returns(TypeDesc::of::<Result<MonoObject, Error>>())
}

/// Converts `Object.invoke`'s trailing arguments: an `int` passes as a 32-bit
/// `int` (or int-backed enum), a `float` as a 32-bit `float`, a `bool` as is,
/// an `Object` (or `()`, for `null`) as a reference.
fn invoke_args(args: &[Value]) -> Result<Vec<hao_runtime::InvokeArg<'static>>, RuntimeError> {
    use hao_runtime::InvokeArg;
    args.iter()
        .map(|v| match v {
            Value::Bool(b) => Ok(InvokeArg::Bool(*b)),
            Value::Int(i) => {
                let n = i.to_i128();
                i32::try_from(n)
                    .map(InvokeArg::I32)
                    .map_err(|_| RuntimeError::new(format!("invoke arg {n} does not fit an int")))
            }
            Value::Float(f) => Ok(InvokeArg::F32(f.as_f64() as f32)),
            Value::Native(n) => n
                .with(|o: &MonoObject| InvokeArg::Object(o.0))
                .ok_or_else(|| RuntimeError::new("invoke arg: expected a mono::Object")),
            Value::Unit => Ok(InvokeArg::Object(0)),
            _ => Err(RuntimeError::new("unsupported argument type for invoke")),
        })
        .collect()
}

/// Invokes the method named `method`, taking `args.len()` parameters, on the
/// runtime class of the object at `obj` (or the nearest base class declaring
/// it) through `mono_runtime_invoke`. Because the class is the object's real,
/// fully instantiated one, this reaches methods of generic types such as
/// `AssetOrDirectReference<Sprite>.WaitForCompletion` that a lookup by type
/// name can't. Returns the result object: a reference as is, a value type
/// boxed (its data starts 16 bytes in), the null object for `void`. A managed
/// exception is an error rather than a crash.
fn invoke_on(
    obj: usize,
    method: &str,
    args: &[hao_runtime::InvokeArg<'_>],
) -> Result<MonoObject, Error> {
    let rt = RUNTIME.get().ok_or(Error::NotInitialized)?;
    if obj == 0 {
        return Err(Error::Memory("invoke on a null object".to_string()));
    }
    let count =
        i32::try_from(args.len()).map_err(|_| Error::Clr("too many arguments".to_string()))?;
    // SAFETY: the script vouches that `obj`, which is not null, is the
    // address of a live managed object.
    let handle =
        unsafe { rt.object_method(obj, method, count) }.map_err(|e| Error::Clr(e.to_string()))?;
    // SAFETY: `handle` is a method of `obj`'s class taking `args.len()`
    // parameters, resolved just above; the script vouches that `obj` is live
    // and that `args` are of the parameters' types, object arguments live.
    unsafe { rt.invoke_method(handle, obj, args) }
        .map(MonoObject)
        .map_err(|e| Error::Clr(e.to_string()))
}
