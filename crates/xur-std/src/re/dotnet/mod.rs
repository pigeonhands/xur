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
//!
//! The numbers a decompiler shows lead back to members: `module.lookup_token`
//! turns a raw token into a `MemberToken`, `resolve_method`/`resolve_field`
//! follow one to its definition, and `body.instruction_at_offset` turns an
//! `IL_xxxx` into an index. See `example/re/dotnet/tokens.xur`.
//!
//! `body.cfg()` gives a body's control-flow graph: basic blocks with their
//! terminators and edges, and the exception regions over them. See
//! `example/re/dotnet/cfg.xur`.

mod args;
mod assembly_refs;
mod body;
mod build;
mod cfg;
mod constants;
mod convert;
#[cfg(feature = "re-dotnet-deob")]
mod deob;
mod emitter;
mod entry_edit;
mod entry_parts;
mod exceptions;
mod foreign_import;
#[cfg(feature = "re-dotnet-il2cpp")]
pub(super) mod il2cpp;
mod members;
mod module;
mod module_more;
#[cfg(feature = "re-dotnet-nuget")]
pub mod nuget;
#[cfg(feature = "re-dotnet-obf")]
mod obf;
mod resolve;
#[cfg(feature = "re-dotnet-runtime")]
mod runtime;
mod sig;
mod tokens;
mod type_edit;
mod types;
#[cfg(feature = "re-dotnet-vm")]
mod vm;
mod write_options;

pub use body::IlInstruction;
pub use types::{
    DotnetAssemblyRef, DotnetEvent, DotnetField, DotnetGenericParam, DotnetMethodBody,
    DotnetMethodEntry, DotnetModule, DotnetModuleRef, DotnetParam, DotnetProperty, DotnetTypeDef,
    DotnetWriteOutput,
};

use facet::Facet;
// Most hao types come from its prelude (`WellKnown`, `WellKnownMethod`, the flag
// sets, …).
use bitflags::Flags;
use hao::prelude::*;
use xur_runtime::registry::ModuleBuilder;
use xur_runtime::{OneOf, Registry};

pub(crate) use args::AnyWellKnownMethod;
pub use args::{AssemblyNameArg, TypeArg, TypeNameArg, WellKnownAny};
use types::*;

// ---------------------------------------------------------------------------
// Registration
// ---------------------------------------------------------------------------

pub(super) fn register(registry: &Registry, re: &mut ModuleBuilder<'_>) {
    let mut dotnet = re.submodule("dotnet");
    register_in(registry, &mut dotnet);
    tokens::register(&mut dotnet);
    cfg::register(&mut dotnet);

    // `Module` is registered by hand as a native object. The load-option types
    // (`ModuleLoadOptions`/`MetadataLoadOptions`) are left to the walk so their
    // fields stay reflected from hao; their builder methods are attached below
    // (after the walk) via `ty_existing`.
    // Walk hao's roots. Besides `Module`'s graph they seed what it can't reach:
    // the Portable PDB debug model (`MethodDebug`, whose walk registers
    // `Document`, `SequencePoint`, `LocalScope`, … into the `il` submodule) and
    // the catalog vocabularies (`WellKnownMethod`/`Field`/`Namespace`, …) that
    // `vm` intrinsics hooks match on.
    let roots = hao::reflect::roots();
    let skip = [hao::Module::SHAPE];
    crate::reflect::walk::register(registry, &mut dotnet, roots, submodule_of, &skip);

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
        )
        .named_method(
            "strict_stream_bounds",
            &["strict"],
            |o: &ModuleLoadOptions, strict: bool| -> ModuleLoadOptions {
                o.with_strict_stream_bounds(strict)
            },
        )
        .named_method(
            "strict_resources",
            &["strict"],
            |o: &ModuleLoadOptions, strict: bool| -> ModuleLoadOptions {
                o.with_strict_resources(strict)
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
                WellKnownAny::Type(w) => w.0.type_name().to_string(),
            }
        })
        .named_function("method_name", &["m"], body::well_known_method_name)
        .named_function("assembly_name", &["w"], |w: WellKnownModule| {
            w.assembly_name().to_string()
        })
        .named_function("module_of", &["w"], |w: WellKnown| w.module());

    constants::register(&mut dotnet);
    exceptions::register(&mut dotnet);
    body::register_written_offsets(&mut dotnet);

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
    convert::register_flags(registry);
    convert::register_entries(registry);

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
    dotnet.reflect_type::<resolve::AssemblyLoadResult>(
        resolve::AssemblyLoadResult::SHAPE.type_identifier,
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

    members::register_type_def_methods(dotnet);
    members::register_method_entry_methods(dotnet);
    members::register_special_names(dotnet);
    members::register_field_methods(dotnet);
    members::register_property_event_param(dotnet);
    members::register_custom_attributes(dotnet);

    module::register(dotnet);
    module_more::register(dotnet);
    write_options::register(dotnet);
    foreign_import::register(dotnet);
    assembly_refs::register(dotnet);
    type_edit::register(dotnet);
    entry_edit::register(dotnet);
    entry_parts::register(dotnet);
    sig::register_signature_methods(dotnet);

    build::register(dotnet);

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
    // What a reflection lookup (`Type.GetMethod`, `GetFields`, ...) takes to
    // say which members it wants: the integer an `ldc.i4` loads for it.
    super::flags::register_flags!(
        dotnet,
        "binding_flags",
        hao::dotnet::entries::well_known::BindingFlags,
        i32
    );
    // The same flags as values, to combine with `|`.
    dotnet.repr_enum(
        "BindingFlags",
        &super::flags::flag_variants!(hao::dotnet::entries::well_known::BindingFlags, i32),
    );
}
