//! `std::re::dotnet`: .NET assembly reading and writing, with
//! [hao](https://docs.rs/hao).
//!
//! `dotnet::open(path)` loads a module and its dependencies;
//! `dotnet::parse(bytes)` parses raw bytes without resolving.
//! The returned `Module` gives access to every type, method, field,
//! property and event in the assembly.
//!
//! ```text
//! let module = std::re::dotnet::open("Game.dll")?;
//! for ty in module.all_types() {
//!     io::println("{}.{}", ty.namespace, ty.name);
//! }
//! ```

mod emitter;
#[cfg(feature = "re-dotnet-il2cpp")]
pub(super) mod il2cpp;
#[cfg(feature = "re-dotnet-runtime")]
mod runtime;
mod sig;

use std::borrow::Cow;
use std::sync::{Arc, Mutex};

use facet::{Facet, Peek};
// Most hao types come from its prelude; these are the few it doesn't re-export.
// `WellKnown`, `WellKnownMethod`, the flag sets and most hao types come from the
// prelude; `SystemType` (a `well_known` sub-enum) is the only extra we name.
use hao::dotnet::entries::well_known::SystemType;
use hao::prelude::*;
use xur_runtime::convert::{into_value, reflect_error, to_value};
use xur_runtime::registry::{ElemHint, ModuleBuilder, XurType};
use xur_runtime::{OneOf, Registry, RuntimeError, Value, XurStr, one_of};

use crate::{error_text, option, result};

one_of! {
    /// A .NET type name argument, mirroring hao's `TypeName`: a `WellKnown`
    /// value (`dotnet::WellKnown::System(..)`), a bare system type
    /// (`dotnet::SystemType::Object`, shorthand for the `System` namespace), a
    /// full `Namespace.Name` string, or a `(namespace, name)` pair.
    pub enum TypeNameArg {
        Known(WellKnown),
        System(SystemType),
        // A `(namespace, name)` pair. `String`, not `XurStr`: tuple marshalling
        // goes through facet, which `XurStr` does not implement.
        Parts((String, String)),
        Full(XurStr),
    }
}

// `TypeNameArg` is itself a hao `TypeName`, so every call site can pass it
// straight to `full_name_is` / `extends_type` without matching the variant.
impl TypeName for TypeNameArg {
    fn type_name(&self) -> (Cow<'_, str>, Cow<'_, str>) {
        match self {
            TypeNameArg::Known(wk) => {
                let (namespace, name) = wk.full_name();
                (Cow::Borrowed(namespace), Cow::Borrowed(name))
            }
            TypeNameArg::System(sys) => {
                let (namespace, name) = WellKnown::System(*sys).full_name();
                (Cow::Borrowed(namespace), Cow::Borrowed(name))
            }
            TypeNameArg::Full(s) => {
                let full: &str = &s.0;
                let (namespace, name) = full.rsplit_once('.').unwrap_or(("", full));
                (Cow::Borrowed(namespace), Cow::Borrowed(name))
            }
            TypeNameArg::Parts((namespace, name)) => {
                (Cow::Borrowed(namespace), Cow::Borrowed(name))
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Opaque wrapper types
// ---------------------------------------------------------------------------

#[derive(Facet, Clone)]
#[facet(opaque)]
struct DotnetModule(Arc<Mutex<hao::Module>>);

impl std::fmt::Display for DotnetModule {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Module({})", self.0.lock().unwrap().name())
    }
}

#[derive(Facet, Clone)]
#[facet(opaque)]
struct DotnetEmitter(Arc<Mutex<Option<hao::dotnet::il::Emitter>>>);

impl std::fmt::Display for DotnetEmitter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Emitter")
    }
}

#[derive(Facet, Clone)]
#[facet(opaque)]
struct DotnetToken(MemberToken);

impl std::fmt::Display for DotnetToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Token")
    }
}

#[derive(Facet, Clone)]
#[facet(opaque)]
struct DotnetTypeSig(TypeSig);

impl std::fmt::Display for DotnetTypeSig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}", self.0)
    }
}

#[derive(Facet, Clone)]
#[facet(opaque)]
struct DotnetMethodSig(MethodSig);

impl std::fmt::Display for DotnetMethodSig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "(")?;
        for (i, p) in self.0.params.iter().enumerate() {
            if i > 0 {
                write!(f, ", ")?;
            }
            write!(f, "{}", DotnetTypeSig(p.clone()))?;
        }
        write!(f, ") -> {}", DotnetTypeSig(self.0.ret.clone()))
    }
}

#[derive(Facet, Clone)]
#[facet(opaque)]
struct DotnetTypeDef(Entry<TypeDef>);

impl std::fmt::Display for DotnetTypeDef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "TypeDef({})", self.0.get().full_name())
    }
}

#[derive(Facet, Clone)]
#[facet(opaque)]
struct DotnetMethodEntry(Entry<Method>);

