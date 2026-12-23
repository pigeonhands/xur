//! More of a module's methods: its top-level types and module references,
//! adding static classes, delegates and types found by attribute, importing
//! types, methods and fields, loading method bodies, and its embedded
//! resources.
//!
//! ```text
//! for ty in module.types() { ... }                 // top level only
//! let logger = module.add_static_class("App", "Log")?;
//! let obsolete = module.types_with_attribute("System.ObsoleteAttribute");
//! let token = module.import_method_on(ty_ref, "Write", sig)?;
//! module.load_all_bodies()?;
//! module.add_embedded_resource("data.bin", bytes);
//! ```
//!
//! These add methods to `Module`, which `mod.rs` registers, through
//! `ty_existing`, so it runs after it.

use hao::dotnet::entries::ResourceData;
use hao::dotnet::signature::FieldSig;
use hao::prelude::*;
use xur_runtime::registry::ModuleBuilder;
use xur_runtime::{OneOf, OptionalArg, XurStr, lock};

use super::args::TypeNameArg;
use super::types::{
    DotnetMethodBody, DotnetMethodEntry, DotnetMethodSig, DotnetModule, DotnetModuleRef,
    DotnetResource, DotnetToken, DotnetTypeDef, DotnetTypeRef, DotnetTypeSig,
};
use crate::error_text;

