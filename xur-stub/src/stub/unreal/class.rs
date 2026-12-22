//! The `UClass` script type.

use xur_runtime::convert::into_value;
use xur_runtime::registry::{ModuleBuilder, RawSig};
use xur_runtime::{TypeDesc, Value};

use super::types::*;
use super::{Error, err, get_sdk, sdk_ref, xur_option};

pub(super) fn register(m: &mut ModuleBuilder<'_>) {
    m.ty_named::<XurUnrealClass>("UClass")
        .named_function("name", &["cls"], |cls: &XurUnrealClass| -> String {
            let sdk = get_sdk().expect("SDK not initialized");
            unrealkit::UClass::new(cls.0, &sdk.names).name()
        })
        .raw_method_sig(
            "super_class",
            RawSig::new().returns(TypeDesc::of::<Option<XurUnrealClass>>()),
            |cx, args| {
                let this = extract_uclass(&args[0])?;
                let sdk = get_sdk()?;
                let ucls = unrealkit::UClass::new(this.0, &sdk.names);
                let sup = ucls
                    .super_class()
                    .map(|s| into_value(cx, XurUnrealClass(s.ptr())))
                    .transpose()?;
                Ok(xur_option(cx, sup))
            },
        )
        .method(
            "children",
            |this: &XurUnrealClass| -> Result<Vec<String>, Error> {
                let sdk = sdk_ref()?;
                let ucls = unrealkit::UClass::new(this.0, &sdk.names);
                Ok(ucls
                    .children()
                    .map(|f| format!("{} ({})", f.name(), f.class_name()))
                    .collect())
            },
        )
        .named_function("instance_size", &["cls"], |cls: &XurUnrealClass| -> i64 {
            let sdk = get_sdk().expect("SDK not initialized");
            unrealkit::UClass::new(cls.0, &sdk.names).instance_size() as i64
        })
        .method(
            "hierarchy",
            |this: &XurUnrealClass| -> Result<Vec<String>, Error> {
                let sdk = sdk_ref()?;
                let ucls = unrealkit::UClass::new(this.0, &sdk.names);
                Ok(ucls.class_hierarchy().map(|c| c.name()).collect())
            },
        )
        .raw_method_sig(
            "property",
            RawSig::new()
                .param("name", TypeDesc::STR)
                .returns(TypeDesc::of::<Option<XurUnrealProperty>>()),
            |cx, args| {
                if args.len() != 2 {
                    return Err(err("`property` takes (name: str)"));
                }
                let this = extract_uclass(&args[0])?;
                let Value::Str(name) = &args[1] else {
                    return Err(err("`property` takes (name: str)"));
                };
                let sdk = get_sdk()?;
                let ucls = unrealkit::UClass::new(this.0, &sdk.names);
                match ucls.find_property(name) {
                    Some(prop) => {
                        let v = into_value(cx, XurUnrealProperty(prop.ptr()))?;
                        Ok(xur_option(cx, Some(v)))
                    }
                    None => Ok(xur_option(cx, None)),
                }
            },
        )
        .method(
            "properties",
            |this: &XurUnrealClass| -> Result<Vec<XurUnrealProperty>, Error> {
                let sdk = sdk_ref()?;
                let ucls = unrealkit::UClass::new(this.0, &sdk.names);
                Ok(ucls
                    .properties()
                    .map(|p| XurUnrealProperty(p.ptr()))
                    .collect())
            },
        )
        .method(
            "all_properties",
            |this: &XurUnrealClass| -> Result<Vec<XurUnrealProperty>, Error> {
                let sdk = sdk_ref()?;
                let ucls = unrealkit::UClass::new(this.0, &sdk.names);
                Ok(ucls
                    .class_hierarchy()
                    .flat_map(|c| c.properties())
                    .map(|p| XurUnrealProperty(p.ptr()))
                    .collect())
            },
        )
        .raw_method_sig(
            "method",
            RawSig::new()
                .param("name", TypeDesc::STR)
                .returns(TypeDesc::of::<Option<XurUnrealFunction>>()),
            |cx, args| {
                if args.len() != 2 {
                    return Err(err("`method` takes (name: str)"));
                }
                let this = extract_uclass(&args[0])?;
                let Value::Str(name) = &args[1] else {
                    return Err(err("`method` takes (name: str)"));
                };
                let sdk = get_sdk()?;
                let ucls = unrealkit::UClass::new(this.0, &sdk.names);
                match ucls.find_function(name) {
                    Some(func) => {
                        let v = into_value(cx, XurUnrealFunction(func.ptr()))?;
                        Ok(xur_option(cx, Some(v)))
                    }
                    None => Ok(xur_option(cx, None)),
                }
            },
        )
        .method(
            "methods",
            |this: &XurUnrealClass| -> Result<Vec<XurUnrealFunction>, Error> {
                let sdk = sdk_ref()?;
                let ucls = unrealkit::UClass::new(this.0, &sdk.names);
                Ok(ucls
                    .functions()
                    .map(|f| XurUnrealFunction(f.ptr()))
                    .collect())
            },
        )
        .method(
            "all_methods",
            |this: &XurUnrealClass| -> Result<Vec<XurUnrealFunction>, Error> {
                let sdk = sdk_ref()?;
                let ucls = unrealkit::UClass::new(this.0, &sdk.names);
                Ok(ucls
                    .class_hierarchy()
                    .flat_map(|c| c.functions())
                    .map(|f| XurUnrealFunction(f.ptr()))
                    .collect())
            },
        );
}
