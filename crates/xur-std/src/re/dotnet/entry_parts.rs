//! The parts of a module's definitions beyond their names and flags: nested
//! types, implemented interfaces, explicit layout, generic parameters,
//! P/Invoke maps, field data, and the custom attributes of properties,
//! events and parameters.
//!
//! ```text
//! outer.add_nested_type(inner);
//! ty.add_interface(module.corlib_type("System.IDisposable")?);
//! ty.set_class_layout(1, 16);
//! field.set_offset(Some(8));  field.set_initial_value(Some(data));
//! method.set_impl_map(module.add_module_ref("kernel32"), "Sleep");
//! let t = ty.add_generic_param("T");  t.add_constraint(base);
//! ```
//!
//! These add methods to types `mod.rs` registers (`TypeDefEntry`,
//! `MethodEntry`, `FieldEntry`, `PropertyEntry`, `EventEntry`, `ParamEntry`,
//! `ModuleRefEntry`), through `ty_existing`, so it runs after them.

use facet::Facet;
use hao::dotnet::entries::{
    ClassLayout, GenericParam, GenericParamConstraint, HasCustomAttributes, ImplMap, InterfaceImpl,
    TypeDefOrRef,
};
use hao::prelude::*;
use xur_runtime::registry::ModuleBuilder;
use xur_runtime::{OneOf, OptionalArg, XurStr};

use super::args::{TypeArg, TypeNameArg};
use super::type_edit::BaseType;
use super::types::{
    DotnetEvent, DotnetField, DotnetGenericParam, DotnetMethodEntry, DotnetModuleRef, DotnetParam,
    DotnetProperty, DotnetTypeDef, DotnetTypeRef, DotnetTypeSig,
};

/// The native function a P/Invoke method stands for, from
/// `MethodEntry.impl_map`.
#[derive(Facet, Clone)]
pub struct PInvokeMap {
    /// Character set, calling convention and name mangling options;
    /// `dotnet::pinvoke_map_flags_names` names them.
    pub flags: u16,
    /// The native function's name.
    pub import_name: String,
    /// The native library it is imported from.
    pub scope: DotnetModuleRef,
}

/// `custom_attributes()` and `has_attribute(name)` on an entry handle.
macro_rules! attribute_readers {
    ($dotnet:expr, $handle:ty, existing) => {
        attribute_readers!(@has $dotnet.ty_existing::<$handle>(), $handle);
    };
    ($dotnet:expr, $handle:ty) => {
        attribute_readers!(@has $dotnet.ty_existing::<$handle>().method(
            "custom_attributes",
            |entry: &$handle| -> Vec<CustomAttribute> { entry.0.get().custom_attributes.clone() },
        ), $handle);
    };
    (@has $builder:expr, $handle:ty) => {
        // Whether the entry carries an attribute of this type.
        $builder.named_method(
            "has_attribute",
            &["name"],
            |entry: &$handle, name: OneOf<TypeNameArg>| entry.0.get().has_attribute(name.0),
        );
    };
}

pub(super) fn register(dotnet: &mut ModuleBuilder<'_>) {
    crate::re::flags::register_flags!(dotnet, "pinvoke_map_flags", PInvokeMapFlags, u16);

    dotnet.ty::<PInvokeMap>();

    register_type_def(dotnet);
    register_method(dotnet);
    register_field(dotnet);
    register_generic_param(dotnet);

    dotnet
        .ty_existing::<DotnetProperty>()
        // The property's type: what its getter returns.
        .method(
            "property_type",
            |property: &DotnetProperty| -> DotnetTypeSig {
                DotnetTypeSig(property.0.get().signature.ty.clone())
            },
        )
        .named_method(
            "set_property_type",
            &["property_type"],
            |property: &DotnetProperty, property_type: DotnetTypeSig| {
                property.0.get_mut().signature.ty = property_type.0;
            },
        );
    dotnet
        .ty_existing::<DotnetModuleRef>()
        .method("name", |module_ref: &DotnetModuleRef| {
            module_ref.0.get().name.clone()
        });

    attribute_readers!(dotnet, DotnetTypeDef, existing);
    attribute_readers!(dotnet, DotnetMethodEntry, existing);
    attribute_readers!(dotnet, DotnetField, existing);
    attribute_readers!(dotnet, DotnetProperty);
    attribute_readers!(dotnet, DotnetEvent);
    attribute_readers!(dotnet, DotnetParam);
    attribute_readers!(dotnet, DotnetGenericParam);
}

