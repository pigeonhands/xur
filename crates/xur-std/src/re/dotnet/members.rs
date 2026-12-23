//! The methods of a module's members: types, methods, fields, properties,
//! events, parameters and custom attributes.

use hao::prelude::*;
use xur_runtime::OneOf;
use xur_runtime::registry::ModuleBuilder;

use super::args::TypeNameArg;
use super::body;
use super::types::*;

pub(super) fn register_type_def_methods(dotnet: &mut ModuleBuilder<'_>) {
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
        // Adds `method` to the type and returns its handle. A method that
        // belongs to no type yet is added itself, so the handle passed in and
        // the one returned name the same method; one that already has a
        // declaring type is added as a copy (a method listed by two types
        // can't be written).
        .named_method(
            "add_method",
            &["method"],
            |t: &DotnetTypeDef, method: DotnetMethodEntry| -> DotnetMethodEntry {
                let has_declaring_type = method.0.get().declaring_type.upgrade().is_some();
                if has_declaring_type {
                    let copy = method.0.get().clone();
                    return DotnetMethodEntry(TypeDef::add_method(&t.0, copy));
                }
                method.0.get_mut().declaring_type = t.0.downgrade();
                t.0.get_mut().methods.push(method.0.clone());
                method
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

pub(super) fn register_method_entry_methods(dotnet: &mut ModuleBuilder<'_>) {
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
            m.0.get().accessibility() == hao::dotnet::entries::MemberAccessibility::Public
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
        .method("flags", |m: &DotnetMethodEntry| -> u16 {
            m.0.get().flags.bits()
        })
        .method("is_ctor", |m: &DotnetMethodEntry| m.0.get().is_ctor())
        .method("is_cctor", |m: &DotnetMethodEntry| m.0.get().is_cctor())
        // The runtime-special meaning of the method name, if any: `Ctor`
        // (`.ctor`) or `Cctor` (`.cctor`); `none` for an ordinary method.
        .method(
            "special_name",
            |m: &DotnetMethodEntry| -> Option<MethodSpecialName> { m.0.get().special_name() },
        )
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
                m.0.get()
                    .body
                    .as_ref()
                    .map(|b| DotnetMethodBody::new(b.clone()))
            },
        );

    register_method_body(dotnet);
}

fn register_method_body(dotnet: &mut ModuleBuilder<'_>) {
    body::register(dotnet);
}

/// The names the runtime treats specially, as `special_name()` gives them.
pub(super) fn register_special_names(dotnet: &mut ModuleBuilder<'_>) {
    dotnet
        .ty::<MethodSpecialName>()
        // The name as the metadata holds it: `.ctor` or `.cctor`.
        .method("name", |special: &MethodSpecialName| special.as_str());
    dotnet
        .ty::<FieldSpecialName>()
        // The name as the metadata holds it: `value__`.
        .method("name", |special: &FieldSpecialName| special.as_str());
}

pub(super) fn register_field_methods(dotnet: &mut ModuleBuilder<'_>) {
    dotnet
        .ty_named::<DotnetField>("FieldEntry")
        .method("token", |f: &DotnetField| body::token(0x04, f.0.rid()))
        .method("name", |f: &DotnetField| f.0.get().name.clone())
        .method("is_static", |f: &DotnetField| f.0.get().is_static())
        // `"value__"` for an enum's underlying-value backing field, else `none`.
        .method(
            "special_name",
            |f: &DotnetField| -> Option<FieldSpecialName> { f.0.get().special_name() },
        )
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

pub(super) fn register_property_event_param(dotnet: &mut ModuleBuilder<'_>) {
    dotnet
        .ty_named::<DotnetProperty>("PropertyEntry")
        .method("name", |p: &DotnetProperty| p.0.get().name.clone())
        .method("flags", |p: &DotnetProperty| -> u16 {
            p.0.get().flags.bits()
        })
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
        .method("flags", |e: &DotnetEvent| -> u16 { e.0.get().flags.bits() })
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
        .method("flags", |p: &DotnetParam| -> u16 { p.0.get().flags.bits() })
        .method("constant", |p: &DotnetParam| -> Option<ConstantValue> {
            p.0.get().constant.as_ref().and_then(|c| c.decode())
        });
}

// `CustomAttribute` is already a reflected type (reached from a type's
// `custom_attributes`), so scripts hold it directly; its computed `type_name`
// and `is_type` are exposed as free functions over that reflected value.
pub(super) fn register_custom_attributes(dotnet: &mut ModuleBuilder<'_>) {
    dotnet.named_function("attribute_type_name", &["attr"], |attr: CustomAttribute| {
        attr.type_name()
    });
    dotnet.named_function(
        "attribute_is_type",
        &["attr", "name"],
        |attr: CustomAttribute, name: OneOf<TypeNameArg>| attr.is_type(name.0),
    );
}
