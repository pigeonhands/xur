//! The assemblies a module refers to.
//!
//! ```text
//! let helper = module.add_assembly_ref(("Helper", (1, 0, 0, 0)));
//! for reference in module.assembly_refs() { io::println("{}", reference.name()); }
//! module.find_assembly_ref("Helper")?.set_version(2, 0, 0, 0);
//! ```
//!
//! This adds methods to `Module`, which `mod.rs` registers, through
//! `ty_existing`, so it runs after it.

use hao::prelude::*;
use xur_runtime::registry::ModuleBuilder;
use xur_runtime::{XurStr, lock};

use super::types::{DotnetAssemblyRef, DotnetModule};

pub(super) fn register(dotnet: &mut ModuleBuilder<'_>) {
    dotnet
        .ty_named::<DotnetAssemblyRef>("AssemblyRefEntry")
        .method("name", |reference: &DotnetAssemblyRef| {
            reference.0.get().name.clone()
        })
        .named_method(
            "set_name",
            &["name"],
            |reference: &DotnetAssemblyRef, name: XurStr| {
                reference.0.get_mut().name = name.to_string();
            },
        )
        .method("version", |reference: &DotnetAssemblyRef| -> Version {
            reference.0.get().version
        })
        .named_method(
            "set_version",
            &["major", "minor", "build", "revision"],
            |reference: &DotnetAssemblyRef, major: u16, minor: u16, build: u16, revision: u16| {
                reference.0.get_mut().version = Version {
                    major,
                    minor,
                    build,
                    revision,
                };
            },
        )
        // The reference's attribute bits; `dotnet::assembly_flags_names`
        // names them.
        .method("flags", |reference: &DotnetAssemblyRef| -> u32 {
            reference.0.get().flags.bits()
        })
        .named_method(
            "set_flags",
            &["flags"],
            |reference: &DotnetAssemblyRef, flags: u32| {
                reference.0.get_mut().flags = AssemblyFlags::from_bits_retain(flags);
            },
        )
        // The referenced assembly's public key, or (usually) its 8 byte
        // token; empty for an unsigned assembly.
        .method(
            "public_key_or_token",
            |reference: &DotnetAssemblyRef| -> Vec<u8> {
                reference.0.get().public_key_or_token.clone()
            },
        )
        .named_method(
            "set_public_key_or_token",
            &["public_key_or_token"],
            |reference: &DotnetAssemblyRef, public_key_or_token: Vec<u8>| {
                reference.0.get_mut().public_key_or_token = public_key_or_token;
            },
        )
        // The culture of a satellite assembly (`"en-US"`); empty for a
        // neutral one.
        .method("culture", |reference: &DotnetAssemblyRef| {
            reference.0.get().culture.clone()
        })
        .named_method(
            "set_culture",
            &["culture"],
            |reference: &DotnetAssemblyRef, culture: XurStr| {
                reference.0.get_mut().culture = culture.to_string();
            },
        )
        // Whether this names the core library, where `System.Object` lives.
        .method("is_corlib", |reference: &DotnetAssemblyRef| {
            reference.0.get().is_corlib()
        })
        // Whether this names an assembly of the base class library.
        .method("is_base_class_library", |reference: &DotnetAssemblyRef| {
            reference.0.get().is_base_class_library()
        });

    dotnet
        .ty_existing::<DotnetModule>()
        .method(
            "assembly_refs",
            |module: &DotnetModule| -> Vec<DotnetAssemblyRef> {
                lock(&module.0)
                    .assembly_refs
                    .iter()
                    .cloned()
                    .map(DotnetAssemblyRef)
                    .collect()
            },
        )
        .named_method(
            "find_assembly_ref",
            &["name"],
            |module: &DotnetModule, name: XurStr| -> Option<DotnetAssemblyRef> {
                lock(&module.0)
                    .find_assembly_ref(&name)
                    .map(DotnetAssemblyRef)
            },
        )
        // The reference to the core library, if the module has one.
        .method(
            "corlib",
            |module: &DotnetModule| -> Option<DotnetAssemblyRef> {
                lock(&module.0).corlib().map(DotnetAssemblyRef)
            },
        );
}
