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

use std::sync::Arc;

use facet::Facet;

mod dispatch;
mod field;
mod proxy;
pub(crate) mod unity;

use xur_runtime::convert::{from_value, into_value};
use xur_runtime::registry::{ModuleBuilder, RawSig};
use xur_runtime::{OptionalArg, Registry, RuntimeError, TypeDesc, Value, XurStr};

use hao_runtime::{MonoOptions, Runtime};

use super::managed::object::ObjectValue;
use super::managed::rooted::Rooted;
use super::managed::{self, Error, PtrVal, RUNTIME, method_ptr::MethodPointer};
use super::native_hook;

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
    /// Whether the script asked for calls that jump straight to the code
    /// (`direct()`), which nothing catches an exception of.
    direct: bool,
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
            direct: false,
        }
    }
}

impl PtrVal for MonoMethodPtr {
    fn ptr(&self) -> usize {
        self.address
    }
}

impl MethodPointer for MonoMethodPtr {
    type Object = MonoObject;

    fn method(&self) -> Option<&'static native_hook::metadata::ManagedMethod> {
        self.method
    }

    fn invoked_method(&self) -> Option<&'static native_hook::metadata::ManagedMethod> {
        if self.direct { None } else { self.method }
    }

    /// Mono threads carry no GC mode for a detour to mark.
    fn entered_from() -> native_hook::EnteredFrom {
        native_hook::EnteredFrom::Native
    }
}

impl std::fmt::Display for MonoMethodPtr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "MethodPtr(0x{:x})", self.address)
    }
}

managed::object::object_value! {
    /// A script's `Object`: a Mono object rooted in a GC handle its copies
    /// share, or null.
    pub(crate) struct MonoObject, shown as "Object"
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
                // Handles of dropped objects are freed by the script's
                // `drain` calls, once it has started making them.
                managed::release::free_on(dispatch::queue_on_main_thread);
                return Ok(MonoRuntime);
            }
            Err(e) => last_err = Error::from(e),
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

        // Loads a .NET assembly from its raw bytes (read from a file or
        // built elsewhere) into the attached runtime, under `name`.
        m.named_function(
            "load_library",
            &["name", "bytes"],
            |name: String, bytes: Vec<u8>| -> Result<(), Error> {
                let rt = RUNTIME.get().ok_or(Error::NotInitialized)?;
                rt.load_assembly_bytes(&name, &bytes).map_err(Error::from)
            },
        );

        managed::object::register_object_functions::<MonoObject>(m);

        register_runtime(m);
        register_method_ptr(m);
        register_object(m);
        field::register_field(m);
    });
    // The common `UnityEngine` wrappers live in the nested `std::stub::mono::unity`.
    unity::register_unity(registry);
}