fn register_type_def(dotnet: &mut ModuleBuilder<'_>) {
    dotnet
        .ty_existing::<DotnetTypeDef>()
        // The type as a reference to it: what a base type, an interface, a
        // constraint or a signature names.
        .method("as_type_ref", |t: &DotnetTypeDef| -> DotnetTypeRef {
            DotnetTypeRef(TypeDefOrRef::TypeDef(t.0.clone()))
        })
        // Nests `nested_type` in this type and returns it. This type becomes
        // its declaring type, and it the declaring type of the fields,
        // methods and nested types it lists.
        .named_method(
            "add_nested_type",
            &["nested_type"],
            |t: &DotnetTypeDef, nested_type: DotnetTypeDef| -> DotnetTypeDef {
                nested_type.0.get_mut().declaring_type = t.0.downgrade();
                nested_type.0.adopt_members();
                t.0.get_mut().nested_types.push(nested_type.0.clone());
                nested_type
            },
        )
        // Makes this type the declaring type of every field, method and
        // nested type it lists. Adding a type to a module or nesting it
        // does this; a type used before either (a `deep_clone`, whose
        // members still name the original) needs it called.
        .method("adopt_members", |t: &DotnetTypeDef| t.0.adopt_members())
        // The type reached by following `names` through the nested types,
        // one level per name.
        .named_method(
            "find_nested_type_path",
            &["names"],
            |t: &DotnetTypeDef, names: Vec<String>| -> Option<DotnetTypeDef> {
                t.0.find_nested_type_path(names).map(DotnetTypeDef)
            },
        )
        // Whether this is `enclosing_type` or nested in it at any depth.
        .named_method(
            "is_same_or_nested_in",
            &["enclosing_type"],
            |t: &DotnetTypeDef, enclosing_type: DotnetTypeDef| -> bool {
                t.0.is_same_or_nested_in(&enclosing_type.0)
            },
        )
        // Whether this type, or a type it is nested in, derives from
        // `base_type`: what reaching a `protected` member takes.
        .named_method(
            "is_family_of",
            &["base_type"],
            |t: &DotnetTypeDef, base_type: DotnetTypeDef| -> bool {
                t.0.is_family_of(&base_type.0)
            },
        )
        // `base_types()` of this type instantiated with `type_args`.
        .named_method(
            "base_types_of_instance",
            &["type_args"],
            |t: &DotnetTypeDef, type_args: Vec<DotnetTypeSig>| -> Vec<BaseType> {
                let type_args: Vec<_> = type_args.into_iter().map(|arg| arg.0).collect();
                t.0.base_types_of_instance(&type_args)
                    .map(|(ty, type_args)| BaseType {
                        ty: DotnetTypeDef(ty),
                        type_args: type_args.into_iter().map(DotnetTypeSig).collect(),
                    })
                    .collect()
            },
        )
        // The interfaces the type declares it implements.
        .method("interfaces", |t: &DotnetTypeDef| -> Vec<DotnetTypeRef> {
            t.0.get()
                .interfaces
                .iter()
                .map(|implemented| DotnetTypeRef(implemented.interface.clone()))
                .collect()
        })
        .named_method(
            "add_interface",
            &["interface"],
            |t: &DotnetTypeDef, interface: OneOf<TypeArg>| {
                t.0.get_mut()
                    .interfaces
                    .push(InterfaceImpl::new(interface.0.into_type()));
            },
        )
        // Stops declaring `interface`; `false` when the type did not.
        .named_method(
            "remove_interface",
            &["interface"],
            |t: &DotnetTypeDef, interface: OneOf<TypeArg>| -> bool {
                let interface = interface.0.into_type();
                let mut ty = t.0.get_mut();
                let before = ty.interfaces.len();
                ty.interfaces
                    .retain(|implemented| implemented.interface != interface);
                ty.interfaces.len() != before
            },
        )
        // The explicit packing and size (`[StructLayout]`), when the type
        // has them.
        .method("class_layout", |t: &DotnetTypeDef| -> Option<ClassLayout> {
            t.0.get().class_layout
        })
        // `packing_size` is the field alignment in bytes (0 for the
        // default), `class_size` the total size (0 to compute it).
        .named_method(
            "set_class_layout",
            &["packing_size", "class_size"],
            |t: &DotnetTypeDef, packing_size: u16, class_size: u32| {
                t.0.get_mut().class_layout = Some(ClassLayout {
                    packing_size,
                    class_size,
                });
            },
        )
        .method("clear_class_layout", |t: &DotnetTypeDef| {
            t.0.get_mut().class_layout = None;
        })
        .method(
            "generic_params",
            |t: &DotnetTypeDef| -> Vec<DotnetGenericParam> {
                t.0.get()
                    .generic_params
                    .iter()
                    .cloned()
                    .map(DotnetGenericParam)
                    .collect()
            },
        )
        // Appends a generic parameter, numbered after those the type has.
        .named_method(
            "add_generic_param",
            &["name"],
            |t: &DotnetTypeDef, name: XurStr| -> DotnetGenericParam {
                let number = t.0.get().generic_params.len() as u16;
                DotnetGenericParam(t.0.add_generic_param(GenericParam::new(number, &*name)))
            },
        );
}

