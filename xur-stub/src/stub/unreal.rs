//! `std::stub::unreal` — Unreal Engine introspection for game mods.
//!
//! Wraps unrealkit to provide UObject iteration, name resolution, and
//! class introspection from xur scripts.
//!
//! ```text
//! use std::stub::unreal;
//!
//! let sdk = unreal::init(unreal::UE5, text_base, text_size).unwrap();
//! for obj in unreal::objects() {
//!     io::println(unreal::obj_full_name(obj));
//! }
//! ```

use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::OnceLock;

use facet::Facet;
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
// Opaque wrappers
// ---------------------------------------------------------------------------

#[derive(Facet, Clone)]
#[facet(opaque)]
struct XurUnrealSdk;

impl std::fmt::Display for XurUnrealSdk {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "UnrealSdk")
    }
}

#[derive(Facet, Clone)]
#[facet(opaque)]
struct XurUnrealObject(*const u8);

unsafe impl Send for XurUnrealObject {}
unsafe impl Sync for XurUnrealObject {}

impl std::fmt::Display for XurUnrealObject {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Ok(sdk) = get_sdk() {
            let obj = unrealkit::UObject::new(self.0, &sdk.names);
            write!(f, "UObject({})", obj.name())
        } else {
            write!(f, "UObject({:#x})", self.0 as usize)
        }
    }
}

#[derive(Facet, Clone)]
#[facet(opaque)]
struct XurUnrealClass(*const u8);

unsafe impl Send for XurUnrealClass {}
unsafe impl Sync for XurUnrealClass {}

impl std::fmt::Display for XurUnrealClass {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Ok(sdk) = get_sdk() {
            let cls = unrealkit::UClass::new(self.0, &sdk.names);
            write!(f, "UClass({})", cls.name())
        } else {
            write!(f, "UClass({:#x})", self.0 as usize)
        }
    }
}

#[derive(Facet, Clone)]
#[facet(opaque)]
struct XurUnrealProperty(*const u8);

unsafe impl Send for XurUnrealProperty {}
unsafe impl Sync for XurUnrealProperty {}

impl std::fmt::Display for XurUnrealProperty {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Ok(sdk) = get_sdk() {
            let prop = unrealkit::FProperty::new(self.0, &sdk.names);
            write!(f, "UProperty({}: {})", prop.name(), prop.class_name())
        } else {
            write!(f, "UProperty({:#x})", self.0 as usize)
        }
    }
}

#[derive(Facet, Clone)]
#[facet(opaque)]
struct XurUnrealFunction(*const u8);

unsafe impl Send for XurUnrealFunction {}
unsafe impl Sync for XurUnrealFunction {}