fn register_runtime(m: &mut ModuleBuilder<'_>) {
    let mut ty = m.ty_named::<MonoRuntime>("Runtime");
    managed::string::register_string::<MonoRuntime, MonoObject>(&mut ty);
    ty.named_method(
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
                .map_err(Error::from)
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
                .map_err(Error::from)
        },
    )
    // Like `find_method`, but also requires the first parameter's type (by
    // full name), to tell apart overloads with the same parameter count.
    .named_method(
        "find_method_typed",
        &[
            "assembly",
            "type_name",
            "method",
            "param_count",
            "first_param",
        ],
        |_this: &MonoRuntime,
         assembly: XurStr,
         type_name: XurStr,
         method: XurStr,
         param_count: i64,
         first_param: XurStr|
         -> Result<MonoMethodPtr, Error> {
            let rt = RUNTIME.get().ok_or(Error::NotInitialized)?;
            let pc = i32::try_from(param_count)
                .map_err(|_| Error::Clr("param_count out of range".to_string()))?;
            rt.find_method_from_loaded_typed(&assembly, &type_name, &method, pc, &first_param)
                .map(|ptr| {
                    MonoMethodPtr::resolved(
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
                .map_err(Error::from)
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
                .map_err(Error::from)
        },
    )
    .named_method(
        "load_assembly",
        &["path"],
        |_this: &MonoRuntime, path: XurStr| -> Result<(), Error> {
            let rt = RUNTIME.get().ok_or(Error::NotInitialized)?;
            rt.load_assembly(&*path).map_err(Error::from)
        },
    )
    .named_method(
        "type_names",
        &["assembly"],
        |_this: &MonoRuntime, assembly: XurStr| -> Result<Vec<String>, Error> {
            let rt = RUNTIME.get().ok_or(Error::NotInitialized)?;
            rt.type_names(&assembly).map_err(Error::from)
        },
    )
    .named_method(
        "method_names",
        &["assembly", "type_name"],
        |_this: &MonoRuntime, assembly: XurStr, type_name: XurStr| -> Result<Vec<String>, Error> {
            let rt = RUNTIME.get().ok_or(Error::NotInitialized)?;
            rt.method_names(&assembly, &type_name).map_err(Error::from)
        },
    );
}

fn register_method_ptr(m: &mut ModuleBuilder<'_>) {
    let mut ty = m.ty_named::<MonoMethodPtr>("MethodPtr");
    managed::method_ptr::register_method_ptr(&mut ty);
    // This pointer, with calls that jump straight to the method's code and
    // skip the runtime's invoke: nothing catches an exception the method
    // throws there, and the runtime ends the process.
    ty.method("direct", |p: &MonoMethodPtr| MonoMethodPtr {
        direct: true,
        ..*p
    });
}

fn register_object(m: &mut ModuleBuilder<'_>) {
    let mut ty = m.ty_named::<MonoObject>("Object");
    managed::object::register_object(&mut ty);
    ty.named_method(
        "read_f32",
        &["offset"],
        |o: &MonoObject, offset: i64| -> Result<f64, Error> {
            managed::object::read(o, |base| managed::read_f32_at(base, offset))
        },
    )
    .named_method(
        "write_f32",
        &["offset", "value"],
        |o: &MonoObject, offset: i64, value: f64| -> Result<(), Error> {
            managed::object::write(o, |base| managed::write_f32_at(base, offset, value))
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
        into_value(cx, invoke_on(&this, &method, &packed))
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
                TypeDesc::STR,
                TypeDesc::UNIT,
            ]),
        )
        .returns(TypeDesc::of::<Result<MonoObject, Error>>())
}

/// One of `Object.invoke`'s trailing arguments.
enum InvokeArgument {
    Bool(bool),
    I32(i32),
    F32(f32),
    /// A reference: the object (`None` for null), passed by its address of
    /// the moment the call is made.
    Object(Option<Arc<Rooted>>),
}

/// Converts `Object.invoke`'s trailing arguments: an `int` passes as a 32-bit
/// `int` (or int-backed enum), a `float` as a 32-bit `float`, a `bool` as is,
/// an `Object` (or `()`, for `null`) as a reference, and text as a reference
/// to a managed string made here, which is freed once the arguments are
/// dropped.
fn invoke_args(args: &[Value]) -> Result<Vec<InvokeArgument>, RuntimeError> {
    args.iter()
        .map(|v| match v {
            Value::Bool(b) => Ok(InvokeArgument::Bool(*b)),
            Value::Int(i) => {
                let n = i.to_i128();
                i32::try_from(n)
                    .map(InvokeArgument::I32)
                    .map_err(|_| RuntimeError::new(format!("invoke arg {n} does not fit an int")))
            }
            Value::Float(f) => Ok(InvokeArgument::F32(f.as_f64() as f32)),
            Value::Native(n) => n
                .with(|o: &MonoObject| InvokeArgument::Object(o.rooted().cloned()))
                .ok_or_else(|| RuntimeError::new("invoke arg: expected a mono::Object")),
            Value::Str(text) => managed::string::rooted_string(text)
                .map(|string| InvokeArgument::Object(Some(string)))
                .map_err(|error| RuntimeError::new(format!("invoke arg: {error}"))),
            Value::Unit => Ok(InvokeArgument::Object(None)),
            _ => Err(RuntimeError::new("unsupported argument type for invoke")),
        })
        .collect()
}

/// Invokes the method named `method`, taking `args.len()` parameters, on the
/// runtime class of `object` (or the nearest base class declaring it)
/// through `mono_runtime_invoke`. Because the class is the object's real,
/// fully instantiated one, this reaches methods of generic types such as
/// `AssetOrDirectReference<Sprite>.WaitForCompletion` that a lookup by type
/// name can't. Returns the result object, rooted: a reference as is, a value
/// type boxed (its data starts 16 bytes in), the null object for `void`. A
/// managed exception is an error rather than a crash.
fn invoke_on(
    object: &MonoObject,
    method: &str,
    args: &[InvokeArgument],
) -> Result<MonoObject, Error> {
    use hao_runtime::InvokeArg;
    let rt = RUNTIME.get().ok_or(Error::NotInitialized)?;
    let Some(rooted) = object.rooted() else {
        return Err(Error::Memory("invoke on a null object".to_string()));
    };
    let count =
        i32::try_from(args.len()).map_err(|_| Error::Clr("too many arguments".to_string()))?;
    managed::release::free_pending_here();
    // The addresses stay in locals of this thread, which the runtime
    // attaches, from here to the call: the collector neither moves nor frees
    // what they name.
    let this = rooted.address()?;
    let packed = args
        .iter()
        .map(|argument| {
            Ok(match argument {
                InvokeArgument::Bool(flag) => InvokeArg::Bool(*flag),
                InvokeArgument::I32(integer) => InvokeArg::I32(*integer),
                InvokeArgument::F32(float) => InvokeArg::F32(*float),
                InvokeArgument::Object(object) => {
                    InvokeArg::Object(managed::rooted::address_of(object.as_ref())?)
                }
            })
        })
        .collect::<Result<Vec<_>, Error>>()?;
    // SAFETY: `this` is the address of the live object the handle roots.
    let handle = unsafe { rt.object_method(this, method, count) }.map_err(Error::from)?;
    // SAFETY: `handle` is a method of the object's class taking `args.len()`
    // parameters, resolved just above; the script vouches that `args` are of
    // the parameters' types, and each object argument is one a handle roots.
    let result = unsafe { rt.invoke_method(handle, this, &packed) }.map_err(Error::from)?;
    // SAFETY: the runtime just returned the result's address to this
    // attached thread, which has held it in a local since.
    unsafe { managed::object::at_address(result) }
}
