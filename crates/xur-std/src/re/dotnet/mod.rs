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
//!
//! Debug info uses standalone Portable PDBs. `dotnet::parse_with_pdb(pe, pdb)`
//! (or `module.attach_pdb(pdb)`) attaches a PDB's source mapping to the loaded
//! methods, after which `body.debug()` gives the `MethodDebug` for a body: its
//! source document, sequence points, and local scopes. On the write side the IL
//! emitter records a document and sequence points (`set_document`,
//! `sequence_point`, `hidden_sequence_point`), and `module.write_pdb(path)`
//! writes the PE plus a standalone `.pdb`. See `example/re/dotnet/pdb.xur`.

mod body;
#[cfg(feature = "re-dotnet-deob")]
mod deob;
mod emitter;
#[cfg(feature = "re-dotnet-il2cpp")]
pub(super) mod il2cpp;
#[cfg(feature = "re-dotnet-nuget")]
pub mod nuget;
#[cfg(feature = "re-dotnet-obf")]
mod obf;
mod resolve;
#[cfg(feature = "re-dotnet-runtime")]
mod runtime;
mod sig;
mod types;
#[cfg(feature = "re-dotnet-vm")]
mod vm;

pub use body::IlInstruction;
pub use types::{
    DotnetEvent, DotnetField, DotnetMethodBody, DotnetMethodEntry, DotnetModule, DotnetModuleRef,
    DotnetParam, DotnetProperty, DotnetTypeDef, DotnetWriteOutput,
};

use std::borrow::Cow;
use std::sync::{Arc, Mutex};

use facet::{Facet, Peek};
// Most hao types come from its prelude; these are the few it doesn't re-export.
// `WellKnown`, `WellKnownMethod`, the flag sets and most hao types come from the
// prelude; `SystemType` (a `well_known` sub-enum) is the only extra we name.
use hao::dotnet::entries::well_known::SystemType;
// The one-step import+emit extension trait for registry methods (brings
// `.emit_call` into scope for `WellKnownMethod`).
use hao::dotnet::il::EmitCall;
// Write-customization options (not re-exported from the prelude); used by the
// `write_pdb` PDB-emitting write path.
use hao::dotnet::WriterOptions;
// The well-known method sub-enums (`ConsoleMethod`, `StringMethod`, …). A glob so
// a newly-added group in hao's catalog needs no edit here to be nameable.
use hao::prelude::well_known::*;
use hao::prelude::*;
use xur_runtime::convert::{reflect_error, to_value};
use xur_runtime::registry::ModuleBuilder;
use xur_runtime::{OneOf, OptionalArg, Raise, Registry, RuntimeError, Value, XurStr, one_of};

use crate::error_text;
use types::*;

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
        Int32(Int32Method),
        Enum(EnumMethod),
        StringBuilder(StringBuilderMethod),
        AppendInterpolatedStringHandler(AppendInterpolatedStringHandlerMethod),
        DefaultInterpolatedStringHandler(DefaultInterpolatedStringHandlerMethod),
        Encoding(EncodingMethod),
        Stream(StreamMethod),
        MemoryStream(MemoryStreamMethod),
        BitConverter(BitConverterMethod),
        Buffer(BufferMethod),
        File(FileMethod),
        IEnumerableT(IEnumerableTMethod),
        IEnumeratorT(IEnumeratorTMethod),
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
        ListT(ListTMethod),
        FieldInfo(FieldInfoMethod),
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
            WellKnownMethodArg::Int32(m) => m.into(),
            WellKnownMethodArg::Enum(m) => m.into(),
            WellKnownMethodArg::StringBuilder(m) => m.into(),
            WellKnownMethodArg::AppendInterpolatedStringHandler(m) => m.into(),
            WellKnownMethodArg::DefaultInterpolatedStringHandler(m) => m.into(),
            WellKnownMethodArg::Encoding(m) => m.into(),
            WellKnownMethodArg::Stream(m) => m.into(),
            WellKnownMethodArg::MemoryStream(m) => m.into(),
            WellKnownMethodArg::BitConverter(m) => m.into(),
            WellKnownMethodArg::Buffer(m) => m.into(),
            WellKnownMethodArg::File(m) => m.into(),
            WellKnownMethodArg::IEnumerableT(m) => m.into(),
            WellKnownMethodArg::IEnumeratorT(m) => m.into(),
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
            WellKnownMethodArg::ListT(m) => m.into(),
            WellKnownMethodArg::FieldInfo(m) => m.into(),
        }
    }
}