fn register_method(dotnet: &mut ModuleBuilder<'_>) {
    dotnet
        .ty_existing::<DotnetMethodEntry>()
        // The native function a P/Invoke method stands for: its `flags`
        // (see `pinvoke_map_flags_names`), `import_name` and the `scope`
        // library it is imported from.
        .method("impl_map", |m: &DotnetMethodEntry| -> Option<PInvokeMap> {
            m.0.get().impl_map.as_ref().map(|map| PInvokeMap {
                flags: map.flags.bits(),
                import_name: map.import_name.clone(),
                scope: DotnetModuleRef(map.scope.clone()),
            })
        })
        // Names the native function the method stands for: `import_name` of
        // the library `scope` (from `Module.add_module_ref`), with
        // `pinvoke_map_flags` (none when left out). The method's own flags
        // are left alone: `dotnet::pinvoke_method` builds one whole.
        .named_method(
            "set_impl_map",
            &["scope", "import_name", "flags"],
            |m: &DotnetMethodEntry,
             scope: DotnetModuleRef,
             import_name: XurStr,
             flags: OptionalArg<u16>| {
                m.0.get_mut().impl_map = Some(ImplMap {
                    flags: PInvokeMapFlags::from_bits_retain(flags.0.unwrap_or(0)),
                    import_name: import_name.to_string(),
                    scope: scope.0,
                });
            },
        )
        .method("clear_impl_map", |m: &DotnetMethodEntry| {
            m.0.get_mut().impl_map = None;
        })
        // Whether code in another assembly can name the method: its own
        // accessibility, and that of every type around it.
        .method("is_externally_visible", |m: &DotnetMethodEntry| {
            m.0.get().is_externally_visible()
        })
        // The `Param` row with this sequence number: 0 is the return value,
        // 1 the first parameter.
        .named_method(
            "param",
            &["sequence"],
            |m: &DotnetMethodEntry, sequence: u16| -> Option<DotnetParam> {
                m.0.get().param(sequence).map(DotnetParam)
            },
        )
        .method(
            "generic_params",
            |m: &DotnetMethodEntry| -> Vec<DotnetGenericParam> {
                m.0.get()
                    .generic_params
                    .iter()
                    .cloned()
                    .map(DotnetGenericParam)
                    .collect()
            },
        )
        // Appends a generic parameter, numbered after those the method has.
        // The signature's count of them is the script's to keep in step.
        .named_method(
            "add_generic_param",
            &["name"],
            |m: &DotnetMethodEntry, name: XurStr| -> DotnetGenericParam {
                let number = m.0.get().generic_params.len() as u16;
                DotnetGenericParam(m.0.add_generic_param(GenericParam::new(number, &*name)))
            },
        );
}

fn register_field(dotnet: &mut ModuleBuilder<'_>) {
    dotnet
        .ty_existing::<DotnetField>()
        // The field's byte offset in a type with explicit layout.
        .method("offset", |f: &DotnetField| -> Option<u32> {
            f.0.get().offset
        })
        .named_method(
            "set_offset",
            &["offset"],
            |f: &DotnetField, offset: Option<u32>| {
                f.0.get_mut().offset = offset;
            },
        )
        // The bytes a field with `HasFieldRVA` starts with, stored in the
        // image: an array initializer's data, say.
        .method("initial_value", |f: &DotnetField| -> Option<Vec<u8>> {
            f.0.get().initial_value.clone()
        })
        .named_method(
            "set_initial_value",
            &["initial_value"],
            |f: &DotnetField, initial_value: Option<Vec<u8>>| {
                f.0.get_mut().initial_value = initial_value;
            },
        )
        // Whether code in another assembly can name the field.
        .method("is_externally_visible", |f: &DotnetField| {
            f.0.get().is_externally_visible()
        });
}

fn register_generic_param(dotnet: &mut ModuleBuilder<'_>) {
    dotnet
        .ty_named::<DotnetGenericParam>("GenericParamEntry")
        .method("name", |p: &DotnetGenericParam| p.0.get().name.clone())
        .named_method(
            "set_name",
            &["name"],
            |p: &DotnetGenericParam, name: XurStr| {
                p.0.get_mut().name = name.to_string();
            },
        )
        // Its position in its owner's generic parameters, from 0.
        .method("number", |p: &DotnetGenericParam| -> u16 {
            p.0.get().number
        })
        .named_method(
            "set_number",
            &["number"],
            |p: &DotnetGenericParam, number: u16| {
                p.0.get_mut().number = number;
            },
        )
        // Variance and special constraints; `dotnet::generic_param_flags_names`
        // names them.
        .method("flags", |p: &DotnetGenericParam| -> u16 {
            p.0.get().flags.bits()
        })
        .named_method(
            "set_flags",
            &["flags"],
            |p: &DotnetGenericParam, flags: u16| {
                p.0.get_mut().flags = GenericParamFlags::from_bits_retain(flags);
            },
        )
        // The types an argument for it must derive from or implement.
        .method(
            "constraints",
            |p: &DotnetGenericParam| -> Vec<DotnetTypeRef> {
                p.0.get()
                    .constraints
                    .iter()
                    .map(|constraint| DotnetTypeRef(constraint.constraint.clone()))
                    .collect()
            },
        )
        .named_method(
            "add_constraint",
            &["constraint"],
            |p: &DotnetGenericParam, constraint: OneOf<TypeArg>| {
                p.0.get_mut()
                    .constraints
                    .push(GenericParamConstraint::new(constraint.0.into_type()));
            },
        );
}
