//! Renaming a module's definitions and setting what they are declared with:
//! flags, signatures, base types, accessors; and removing them again.
//!
//! ```text
//! ty.set_name("Gadget");  ty.set_namespace("App.Parts");
//! ty.set_flags(ty.flags() | dotnet::type_attributes(["Sealed"]));
//! ty.set_base_type(other.base_type());
//! method.set_signature(sig::method_static(sig::int64(), [sig::string()]));
//! method.add_param(1, "text");
//! ty.remove_method(method);  module.remove_type(ty);
//! ```
//!
//! These add methods to types `mod.rs` registers (`Module`, `TypeDefEntry`,
//! `MethodEntry`, `FieldEntry`, `PropertyEntry`, `EventEntry`, `ParamEntry`),
//! through `ty_existing`, so it runs after them.

use hao::dotnet::entries::{Param, TypeDef};
use hao::dotnet::signature::FieldSig;
use hao::prelude::*;
use xur_runtime::registry::ModuleBuilder;
use xur_runtime::{XurStr, lock};

use super::types::{
    DotnetEvent, DotnetField, DotnetMethodEntry, DotnetMethodSig, DotnetModule, DotnetParam,
    DotnetProperty, DotnetTypeDef, DotnetTypeRef, DotnetTypeSig,
};

pub(super) fn register(dotnet: &mut ModuleBuilder<'_>) {
    crate::re::flags::register_flags!(dotnet, "method_impl_flags", MethodImplFlags, u16);

    register_type_def(dotnet);
    register_method(dotnet);
    register_field(dotnet);
    register_property_event_param(dotnet);
    register_module(dotnet);
}

fn register_type_def(dotnet: &mut ModuleBuilder<'_>) {
    dotnet
        .ty_existing::<DotnetTypeDef>()
        .named_method("set_name", &["name"], |t: &DotnetTypeDef, name: XurStr| {
            t.0.get_mut().name = name.to_string();
        })
        .named_method(
            "set_namespace",
            &["namespace"],
            |t: &DotnetTypeDef, namespace: XurStr| {
                t.0.get_mut().namespace = namespace.to_string();
            },
        )
        // The type's attribute bits; `dotnet::type_attributes_names` names
        // them.
        .method("flags", |t: &DotnetTypeDef| -> u32 {
            t.0.get().flags.bits()
        })
        .named_method("set_flags", &["flags"], |t: &DotnetTypeDef, flags: u32| {
            t.0.get_mut().flags = TypeAttributes::from_bits_retain(flags);
        })
        // Sets the type this one extends; `none` leaves it without a base
        // type, as an interface or `System.Object` is.
        .named_method(
            "set_base_type",
            &["base_type"],
            |t: &DotnetTypeDef, base_type: Option<DotnetTypeRef>| {
                t.0.get_mut().extends = base_type.map(|base_type| base_type.0);
            },
        )
        // The type this one is nested in; `none` for a top-level type.
        .method(
            "declaring_type",
            |t: &DotnetTypeDef| -> Option<DotnetTypeDef> {
                t.0.get().declaring_type.upgrade().map(DotnetTypeDef)
            },
        )
        // The type nested directly in this one with this name.
        .named_method(
            "find_nested_type",
            &["name"],
            |t: &DotnetTypeDef, name: XurStr| -> Option<DotnetTypeDef> {
                t.0.get().find_nested_type(&name).map(DotnetTypeDef)
            },
        )
        // Removes a field of this type; `false` when it is not one. The
        // field no longer has a declaring type.
        .named_method(
            "remove_field",
            &["field"],
            |t: &DotnetTypeDef, field: DotnetField| -> bool {
                TypeDef::remove_field(&t.0, &field.0)
            },
        )
        // Removes a method of this type; `false` when it is not one. The
        // method no longer has a declaring type.
        .named_method(
            "remove_method",
            &["method"],
            |t: &DotnetTypeDef, method: DotnetMethodEntry| -> bool {
                TypeDef::remove_method(&t.0, &method.0)
            },
        )
        // Removes a type nested directly in this one; `false` when it is
        // not one.
        .named_method(
            "remove_nested_type",
            &["nested_type"],
            |t: &DotnetTypeDef, nested_type: DotnetTypeDef| -> bool {
                TypeDef::remove_nested_type(&t.0, &nested_type.0)
            },
        );
}

