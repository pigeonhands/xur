//! `std::stub::il2cpp` — runtime Il2Cpp access for game mods.
//!
//! Exposes class lookup, field read/write (instance and static), and
//! method invocation through the live Il2Cpp runtime.
//!
//! ```text
//! let il2cpp = std::stub::il2cpp::loaded()?;
//! let cls = il2cpp.class("Assembly-CSharp", "Assets.Scripts.Actors.Player", "MyPlayer")?;
//! let player = cls.field("Instance")?.read_static()?;
//! cls.field("isInvincible")?.write(player, true)?;
//! ```

#[cfg(feature = "il2cpp-unity")]
mod bindings;
#[cfg(feature = "il2cpp-unity")]
mod dispatch;
mod field;
mod hook;
#[cfg(all(test, target_arch = "x86_64"))]
mod hook_tests;
mod invoke;
mod method;
mod proxy;
mod runtime;
mod scalar;
// Not yet what makes a hook: only its tests use it.
#[allow(dead_code)]
mod signature;
mod types;
#[cfg(any(feature = "egui", feature = "il2cpp-unity"))]
mod unity;

use facet::Facet;
use hao_il2cpp_runtime::{self as rt, Il2Cpp};
pub(crate) use types::XurUnityObject;
use types::{XurUnityClass, XurUnityField, XurUnityImage, XurUnityMethod, XurUnitySdk};
use xur_runtime::convert::into_value;
use xur_runtime::registry::RawSig;
use xur_runtime::{Registry, RuntimeError, TypeDesc, Value};

/// A recoverable il2cpp error. Match it as `Err(il2cpp::Error::NotLoaded)`.
#[derive(Clone, facet::Facet)]
#[repr(C)]
pub enum Error {
    /// il2cpp is not loaded yet.
    NotLoaded,
    /// A hook operation failed, with its message.
    HookFailed(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::NotLoaded => f.write_str("il2cpp not loaded"),
            Error::HookFailed(m) => write!(f, "hook failed: {m}"),
        }
    }
}

fn rt_err(e: rt::Error) -> RuntimeError {
    RuntimeError::new(e.to_string())
}

fn xur_result(cx: &dyn xur_runtime::registry::Context, value: Result<Value, String>) -> Value {
    let lang = cx.lang();
    match value {
        Ok(v) => Value::adt(lang.ok, vec![v]),
        Err(msg) => Value::adt(lang.err, vec![Value::str(&msg)]),
    }
}

// ---------------------------------------------------------------------------
// Registration
// ---------------------------------------------------------------------------