pub(super) fn register(dotnet: &mut ModuleBuilder<'_>) {
    crate::re::flags::register_flags!(
        dotnet,
        "manifest_resource_flags",
        ManifestResourceFlags,
        u32
    );

    register_resource(dotnet);

    dotnet
        .ty_existing::<DotnetModule>()
        // The native libraries and sibling modules this module refers to.
        .method("module_refs", |m: &DotnetModule| -> Vec<DotnetModuleRef> {
            lock(&m.0)
                .module_refs
                .iter()
                .cloned()
                .map(DotnetModuleRef)
                .collect()
        })
        // Adds a `public static class` and returns it.
        .named_method(
            "add_static_class",
            &["namespace", "name"],
            |m: &DotnetModule, namespace: XurStr, name: XurStr| -> Result<DotnetTypeDef, String> {
                lock(&m.0)
                    .add_static_class(&namespace, &name)
                    .map(DotnetTypeDef)
                    .map_err(error_text)
            },
        )
        // Adds a `public sealed` delegate whose `Invoke` has signature
        // `invoke`, with its runtime-implemented `.ctor` and `Invoke`.
        .named_method(
            "add_delegate",
            &["namespace", "name", "invoke"],
            |m: &DotnetModule,
             namespace: XurStr,
             name: XurStr,
             invoke: DotnetMethodSig|
             -> Result<DotnetTypeDef, String> {
                lock(&m.0)
                    .add_delegate(&namespace, &name, invoke.0)
                    .map(DotnetTypeDef)
                    .map_err(error_text)
            },
        )
        // Every type (nested included) carrying a custom attribute of this
        // type, such as all `[Obsolete]` types.
        .named_method(
            "types_with_attribute",
            &["attribute"],
            |m: &DotnetModule, attribute: OneOf<TypeNameArg>| -> Vec<DotnetTypeDef> {
                lock(&m.0)
                    .types_with_attribute(attribute.0)
                    .into_iter()
                    .map(DotnetTypeDef)
                    .collect()
            },
        )
        // Every method carrying a custom attribute of this type.
        .named_method(
            "methods_with_attribute",
            &["attribute"],
            |m: &DotnetModule, attribute: OneOf<TypeNameArg>| -> Vec<DotnetMethodEntry> {
                lock(&m.0)
                    .methods_with_attribute(attribute.0)
                    .into_iter()
                    .map(DotnetMethodEntry)
                    .collect()
            },
        )
        // The type definitions this attribute names: its own type, and the
        // types its `typeof` and enum arguments name.
        .named_method(
            "types_named_by_attribute",
            &["attribute"],
            |m: &DotnetModule, attribute: CustomAttribute| -> Vec<DotnetTypeDef> {
                lock(&m.0)
                    .types_named_by_attribute(&attribute)
                    .into_iter()
                    .map(DotnetTypeDef)
                    .collect()
            },
        )
        // The type a serialized type name (`Ns.Type, Assembly`, with nesting
        // and generic arguments) names, looked up here and in loaded
        // dependencies; a generic instance resolves to its definition.
        .named_method(
            "resolve_serialized_type",
            &["type_name"],
            |m: &DotnetModule, type_name: XurStr| -> Option<DotnetTypeDef> {
                lock(&m.0)
                    .resolve_serialized_type(&type_name)
                    .map(DotnetTypeDef)
            },
        )
        // A reference to a type for use in signatures and instructions: this
        // module's definition, an existing reference, or a loaded dependency's
        // type.
        .named_method(
            "import_type",
            &["ty"],
            |m: &DotnetModule, ty: OneOf<TypeNameArg>| -> Result<DotnetTypeRef, String> {
                lock(&m.0)
                    .import_type(ty.0)
                    .map(DotnetTypeRef)
                    .map_err(error_text)
            },
        )
        // A reference to a type in an already-referenced assembly (see
        // `add_assembly_ref`).
        .named_method(
            "import_type_from",
            &["assembly", "ty"],
            |m: &DotnetModule,
             assembly: OneOf<super::args::AssemblyNameArg>,
             ty: OneOf<TypeNameArg>|
             -> Result<DotnetTypeRef, String> {
                lock(&m.0)
                    .import_type_from(assembly.0, ty.0)
                    .map(DotnetTypeRef)
                    .map_err(error_text)
            },
        )
        // A token for a method of a type already referenced (`import_type` /
        // `import_type_from` / a generic instance): the method itself when the
        // type is this module's, else a `MemberRef` on it.
        .named_method(
            "import_method_on",
            &["ty", "name", "sig"],
            |m: &DotnetModule,
             ty: DotnetTypeRef,
             name: XurStr,
             sig: DotnetMethodSig|
             -> Result<DotnetToken, String> {
                lock(&m.0)
                    .import_method_on(&ty.0, &name, sig.0)
                    .map(DotnetToken)
                    .map_err(error_text)
            },
        )
        // A token for a field of a named type, ready for `ldfld` / `ldsfld`.
        .named_method(
            "import_field",
            &["ty", "name", "field_type"],
            |m: &DotnetModule,
             ty: OneOf<TypeNameArg>,
             name: XurStr,
             field_type: DotnetTypeSig|
             -> Result<DotnetToken, String> {
                lock(&m.0)
                    .import_field(ty.0, &name, FieldSig { ty: field_type.0 })
                    .map(DotnetToken)
                    .map_err(error_text)
            },
        )
        // A token for a field of a type already referenced.
        .named_method(
            "import_field_on",
            &["ty", "name", "field_type"],
            |m: &DotnetModule,
             ty: DotnetTypeRef,
             name: XurStr,
             field_type: DotnetTypeSig|
             -> Result<DotnetToken, String> {
                lock(&m.0)
                    .import_field_on(&ty.0, &name, FieldSig { ty: field_type.0 })
                    .map(DotnetToken)
                    .map_err(error_text)
            },
        )
        // Reads every IL method body still unread (for a module loaded with
        // `skip_method_bodies`), and reports how many it read.
        .method(
            "load_all_bodies",
            |m: &DotnetModule| -> Result<i64, String> {
                lock(&m.0)
                    .load_all_bodies()
                    .map(|count| count as i64)
                    .map_err(error_text)
            },
        )
        // Reads `method`'s body if it is not read yet, storing it on the
        // method; `false` when it was already read or the method has none.
        .named_method(
            "load_body",
            &["method"],
            |m: &DotnetModule, method: DotnetMethodEntry| -> Result<bool, String> {
                lock(&m.0).load_body(&method.0).map_err(error_text)
            },
        )
        // The method body stored at an image RVA, decoded with the options the
        // module was loaded with; errors when the module was not read from an
        // image.
        .named_method(
            "read_body_at_rva",
            &["rva"],
            |m: &DotnetModule, rva: u32| -> Result<DotnetMethodBody, String> {
                lock(&m.0)
                    .read_body_at_rva(rva)
                    .map(DotnetMethodBody::new)
                    .map_err(error_text)
            },
        )
        // The module's manifest resources.
        .method("resources", |m: &DotnetModule| -> Vec<DotnetResource> {
            lock(&m.0)
                .resources
                .iter()
                .cloned()
                .map(DotnetResource)
                .collect()
        })
        // Adds a resource whose bytes are stored in this module's image, and
        // returns it. `public` (the default) exports it from the assembly.
        .named_method(
            "add_embedded_resource",
            &["name", "bytes", "public"],
            |m: &DotnetModule,
             name: XurStr,
             bytes: Vec<u8>,
             public: OptionalArg<bool>|
             -> DotnetResource {
                let flags = if public.0.unwrap_or(true) {
                    ManifestResourceFlags::Public
                } else {
                    ManifestResourceFlags::Private
                };
                DotnetResource(lock(&m.0).add_embedded_resource(name.to_string(), flags, bytes))
            },
        )
        // The manifest resource with this name, if any.
        .named_method(
            "find_resource",
            &["name"],
            |m: &DotnetModule, name: XurStr| -> Option<DotnetResource> {
                lock(&m.0).find_resource(&name).map(DotnetResource)
            },
        )
        // The bytes of the embedded resource with this name; `none` when there
        // is no such resource or it is stored in another file.
        .named_method(
            "embedded_resource",
            &["name"],
            |m: &DotnetModule, name: XurStr| -> Option<Vec<u8>> {
                lock(&m.0).embedded_resource(&name)
            },
        )
        // Removes the first resource with this name; `true` when there was
        // one.
        .named_method(
            "remove_resource",
            &["name"],
            |m: &DotnetModule, name: XurStr| -> bool {
                lock(&m.0).remove_resource(&name).is_some()
            },
        )
        // Removes this very resource, leaving any other of the same name;
        // `true` when it was in the module.
        .named_method(
            "remove_resource_entry",
            &["resource"],
            |m: &DotnetModule, resource: DotnetResource| -> bool {
                lock(&m.0).remove_resource_entry(&resource.0)
            },
        );
}