fn register_method(dotnet: &mut ModuleBuilder<'_>) {
    dotnet
        .ty_existing::<DotnetMethodEntry>()
        .named_method(
            "set_name",
            &["name"],
            |m: &DotnetMethodEntry, name: XurStr| {
                m.0.get_mut().name = name.to_string();
            },
        )
        // Sets every flag at once, the accessibility bits among them
        // (`dotnet::method_flags` makes the bits from names).
        .named_method(
            "set_flags",
            &["flags"],
            |m: &DotnetMethodEntry, flags: u16| {
                m.0.get_mut().flags = MethodFlags::from_bits_retain(flags);
            },
        )
        // How the method is implemented (IL, native, runtime-provided,
        // inlining); `dotnet::method_impl_flags_names` names the bits.
        .method("impl_flags", |m: &DotnetMethodEntry| -> u16 {
            m.0.get().impl_flags.bits()
        })
        .named_method(
            "set_impl_flags",
            &["flags"],
            |m: &DotnetMethodEntry, flags: u16| {
                m.0.get_mut().impl_flags = MethodImplFlags::from_bits_retain(flags);
            },
        )
        // Replaces the signature. The body and the parameter rows are left
        // as they are.
        .named_method(
            "set_signature",
            &["signature"],
            |m: &DotnetMethodEntry, signature: DotnetMethodSig| {
                m.0.get_mut().signature = signature.0;
            },
        )
        // Adds a parameter row: the name (and, once set, the flags) of the
        // parameter at `sequence`, counted from 1; 0 is the return value.
        .named_method(
            "add_param",
            &["sequence", "name"],
            |m: &DotnetMethodEntry, sequence: u16, name: XurStr| -> DotnetParam {
                let param = Entry::new(Param::new(sequence, &*name));
                m.0.get_mut().params.push(param.clone());
                DotnetParam(param)
            },
        )
        // The type the method is a member of; `none` for a method not added
        // to a type, or removed from it.
        .method(
            "declaring_type",
            |m: &DotnetMethodEntry| -> Option<DotnetTypeDef> {
                m.0.get().declaring_type.upgrade().map(DotnetTypeDef)
            },
        );
}

fn register_field(dotnet: &mut ModuleBuilder<'_>) {
    dotnet
        .ty_existing::<DotnetField>()
        .named_method("set_name", &["name"], |f: &DotnetField, name: XurStr| {
            f.0.get_mut().name = name.to_string();
        })
        // The field's attribute bits; `dotnet::field_flags_names` names them.
        .method("flags", |f: &DotnetField| -> u16 { f.0.get().flags.bits() })
        .named_method("set_flags", &["flags"], |f: &DotnetField, flags: u16| {
            f.0.get_mut().flags = FieldFlags::from_bits_retain(flags);
        })
        // Sets the field's type.
        .named_method(
            "set_signature",
            &["field_type"],
            |f: &DotnetField, field_type: DotnetTypeSig| {
                f.0.get_mut().signature = FieldSig { ty: field_type.0 };
            },
        )
        // The type the field is a member of; `none` once it is removed.
        .method(
            "declaring_type",
            |f: &DotnetField| -> Option<DotnetTypeDef> {
                f.0.get().declaring_type.upgrade().map(DotnetTypeDef)
            },
        );
}