impl std::fmt::Display for DotnetMethodEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Method({})", self.0.get().name)
    }
}

#[derive(Facet, Clone)]
#[facet(opaque)]
struct DotnetMethodBody(hao::dotnet::il::MethodBody);

impl std::fmt::Display for DotnetMethodBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "MethodBody({} instructions)", self.0.instructions.len())
    }
}

#[derive(Facet, Clone)]
#[facet(opaque)]
struct DotnetTypeRef(hao::dotnet::entries::TypeDefOrRef);

impl std::fmt::Display for DotnetTypeRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "TypeRef({})", self.0.full_name())
    }
}

#[derive(Facet, Clone)]
#[facet(opaque)]
struct DotnetField(Entry<Field>);

impl std::fmt::Display for DotnetField {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Field({})", self.0.get().name)
    }
}

#[derive(Facet, Clone)]
#[facet(opaque)]
struct DotnetProperty(Entry<Property>);

impl std::fmt::Display for DotnetProperty {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Property({})", self.0.get().name)
    }
}

#[derive(Facet, Clone)]
#[facet(opaque)]
struct DotnetEvent(Entry<Event>);

impl std::fmt::Display for DotnetEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Event({})", self.0.get().name)
    }
}

#[derive(Facet, Clone)]
#[facet(opaque)]
struct DotnetParam(Entry<Param>);

impl std::fmt::Display for DotnetParam {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Param({})", self.0.get().name)
    }
}

// ---------------------------------------------------------------------------
// Registration
// ---------------------------------------------------------------------------

pub(super) fn register(registry: &Registry, re: &mut ModuleBuilder<'_>) {
    let mut dotnet = re.submodule("dotnet");
    register_in(registry, &mut dotnet);

    let skip = [hao::Module::SHAPE];
    super::walk::register(
        registry,
        &mut dotnet,
        hao::reflect::roots(),
        submodule_of,
        &skip,
    );

    #[cfg(feature = "re-dotnet-il2cpp")]
    il2cpp::register(registry, &mut dotnet);
    #[cfg(feature = "re-dotnet-runtime")]
    runtime::register(registry, &mut dotnet);
}

fn submodule_of(shape: &facet::Shape) -> Option<&'static str> {
    let path = shape.module_path?;
    if !path.starts_with("hao") {
        return None;
    }
    let mut segments = path.split("::");
    let _ = segments.next(); // "hao"
    match segments.next() {
        Some("dotnet") => match segments.next() {
            Some("il") => Some("il"),
            Some("signature") => Some("sig"),
            _ => Some(""),
        },
        _ => Some(""),
    }
}

// ---------------------------------------------------------------------------
// Core registration: module I/O + methods
// ---------------------------------------------------------------------------

