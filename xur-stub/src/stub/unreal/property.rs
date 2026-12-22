//! The `UProperty` script type and property value conversion.

use xur_runtime::convert::into_value;
use xur_runtime::registry::{Context, ModuleBuilder, RawSig};
use xur_runtime::{RuntimeError, TypeDesc, Value};

use super::types::*;
use super::{err, get_sdk, xur_option};

pub(super) fn register(m: &mut ModuleBuilder<'_>) {
    m.ty_named::<XurUnrealProperty>("UProperty")
        .named_function("name", &["prop"], |prop: &XurUnrealProperty| -> String {
            let sdk = get_sdk().expect("SDK not initialized");
            unrealkit::FProperty::new(prop.0, &sdk.names).name()
        })
        .named_function(
            "type_name",
            &["prop"],
            |prop: &XurUnrealProperty| -> String {
                let sdk = get_sdk().expect("SDK not initialized");
                unrealkit::FProperty::new(prop.0, &sdk.names).class_name()
            },
        )
        .named_function("offset", &["prop"], |prop: &XurUnrealProperty| -> i64 {
            let sdk = get_sdk().expect("SDK not initialized");
            unrealkit::FProperty::new(prop.0, &sdk.names).offset() as i64
        })
        .named_function(
            "element_size",
            &["prop"],
            |prop: &XurUnrealProperty| -> i64 {
                let sdk = get_sdk().expect("SDK not initialized");
                unrealkit::FProperty::new(prop.0, &sdk.names).element_size() as i64
            },
        )
        .named_function("ptr", &["prop"], |prop: &XurUnrealProperty| -> i64 {
            prop.0 as usize as i64
        })
        .raw_method_sig(
            "read",
            RawSig::new()
                .param("obj", TypeDesc::of::<XurUnrealObject>())
                .returns(property_value()),
            |cx, args| {
                if args.len() != 2 {
                    return Err(err("`read` takes (obj: UObject)"));
                }
                let this = extract_uproperty(&args[0])?;
                let obj = extract_uobject(&args[1])?;
                let sdk = get_sdk()?;
                let prop = unrealkit::FProperty::new(this.0, &sdk.names);
                let pv = unsafe { prop.read(obj.0) };
                property_value_to_xur(cx, pv)
            },
        )
        .raw_method_sig(
            "write",
            RawSig::new()
                .param("obj", TypeDesc::of::<XurUnrealObject>())
                .param("value", property_input()),
            |cx, args| {
                if args.len() != 3 {
                    return Err(err("`write` takes (obj: UObject, value)"));
                }
                let this = extract_uproperty(&args[0])?;
                let obj = extract_uobject(&args[1])?;
                let sdk = get_sdk()?;
                let prop = unrealkit::FProperty::new(this.0, &sdk.names);
                let pv = xur_to_property_value(cx, &args[2])?;
                unsafe { prop.write(obj.0 as *mut u8, &pv) };
                Ok(Value::Unit)
            },
        );
}

/// The values a property holds, as Xur sees them.
pub(super) fn property_scalars() -> [TypeDesc; 5] {
    [
        TypeDesc::of::<bool>(),
        TypeDesc::of::<i64>(),
        TypeDesc::of::<f64>(),
        TypeDesc::STR,
        TypeDesc::BYTES,
    ]
}

/// What `property_value_to_xur` returns: `None` for a null object.
pub(super) fn property_value() -> TypeDesc {
    TypeDesc::union(
        property_scalars()
            .into_iter()
            .chain([TypeDesc::option(TypeDesc::of::<XurUnrealObject>())]),
    )
}

/// What `xur_to_property_value` takes.
pub(super) fn property_input() -> TypeDesc {
    TypeDesc::union(property_scalars().into_iter().chain([
        TypeDesc::of::<XurUnrealObject>(),
        TypeDesc::option(TypeDesc::of::<XurUnrealObject>()),
    ]))
}

pub(super) fn property_value_to_xur(
    cx: &mut dyn Context,
    pv: unrealkit::PropertyValue,
) -> Result<Value, RuntimeError> {
    match pv {
        unrealkit::PropertyValue::Bool(v) => Ok(Value::Bool(v)),
        unrealkit::PropertyValue::Int(v) => Ok(Value::int(v)),
        unrealkit::PropertyValue::Float(v) => Ok(Value::float(v)),
        unrealkit::PropertyValue::Name(s) | unrealkit::PropertyValue::Str(s) => Ok(Value::str(&s)),
        // An object property may be null: Some(object) or None.
        unrealkit::PropertyValue::Object(ptr) => {
            let object = if ptr.is_null() {
                None
            } else {
                Some(into_value(cx, XurUnrealObject(ptr))?)
            };
            Ok(xur_option(cx, object))
        }
        unrealkit::PropertyValue::Bytes(b) => Ok(Value::bytes(b)),
    }
}

pub(super) fn xur_to_property_value(
    cx: &dyn Context,
    val: &Value,
) -> Result<unrealkit::PropertyValue, RuntimeError> {
    match val {
        // An object property takes Some(object), or None for null.
        Value::Adt(adt) if adt.ctor == cx.lang().some && adt.fields.len() == 1 => {
            xur_to_property_value(cx, &adt.fields[0])
        }
        Value::Adt(adt) if adt.ctor == cx.lang().none => {
            Ok(unrealkit::PropertyValue::Object(std::ptr::null_mut()))
        }
        Value::Bool(v) => Ok(unrealkit::PropertyValue::Bool(*v)),
        Value::Int(v) => Ok(unrealkit::PropertyValue::Int(
            v.to_i64().ok_or_else(|| err("integer out of i64 range"))?,
        )),
        Value::Float(v) => Ok(unrealkit::PropertyValue::Float(v.as_f64())),
        Value::Str(s) => Ok(unrealkit::PropertyValue::Str(s.to_string())),
        Value::Bytes(b) => {
            let bytes = b.lock().map_err(|e| err(e.to_string()))?.clone();
            Ok(unrealkit::PropertyValue::Bytes(bytes))
        }
        Value::Native(_) => {
            let obj = extract_uobject(val)?;
            Ok(unrealkit::PropertyValue::Object(obj.0))
        }
        _ => Err(err("cannot convert value to property type")),
    }
}