impl std::fmt::Display for XurUnrealFunction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Ok(sdk) = get_sdk() {
            let func = unrealkit::UFunction::new(self.0, &sdk.names);
            write!(f, "UFunction({})", func.name())
        } else {
            write!(f, "UFunction({:#x})", self.0 as usize)
        }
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
                    (v, *base, s)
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
                    (v, *gn, *go)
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
                let vtable_ptr = unsafe { *(obj.ptr() as *const *const *const u8) };
                let idx = usize::try_from(index).map_err(|_| Error::OutOfRange)?;
                let fn_ptr = unsafe { *vtable_ptr.add(idx) };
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

        // --- UClass type ---

        m.ty_named::<XurUnrealClass>("UClass")
            .named_function("name", &["cls"], |cls: &XurUnrealClass| -> String {
                let sdk = get_sdk().expect("SDK not initialized");
                unrealkit::UClass::new(cls.0, &sdk.names).name()
            })
            .raw_method_sig(
                "super_class",
                RawSig::new().returns(TypeDesc::of::<Option<XurUnrealClass>>()),
                |cx, args| {
                    let this = extract_uclass(&args[0])?;
                    let sdk = get_sdk()?;
                    let ucls = unrealkit::UClass::new(this.0, &sdk.names);
                    let sup = ucls
                        .super_class()
                        .map(|s| into_value(cx, XurUnrealClass(s.ptr())))
                        .transpose()?;
                    Ok(xur_option(cx, sup))
                },
            )
            .method(
                "children",
                |this: &XurUnrealClass| -> Result<Vec<String>, Error> {
                    let sdk = sdk_ref()?;
                    let ucls = unrealkit::UClass::new(this.0, &sdk.names);
                    Ok(ucls
                        .children()
                        .map(|f| format!("{} ({})", f.name(), f.class_name()))
                        .collect())
                },
            )
            .named_function("instance_size", &["cls"], |cls: &XurUnrealClass| -> i64 {
                let sdk = get_sdk().expect("SDK not initialized");
                unrealkit::UClass::new(cls.0, &sdk.names).instance_size() as i64
            })
            .method(
                "hierarchy",
                |this: &XurUnrealClass| -> Result<Vec<String>, Error> {
                    let sdk = sdk_ref()?;
                    let ucls = unrealkit::UClass::new(this.0, &sdk.names);
                    Ok(ucls.class_hierarchy().map(|c| c.name()).collect())
                },
            )
            .raw_method_sig(
                "property",
                RawSig::new()
                    .param("name", TypeDesc::STR)
                    .returns(TypeDesc::of::<Option<XurUnrealProperty>>()),
                |cx, args| {
                    if args.len() != 2 {
                        return Err(err("`property` takes (name: str)"));
                    }
                    let this = extract_uclass(&args[0])?;
                    let Value::Str(name) = &args[1] else {
                        return Err(err("`property` takes (name: str)"));
                    };
                    let sdk = get_sdk()?;
                    let ucls = unrealkit::UClass::new(this.0, &sdk.names);
                    match ucls.find_property(name) {
                        Some(prop) => {
                            let v = into_value(cx, XurUnrealProperty(prop.ptr()))?;
                            Ok(xur_option(cx, Some(v)))
                        }
                        None => Ok(xur_option(cx, None)),
                    }
                },
            )
            .method(
                "properties",
                |this: &XurUnrealClass| -> Result<Vec<XurUnrealProperty>, Error> {
                    let sdk = sdk_ref()?;
                    let ucls = unrealkit::UClass::new(this.0, &sdk.names);
                    Ok(ucls
                        .properties()
                        .map(|p| XurUnrealProperty(p.ptr()))
                        .collect())
                },
            )
            .method(
                "all_properties",
                |this: &XurUnrealClass| -> Result<Vec<XurUnrealProperty>, Error> {
                    let sdk = sdk_ref()?;
                    let ucls = unrealkit::UClass::new(this.0, &sdk.names);
                    Ok(ucls
                        .class_hierarchy()
                        .flat_map(|c| c.properties())
                        .map(|p| XurUnrealProperty(p.ptr()))
                        .collect())
                },
            )
            .raw_method_sig(
                "method",
                RawSig::new()
                    .param("name", TypeDesc::STR)
                    .returns(TypeDesc::of::<Option<XurUnrealFunction>>()),
                |cx, args| {
                    if args.len() != 2 {
                        return Err(err("`method` takes (name: str)"));
                    }
                    let this = extract_uclass(&args[0])?;
                    let Value::Str(name) = &args[1] else {
                        return Err(err("`method` takes (name: str)"));
                    };
                    let sdk = get_sdk()?;
                    let ucls = unrealkit::UClass::new(this.0, &sdk.names);
                    match ucls.find_function(name) {
                        Some(func) => {
                            let v = into_value(cx, XurUnrealFunction(func.ptr()))?;
                            Ok(xur_option(cx, Some(v)))
                        }
                        None => Ok(xur_option(cx, None)),
                    }
                },
            )
            .method(
                "methods",
                |this: &XurUnrealClass| -> Result<Vec<XurUnrealFunction>, Error> {
                    let sdk = sdk_ref()?;
                    let ucls = unrealkit::UClass::new(this.0, &sdk.names);
                    Ok(ucls
                        .functions()
                        .map(|f| XurUnrealFunction(f.ptr()))
                        .collect())
                },
            )
            .method(
                "all_methods",
                |this: &XurUnrealClass| -> Result<Vec<XurUnrealFunction>, Error> {
                    let sdk = sdk_ref()?;
                    let ucls = unrealkit::UClass::new(this.0, &sdk.names);
                    Ok(ucls
                        .class_hierarchy()
                        .flat_map(|c| c.functions())
                        .map(|f| XurUnrealFunction(f.ptr()))
                        .collect())
                },
            );

        // --- UProperty type ---

        m.ty_named::<XurUnrealProperty>("UProperty")
            .named_function("name", &["prop"], |prop: &XurUnrealProperty| -> String {
                let sdk = get_sdk().expect("SDK not initialized");
                unrealkit::FProperty::new(prop.0, &sdk.names).name()
            })
            .named_function(
                "type_name",
                &["prop"],
                |prop: &XurUnrealProperty| -> String {
                    let sdk = get_sdk().expect("SDK not initialized");
                    unrealkit::FProperty::new(prop.0, &sdk.names).class_name()
                },
            )
            .named_function("offset", &["prop"], |prop: &XurUnrealProperty| -> i64 {
                let sdk = get_sdk().expect("SDK not initialized");
                unrealkit::FProperty::new(prop.0, &sdk.names).offset() as i64
            })
            .named_function(
                "element_size",
                &["prop"],
                |prop: &XurUnrealProperty| -> i64 {
                    let sdk = get_sdk().expect("SDK not initialized");
                    unrealkit::FProperty::new(prop.0, &sdk.names).element_size() as i64
                },
            )
            .named_function("ptr", &["prop"], |prop: &XurUnrealProperty| -> i64 {
                prop.0 as usize as i64
            })
            .raw_method_sig(
                "read",
                RawSig::new()
                    .param("obj", TypeDesc::of::<XurUnrealObject>())
                    .returns(property_value()),
                |cx, args| {
                    if args.len() != 2 {
                        return Err(err("`read` takes (obj: UObject)"));
                    }
                    let this = extract_uproperty(&args[0])?;
                    let obj = extract_uobject(&args[1])?;
                    let sdk = get_sdk()?;
                    let prop = unrealkit::FProperty::new(this.0, &sdk.names);
                    let pv = unsafe { prop.read(obj.0) };
                    property_value_to_xur(cx, pv)
                },
            )
            .raw_method_sig(
                "write",
                RawSig::new()
                    .param("obj", TypeDesc::of::<XurUnrealObject>())
                    .param("value", property_input()),
                |cx, args| {
                    if args.len() != 3 {
                        return Err(err("`write` takes (obj: UObject, value)"));
                    }
                    let this = extract_uproperty(&args[0])?;
                    let obj = extract_uobject(&args[1])?;
                    let sdk = get_sdk()?;
                    let prop = unrealkit::FProperty::new(this.0, &sdk.names);
                    let pv = xur_to_property_value(cx, &args[2])?;
                    unsafe { prop.write(obj.0 as *mut u8, &pv) };
                    Ok(Value::Unit)
                },
            );

        // --- UFunction type ---

        m.ty_named::<XurUnrealFunction>("UFunction")
            .named_function("name", &["f"], |f: &XurUnrealFunction| -> String {
                let sdk = get_sdk().expect("SDK not initialized");
                unrealkit::UFunction::new(f.0, &sdk.names).name()
            })
            .named_function("full_name", &["f"], |f: &XurUnrealFunction| -> String {
                let sdk = get_sdk().expect("SDK not initialized");
                unrealkit::UFunction::new(f.0, &sdk.names).full_name()
            })
            .named_function("num_params", &["f"], |f: &XurUnrealFunction| -> i64 {
                let sdk = get_sdk().expect("SDK not initialized");
                unrealkit::UFunction::new(f.0, &sdk.names).num_params() as i64
            })
            .named_function("params_size", &["f"], |f: &XurUnrealFunction| -> i64 {
                let sdk = get_sdk().expect("SDK not initialized");
                unrealkit::UFunction::new(f.0, &sdk.names).params_size() as i64
            })
            .named_function("flags", &["f"], |f: &XurUnrealFunction| -> i64 {
                let sdk = get_sdk().expect("SDK not initialized");
                unrealkit::UFunction::new(f.0, &sdk.names).function_flags() as i64
            })
            .named_function("native_ptr", &["f"], |f: &XurUnrealFunction| -> i64 {
                let sdk = get_sdk().expect("SDK not initialized");
                unrealkit::UFunction::new(f.0, &sdk.names).native_func_ptr() as usize as i64
            })
            .named_function("ptr", &["f"], |f: &XurUnrealFunction| -> i64 {
                f.0 as usize as i64
            })
            .method(
                "signature",
                |this: &XurUnrealFunction| -> Result<String, Error> {
                    let sdk = sdk_ref()?;
                    let func = unrealkit::UFunction::new(this.0, &sdk.names);
                    Ok(func.signature())
                },
            )
            .method(
                "params",
                |this: &XurUnrealFunction| -> Result<Vec<XurUnrealProperty>, Error> {
                    let sdk = sdk_ref()?;
                    let func = unrealkit::UFunction::new(this.0, &sdk.names);
                    Ok(func.params().map(|p| XurUnrealProperty(p.ptr())).collect())
                },
            )
            .named_method(
                "hook",
                &["detour_addr"],
                |this: &XurUnrealFunction, detour_addr: i64| -> Result<i64, Error> {
                    let detour = usize::try_from(detour_addr).map_err(|_| Error::OutOfRange)?;
                    let sdk = sdk_ref()?;
                    let func = unrealkit::UFunction::new(this.0, &sdk.names);
                    let native = NonNull::new(func.native_func_ptr() as *mut c_void)
                        .ok_or(Error::NoNativePointer)?;
                    let detour = NonNull::new(detour as *mut c_void).ok_or(Error::OutOfRange)?;
                    // SAFETY: `native` is the UFunction's native function, and
                    // the script vouches that the detour address is a
                    // function of the same signature.
                    let mut hook = unsafe { hooking::Hook::create(native, detour) }
                        .map_err(|e| Error::Hook(e.to_string()))?;
                    unsafe { hook.apply_hook() }.map_err(|e| Error::Hook(e.to_string()))?;
                    let original = hook.original_function().as_ptr() as usize;
                    hook.leak();
                    Ok(original as i64)
                },
            )
            .raw_method_sig(
                "invoke",
                RawSig::new()
                    .param("obj", TypeDesc::of::<XurUnrealObject>())
                    .rest("params", property_input())
                    .returns(TypeDesc::union([
                        TypeDesc::of::<bool>(),
                        TypeDesc::of::<i64>(),
                        TypeDesc::of::<f64>(),
                        TypeDesc::STR,
                        TypeDesc::BYTES,
                        TypeDesc::option(TypeDesc::of::<XurUnrealObject>()),
                        TypeDesc::UNIT,
                    ])),
                |cx, args| {
                    if args.len() < 2 {
                        return Err(err("`invoke` takes (obj: UObject, ...params)"));
                    }
                    let this = extract_ufunction(&args[0])?;
                    let obj = extract_uobject(&args[1])?;
                    let pe = PROCESS_EVENT.get().ok_or_else(|| {
                        err("ProcessEvent not set — call set_process_event() first")
                    })?;
                    let sdk = get_sdk()?;
                    let func = unrealkit::UFunction::new(this.0, &sdk.names);

                    let mut params_buf = func.alloc_params();

                    let input_params: Vec<_> = func.input_params().collect();
                    for (i, prop) in input_params.iter().enumerate() {
                        if let Some(arg_val) = args.get(i + 2) {
                            let pv = xur_to_property_value(cx, arg_val)?;
                            unsafe { prop.write(params_buf.as_mut_ptr(), &pv) };
                        }
                    }

                    unsafe { pe(obj.0, func.ptr(), params_buf.as_mut_ptr()) };

                    if let Some(ret_prop) = func.return_param() {
                        let pv = unsafe { ret_prop.read(params_buf.as_ptr()) };
                        property_value_to_xur(cx, pv)
                    } else {
                        Ok(Value::Unit)
                    }
                },
            );
    }); // end lazy_module
}