fn register_in(registry: &Registry, dotnet: &mut ModuleBuilder<'_>) {
    register_flags(registry);
    register_entries(registry);

    dotnet.ty::<DotnetToken>("MemberToken");
    dotnet.ty::<DotnetTypeSig>("TypeSigDef");
    dotnet.ty::<DotnetMethodSig>("MethodSigDef");
    dotnet
        .ty::<DotnetTypeRef>("BaseTypeRef")
        .method("full_name", |t: &DotnetTypeRef| t.0.full_name())
        .method("name", |t: &DotnetTypeRef| t.0.name())
        .method("namespace", |t: &DotnetTypeRef| t.0.namespace())
        .method(
            "full_name_is",
            |t: &DotnetTypeRef, name: OneOf<TypeNameArg>| t.0.full_name_is(name.0),
        )
        .method("resolve", |t: &DotnetTypeRef| -> Option<DotnetTypeDef> {
            t.0.resolve().map(DotnetTypeDef)
        });

    register_type_def_methods(dotnet);
    register_method_entry_methods(dotnet);
    register_field_methods(dotnet);
    register_property_event_param(dotnet);
    register_custom_attributes(dotnet);

    // --- module creation / loading ---

    dotnet
        .raw_function_returns::<DotnetModule>("new", |cx, args| {
            let (name, kind) = match args {
                [Value::Str(name)] => (name.as_ref(), ModuleKind::Dll),
                [Value::Str(name), Value::Str(kind)] => {
                    let k = match kind.as_ref() {
                        "dll" => ModuleKind::Dll,
                        "console" | "exe" => ModuleKind::Console,
                        "windows" => ModuleKind::Windows,
                        other => {
                            return Err(RuntimeError::new(format!(
                                "unknown module kind `{other}`; use \"dll\", \"console\" or \"windows\""
                            )))
                        }
                    };
                    (name.as_ref(), k)
                }
                _ => return Err(RuntimeError::new("`new` takes a name and optional kind")),
            };
            let module = hao::Module::new(name, kind, TargetRuntime::NetCore(9));
            let v = into_value(cx, DotnetModule(Arc::new(Mutex::new(module))))?;
            Ok(v)
        })
        .raw_function_returns::<DotnetModule>("open", |cx, args| {
            let [Value::Str(path)] = args else {
                return Err(RuntimeError::new("`open` takes a path string"));
            };
            match hao::Module::from_path(path.as_ref()) {
                Ok(module) => {
                    let v = into_value(cx, DotnetModule(Arc::new(Mutex::new(module))))?;
                    Ok(result(cx, Ok(v)))
                }
                Err(e) => Ok(result(cx, Err(error_text(e)))),
            }
        })
        .raw_function_returns::<DotnetModule>("parse", |cx, args| {
            let [Value::Bytes(bytes)] = args else {
                return Err(RuntimeError::new("`parse` takes bytes"));
            };
            let bytes = bytes.lock().unwrap();
            match hao::Module::from_bytes(&bytes) {
                Ok(module) => {
                    let v = into_value(cx, DotnetModule(Arc::new(Mutex::new(module))))?;
                    Ok(result(cx, Ok(v)))
                }
                Err(e) => Ok(result(cx, Err(error_text(e)))),
            }
        });

    // --- read-only module methods ---

    dotnet
        .ty::<DotnetModule>("Module")
        .method("name", |m: &DotnetModule| m.0.lock().unwrap().name())
        .method(
            "find_method",
            |m: &DotnetModule, type_full_name: String, name: String| -> Option<DotnetMethodEntry> {
                m.0.lock()
                    .unwrap()
                    .find_method(&type_full_name, &name)
                    .map(DotnetMethodEntry)
            },
        )
        .method(
            "find_field",
            |m: &DotnetModule, type_full_name: String, name: String| -> Option<DotnetField> {
                m.0.lock()
                    .unwrap()
                    .find_field(&type_full_name, &name)
                    .map(DotnetField)
            },
        )
        .method(
            "resolve_type",
            |m: &DotnetModule, namespace: String, name: String| -> Option<DotnetTypeDef> {
                m.0.lock()
                    .unwrap()
                    .resolve_type(&namespace, &name)
                    .map(DotnetTypeDef)
            },
        )
        .method("runtime_version", |m: &DotnetModule| {
            m.0.lock().unwrap().runtime_version.clone()
        })
        .method("all_types", |m: &DotnetModule| -> Vec<DotnetTypeDef> {
            m.0.lock()
                .unwrap()
                .all_types()
                .into_iter()
                .map(DotnetTypeDef)
                .collect()
        })
        .method(
            "all_methods",
            |m: &DotnetModule| -> Vec<DotnetMethodEntry> {
                m.0.lock()
                    .unwrap()
                    .all_methods()
                    .into_iter()
                    .map(DotnetMethodEntry)
                    .collect()
            },
        )
        .method("all_fields", |m: &DotnetModule| -> Vec<DotnetField> {
            m.0.lock()
                .unwrap()
                .all_fields()
                .into_iter()
                .map(DotnetField)
                .collect()
        })
        .raw_function_returns_xur(
            "find_type",
            XurType::Named("Option", &[ElemHint::Name("TypeDefEntry")]),
            |cx, args| {
                let [this, Value::Str(namespace), Value::Str(name)] = args else {
                    return Err(RuntimeError::new(
                        "`find_type` takes (namespace: str, name: str)",
                    ));
                };
                with_module(this, |m| {
                    let val = m
                        .find_type(namespace, name)
                        .map(|e| into_value(cx, DotnetTypeDef(e)))
                        .transpose()?;
                    Ok(option(cx, val))
                })
            },
        )
        .raw_function_returns_xur(
            "find_type_by_full_name",
            XurType::Named("Option", &[ElemHint::Name("TypeDefEntry")]),
            |cx, args| {
                let [this, Value::Str(full_name)] = args else {
                    return Err(RuntimeError::new("`find_type_by_full_name` takes a string"));
                };
                with_module(this, |m| {
                    let val = m
                        .find_type_by_full_name(full_name)
                        .map(|e| into_value(cx, DotnetTypeDef(e)))
                        .transpose()?;
                    Ok(option(cx, val))
                })
            },
        )
        .raw_function_returns_xur(
            "global_type",
            XurType::Named("Option", &[ElemHint::Name("TypeDefEntry")]),
            |cx, args| {
                let [this] = args else {
                    return Err(RuntimeError::new("`global_type` takes no arguments"));
                };
                with_module(this, |m| {
                    let val = m
                        .global_type()
                        .map(|e| into_value(cx, DotnetTypeDef(e)))
                        .transpose()?;
                    Ok(option(cx, val))
                })
            },
        )
        .method("original_image", |m: &DotnetModule| {
            m.0.lock().unwrap().original_image().to_vec()
        })
        .method("to_csharp", |m: &DotnetModule| {
            m.0.lock().unwrap().to_csharp()
        })
        .method("write", |m: &DotnetModule| -> Result<Vec<u8>, String> {
            m.0.lock().unwrap().write().map_err(error_text)
        })
        .method(
            "write_to_path",
            |m: &DotnetModule, path: XurStr| -> Result<(), String> {
                m.0.lock()
                    .unwrap()
                    .write_to_path(&*path)
                    .map_err(error_text)
            },
        )
        .raw_function_returns_xur("add_assembly_ref", XurType::UNIT, |_cx, args| {
            let [this, Value::Str(name)] = args else {
                return Err(RuntimeError::new(
                    "`add_assembly_ref` takes an assembly name",
                ));
            };
            let Value::Native(obj) = this else {
                return Err(RuntimeError::new("expected a `Module`"));
            };
            obj.with(|m: &DotnetModule| {
                m.0.lock()
                    .unwrap()
                    .add_assembly_ref(name.as_ref(), Default::default(), &[]);
            })
            .ok_or_else(|| RuntimeError::new("expected a `Module`"))?;
            Ok(Value::Unit)
        })
        .raw_function_returns::<DotnetToken>("import_method", |cx, args| {
            let [
                this,
                Value::Str(assembly),
                Value::Str(type_name),
                Value::Str(method_name),
                Value::Native(sig),
            ] = args
            else {
                return Err(RuntimeError::new(
                    "`import_method` takes (assembly, type, method, method_sig)",
                ));
            };
            let Value::Native(obj) = this else {
                return Err(RuntimeError::new("expected a `Module`"));
            };
            let method_sig = sig
                .with(|s: &DotnetMethodSig| s.0.clone())
                .ok_or_else(|| RuntimeError::new("expected a MethodSig"))?;
            let res = obj
                .with(|m: &DotnetModule| {
                    let mut module = m.0.lock().unwrap();
                    let ty = module
                        .import_type_from(assembly.as_ref(), type_name.as_ref())
                        .map_err(error_text)?;
                    module
                        .import_method_on(&ty, method_name.as_ref(), method_sig)
                        .map_err(error_text)
                })
                .ok_or_else(|| RuntimeError::new("expected a `Module`"))?;
            match res {
                Ok(token) => {
                    let v = into_value(cx, DotnetToken(token))?;
                    Ok(result(cx, Ok(v)))
                }
                Err(e) => Ok(result(cx, Err(e))),
            }
        })
        .raw_function_returns::<DotnetTypeRef>("corlib_type", |cx, args| {
            let [this, Value::Str(full_name)] = args else {
                return Err(RuntimeError::new("`corlib_type` takes a full type name"));
            };
            let Value::Native(obj) = this else {
                return Err(RuntimeError::new("expected a `Module`"));
            };
            let res = obj
                .with(|m: &DotnetModule| {
                    m.0.lock()
                        .unwrap()
                        .corlib_type(full_name.as_ref())
                        .map_err(error_text)
                })
                .ok_or_else(|| RuntimeError::new("expected a `Module`"))?;
            match res {
                Ok(tyref) => {
                    let v = into_value(cx, DotnetTypeRef(tyref))?;
                    Ok(result(cx, Ok(v)))
                }
                Err(e) => Ok(result(cx, Err(e))),
            }
        })
        .raw_function_returns_xur("add_type", XurType::UNIT, |_cx, args| {
            let [this, Value::Native(typedef)] = args else {
                return Err(RuntimeError::new("`add_type` takes a TypeDef"));
            };
            let Value::Native(obj) = this else {
                return Err(RuntimeError::new("expected a `Module`"));
            };
            let entry = typedef
                .with(|t: &DotnetTypeDef| t.0.clone())
                .ok_or_else(|| RuntimeError::new("expected a TypeDef"))?;
            obj.with(|m: &DotnetModule| {
                m.0.lock().unwrap().types.push(entry);
            })
            .ok_or_else(|| RuntimeError::new("expected a `Module`"))?;
            Ok(Value::Unit)
        })
        .raw_function_returns_xur("set_entry_point", XurType::UNIT, |_cx, args| {
            let [this, Value::Native(method)] = args else {
                return Err(RuntimeError::new("`set_entry_point` takes a Method"));
            };
            let Value::Native(obj) = this else {
                return Err(RuntimeError::new("expected a `Module`"));
            };
            let entry = method
                .with(|m: &DotnetMethodEntry| m.0.clone())
                .ok_or_else(|| RuntimeError::new("expected a Method"))?;
            obj.with(|m: &DotnetModule| {
                m.0.lock().unwrap().entry_point = Some(entry);
            })
            .ok_or_else(|| RuntimeError::new("expected a `Module`"))?;
            Ok(Value::Unit)
        });

    // --- type/method construction ---

    dotnet.raw_function_returns::<DotnetTypeDef>("static_class", |cx, args| {
        let [
            Value::Native(module),
            Value::Str(namespace),
            Value::Str(name),
        ] = args
        else {
            return Err(RuntimeError::new(
                "`static_class` takes (module, namespace, name)",
            ));
        };
        let base = module
            .with(|m: &DotnetModule| {
                m.0.lock()
                    .unwrap()
                    .corlib_type("System.Object")
                    .map_err(error_text)
            })
            .ok_or_else(|| RuntimeError::new("expected a Module"))?
            .map_err(RuntimeError::new)?;
        let td = TypeDef::new_static_class(namespace.as_ref(), name.as_ref(), base);
        let entry = Entry::new(td);
        into_value(cx, DotnetTypeDef(entry))
    });

    dotnet.raw_function_returns::<DotnetMethodEntry>("public_static_method", |cx, args| {
        let [
            Value::Str(name),
            Value::Native(sig),
            Value::Native(body_val),
        ] = args
        else {
            return Err(RuntimeError::new(
                "`public_static_method` takes (name, method_sig, body)",
            ));
        };
        let method_sig = sig
            .with(|s: &DotnetMethodSig| s.0.clone())
            .ok_or_else(|| RuntimeError::new("expected a MethodSig"))?;
        let body = body_val
            .with(|b: &DotnetMethodBody| b.0.clone())
            .ok_or_else(|| RuntimeError::new("expected a MethodBody"))?;
        let method = Method::public_static(name.as_ref(), method_sig).with_body(body);
        into_value(cx, DotnetMethodEntry(Entry::new(method)))
    });

    dotnet.raw_function_returns::<DotnetMethodEntry>("add_method", |cx, args| {
        let [Value::Native(typedef), Value::Native(method)] = args else {
            return Err(RuntimeError::new("`add_method` takes (typedef, method)"));
        };
        let td_entry = typedef
            .with(|t: &DotnetTypeDef| t.0.clone())
            .ok_or_else(|| RuntimeError::new("expected a TypeDef"))?;
        let m_entry = method
            .with(|m: &DotnetMethodEntry| m.0.clone())
            .ok_or_else(|| RuntimeError::new("expected a Method"))?;
        let m_inner = m_entry.get().clone();
        let result_entry = TypeDef::add_method(&td_entry, m_inner);
        into_value(cx, DotnetMethodEntry(result_entry))
    });

    emitter::register(dotnet);
    sig::register(dotnet);

    // --- flags ---

    super::flags::register_flags!(dotnet, "type_attributes", TypeAttributes, u32);
    super::flags::register_flags!(dotnet, "method_flags", MethodFlags, u16);
    super::flags::register_flags!(dotnet, "field_flags", FieldFlags, u16);
    super::flags::register_flags!(dotnet, "param_flags", ParamFlags, u16);
    super::flags::register_flags!(dotnet, "event_flags", EventFlags, u16);
    super::flags::register_flags!(dotnet, "property_flags", PropertyFlags, u16);
    super::flags::register_flags!(dotnet, "assembly_flags", AssemblyFlags, u32);
    super::flags::register_flags!(dotnet, "generic_param_flags", GenericParamFlags, u16);
}