// ---------------------------------------------------------------------------
// Registration
// ---------------------------------------------------------------------------

pub(super) fn register(registry: &Registry, re: &mut ModuleBuilder<'_>) {
    let mut dotnet = re.submodule("dotnet");
    register_in(registry, &mut dotnet);

    // `Module` is registered by hand as a native object. The load-option types
    // (`ModuleLoadOptions`/`MetadataLoadOptions`) are left to the walk so their
    // fields stay reflected from hao; their builder methods are attached below
    // (after the walk) via `ty_existing`.
    // Walk hao's own roots plus the Portable PDB debug model. `MethodDebug` is
    // not reachable from `Module` (the module is hand-registered, opaque), so it
    // is seeded as an extra root; the walk's transitive `children` pass then
    // registers everything it reaches — `Document`, `DocumentHash`, `SourceSpan`,
    // `SequencePoint`, `LocalScope`, `LocalVariable`, and the `DocumentLanguage`
    // / `HashAlgorithm` enums — all into the `il` submodule. (Appending roots
    // here needs no change to hao.)
    let mut roots: Vec<&'static facet::Shape> = hao::reflect::roots().to_vec();
    roots.push(<hao::dotnet::il::MethodDebug as facet::Facet>::SHAPE);
    let skip = [hao::Module::SHAPE];
    crate::reflect::walk::register(registry, &mut dotnet, &roots, submodule_of, &skip);

    // Builder methods on the walk-registered `ModuleLoadOptions`. The walk
    // exposes its fields (kept in sync with hao); here it gains the chainable
    // `with_*` wrappers. `ty_existing` finds the walk's native registration and
    // the method receiver is the live value per call, so each method is a
    // value→value transform (`ModuleLoadOptions` is `Copy`). hao's `with_*` helpers
    // also flatten the nested `MetadataLoadOptions` knobs, so the whole option set
    // is reachable here. `load_options()` (a free fn, below) yields the defaults.
    dotnet
        .ty_existing::<ModuleLoadOptions>()
        .named_method(
            "skip_method_bodies",
            &["skip"],
            |o: &ModuleLoadOptions, skip: bool| -> ModuleLoadOptions {
                o.with_skip_method_bodies(skip)
            },
        )
        .named_method(
            "strict_field_rva",
            &["strict"],
            |o: &ModuleLoadOptions, strict: bool| -> ModuleLoadOptions {
                o.with_strict_field_rva(strict)
            },
        )
        .named_method(
            "max_table_rows",
            &["max"],
            |o: &ModuleLoadOptions, max: Option<u32>| -> ModuleLoadOptions {
                o.with_max_table_rows(max)
            },
        )
        .named_method(
            "strict_missing_heaps",
            &["strict"],
            |o: &ModuleLoadOptions, strict: bool| -> ModuleLoadOptions {
                o.with_strict_missing_heaps(strict)
            },
        )
        .named_method(
            "recover_clr_header",
            &["recover"],
            |o: &ModuleLoadOptions, recover: bool| -> ModuleLoadOptions {
                o.with_recover_clr_header(recover)
            },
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
                WellKnownAny::System(t) => t.metadata_name().to_string(),
            }
        })
        .named_function("method_name", &["m"], body::well_known_method_name)
        .named_function("assembly_name", &["w"], |w: WellKnownModule| {
            w.assembly_name().to_string()
        })
        .named_function("module_of", &["w"], |w: WellKnown| w.module());

    #[cfg(feature = "re-dotnet-il2cpp")]
    il2cpp::register(registry, &mut dotnet);
    #[cfg(feature = "re-dotnet-runtime")]
    runtime::register(registry, &mut dotnet);
    #[cfg(feature = "re-dotnet-vm")]
    vm::register(registry, &mut dotnet);
    #[cfg(feature = "re-dotnet-obf")]
    obf::register(registry, &mut dotnet);
    #[cfg(feature = "re-dotnet-deob")]
    deob::register(registry, &mut dotnet);
    #[cfg(feature = "re-dotnet-nuget")]
    nuget::register(registry, &mut dotnet);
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

    dotnet
        .ty_named::<DotnetToken>("MemberToken")
        // The member's simple name (no namespace / declaring type).
        .method("name", |t: &DotnetToken| t.0.name())
        // The type that declares this member, if any (none for a type token).
        .method(
            "declaring_type",
            |t: &DotnetToken| -> Option<DotnetTypeRef> { t.0.declaring_type().map(DotnetTypeRef) },
        )
        // A method operand's declared parameter count, excluding `this`.
        .method("param_count", |t: &DotnetToken| -> Option<i64> {
            t.0.param_count().map(|n| n as i64)
        })
        // Whether the method operand is an instance method.
        .method("has_this", |t: &DotnetToken| t.0.has_this())
        // Whether the method operand returns a value (not `void`).
        .method("returns_value", |t: &DotnetToken| -> Option<bool> {
            t.0.returns_value()
        })
        // Whether the member is a constructor (`.ctor`).
        .method("is_ctor", |t: &DotnetToken| t.0.is_ctor());
    dotnet.ty_named::<DotnetTypeSig>("TypeSigDef");
    dotnet.ty_named::<DotnetMethodSig>("MethodSigDef");
    dotnet.ty_named::<DotnetModuleRef>("ModuleRefEntry");
    // The IL opcode enum, reflected from hao so `vm::machine().override_op`/
    // `disable` take `dotnet::OpCode::Add` rather than a string.
    dotnet.ty::<hao::dotnet::il::OpCode>();
    // The `load_dependencies` callback's return enum. Not `Clone`, so it is
    // registered by shape (`reflect_type`) and a script-constructed value stays
    // a record that converts back through `from_value`; its `Loaded(Module)`
    // field round-trips as the native `Module`.
    dotnet.reflect_type(
        resolve::AssemblyLoadResult::SHAPE.type_identifier,
        resolve::AssemblyLoadResult::SHAPE,
    );
    dotnet
        .ty_named::<DotnetTypeRef>("BaseTypeRef")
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
        )
        // Parse a PE and attach the debug info from its standalone Portable PDB
        // in one step, so each method body carries its `debug()` (source
        // document, sequence points, local scopes). Equivalent to `parse`
        // followed by `module.attach_pdb`.
        .named_function(
            "parse_with_pdb",
            &["pe", "pdb"],
            |pe: Vec<u8>, pdb: Vec<u8>| -> Result<DotnetModule, String> {
                hao::Module::from_bytes_with_pdb(&pe, &pdb, ModuleLoadOptions::default())
                    .map(|module| DotnetModule(Arc::new(Mutex::new(module))))
                    .map_err(error_text)
            },
        );

    // --- parse/load options ---
    //
    // hao's `ModuleLoadOptions` (Facet-reflected) is exposed directly, so the
    // option set stays in sync with hao. The walk registers it as a reflected
    // record; its builder methods are attached in `register` (after the walk).
    // `load_options()` yields the defaults; `open_with`/`parse_with` take the
    // options by value.

    dotnet.named_function("load_options", &[], || -> ModuleLoadOptions {
        ModuleLoadOptions::default()
    });

    dotnet
        .named_function(
            "open_with",
            &["path", "options"],
            |path: XurStr, options: ModuleLoadOptions| -> Result<DotnetModule, String> {
                hao::Module::from_path_no_resolve_with_options(&*path, options)
                    .map(|module| DotnetModule(Arc::new(Mutex::new(module))))
                    .map_err(error_text)
            },
        )
        .named_function(
            "parse_with",
            &["bytes", "options"],
            |bytes: Vec<u8>, options: ModuleLoadOptions| -> Result<DotnetModule, String> {
                hao::Module::from_bytes_with_options(&bytes, options)
                    .map(|module| DotnetModule(Arc::new(Mutex::new(module))))
                    .map_err(error_text)
            },
        );

    // The result of `module.write_pdb`: the PE bytes and the optional `.pdb`
    // bytes, each read back through an accessor.
    dotnet
        .ty_named::<DotnetWriteOutput>("WriteOutput")
        .method("pe", |o: &DotnetWriteOutput| -> Vec<u8> { o.0.pe.clone() })
        .method("pdb", |o: &DotnetWriteOutput| -> Option<Vec<u8>> {
            o.0.pdb.clone()
        });

    // --- read-only module methods ---

    dotnet
        .ty_named::<DotnetModule>("Module")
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
        .named_method(
            "load_dependencies",
            &["resolve"],
            resolve::load_dependencies,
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
                    .find_type((namespace.as_str(), name.as_str()))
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
        // Write the module and, alongside it, a standalone Portable PDB carrying
        // whatever debug info its method bodies hold (see the emitter's
        // `set_document` / `sequence_point`). `pdb_path` is the `.pdb` name
        // recorded in the PE's debug directory. The result's `pdb()` is `None`
        // when no method carried debug info.
        .named_method(
            "write_pdb",
            &["pdb_path"],
            |m: &DotnetModule, pdb_path: XurStr| -> Result<DotnetWriteOutput, String> {
                m.0.lock()
                    .unwrap()
                    .write_with_debug(WriterOptions::default().emit_pdb(&*pdb_path))
                    .map(DotnetWriteOutput)
                    .map_err(error_text)
            },
        )
        // Read debug info from a standalone Portable PDB and attach it to this
        // module's already-loaded methods, filling each body's `debug()`. The
        // PDB's MethodDebugInformation is matched to methods by RID; methods
        // with no debug info (or no loaded body) are left untouched.
        .named_method(
            "attach_pdb",
            &["pdb"],
            |m: &DotnetModule, pdb: Vec<u8>| -> Result<(), String> {
                m.0.lock().unwrap().attach_pdb(&pdb).map_err(error_text)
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
            // The *instantiated* form of a well-known method: `type_args`
            // instantiate the declaring type (parent becomes a TypeSpec, e.g.
            // `IEnumerable<int>`), `method_args` the method itself (wrapping the
            // result in a MethodSpec, e.g. `AppendFormatted<int>`). Either may be
            // empty. This is the token real generic IL calls through, vs. the open
            // form from `import_well_known_method`.
            "import_well_known_method_generic",
            &["method", "type_args", "method_args"],
            |m: &DotnetModule,
             method: OneOf<WellKnownMethodArg>,
             type_args: Vec<DotnetTypeSig>,
             method_args: Vec<DotnetTypeSig>|
             -> Result<DotnetToken, String> {
                let type_args: Vec<_> = type_args.into_iter().map(|t| t.0).collect();
                let method_args: Vec<_> = method_args.into_iter().map(|t| t.0).collect();
                m.0.lock()
                    .unwrap()
                    .import_well_known_method_generic(method.0, &type_args, &method_args)
                    .map_err(error_text)
                    .map(DotnetToken)
            },
        )
        .named_method(
            // `generic_type<type_args..>` as a TypeSpec, e.g. `IEnumerable<int>`.
            // `generic_type` is the open generic type (from `corlib_type` /
            // `import_well_known_type`); the result is the parent a call on a member
            // of the instantiated type uses.
            "import_generic_instance",
            &["generic_type", "type_args"],
            |m: &DotnetModule,
             generic_type: DotnetTypeRef,
             type_args: Vec<DotnetTypeSig>|
             -> DotnetTypeRef {
                let type_args: Vec<_> = type_args.into_iter().map(|t| t.0).collect();
                DotnetTypeRef(
                    m.0.lock()
                        .unwrap()
                        .import_generic_instance(generic_type.0, type_args),
                )
            },
        )
        .named_method(
            // `method<type_args..>` as a MethodSpec — the operand a generic-method
            // call uses. `method` must be a method token (from `import_method` /
            // `import_well_known_method` / `import_method_on`).
            "import_method_spec",
            &["method", "type_args"],
            |m: &DotnetModule,
             method: DotnetToken,
             type_args: Vec<DotnetTypeSig>|
             -> Result<DotnetToken, String> {
                let type_args: Vec<_> = type_args.into_iter().map(|t| t.0).collect();
                m.0.lock()
                    .unwrap()
                    .import_method_spec(method.0, type_args)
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
            // Reference a nested type by name inside an already-imported enclosing
            // type reference (from `corlib_type` / `import_well_known_type`).
            "import_nested_type",
            &["enclosing", "nested_name"],
            |m: &DotnetModule,
             enclosing: DotnetTypeRef,
             nested_name: String|
             -> Result<DotnetTypeRef, String> {
                m.0.lock()
                    .unwrap()
                    .import_nested_type(enclosing.0, &nested_name)
                    .map_err(error_text)
                    .map(DotnetTypeRef)
            },
        )
        .named_method(
            // The resolved `MethodSig` of a well-known method, with named/generic
            // signature types resolved against this module (what the generic import
            // form needs).
            "well_known_method_sig",
            &["method"],
            |m: &DotnetModule,
             method: OneOf<WellKnownMethodArg>|
             -> Result<DotnetMethodSig, String> {
                let mut module = m.0.lock().unwrap();
                WellKnownMethod::from(method.0)
                    .method_sig(&mut module)
                    .map_err(error_text)
                    .map(DotnetMethodSig)
            },
        )
        .named_method(
            // Import a well-known method and emit its call against `emitter` in one
            // step — `call`/`callvirt`/`newobj` is chosen automatically. Arguments
            // (and the receiver, for an instance call) must already be on the stack.
            "emit_well_known_call",
            &["emitter", "method"],
            |m: &DotnetModule,
             emitter: DotnetEmitter,
             method: OneOf<WellKnownMethodArg>|
             -> Result<(), String> {
                let mut module = m.0.lock().unwrap();
                let mut guard = emitter.0.lock().unwrap();
                let e = guard
                    .as_mut()
                    .ok_or_else(|| "emitter already finished".to_string())?;
                WellKnownMethod::from(method.0)
                    .emit_call(&mut module, e)
                    .map_err(error_text)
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
        )
        // Add (or reuse) a reference to a native library, e.g. "kernel32.dll",
        // for use as the scope of a P/Invoke import (see `pinvoke_method`).
        .named_method(
            "add_module_ref",
            &["name"],
            |m: &DotnetModule, name: String| -> DotnetModuleRef {
                DotnetModuleRef(m.0.lock().unwrap().add_module_ref(name))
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
        "pinvoke_method",
        &["name", "sig", "scope", "import_name"],
        |name: String,
         sig: DotnetMethodSig,
         scope: DotnetModuleRef,
         import_name: String|
         -> DotnetMethodEntry {
            // A `static extern` P/Invoke import: no body, resolved at runtime
            // against `scope` (a module ref from `module.add_module_ref`). A VM
            // run resolves it through an `options().pinvoke` hook instead.
            let method = Method::new_pinvoke(
                &name,
                sig.0,
                scope.0,
                &import_name,
                PInvokeMapFlags::empty(),
            );
            DotnetMethodEntry(Entry::new(method))
        },
    );

    dotnet.named_function(
        "class",
        &["module", "namespace", "name"],
        |module: DotnetModule, namespace: String, name: String| -> Raise<DotnetTypeDef> {
            let base = match module.0.lock().unwrap().corlib_type("System.Object") {
                Ok(base) => base,
                Err(e) => return Raise(Err(RuntimeError::new(error_text(e)))),
            };
            let td = TypeDef::new(TypeAttributes::Public, &namespace, &name, Some(base));
            Raise(Ok(DotnetTypeDef(Entry::new(td))))
        },
    );

    dotnet.named_function(
        "public_method",
        &["name", "sig", "body"],
        |name: String, sig: DotnetMethodSig, body: DotnetMethodBody| -> DotnetMethodEntry {
            // Instance (no `static` flag); pair with `sig::method_instance` so the
            // receiver is argument 0.
            let method = Method::new(MethodFlags::Public | MethodFlags::HideBySig, &name, sig.0)
                .with_body(body.0);
            DotnetMethodEntry(Entry::new(method))
        },
    );

    dotnet.named_function(
        "static_constructor",
        &["body"],
        |body: DotnetMethodBody| -> DotnetMethodEntry {
            // `static void .cctor()`: the type initializer, run before the
            // type's statics are first used.
            let method = Method::new(
                MethodFlags::Private
                    | MethodFlags::Static
                    | MethodFlags::HideBySig
                    | MethodFlags::SpecialName
                    | MethodFlags::RTSpecialName,
                ".cctor",
                MethodSig::new_static(TypeSig::VOID, Vec::new()),
            )
            .with_body(body.0);
            DotnetMethodEntry(Entry::new(method))
        },
    );

    dotnet.named_function(
        "constructor",
        &["params", "body"],
        |params: Vec<DotnetTypeSig>, body: DotnetMethodBody| -> DotnetMethodEntry {
            // `public instance void .ctor(<params>)`: only the parameter types are
            // given (return is always void, receiver implicit). Pair with
            // `sig::method_instance` and open the body with a base-constructor call.
            let params = params.into_iter().map(|t| t.0).collect();
            let method = Method::new_ctor(params).with_body(body.0);
            DotnetMethodEntry(Entry::new(method))
        },
    );

    dotnet.named_function(
        "well_known_call_kind",
        &["method"],
        |method: OneOf<WellKnownMethodArg>| -> String {
            body::call_kind_name(WellKnownMethod::from(method.0).default_call_kind()).to_string()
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
        .ty_named::<DotnetTypeDef>("TypeDefEntry")
        .method("token", |t: &DotnetTypeDef| body::token(0x02, t.0.rid()))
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
        .named_method(
            "add_method",
            &["method"],
            |t: &DotnetTypeDef, method: DotnetMethodEntry| -> DotnetMethodEntry {
                let m_inner = method.0.get().clone();
                DotnetMethodEntry(TypeDef::add_method(&t.0, m_inner))
            },
        )
        .named_method(
            "add_field",
            &["name", "ty"],
            |t: &DotnetTypeDef, name: String, ty: DotnetTypeSig| -> DotnetField {
                let field = Field::new(FieldFlags::Public, &name, FieldSig { ty: ty.0 });
                DotnetField(TypeDef::add_field(&t.0, field))
            },
        )
        .named_method(
            "add_static_field",
            &["name", "ty"],
            |t: &DotnetTypeDef, name: String, ty: DotnetTypeSig| -> DotnetField {
                let field = Field::new(
                    FieldFlags::Public | FieldFlags::Static,
                    &name,
                    FieldSig { ty: ty.0 },
                );
                DotnetField(TypeDef::add_field(&t.0, field))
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
        .ty_named::<DotnetMethodEntry>("MethodEntry")
        .method("name", |m: &DotnetMethodEntry| m.0.get().name.clone())
        .method("token", |m: &DotnetMethodEntry| {
            body::token(0x06, m.0.rid())
        })
        // Replaces the method's body (one edited from `body()`); hosts sharing the
        // method see the new one.
        .named_method(
            "set_body",
            &["body"],
            |m: &DotnetMethodEntry, b: DotnetMethodBody| {
                m.0.get_mut().body = Some(b.0);
            },
        )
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
        // The runtime-special meaning of the method name, if any: `".ctor"` or
        // `".cctor"`; `none` for an ordinary method.
        .method("special_name", |m: &DotnetMethodEntry| -> Option<String> {
            m.0.get().special_name().map(|n| n.as_str().to_string())
        })
        // The method as an instruction operand (`call` / `newobj` take it):
        // for calling a method of the module being built.
        .method("member_token", |m: &DotnetMethodEntry| {
            DotnetToken(MemberToken::Method(m.0.clone()))
        })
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
    body::register(dotnet);
}

fn register_field_methods(dotnet: &mut ModuleBuilder<'_>) {
    dotnet
        .ty_named::<DotnetField>("FieldEntry")
        .method("token", |f: &DotnetField| body::token(0x04, f.0.rid()))
        .method("name", |f: &DotnetField| f.0.get().name.clone())
        .method("is_static", |f: &DotnetField| f.0.get().is_static())
        // `"value__"` for an enum's underlying-value backing field, else `none`.
        .method("special_name", |f: &DotnetField| -> Option<String> {
            f.0.get().special_name().map(|n| n.as_str().to_string())
        })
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
        .ty_named::<DotnetProperty>("PropertyEntry")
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
        .ty_named::<DotnetEvent>("EventEntry")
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
        .ty_named::<DotnetParam>("ParamEntry")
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