/// The values a property holds, as Xur sees them.
fn property_scalars() -> [TypeDesc; 5] {
    [
        TypeDesc::of::<bool>(),
        TypeDesc::of::<i64>(),
        TypeDesc::of::<f64>(),
        TypeDesc::STR,
        TypeDesc::BYTES,
    ]
}

/// What `property_value_to_xur` returns: `None` for a null object.
fn property_value() -> TypeDesc {
    TypeDesc::union(
        property_scalars()
            .into_iter()
            .chain([TypeDesc::option(TypeDesc::of::<XurUnrealObject>())]),
    )
}

/// What `xur_to_property_value` takes.
fn property_input() -> TypeDesc {
    TypeDesc::union(property_scalars().into_iter().chain([
        TypeDesc::of::<XurUnrealObject>(),
        TypeDesc::option(TypeDesc::of::<XurUnrealObject>()),
    ]))
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn extract_uobject(val: &Value) -> Result<XurUnrealObject, RuntimeError> {
    let Value::Native(n) = val else {
        return Err(err("expected a UObject"));
    };
    n.with(|o: &XurUnrealObject| o.clone())
        .ok_or_else(|| err("expected a UObject"))
}

fn extract_uclass(val: &Value) -> Result<XurUnrealClass, RuntimeError> {
    let Value::Native(n) = val else {
        return Err(err("expected a UClass"));
    };
    n.with(|c: &XurUnrealClass| c.clone())
        .ok_or_else(|| err("expected a UClass"))
}

fn extract_ufunction(val: &Value) -> Result<XurUnrealFunction, RuntimeError> {
    let Value::Native(n) = val else {
        return Err(err("expected a UFunction"));
    };
    n.with(|f: &XurUnrealFunction| f.clone())
        .ok_or_else(|| err("expected a UFunction"))
}

fn extract_uproperty(val: &Value) -> Result<XurUnrealProperty, RuntimeError> {
    let Value::Native(n) = val else {
        return Err(err("expected a UProperty"));
    };
    n.with(|p: &XurUnrealProperty| p.clone())
        .ok_or_else(|| err("expected a UProperty"))
}

fn property_value_to_xur(
    cx: &mut dyn Context,
    pv: unrealkit::PropertyValue,
) -> Result<Value, RuntimeError> {
    match pv {
        unrealkit::PropertyValue::Bool(v) => Ok(Value::Bool(v)),
        unrealkit::PropertyValue::Int(v) => Ok(Value::int(v)),
        unrealkit::PropertyValue::Float(v) => Ok(Value::float(v)),
        unrealkit::PropertyValue::Name(s) | unrealkit::PropertyValue::Str(s) => Ok(Value::str(&s)),
        // An object property may be null: Some(object) or None.
        unrealkit::PropertyValue::Object(ptr) => {
            let object = if ptr.is_null() {
                None
            } else {
                Some(into_value(cx, XurUnrealObject(ptr))?)
            };
            Ok(xur_option(cx, object))
        }
        unrealkit::PropertyValue::Bytes(b) => Ok(Value::bytes(b)),
    }
}

fn xur_to_property_value(
    cx: &dyn Context,
    val: &Value,
) -> Result<unrealkit::PropertyValue, RuntimeError> {
    match val {
        // An object property takes Some(object), or None for null.
        Value::Adt(adt) if adt.ctor == cx.lang().some && adt.fields.len() == 1 => {
            xur_to_property_value(cx, &adt.fields[0])
        }
        Value::Adt(adt) if adt.ctor == cx.lang().none => {
            Ok(unrealkit::PropertyValue::Object(std::ptr::null_mut()))
        }
        Value::Bool(v) => Ok(unrealkit::PropertyValue::Bool(*v)),
        Value::Int(v) => Ok(unrealkit::PropertyValue::Int(
            v.to_i64().ok_or_else(|| err("integer out of i64 range"))?,
        )),
        Value::Float(v) => Ok(unrealkit::PropertyValue::Float(v.as_f64())),
        Value::Str(s) => Ok(unrealkit::PropertyValue::Str(s.to_string())),
        Value::Bytes(b) => {
            let bytes = b.lock().map_err(|e| err(e.to_string()))?.clone();
            Ok(unrealkit::PropertyValue::Bytes(bytes))
        }
        Value::Native(_) => {
            let obj = extract_uobject(val)?;
            Ok(unrealkit::PropertyValue::Object(obj.0))
        }
        _ => Err(err("cannot convert value to property type")),
    }
}