// ---------------------------------------------------------------------------
// Converters: flags, entries, weak entries
// ---------------------------------------------------------------------------

macro_rules! flags_converter {
    ($registry:expr, $($ty:ty),* $(,)?) => {
        $(
            $registry.converter(<$ty as Facet>::SHAPE, |_, peek: Peek<'_, 'static>| {
                let flags: &$ty = peek.get().map_err(reflect_error)?;
                Ok(Value::int(flags.bits() as i64))
            });
        )*
    }
}

macro_rules! entry_converter {
    ($registry:expr, $($ty:ty),* $(,)?) => {
        $(
            $registry.converter(<Entry<$ty> as Facet>::SHAPE, |cx, peek: Peek<'_, 'static>| {
                let entry: &Entry<$ty> = peek.get().map_err(reflect_error)?;
                let guard = entry.get();
                to_value(cx, &*guard)
            });
        )*
    }
}

macro_rules! weak_entry_converter {
    ($registry:expr, $($ty:ty),* $(,)?) => {
        $(
            $registry.converter(<WeakEntry<$ty> as Facet>::SHAPE, |_, _peek: Peek<'_, 'static>| {
                Ok(Value::Unit)
            });
        )*
    }
}

fn register_entries(registry: &Registry) {
    entry_converter!(
        registry,
        TypeDef,
        Method,
        Field,
        Property,
        Event,
        GenericParam,
        Param,
        Assembly,
        AssemblyRef,
        TypeRef,
        TypeSpec,
        MemberRef,
        MethodSpec,
        ModuleRef,
        ModuleDef,
        File,
        ExportedType,
        ManifestResource,
    );
    weak_entry_converter!(registry, TypeDef, Method, Field,);
}

