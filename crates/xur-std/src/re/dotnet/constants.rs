//! Compile-time constants (the value of a `const` field, a parameter's
//! default, a property's constant) built and set from scripts, and the
//! declared accessibility of types, methods and fields changed.
//!
//! ```text
//! field.set_constant(Some(dotnet::Constant::new(dotnet::ConstantValue::I4(100))));
//! param.set_constant(Some(dotnet::Constant::null()));
//! field.raw_constant()?.utf16_units();
//! method.set_accessibility(dotnet::MemberAccessibility::Assembly);
//! ty.set_accessibility(dotnet::MemberAccessibility::Public)?;
//! ```
//!
//! These add methods to types `mod.rs` registers and to the reflected
//! `Constant` and `ConstantValue`, through `ty_existing`, so it runs after
//! them and after the shape walk.

use hao::dotnet::entries::{Constant, ConstantValue, MemberAccessibility};
use hao::dotnet::signature::ElementType;
use xur_runtime::registry::ModuleBuilder;

use super::types::{DotnetField, DotnetMethodEntry, DotnetParam, DotnetProperty, DotnetTypeDef};
use crate::error_text;

/// `set_constant` and `raw_constant` on one entry wrapper whose entry has a
/// `constant` and a `set_constant` that keeps its `HasDefault` flag in step.
macro_rules! constant_accessors {
    ($dotnet:expr, $wrapper:ty) => {
        $dotnet
            .ty_existing::<$wrapper>()
            // Sets the constant, or clears it with `none`, keeping the
            // `HasDefault` flag in step.
            .named_method(
                "set_constant",
                &["constant"],
                |entry: &$wrapper, constant: Option<Constant>| {
                    entry.0.get_mut().set_constant(constant);
                },
            )
            // The constant as it is stored: its element type and bytes.
            // `constant()` gives it decoded.
            .method("raw_constant", |entry: &$wrapper| -> Option<Constant> {
                entry.0.get().constant.clone()
            });
    };
}

pub(super) fn register(dotnet: &mut ModuleBuilder<'_>) {
    dotnet
        .ty_existing::<Constant>()
        // The constant holding `value`, with the element type the value has.
        .named_function("new", &["value"], |value: ConstantValue| {
            Constant::new(value)
        })
        // The `null` reference constant.
        .named_function("null", &[], Constant::null)
        // A `char` constant; `none` for a character outside the Basic
        // Multilingual Plane, which one UTF-16 unit cannot hold.
        .named_function("char", &["value"], |value: char| Constant::char(value))
        // A string constant from its exact UTF-16 units, unpaired
        // surrogates included.
        .named_function("from_utf16", &["units"], |units: Vec<u16>| {
            Constant::from_utf16(&units)
        })
        // The exact UTF-16 units of a string constant; `none` for any other.
        .method("utf16_units", |constant: &Constant| constant.utf16_units())
        // The typed value; `none` when the element type has no constant
        // form or the bytes are too few.
        .method("decode", |constant: &Constant| constant.decode())
        // An integer, boolean or character constant as an integer.
        .method("as_i64", |constant: &Constant| constant.as_i64())
        // A string constant's text.
        .method("as_string", |constant: &Constant| constant.as_string());

    dotnet
        .ty_existing::<ConstantValue>()
        // A `Char` value; `none` for a character outside the Basic
        // Multilingual Plane.
        .named_function("char", &["value"], |value: char| ConstantValue::char(value))
        // The element type a constant holding this value has.
        .method("element_type", |value: &ConstantValue| -> ElementType {
            value.element_type()
        })
        // The value as a stored constant.
        .method("encode", |value: &ConstantValue| value.encode())
        .method("as_i64", |value: &ConstantValue| value.as_i64())
        .method("as_string", |value: &ConstantValue| {
            value.as_string().map(str::to_owned)
        });

    constant_accessors!(dotnet, DotnetField);
    constant_accessors!(dotnet, DotnetParam);
    constant_accessors!(dotnet, DotnetProperty);

    dotnet
        .ty_existing::<DotnetMethodEntry>()
        // Sets the declared accessibility, leaving the other flags alone.
        .named_method(
            "set_accessibility",
            &["accessibility"],
            |method: &DotnetMethodEntry, accessibility: MemberAccessibility| {
                method.0.get_mut().set_accessibility(accessibility);
            },
        );
    dotnet.ty_existing::<DotnetField>().named_method(
        "set_accessibility",
        &["accessibility"],
        |field: &DotnetField, accessibility: MemberAccessibility| {
            field.0.get_mut().set_accessibility(accessibility);
        },
    );
    dotnet
        .ty_existing::<DotnetTypeDef>()
        // The type's declared accessibility: `Public` or `Assembly` for a
        // top-level type, any of the six for a nested one.
        .method(
            "accessibility",
            |ty: &DotnetTypeDef| -> MemberAccessibility { ty.0.get().accessibility() },
        )
        // Sets it, keeping the type top-level or nested as it is. An error
        // for a top-level type asked to be anything but `Public` or
        // `Assembly`.
        .named_method(
            "set_accessibility",
            &["accessibility"],
            |ty: &DotnetTypeDef, accessibility: MemberAccessibility| -> Result<(), String> {
                ty.0.get_mut()
                    .set_accessibility(accessibility)
                    .map_err(error_text)
            },
        );
}
