//! `std::stub::unreal` — Unreal Engine introspection for game mods.
//!
//! Wraps unrealkit to provide UObject iteration, name resolution, and
//! class introspection from xur scripts.
//!
//! ```text
//! use std::stub::unreal;
//!
//! // The engine's major version (4 or 5), and where its code is mapped.
//! let sdk = unreal::init(5, text_base, text_size).unwrap();
//! for obj in unreal::objects() {
//!     io::println(unreal::UObject::full_name(obj));
//! }
//! ```

mod class;
mod function;
mod property;
mod types;

use std::sync::OnceLock;

use facet::Facet;
use property::*;
use types::*;
use unrealkit::UeVersion;
use xur_runtime::convert::into_value;
use xur_runtime::registry::{Context, RawSig};
use xur_runtime::{Registry, RuntimeError, TypeDesc, Value, XurStr};

static SDK: OnceLock<unrealkit::Sdk> = OnceLock::new();
static PROCESS_EVENT: OnceLock<unrealkit::ProcessEventFn> = OnceLock::new();

/// A recoverable Unreal error. Match it as `Err(unreal::Error::NotInitialized)`.
#[derive(Clone, Facet)]
#[repr(C)]
pub enum Error {
    /// The SDK was not initialized — call `unreal::init()` first.
    NotInitialized,
    /// A lookup found nothing (e.g. no UObjects for a vtable read).
    NotFound,
    /// An address or index was out of range.
    OutOfRange,
    /// `ProcessEvent` was already set.
    AlreadySet,
    /// The UFunction has no native pointer to hook.
    NoNativePointer,
    /// A hook operation failed, with its message.
    Hook(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::NotInitialized => f.write_str("unreal SDK not initialized — call init() first"),
            Error::NotFound => f.write_str("not found"),
            Error::OutOfRange => f.write_str("address or index out of range"),
            Error::AlreadySet => f.write_str("ProcessEvent already set"),
            Error::NoNativePointer => f.write_str("UFunction has no native pointer"),
            Error::Hook(m) => write!(f, "hook failed: {m}"),
        }
    }
}

fn err(msg: impl std::fmt::Display) -> RuntimeError {
    RuntimeError::new(msg.to_string())
}

fn get_sdk() -> Result<&'static unrealkit::Sdk, RuntimeError> {
    SDK.get()
        .ok_or_else(|| err("unreal SDK not initialized — call unreal::init() first"))
}

/// `get_sdk` as the matchable `unreal::Error`, for typed methods that return a
/// `Result` (an uninitialised SDK is something a script can handle, not fatal).
fn sdk_ref() -> Result<&'static unrealkit::Sdk, Error> {
    SDK.get().ok_or(Error::NotInitialized)
}

fn xur_option(cx: &dyn Context, value: Option<Value>) -> Value {
    let lang = cx.lang();
    match value {
        Some(v) => Value::adt(lang.some, vec![v]),
        None => Value::adt(lang.none, Vec::new()),
    }
}

fn xur_result(cx: &dyn Context, value: Result<Value, String>) -> Value {
    let lang = cx.lang();
    match value {
        Ok(v) => Value::adt(lang.ok, vec![v]),
        Err(msg) => Value::adt(lang.err, vec![Value::str(&msg)]),
    }
}

// ---------------------------------------------------------------------------
// Module registration
// ---------------------------------------------------------------------------