fn register_flags(registry: &Registry) {
    flags_converter!(
        registry,
        TypeAttributes,
        FieldFlags,
        MethodFlags,
        MethodImplFlags,
        ParamFlags,
        EventFlags,
        PropertyFlags,
        PInvokeMapFlags,
        AssemblyFlags,
        FileFlags,
        ManifestResourceFlags,
        GenericParamFlags,
        SignatureFlags,
    );
}

fn register_type_def_methods(dotnet: &mut ModuleBuilder<'_>) {
    dotnet
        .ty::<DotnetTypeDef>("TypeDefEntry")
        .method("name", |t: &DotnetTypeDef| t.0.get().name.clone())
        .method("namespace", |t: &DotnetTypeDef| t.0.get().namespace.clone())
        .method("full_name", |t: &DotnetTypeDef| t.0.get().full_name())
        .method("is_interface", |t: &DotnetTypeDef| t.0.get().is_interface())
        .method("is_enum", |t: &DotnetTypeDef| t.0.get().is_enum())
        .method("is_value_type", |t: &DotnetTypeDef| {
            t.0.get().is_value_type()
        })
        .method("is_visible", |t: &DotnetTypeDef| t.0.get().is_visible())
        .method("kind", |t: &DotnetTypeDef| -> TypeKind { t.0.get().kind() })
        .method("is_delegate", |t: &DotnetTypeDef| t.0.get().is_delegate())
        .method("is_static", |t: &DotnetTypeDef| t.0.get().is_static())
        .method("is_nested", |t: &DotnetTypeDef| t.0.get().is_nested())
        .method("top_level_namespace", |t: &DotnetTypeDef| {
            t.0.get().top_level_namespace()
        })
        .method(
            "full_name_is",
            |t: &DotnetTypeDef, name: OneOf<TypeNameArg>| t.0.get().full_name_is(name.0),
        )
        .method(
            "extends_type",
            |t: &DotnetTypeDef, name: OneOf<TypeNameArg>| t.0.get().extends_type(name.0),
        )
        .raw_function_returns_xur(
            "base_type",
            XurType::Named("Option", &[ElemHint::Name("BaseTypeRef")]),
            |cx, args| {
                let [this] = args else {
                    return Err(RuntimeError::new("`base_type` takes no arguments"));
                };
                with_type_def(this, |td| {
                    let val = td
                        .extends
                        .as_ref()
                        .map(|e| into_value(cx, DotnetTypeRef(e.clone())))
                        .transpose()?;
                    Ok(option(cx, val))
                })
            },
        )
        .method("fields", |t: &DotnetTypeDef| -> Vec<DotnetField> {
            t.0.get().fields.iter().cloned().map(DotnetField).collect()
        })
        .method("methods", |t: &DotnetTypeDef| -> Vec<DotnetMethodEntry> {
            t.0.get()
                .methods
                .iter()
                .cloned()
                .map(DotnetMethodEntry)
                .collect()
        })
        .method("nested_types", |t: &DotnetTypeDef| -> Vec<DotnetTypeDef> {
            t.0.get()
                .nested_types
                .iter()
                .cloned()
                .map(DotnetTypeDef)
                .collect()
        })
        .method("with_nested", |t: &DotnetTypeDef| -> Vec<DotnetTypeDef> {
            TypeDef::with_nested(&t.0)
                .into_iter()
                .map(DotnetTypeDef)
                .collect()
        })
        .method(
            "find_method",
            |t: &DotnetTypeDef, name: String| -> Option<DotnetMethodEntry> {
                t.0.get().find_method(&name).map(DotnetMethodEntry)
            },
        )
        .method(
            "find_field",
            |t: &DotnetTypeDef, name: String| -> Option<DotnetField> {
                t.0.get().find_field(&name).map(DotnetField)
            },
        )
        .method(
            "enum_underlying_field",
            |t: &DotnetTypeDef| -> Option<DotnetField> {
                t.0.get().enum_underlying_field().map(DotnetField)
            },
        )
        .method("properties", |t: &DotnetTypeDef| -> Vec<DotnetProperty> {
            t.0.get()
                .properties
                .iter()
                .cloned()
                .map(DotnetProperty)
                .collect()
        })
        .method("events", |t: &DotnetTypeDef| -> Vec<DotnetEvent> {
            t.0.get().events.iter().cloned().map(DotnetEvent).collect()
        })
        .method(
            "custom_attributes",
            |t: &DotnetTypeDef| -> Vec<CustomAttribute> { t.0.get().custom_attributes.clone() },
        );
}