pub(crate) fn register(registry: &Registry) {
    // The reflected-runtime types module (`std::stub::il2cpp_runtime`) is a
    // submodule of this one, so register it here rather than from `stub::`.
    runtime::register(registry);
    // The UnityEngine reflected types + time/egui helpers (`std::stub::il2cpp::unity`).
    #[cfg(any(feature = "egui", feature = "il2cpp-unity"))]
    unity::register(registry);
    // Typed Unity binding classes (`std::stub::il2cpp::bindings`).
    #[cfg(feature = "il2cpp-unity")]
    bindings::register(registry);
    registry.lazy_module("std::stub::il2cpp", |m| {
        m.ty::<Error>();
        #[cfg(feature = "il2cpp-unity")]
        dispatch::register(m);
        m.register_macro("il2cpp_proxy", proxy::Il2CppProxyExpander);

        // --- loaded() ---
        m.raw_function_sig(
            "loaded",
            RawSig::new().returns(result::<XurUnitySdk>()),
            |cx, args| {
                if !args.is_empty() {
                    return Err(RuntimeError::new("`loaded` takes no arguments"));
                }
                match Il2Cpp::loaded() {
                    Ok(_il2cpp) => {
                        method::ensure_thread_attached();
                        let v = into_value(cx, XurUnitySdk)?;
                        Ok(xur_result(cx, Ok(v)))
                    }
                    Err(e) => Ok(xur_result(cx, Err(e.to_string()))),
                }
            },
        );

        // --- null() ---
        let null = RawSig::new().returns(TypeDesc::of::<XurUnityObject>());
        m.raw_function_sig("null", null, |cx, args| {
            if !args.is_empty() {
                return Err(RuntimeError::new("`null` takes no arguments"));
            }
            into_value(cx, XurUnityObject::NULL)
        });

        // --- Il2Cpp methods ---
        m.ty_named::<XurUnitySdk>("Runtime")
            .raw_method_sig(
                "class",
                RawSig::new()
                    .param("assembly", TypeDesc::STR)
                    .param("namespace", TypeDesc::STR)
                    .param("name", TypeDesc::STR)
                    .returns(result::<XurUnityClass>()),
                |cx, args| {
                    let [
                        _this,
                        Value::Str(assembly),
                        Value::Str(namespace),
                        Value::Str(name),
                    ] = args
                    else {
                        return Err(RuntimeError::new(
                            "`class` takes (assembly, namespace, name)",
                        ));
                    };
                    let il2cpp = Il2Cpp::loaded().map_err(rt_err)?;
                    match il2cpp.class(assembly, namespace, name) {
                        Ok(cls) => {
                            let v = into_value(cx, XurUnityClass::new(&cls))?;
                            Ok(xur_result(cx, Ok(v)))
                        }
                        Err(e) => Ok(xur_result(cx, Err(e.to_string()))),
                    }
                },
            )
            .raw_method_sig(
                "string",
                RawSig::new()
                    .param("value", TypeDesc::STR)
                    .returns(TypeDesc::of::<XurUnityObject>()),
                |cx, args| {
                    let [_this, Value::Str(value)] = args else {
                        return Err(RuntimeError::new("`string` takes a string"));
                    };
                    let il2cpp = Il2Cpp::loaded().map_err(rt_err)?;
                    match il2cpp.string(value) {
                        Ok(s) => into_value(cx, XurUnityObject::from_obj(s.0)),
                        Err(e) => Err(rt_err(e)),
                    }
                },
            )
            .method(
                "assemblies",
                |_this: &XurUnitySdk| -> Result<Vec<XurUnityImage>, Error> {
                    let il2cpp = Il2Cpp::loaded().map_err(|_| Error::NotLoaded)?;
                    Ok(il2cpp.assemblies().iter().map(XurUnityImage::new).collect())
                },
            );

        // --- Class methods ---
        m.ty_named::<XurUnityClass>("Class")
            .raw_method_sig(
                "field",
                RawSig::new()
                    .param("name", TypeDesc::STR)
                    .returns(result::<XurUnityField>()),
                |cx, args| {
                    let [this, Value::Str(name)] = args else {
                        return Err(RuntimeError::new("`field` takes a field name"));
                    };
                    let Value::Native(obj) = this else {
                        return Err(RuntimeError::new("expected a `Class`"));
                    };
                    let result = obj
                        .with(|c: &XurUnityClass| -> Result<Value, RuntimeError> {
                            let cls = c.class();
                            match cls.field(name) {
                                Ok(f) => {
                                    let v = into_value(cx, XurUnityField::new(&f))?;
                                    Ok(xur_result(cx, Ok(v)))
                                }
                                Err(e) => Ok(xur_result(cx, Err(e.to_string()))),
                            }
                        })
                        .ok_or_else(|| RuntimeError::new("expected a `Class`"))??;
                    Ok(result)
                },
            )
            .raw_method_sig(
                "method",
                RawSig::new()
                    .param("name", TypeDesc::STR)
                    .param("param_count", TypeDesc::of::<i64>())
                    .returns(result::<XurUnityMethod>()),
                |cx, args| {
                    let [this, Value::Str(name), Value::Int(param_count)] = args else {
                        return Err(RuntimeError::new("`method` takes (name, parameter_count)"));
                    };
                    let pc = param_count
                        .to_i64()
                        .ok_or_else(|| RuntimeError::new("param_count out of range"))?
                        as i32;
                    let Value::Native(obj) = this else {
                        return Err(RuntimeError::new("expected a `Class`"));
                    };
                    let result = obj
                        .with(|c: &XurUnityClass| -> Result<Value, RuntimeError> {
                            let cls = c.class();
                            match cls.method(name, pc) {
                                Ok(m) => {
                                    let v = into_value(cx, XurUnityMethod::new(&m))?;
                                    Ok(xur_result(cx, Ok(v)))
                                }
                                Err(e) => Ok(xur_result(cx, Err(e.to_string()))),
                            }
                        })
                        .ok_or_else(|| RuntimeError::new("expected a `Class`"))??;
                    Ok(result)
                },
            )
            .raw_method_sig(
                "new_object",
                RawSig::new().returns(TypeDesc::of::<XurUnityObject>()),
                |cx, args| {
                    let [this] = args else {
                        return Err(RuntimeError::new("`new_object` takes no arguments"));
                    };
                    let Value::Native(obj) = this else {
                        return Err(RuntimeError::new("expected a `Class`"));
                    };
                    let result = obj
                        .with(|c: &XurUnityClass| {
                            let cls = c.class();
                            into_value(cx, XurUnityObject::from_obj(cls.new_object()))
                        })
                        .ok_or_else(|| RuntimeError::new("expected a `Class`"))??;
                    Ok(result)
                },
            )
            .method("fields", |c: &XurUnityClass| -> Vec<XurUnityField> {
                c.class().fields().map(|f| XurUnityField::new(&f)).collect()
            })
            .method("methods", |c: &XurUnityClass| -> Vec<XurUnityMethod> {
                c.class()
                    .methods()
                    .map(|m| XurUnityMethod::new(&m))
                    .collect()
            })
            .method("name", |c: &XurUnityClass| -> String {
                c.class().name().to_owned()
            })
            .method("namespace", |c: &XurUnityClass| -> String {
                c.class().namespace().to_owned()
            });

        field::register(m);
        method::register(m);
        hook::register(m);

        // --- Image methods ---
        m.ty_named::<XurUnityImage>("Image")
            .method("name", |i: &XurUnityImage| -> String {
                i.image().name().to_owned()
            })
            .method("classes", |i: &XurUnityImage| -> Vec<XurUnityClass> {
                i.image()
                    .classes()
                    .map(|c| XurUnityClass::new(&c))
                    .collect()
            })
            .method("class_count", |i: &XurUnityImage| -> i64 {
                i.image().class_count() as i64
            });

        // --- Object methods ---
        m.ty_named::<XurUnityObject>("Object")
            .method("address", |o: &XurUnityObject| -> i64 {
                o.address() as i64
            })
            .method("is_null", XurUnityObject::is_null)
            .raw_method_sig(
                "class",
                RawSig::new().returns(TypeDesc::of::<XurUnityClass>()),
                |cx, args| {
                    let [this] = args else {
                        return Err(RuntimeError::new("`class` takes no arguments"));
                    };
                    let object = extract_object(this)?;
                    if object.is_null() {
                        return Err(RuntimeError::new("cannot get class of null object"));
                    }
                    let il2cpp =
                        rt::Il2Cpp::get().ok_or_else(|| RuntimeError::new("il2cpp not loaded"))?;
                    let cls = unsafe { il2cpp.class_of(object) };
                    into_value(cx, XurUnityClass::new(&cls))
                },
            );
    });
}

/// `Result<T, str>`, what `xur_result` builds.
fn result<T: Facet<'static>>() -> TypeDesc {
    TypeDesc::of::<Result<T, String>>()
}

// ---------------------------------------------------------------------------
// Extractors
// ---------------------------------------------------------------------------

fn extract_field(val: &Value) -> Result<rt::Field, RuntimeError> {
    let Value::Native(obj) = val else {
        return Err(RuntimeError::new("expected a `Field`"));
    };
    obj.with(|f: &XurUnityField| f.field())
        .ok_or_else(|| RuntimeError::new("expected a `Field`"))
}

fn extract_method(val: &Value) -> Result<rt::Method, RuntimeError> {
    let Value::Native(obj) = val else {
        return Err(RuntimeError::new("expected a `Method`"));
    };
    obj.with(|m: &XurUnityMethod| m.method())
        .ok_or_else(|| RuntimeError::new("expected a `Method`"))
}

fn extract_object(val: &Value) -> Result<rt::Object, RuntimeError> {
    let Value::Native(obj) = val else {
        return Err(RuntimeError::new("expected an `Object`"));
    };
    obj.with(|o: &XurUnityObject| o.obj())
        .ok_or_else(|| RuntimeError::new("expected an `Object`"))
}
