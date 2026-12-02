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
use hao::prelude::well_known::{
    AppDomainMethod, ArrayListMethod, ArrayMethod, AssemblyMethod, AssemblyNameMethod,
    ConsoleMethod, ConvertMethod, EnvironmentMethod, ExceptionMethod, GcMethod, IEnumerableMethod,
    IEnumeratorMethod, MarshalMethod, MathMethod, MemberInfoMethod, MethodBaseMethod, ObjectMethod,
    RuntimeHelpersMethod, RuntimeMethodHandleMethod, StringBuilderMethod, StringExtMethod,
    StringMethod, TypeExtMethod, TypeMethod,
};
use hao::prelude::*;
use xur_runtime::convert::{reflect_error, to_value};
use xur_runtime::registry::ModuleBuilder;
use xur_runtime::{OneOf, OptionalArg, Raise, Registry, RuntimeError, Value, XurStr, one_of};

use crate::error_text;

one_of! {
    /// A .NET type name argument, mirroring hao's `TypeName`: a `WellKnown`
    /// value (`dotnet::WellKnown::System(..)`), a bare system type
    /// (`dotnet::SystemType::Object`, shorthand for the `System` namespace), a
    /// full `Namespace.Name` string, or a `(namespace, name)` pair.
    pub enum TypeNameArg as "TypeName" {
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
                // Use the metadata name (arity suffix included, e.g. `HashSet`1`)
                // so this resolves a generic type's reference, not just `HashSet`.
                let (namespace, name) = wk.metadata_full_name();
                (Cow::Borrowed(namespace), Cow::Borrowed(name))
            }
            TypeNameArg::System(sys) => {
                let (namespace, name) = WellKnown::System(*sys).metadata_full_name();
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

impl TypeNameArg {
    /// The `(namespace, name)` parts as owned strings.
    fn parts(&self) -> (String, String) {
        let (ns, name) = self.type_name();
        (ns.into_owned(), name.into_owned())
    }

    /// The full `Namespace.Name` string.
    fn full_name(&self) -> String {
        let (ns, name) = self.type_name();
        if ns.is_empty() {
            name.into_owned()
        } else {
            format!("{ns}.{name}")
        }
    }
}

one_of! {
    /// An assembly-reference argument, mirroring hao's `AssemblyName`: a
    /// [`WellKnownModule`] (`dotnet::WellKnownModule::SystemConsole`, carrying the
    /// stable public-key token), a plain assembly name string, or either of those
    /// paired with a `(major, minor, build, revision)` version.
    pub enum AssemblyNameArg as "AssemblyName" {
        // Bare forms first so a lone enum / string doesn't match the tuple forms.
        Known(WellKnownModule),
        Name(XurStr),
        KnownVersioned((WellKnownModule, (u16, u16, u16, u16))),
        NameVersioned((String, (u16, u16, u16, u16))),
    }
}

fn version_of(parts: (u16, u16, u16, u16)) -> Version {
    Version {
        major: parts.0,
        minor: parts.1,
        build: parts.2,
        revision: parts.3,
    }
}

// `AssemblyNameArg` is itself a hao `AssemblyName`, so it flows straight into
// `add_assembly_ref` without matching the variant at the call site.
impl AssemblyName for AssemblyNameArg {
    fn assembly_ref(&self) -> AssemblyRef {
        match self {
            AssemblyNameArg::Known(wk) => wk.assembly_ref(),
            AssemblyNameArg::Name(s) => {
                let name: &str = &s.0;
                name.assembly_ref()
            }
            AssemblyNameArg::KnownVersioned((wk, v)) => (*wk, version_of(*v)).assembly_ref(),
            AssemblyNameArg::NameVersioned((s, v)) => {
                let name: &str = s;
                (name, version_of(*v)).assembly_ref()
            }
        }
    }
}

one_of! {
    /// Any reflected well-known value whose serialize string `dotnet::name`
    /// reads: a `WellKnownModule`, a `WellKnown` type, or a bare `SystemType`.
    pub enum WellKnownAny {
        Module(WellKnownModule),
        Type(WellKnown),
        System(SystemType),
    }
}

one_of! {
    /// A well-known BCL method: either a full `WellKnownMethod`
    /// (`WellKnownMethod::Console(ConsoleMethod::WriteLineStr)`) or a bare method
    /// sub-enum (`ConsoleMethod::WriteLineStr`), which already knows its type.
    pub enum WellKnownMethodArg as "AnyWellKnownMethod" {
        Full(WellKnownMethod),
        Console(ConsoleMethod),
        Object(ObjectMethod),
        Type(TypeMethod),
        String(StringMethod),
        StringBuilder(StringBuilderMethod),
        Math(MathMethod),
        Convert(ConvertMethod),
        Environment(EnvironmentMethod),
        Gc(GcMethod),
        Marshal(MarshalMethod),
        Array(ArrayMethod),
        Exception(ExceptionMethod),
        Assembly(AssemblyMethod),
        TypeExt(TypeExtMethod),
        MethodBase(MethodBaseMethod),
        RuntimeMethodHandle(RuntimeMethodHandleMethod),
        RuntimeHelpers(RuntimeHelpersMethod),
        AppDomain(AppDomainMethod),
        AssemblyName(AssemblyNameMethod),
        MemberInfo(MemberInfoMethod),
        StringExt(StringExtMethod),
        ArrayList(ArrayListMethod),
        IEnumerable(IEnumerableMethod),
        IEnumerator(IEnumeratorMethod),
    }
}

// Every method sub-enum is `Into<WellKnownMethod>` (hao generates the `From`s),
// so the union flows straight into `import_well_known_method`.
impl From<WellKnownMethodArg> for WellKnownMethod {
    fn from(v: WellKnownMethodArg) -> Self {
        match v {
            WellKnownMethodArg::Full(m) => m,
            WellKnownMethodArg::Console(m) => m.into(),
            WellKnownMethodArg::Object(m) => m.into(),
            WellKnownMethodArg::Type(m) => m.into(),
            WellKnownMethodArg::String(m) => m.into(),
            WellKnownMethodArg::StringBuilder(m) => m.into(),
            WellKnownMethodArg::Math(m) => m.into(),
            WellKnownMethodArg::Convert(m) => m.into(),
            WellKnownMethodArg::Environment(m) => m.into(),
            WellKnownMethodArg::Gc(m) => m.into(),
            WellKnownMethodArg::Marshal(m) => m.into(),
            WellKnownMethodArg::Array(m) => m.into(),
            WellKnownMethodArg::Exception(m) => m.into(),
            WellKnownMethodArg::Assembly(m) => m.into(),
            WellKnownMethodArg::TypeExt(m) => m.into(),
            WellKnownMethodArg::MethodBase(m) => m.into(),
            WellKnownMethodArg::RuntimeMethodHandle(m) => m.into(),
            WellKnownMethodArg::RuntimeHelpers(m) => m.into(),
            WellKnownMethodArg::AppDomain(m) => m.into(),
            WellKnownMethodArg::AssemblyName(m) => m.into(),
            WellKnownMethodArg::MemberInfo(m) => m.into(),
            WellKnownMethodArg::StringExt(m) => m.into(),
            WellKnownMethodArg::ArrayList(m) => m.into(),
            WellKnownMethodArg::IEnumerable(m) => m.into(),
            WellKnownMethodArg::IEnumerator(m) => m.into(),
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

    // Serialize-string accessors for the reflected well-known enums. Free
    // functions, because a reflected enum value is a record with no owned Rust
    // value to hang a method on.
    dotnet
        .named_function("name", &["v"], |v: OneOf<WellKnownAny>| -> String {
            match v.0 {
                WellKnownAny::Module(w) => {
                    let s: &'static str = (&w).into();
                    s.to_string()
                }
                WellKnownAny::Type(w) => w.type_name().to_string(),
                WellKnownAny::System(t) => {
                    let s: &'static str = (&t).into();
                    s.to_string()
                }
            }
        })
        .named_function("assembly_name", &["w"], |w: WellKnownModule| {
            w.assembly_name().to_string()
        })
        .named_function("module_of", &["w"], |w: WellKnown| w.module());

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
        .named_method(
            "full_name_is",
            &["name"],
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
        .named_function(
            "new",
            &["name", "kind"],
            |name: XurStr, kind: OptionalArg<XurStr>| -> Raise<DotnetModule> {
                let kind = match kind.0.as_deref() {
                    None | Some("dll") => ModuleKind::Dll,
                    Some("console") | Some("exe") => ModuleKind::Console,
                    Some("windows") => ModuleKind::Windows,
                    Some(other) => {
                        return Raise(Err(RuntimeError::new(format!(
                            "unknown module kind `{other}`; use \"dll\", \"console\" or \"windows\""
                        ))));
                    }
                };
                let module = hao::Module::new(&name, kind, TargetRuntime::NetCore(9));
                Raise(Ok(DotnetModule(Arc::new(Mutex::new(module)))))
            },
        )
        .named_function(
            "open",
            &["path"],
            |path: XurStr| -> Result<DotnetModule, String> {
                hao::Module::from_path(&*path)
                    .map(|module| DotnetModule(Arc::new(Mutex::new(module))))
                    .map_err(error_text)
            },
        )
        .named_function(
            "parse",
            &["bytes"],
            |bytes: Vec<u8>| -> Result<DotnetModule, String> {
                hao::Module::from_bytes(&bytes)
                    .map(|module| DotnetModule(Arc::new(Mutex::new(module))))
                    .map_err(error_text)
            },
        );

    // --- read-only module methods ---

    dotnet
        .ty::<DotnetModule>("Module")
        .method("name", |m: &DotnetModule| m.0.lock().unwrap().name())
        .named_method(
            "find_method",
            &["ty", "name"],
            |m: &DotnetModule, ty: OneOf<TypeNameArg>, name: String| -> Option<DotnetMethodEntry> {
                m.0.lock()
                    .unwrap()
                    .find_method(&ty.0.full_name(), &name)
                    .map(DotnetMethodEntry)
            },
        )
        .named_method(
            "find_field",
            &["ty", "name"],
            |m: &DotnetModule, ty: OneOf<TypeNameArg>, name: String| -> Option<DotnetField> {
                m.0.lock()
                    .unwrap()
                    .find_field(&ty.0.full_name(), &name)
                    .map(DotnetField)
            },
        )
        .named_method(
            "resolve_type",
            &["ty"],
            |m: &DotnetModule, ty: OneOf<TypeNameArg>| -> Option<DotnetTypeDef> {
                let (namespace, name) = ty.0.parts();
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
        .named_method(
            "find_type",
            &["ty"],
            |m: &DotnetModule, ty: OneOf<TypeNameArg>| -> Option<DotnetTypeDef> {
                let (namespace, name) = ty.0.parts();
                m.0.lock()
                    .unwrap()
                    .find_type(&namespace, &name)
                    .map(DotnetTypeDef)
            },
        )
        .named_method(
            "find_type_by_full_name",
            &["ty"],
            |m: &DotnetModule, ty: OneOf<TypeNameArg>| -> Option<DotnetTypeDef> {
                m.0.lock()
                    .unwrap()
                    .find_type_by_full_name(&ty.0.full_name())
                    .map(DotnetTypeDef)
            },
        )
        .method("global_type", |m: &DotnetModule| -> Option<DotnetTypeDef> {
            m.0.lock().unwrap().global_type().map(DotnetTypeDef)
        })
        .method("original_image", |m: &DotnetModule| {
            m.0.lock().unwrap().original_image().to_vec()
        })
        .method("to_csharp", |m: &DotnetModule| {
            m.0.lock().unwrap().to_csharp()
        })
        .method("write", |m: &DotnetModule| -> Result<Vec<u8>, String> {
            m.0.lock().unwrap().write().map_err(error_text)
        })
        .named_method(
            "write_to_path",
            &["path"],
            |m: &DotnetModule, path: XurStr| -> Result<(), String> {
                m.0.lock()
                    .unwrap()
                    .write_to_path(&*path)
                    .map_err(error_text)
            },
        )
        .named_method(
            "add_assembly_ref",
            &["assembly"],
            |m: &DotnetModule, assembly: OneOf<AssemblyNameArg>| {
                m.0.lock().unwrap().add_assembly_ref(assembly.0);
            },
        )
        .named_method(
            "import_method",
            &["assembly", "type_name", "method_name", "sig"],
            |m: &DotnetModule,
             assembly: OneOf<AssemblyNameArg>,
             type_name: OneOf<TypeNameArg>,
             method_name: String,
             sig: DotnetMethodSig|
             -> Result<DotnetToken, String> {
                let mut module = m.0.lock().unwrap();
                let ty = module
                    .import_type_from(assembly.0, type_name.0)
                    .map_err(error_text)?;
                module
                    .import_method_on(&ty, &method_name, sig.0)
                    .map_err(error_text)
                    .map(DotnetToken)
            },
        )
        .named_method(
            "corlib_type",
            &["ty"],
            |m: &DotnetModule, ty: OneOf<TypeNameArg>| -> Result<DotnetTypeRef, String> {
                m.0.lock()
                    .unwrap()
                    .corlib_type(ty.0)
                    .map_err(error_text)
                    .map(DotnetTypeRef)
            },
        )
        .named_method(
            "import_well_known_method",
            &["method"],
            |m: &DotnetModule, method: OneOf<WellKnownMethodArg>| -> Result<DotnetToken, String> {
                m.0.lock()
                    .unwrap()
                    .import_well_known_method(method.0)
                    .map_err(error_text)
                    .map(DotnetToken)
            },
        )
        .named_method(
            "import_corlib_method",
            &["ty", "name", "sig"],
            |m: &DotnetModule,
             ty: OneOf<TypeNameArg>,
             name: String,
             sig: DotnetMethodSig|
             -> Result<DotnetToken, String> {
                m.0.lock()
                    .unwrap()
                    .import_corlib_method(ty.0, &name, sig.0)
                    .map_err(error_text)
                    .map(DotnetToken)
            },
        )
        .named_method(
            "import_well_known_type",
            &["ty"],
            |m: &DotnetModule, ty: WellKnown| -> Result<DotnetTypeRef, String> {
                m.0.lock()
                    .unwrap()
                    .import_well_known_type(ty)
                    .map_err(error_text)
                    .map(DotnetTypeRef)
            },
        )
        .named_method(
            "add_type",
            &["typedef"],
            |m: &DotnetModule, typedef: DotnetTypeDef| {
                m.0.lock().unwrap().types.push(typedef.0);
            },
        )
        .named_method(
            "set_entry_point",
            &["method"],
            |m: &DotnetModule, method: DotnetMethodEntry| {
                m.0.lock().unwrap().entry_point = Some(method.0);
            },
        );

    // --- type/method construction ---

    dotnet.named_function(
        "static_class",
        &["module", "namespace", "name"],
        |module: DotnetModule, namespace: String, name: String| -> Raise<DotnetTypeDef> {
            let base = match module.0.lock().unwrap().corlib_type("System.Object") {
                Ok(base) => base,
                Err(e) => return Raise(Err(RuntimeError::new(error_text(e)))),
            };
            let td = TypeDef::new_static_class(&namespace, &name, base);
            Raise(Ok(DotnetTypeDef(Entry::new(td))))
        },
    );

    dotnet.named_function(
        "public_static_method",
        &["name", "sig", "body"],
        |name: String, sig: DotnetMethodSig, body: DotnetMethodBody| -> DotnetMethodEntry {
            let method = Method::public_static(&name, sig.0).with_body(body.0);
            DotnetMethodEntry(Entry::new(method))
        },
    );

    dotnet.named_function(
        "add_method",
        &["typedef", "method"],
        |typedef: DotnetTypeDef, method: DotnetMethodEntry| -> DotnetMethodEntry {
            let m_inner = method.0.get().clone();
            DotnetMethodEntry(TypeDef::add_method(&typedef.0, m_inner))
        },
    );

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
        .named_method(
            "full_name_is",
            &["name"],
            |t: &DotnetTypeDef, name: OneOf<TypeNameArg>| t.0.get().full_name_is(name.0),
        )
        .named_method(
            "extends_type",
            &["name"],
            |t: &DotnetTypeDef, name: OneOf<TypeNameArg>| t.0.get().extends_type(name.0),
        )
        .method("base_type", |t: &DotnetTypeDef| -> Option<DotnetTypeRef> {
            t.0.get().extends.as_ref().map(|e| DotnetTypeRef(e.clone()))
        })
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
        .named_method(
            "find_method",
            &["name"],
            |t: &DotnetTypeDef, name: String| -> Option<DotnetMethodEntry> {
                t.0.get().find_method(&name).map(DotnetMethodEntry)
            },
        )
        .named_method(
            "find_field",
            &["name"],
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
        .named_method(
            "param_name",
            &["index"],
            |m: &DotnetMethodEntry, index: usize| m.0.get().param_name(index),
        )
        .method("parameters", |m: &DotnetMethodEntry| -> Vec<DotnetParam> {
            m.0.get().params.iter().cloned().map(DotnetParam).collect()
        })
        .method(
            "custom_attributes",
            |m: &DotnetMethodEntry| -> Vec<CustomAttribute> { m.0.get().custom_attributes.clone() },
        )
        .method(
            "body",
            |m: &DotnetMethodEntry| -> Option<DotnetMethodBody> {
                m.0.get().body.as_ref().map(|b| DotnetMethodBody(b.clone()))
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
    dotnet.named_function("attribute_type_name", &["attr"], |attr: CustomAttribute| {
        attr.type_name()
    });
    dotnet.named_function(
        "attribute_is_type",
        &["attr", "name"],
        |attr: CustomAttribute, name: OneOf<TypeNameArg>| attr.is_type(name.0),
    );
}