fn register_method_entry_methods(dotnet: &mut ModuleBuilder<'_>) {
    dotnet
        .ty::<DotnetMethodEntry>("MethodEntry")
        .method("name", |m: &DotnetMethodEntry| m.0.get().name.clone())
        .method("is_static", |m: &DotnetMethodEntry| {
            m.0.get().flags.contains(MethodFlags::Static)
        })
        .method("is_public", |m: &DotnetMethodEntry| {
            m.0.get().flags & MethodFlags::MemberAccessMask == MethodFlags::Public
        })
        .method("signature", |m: &DotnetMethodEntry| -> DotnetMethodSig {
            DotnetMethodSig(m.0.get().signature.clone())
        })
        .method("params", |m: &DotnetMethodEntry| -> Vec<String> {
            m.0.get()
                .params
                .iter()
                .map(|p| p.get().name.clone())
                .collect()
        })
        .method("return_type", |m: &DotnetMethodEntry| -> DotnetTypeSig {
            DotnetTypeSig(m.0.get().signature.ret.clone())
        })
        .method("is_virtual", |m: &DotnetMethodEntry| {
            m.0.get().flags.contains(MethodFlags::Virtual)
        })
        .method("is_abstract", |m: &DotnetMethodEntry| {
            m.0.get().flags.contains(MethodFlags::Abstract)
        })
        .method("flags", |m: &DotnetMethodEntry| {
            m.0.get().flags.bits() as i64
        })
        .method("is_ctor", |m: &DotnetMethodEntry| m.0.get().is_ctor())
        .method("is_cctor", |m: &DotnetMethodEntry| m.0.get().is_cctor())
        .method("param_name", |m: &DotnetMethodEntry, index: usize| {
            m.0.get().param_name(index)
        })
        .method("parameters", |m: &DotnetMethodEntry| -> Vec<DotnetParam> {
            m.0.get().params.iter().cloned().map(DotnetParam).collect()
        })
        .method(
            "custom_attributes",
            |m: &DotnetMethodEntry| -> Vec<CustomAttribute> { m.0.get().custom_attributes.clone() },
        )
        .raw_function_returns_xur(
            "body",
            XurType::Named("Option", &[ElemHint::Name("MethodBody")]),
            |cx, args| {
                let [this] = args else {
                    return Err(RuntimeError::new("`body` takes no arguments"));
                };
                with_method_entry(this, |m| {
                    let val = m
                        .body
                        .as_ref()
                        .map(|b| into_value(cx, DotnetMethodBody(b.clone())))
                        .transpose()?;
                    Ok(option(cx, val))
                })
            },
        );

    register_method_body(dotnet);
}