fn register_resource(dotnet: &mut ModuleBuilder<'_>) {
    dotnet
        .ty_named::<DotnetResource>("ResourceEntry")
        .method("name", |r: &DotnetResource| r.0.get().name.clone())
        .named_method("set_name", &["name"], |r: &DotnetResource, name: XurStr| {
            r.0.get_mut().name = name.to_string();
        })
        // Its attribute bits; `dotnet::manifest_resource_flags_names` names
        // them (`Public`, `Private`).
        .method("flags", |r: &DotnetResource| -> u32 {
            r.0.get().flags.bits()
        })
        .named_method("set_flags", &["flags"], |r: &DotnetResource, flags: u32| {
            r.0.get_mut().flags = ManifestResourceFlags::from_bits_retain(flags);
        })
        // Whether the resource is exported from the assembly.
        .method("is_public", |r: &DotnetResource| {
            r.0.get().flags.contains(ManifestResourceFlags::Public)
        })
        // The resource's bytes when they are embedded in this module's image;
        // `none` when they are stored in another file or assembly.
        .method("data", |r: &DotnetResource| -> Option<Vec<u8>> {
            match &r.0.get().data {
                ResourceData::Embedded(bytes) => Some(bytes.clone()),
                ResourceData::Linked { .. } => None,
            }
        })
        // Stores `data` in this module's image as the resource's bytes.
        .named_method(
            "set_data",
            &["data"],
            |r: &DotnetResource, data: Vec<u8>| {
                r.0.get_mut().data = ResourceData::Embedded(data);
            },
        );
}