pub(crate) fn register(registry: &Registry) {
    registry.lazy_module("std::stub::unreal", |m| {
        m.ty::<Error>();
        // What init returns: a handle saying the SDK is set up.
        m.ty_named::<XurUnrealSdk>("UnrealSdk");
        // init(version: int, text_base: ptr, text_size: int) -> Result<UnrealSdk>
        let init = RawSig::new()
            .param("version", TypeDesc::of::<i64>())
            .param("text_base", TypeDesc::PTR)
            .param("text_size", TypeDesc::of::<i64>())
            .returns(TypeDesc::of::<Result<XurUnrealSdk, String>>());
        m.raw_function_sig("init", init, |cx, args| {
            let (version_int, text_base, text_size) = match args {
                [Value::Int(v), Value::Ptr(base), Value::Int(size)] => {
                    let v = v.to_i64().ok_or_else(|| err("version out of range"))?;
                    let s = size
                        .to_usize()
                        .ok_or_else(|| err("text_size out of range"))?;
                    (v, base.address, s)
                }
                _ => {
                    return Err(err(
                        "`init` takes (version: int, text_base: ptr, text_size: int)",
                    ));
                }
            };

            let version = match version_int {
                4 => UeVersion::Ue4,
                5 => UeVersion::Ue5,
                _ => {
                    return Err(err(format!(
                        "unknown UE version: {version_int}, use 4 or 5"
                    )));
                }
            };

            match unsafe {
                unrealkit::discovery::discover(text_base as *const u8, text_size, version)
            } {
                Ok(sdk) => {
                    SDK.set(sdk)
                        .map_err(|_| err("unreal SDK already initialized"))?;
                    let v = into_value(cx, XurUnrealSdk)?;
                    Ok(xur_result(cx, Ok(v)))
                }
                Err(e) => Ok(xur_result(cx, Err(e.to_string()))),
            }
        });

        // init_from_pointers(version: int, gnames: ptr, gobjects: ptr) -> Result<UnrealSdk>
        let init_from_pointers = RawSig::new()
            .param("version", TypeDesc::of::<i64>())
            .param("gnames", TypeDesc::PTR)
            .param("gobjects", TypeDesc::PTR)
            .returns(TypeDesc::of::<Result<XurUnrealSdk, String>>());
        m.raw_function_sig("init_from_pointers", init_from_pointers, |cx, args| {
            let (version_int, gnames_ptr, gobjects_ptr) = match args {
                [Value::Int(v), Value::Ptr(gn), Value::Ptr(go)] => {
                    let v = v.to_i64().ok_or_else(|| err("version out of range"))?;
                    (v, gn.address, go.address)
                }
                _ => {
                    return Err(err(
                        "`init_from_pointers` takes (version, gnames_ptr, gobjects_ptr)",
                    ));
                }
            };

            let version = match version_int {
                4 => UeVersion::Ue4,
                5 => UeVersion::Ue5,
                _ => return Err(err(format!("unknown UE version: {version_int}"))),
            };

            match unsafe {
                unrealkit::Sdk::from_pointers(
                    gnames_ptr as *const u8,
                    gobjects_ptr as *const u8,
                    version,
                )
            } {
                Ok(sdk) => {
                    SDK.set(sdk)
                        .map_err(|_| err("unreal SDK already initialized"))?;
                    let v = into_value(cx, XurUnrealSdk)?;
                    Ok(xur_result(cx, Ok(v)))
                }
                Err(e) => Ok(xur_result(cx, Err(e.to_string()))),
            }
        });

        // objects() -> [UObject]
        let objects = RawSig::new().returns(TypeDesc::of::<Vec<XurUnrealObject>>());
        m.raw_function_sig("objects", objects, |cx, args| {
            if !args.is_empty() {
                return Err(err("`objects` takes no arguments"));
            }

            let sdk = get_sdk()?;
            let objects: Result<Vec<Value>, _> = sdk
                .objects()
                .map(|obj| into_value(cx, XurUnrealObject(obj.ptr())))
                .collect();

            Ok(Value::list(objects?))
        });

        // find_object(name: str) -> Option<UObject>
        let find_object = RawSig::new()
            .param("name", TypeDesc::STR)
            .returns(TypeDesc::of::<Option<XurUnrealObject>>());
        m.raw_function_sig("find_object", find_object, |cx, args| {
            let name = match args {
                [Value::Str(s)] => s.clone(),
                _ => return Err(err("`find_object` takes (name: str)")),
            };

            let sdk = get_sdk()?;
            let found = sdk
                .find_object_by_name(&name)
                .map(|obj| into_value(cx, XurUnrealObject(obj.ptr())))
                .transpose()?;
            Ok(xur_option(cx, found))
        });

        // find_objects_by_class(class_name: str) -> [UObject]
        let find_objects_by_class = RawSig::new()
            .param("class_name", TypeDesc::STR)
            .returns(TypeDesc::of::<Vec<XurUnrealObject>>());
        m.raw_function_sig(
            "find_objects_by_class",
            find_objects_by_class,
            |cx, args| {
                let class_name = match args {
                    [Value::Str(s)] => s.clone(),
                    _ => return Err(err("`find_objects_by_class` takes (class_name: str)")),
                };

                let sdk = get_sdk()?;
                let objects: Result<Vec<Value>, _> = sdk
                    .objects()
                    .filter(|obj| obj.class().name() == *class_name)
                    .map(|obj| into_value(cx, XurUnrealObject(obj.ptr())))
                    .collect();

                Ok(Value::list(objects?))
            },
        );

        // set_process_event(addr: int) -> ()
        m.named_function(
            "set_process_event",
            &["addr"],
            |addr: i64| -> Result<(), Error> {
                let addr = usize::try_from(addr).map_err(|_| Error::OutOfRange)?;
                // A function pointer is never null.
                if addr == 0 {
                    return Err(Error::OutOfRange);
                }
                // SAFETY: the address is not null, and the script vouches it
                // is the engine's `ProcessEvent`.
                let fn_ptr: unrealkit::ProcessEventFn = unsafe { std::mem::transmute(addr) };
                PROCESS_EVENT.set(fn_ptr).map_err(|_| Error::AlreadySet)?;
                Ok(())
            },
        );

        // set_process_event_vtable(index: int) -> ()
        m.named_function(
            "set_process_event_vtable",
            &["index"],
            |index: i64| -> Result<(), Error> {
                let sdk = sdk_ref()?;
                let obj = sdk.objects().next().ok_or(Error::NotFound)?;
                // SAFETY: a live object starts with its vtable pointer.
                let vtable_ptr = unsafe { *(obj.ptr() as *const *const *const u8) };
                let idx = usize::try_from(index).map_err(|_| Error::OutOfRange)?;
                // SAFETY: the script vouches the index is inside the
                // object's vtable.
                let fn_ptr = unsafe { *vtable_ptr.add(idx) };
                // A function pointer is never null.
                if fn_ptr.is_null() {
                    return Err(Error::NotFound);
                }
                // SAFETY: the entry is not null, and the script vouches it
                // is the engine's `ProcessEvent`.
                let pe: unrealkit::ProcessEventFn = unsafe { std::mem::transmute(fn_ptr) };
                PROCESS_EVENT.set(pe).map_err(|_| Error::AlreadySet)?;
                Ok(())
            },
        );

        // --- UObject type ---

        m.ty_named::<XurUnrealObject>("UObject")
            .named_function("name", &["obj"], |obj: &XurUnrealObject| -> String {
                let sdk = get_sdk().expect("SDK not initialized");
                unrealkit::UObject::new(obj.0, &sdk.names).name()
            })
            .named_function("full_name", &["obj"], |obj: &XurUnrealObject| -> String {
                let sdk = get_sdk().expect("SDK not initialized");
                unrealkit::UObject::new(obj.0, &sdk.names).full_name()
            })
            .raw_method_sig(
                "class",
                RawSig::new().returns(TypeDesc::of::<XurUnrealClass>()),
                |cx, args| {
                    let this = extract_uobject(&args[0])?;
                    let sdk = get_sdk()?;
                    let uobj = unrealkit::UObject::new(this.0, &sdk.names);
                    into_value(cx, XurUnrealClass(uobj.class().ptr()))
                },
            )
            .raw_method_sig(
                "outer",
                RawSig::new().returns(TypeDesc::of::<Option<XurUnrealObject>>()),
                |cx, args| {
                    let this = extract_uobject(&args[0])?;
                    let sdk = get_sdk()?;
                    let uobj = unrealkit::UObject::new(this.0, &sdk.names);
                    let outer = uobj
                        .outer()
                        .map(|o| into_value(cx, XurUnrealObject(o.ptr())))
                        .transpose()?;
                    Ok(xur_option(cx, outer))
                },
            )
            .named_method(
                "is_a",
                &["class_name"],
                |this: &XurUnrealObject, class_name: XurStr| -> Result<bool, Error> {
                    let sdk = sdk_ref()?;
                    let uobj = unrealkit::UObject::new(this.0, &sdk.names);
                    Ok(uobj.is_a(&class_name))
                },
            )
            .named_function("ptr", &["obj"], |obj: &XurUnrealObject| -> u64 {
                obj.0 as u64
            })
            .raw_method_sig(
                "get",
                RawSig::new()
                    .param("name", TypeDesc::STR)
                    .returns(property_value()),
                |cx, args| {
                    if args.len() != 2 {
                        return Err(err("`get` takes (name: str)"));
                    }
                    let this = extract_uobject(&args[0])?;
                    let Value::Str(name) = &args[1] else {
                        return Err(err("`get` takes (name: str)"));
                    };
                    let sdk = get_sdk()?;
                    let uobj = unrealkit::UObject::new(this.0, &sdk.names);
                    let ucls = uobj.class();
                    let prop = ucls
                        .find_property(name)
                        .ok_or_else(|| err(format!("no property '{name}'")))?;
                    let pv = unsafe { prop.read(this.0) };
                    property_value_to_xur(cx, pv)
                },
            )
            .raw_method_sig(
                "set",
                RawSig::new()
                    .param("name", TypeDesc::STR)
                    .param("value", property_input()),
                |cx, args| {
                    if args.len() != 3 {
                        return Err(err("`set` takes (name: str, value)"));
                    }
                    let this = extract_uobject(&args[0])?;
                    let Value::Str(name) = &args[1] else {
                        return Err(err("`set` takes (name: str, value)"));
                    };
                    let sdk = get_sdk()?;
                    let uobj = unrealkit::UObject::new(this.0, &sdk.names);
                    let ucls = uobj.class();
                    let prop = ucls
                        .find_property(name)
                        .ok_or_else(|| err(format!("no property '{name}'")))?;
                    let pv = xur_to_property_value(cx, &args[2])?;
                    unsafe { prop.write(this.0 as *mut u8, &pv) };
                    Ok(Value::Unit)
                },
            );

        class::register(m);
        property::register(m);
        function::register(m);
    }); // end lazy_module
}

#[cfg(test)]
mod tests {
    use crate::stub::native_hook::test_scripts::{load, run_main_text};

    #[test]
    fn a_null_process_event_address_is_refused() {
        let vm = load(
            r#"
use std::stub::unreal;

fn main() -> str {
    match unreal::set_process_event(0) {
        Ok(_) => "set",
        Err(_) => "refused",
    }
}
"#,
        );
        assert_eq!(run_main_text(&vm), "refused");
        // Nothing was stored: the engine's function can still be set.
        assert!(super::PROCESS_EVENT.get().is_none());
    }
}