fn register_method_body(dotnet: &mut ModuleBuilder<'_>) {
    use hao::dotnet::il::{MemberToken as MT, Operand};

    dotnet
        .ty::<DotnetMethodBody>("MethodBody")
        .method("size", |b: &DotnetMethodBody| b.0.instructions.len() as i64)
        .method("instructions", |b: &DotnetMethodBody| -> Vec<String> {
            b.0.instructions
                .iter()
                .enumerate()
                .map(|(i, instr)| {
                    let op = &instr.operand;
                    let operand_str = match op {
                        Operand::None => String::new(),
                        Operand::Int32(v) => format!(" {v}"),
                        Operand::Int64(v) => format!(" {v}"),
                        Operand::Float32(v) => format!(" {v}"),
                        Operand::Float64(v) => format!(" {v}"),
                        Operand::Target(l) => format!(" IL_{:04x}", l.0),
                        Operand::Switch(targets) => {
                            let labels: Vec<String> =
                                targets.iter().map(|l| format!("IL_{:04x}", l.0)).collect();
                            format!(" ({})", labels.join(", "))
                        }
                        Operand::Local(idx) => format!(" V_{idx}"),
                        Operand::Arg(idx) => format!(" A_{idx}"),
                        Operand::String(s) => format!(" \"{s}\""),
                        Operand::Sig(_) => " <sig>".into(),
                        Operand::Token(token) => match token {
                            MT::Method(m) => {
                                let g = m.get();
                                let ty = g
                                    .declaring_type
                                    .upgrade()
                                    .map(|t| t.get().full_name())
                                    .unwrap_or_default();
                                format!(" {ty}::{}", g.name)
                            }
                            MT::Field(f) => {
                                let g = f.get();
                                let ty = g
                                    .declaring_type
                                    .upgrade()
                                    .map(|t| t.get().full_name())
                                    .unwrap_or_default();
                                format!(" {ty}::{}", g.name)
                            }
                            MT::MemberRef(mr) => {
                                let g = mr.get();
                                let class = match &g.parent {
                                    hao::dotnet::entries::MemberRefParent::TypeRef(tr) => {
                                        tr.get().full_name()
                                    }
                                    hao::dotnet::entries::MemberRefParent::TypeDef(td) => {
                                        td.get().full_name()
                                    }
                                    _ => String::new(),
                                };
                                format!(" {class}::{}", g.name)
                            }
                            MT::TypeDef(t) => format!(" {}", t.get().full_name()),
                            MT::TypeRef(t) => format!(" {}", t.get().full_name()),
                            MT::TypeSpec(_) => " <typespec>".into(),
                            MT::MethodSpec(_) => " <methodspec>".into(),
                        },
                    };
                    format!("IL_{i:04x}: {}{operand_str}", instr.opcode)
                })
                .collect()
        });
}