fn register_property_event_param(dotnet: &mut ModuleBuilder<'_>) {
    dotnet
        .ty_existing::<DotnetProperty>()
        .named_method("set_name", &["name"], |p: &DotnetProperty, name: XurStr| {
            p.0.get_mut().name = name.to_string();
        })
        .named_method("set_flags", &["flags"], |p: &DotnetProperty, flags: u16| {
            p.0.get_mut().flags = PropertyFlags::from_bits_retain(flags);
        })
        // Sets the `get` accessor; `none` leaves the property without one.
        .named_method(
            "set_getter",
            &["getter"],
            |p: &DotnetProperty, getter: Option<DotnetMethodEntry>| {
                p.0.get_mut().getter = getter.map(|method| method.0);
            },
        )
        // Sets the `set` accessor; `none` leaves the property without one.
        .named_method(
            "set_setter",
            &["setter"],
            |p: &DotnetProperty, setter: Option<DotnetMethodEntry>| {
                p.0.get_mut().setter = setter.map(|method| method.0);
            },
        );

    dotnet
        .ty_existing::<DotnetEvent>()
        .named_method("set_name", &["name"], |e: &DotnetEvent, name: XurStr| {
            e.0.get_mut().name = name.to_string();
        })
        .named_method("set_flags", &["flags"], |e: &DotnetEvent, flags: u16| {
            e.0.get_mut().flags = EventFlags::from_bits_retain(flags);
        })
        // Sets the delegate type of the event's handlers.
        .named_method(
            "set_event_type",
            &["event_type"],
            |e: &DotnetEvent, event_type: Option<DotnetTypeRef>| {
                e.0.get_mut().event_type = event_type.map(|event_type| event_type.0);
            },
        )
        .named_method(
            "set_add",
            &["add"],
            |e: &DotnetEvent, add: Option<DotnetMethodEntry>| {
                e.0.get_mut().add = add.map(|method| method.0);
            },
        )
        .named_method(
            "set_remove",
            &["remove"],
            |e: &DotnetEvent, remove: Option<DotnetMethodEntry>| {
                e.0.get_mut().remove = remove.map(|method| method.0);
            },
        )
        .named_method(
            "set_fire",
            &["fire"],
            |e: &DotnetEvent, fire: Option<DotnetMethodEntry>| {
                e.0.get_mut().fire = fire.map(|method| method.0);
            },
        );

    dotnet
        .ty_existing::<DotnetParam>()
        .named_method("set_name", &["name"], |p: &DotnetParam, name: XurStr| {
            p.0.get_mut().name = name.to_string();
        })
        .named_method("set_flags", &["flags"], |p: &DotnetParam, flags: u16| {
            p.0.get_mut().flags = ParamFlags::from_bits_retain(flags);
        })
        // Sets which parameter the row describes, counted from 1; 0 is the
        // return value.
        .named_method(
            "set_sequence",
            &["sequence"],
            |p: &DotnetParam, sequence: u16| {
                p.0.get_mut().sequence = sequence;
            },
        );
}

fn register_module(dotnet: &mut ModuleBuilder<'_>) {
    dotnet
        .ty_existing::<DotnetModule>()
        // Whether the module is a library, a console program or a windowed
        // program.
        .method("kind", |m: &DotnetModule| -> ModuleKind {
            lock(&m.0).kind()
        })
        // The assembly's simple name: the assembly definition's name, or the
        // module's file name without its extension.
        .method("assembly_name", |m: &DotnetModule| -> String {
            lock(&m.0).assembly_name()
        })
        // Renames the assembly and the module file, which keeps its
        // extension.
        .named_method(
            "set_assembly_name",
            &["name"],
            |m: &DotnetModule, name: XurStr| {
                lock(&m.0).set_assembly_name(&name);
            },
        )
        // The method the program starts in; `none` for a library.
        .method(
            "entry_point",
            |m: &DotnetModule| -> Option<DotnetMethodEntry> {
                lock(&m.0).entry_point.clone().map(DotnetMethodEntry)
            },
        )
        // Sets the runtime version text of the metadata header
        // (`"v4.0.30319"`).
        .named_method(
            "set_runtime_version",
            &["version"],
            |m: &DotnetModule, version: XurStr| {
                lock(&m.0).runtime_version = version.to_string();
            },
        )
        // The top-level types, in metadata order; `all_types` also has the
        // types nested in them.
        .method("types", |m: &DotnetModule| -> Vec<DotnetTypeDef> {
            lock(&m.0)
                .types
                .iter()
                .cloned()
                .map(DotnetTypeDef)
                .collect()
        })
        // Removes a top-level type, with the types nested in it; `false`
        // when it is not one of this module's.
        .named_method(
            "remove_type",
            &["ty"],
            |m: &DotnetModule, ty: DotnetTypeDef| -> bool { lock(&m.0).remove_type(&ty.0) },
        );
}