fn register_field_methods(dotnet: &mut ModuleBuilder<'_>) {
    dotnet
        .ty::<DotnetField>("FieldEntry")
        .method("name", |f: &DotnetField| f.0.get().name.clone())
        .method("is_static", |f: &DotnetField| f.0.get().is_static())
        .method("field_type", |f: &DotnetField| -> DotnetTypeSig {
            DotnetTypeSig(f.0.get().signature.ty.clone())
        })
        .method("signature", |f: &DotnetField| -> DotnetTypeSig {
            DotnetTypeSig(f.0.get().signature.ty.clone())
        })
        .method("constant", |f: &DotnetField| -> Option<ConstantValue> {
            f.0.get().constant.as_ref().and_then(|c| c.decode())
        })
        .method(
            "custom_attributes",
            |f: &DotnetField| -> Vec<CustomAttribute> { f.0.get().custom_attributes.clone() },
        );
}

fn register_property_event_param(dotnet: &mut ModuleBuilder<'_>) {
    dotnet
        .ty::<DotnetProperty>("PropertyEntry")
        .method("name", |p: &DotnetProperty| p.0.get().name.clone())
        .method("flags", |p: &DotnetProperty| p.0.get().flags.bits() as i64)
        .method(
            "getter",
            |p: &DotnetProperty| -> Option<DotnetMethodEntry> {
                p.0.get().getter.clone().map(DotnetMethodEntry)
            },
        )
        .method(
            "setter",
            |p: &DotnetProperty| -> Option<DotnetMethodEntry> {
                p.0.get().setter.clone().map(DotnetMethodEntry)
            },
        )
        .method("constant", |p: &DotnetProperty| -> Option<ConstantValue> {
            p.0.get().constant.as_ref().and_then(|c| c.decode())
        });

    dotnet
        .ty::<DotnetEvent>("EventEntry")
        .method("name", |e: &DotnetEvent| e.0.get().name.clone())
        .method("flags", |e: &DotnetEvent| e.0.get().flags.bits() as i64)
        .method("event_type", |e: &DotnetEvent| -> Option<DotnetTypeRef> {
            e.0.get().event_type.clone().map(DotnetTypeRef)
        })
        .method("add", |e: &DotnetEvent| -> Option<DotnetMethodEntry> {
            e.0.get().add.clone().map(DotnetMethodEntry)
        })
        .method("remove", |e: &DotnetEvent| -> Option<DotnetMethodEntry> {
            e.0.get().remove.clone().map(DotnetMethodEntry)
        })
        .method("fire", |e: &DotnetEvent| -> Option<DotnetMethodEntry> {
            e.0.get().fire.clone().map(DotnetMethodEntry)
        });

    dotnet
        .ty::<DotnetParam>("ParamEntry")
        .method("name", |p: &DotnetParam| p.0.get().name.clone())
        .method("sequence", |p: &DotnetParam| p.0.get().sequence as i64)
        .method("flags", |p: &DotnetParam| p.0.get().flags.bits() as i64)
        .method("constant", |p: &DotnetParam| -> Option<ConstantValue> {
            p.0.get().constant.as_ref().and_then(|c| c.decode())
        });
}

// `CustomAttribute` is already a reflected type (reached from a type's
// `custom_attributes`), so scripts hold it directly; its computed `type_name`
// and `is_type` are exposed as free functions over that reflected value.
fn register_custom_attributes(dotnet: &mut ModuleBuilder<'_>) {
    dotnet.function("attribute_type_name", |attr: CustomAttribute| {
        attr.type_name()
    });
    dotnet.function(
        "attribute_is_type",
        |attr: CustomAttribute, name: OneOf<TypeNameArg>| attr.is_type(name.0),
    );
}

fn with_type_def(
    val: &Value,
    f: impl FnOnce(&TypeDef) -> Result<Value, RuntimeError>,
) -> Result<Value, RuntimeError> {
    let Value::Native(obj) = val else {
        return Err(RuntimeError::new("expected a `TypeDefEntry`"));
    };
    obj.with(|t: &DotnetTypeDef| f(&t.0.get()))
        .ok_or_else(|| RuntimeError::new("expected a `TypeDefEntry`"))?
}

fn with_method_entry(
    val: &Value,
    f: impl FnOnce(&Method) -> Result<Value, RuntimeError>,
) -> Result<Value, RuntimeError> {
    let Value::Native(obj) = val else {
        return Err(RuntimeError::new("expected a `MethodEntry`"));
    };
    obj.with(|m: &DotnetMethodEntry| f(&m.0.get()))
        .ok_or_else(|| RuntimeError::new("expected a `MethodEntry`"))?
}

fn with_module(
    val: &Value,
    f: impl FnOnce(&hao::Module) -> Result<Value, RuntimeError>,
) -> Result<Value, RuntimeError> {
    let Value::Native(obj) = val else {
        return Err(RuntimeError::new("expected a `Module`"));
    };
    obj.with(|m: &DotnetModule| f(&m.0.lock().unwrap()))
        .ok_or_else(|| RuntimeError::new("expected a `Module`"))?
}
