//! The script-facing wrappers of Unreal objects, and their extractors.

use facet::Facet;
use xur_runtime::{RuntimeError, Value};

use super::{err, get_sdk};

#[derive(Facet, Clone)]
#[facet(opaque)]
pub(super) struct XurUnrealSdk;

impl std::fmt::Display for XurUnrealSdk {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "UnrealSdk")
    }
}

#[derive(Facet, Clone)]
#[facet(opaque)]
pub(super) struct XurUnrealObject(pub(super) *const u8);

unsafe impl Send for XurUnrealObject {}
unsafe impl Sync for XurUnrealObject {}

impl std::fmt::Display for XurUnrealObject {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Ok(sdk) = get_sdk() {
            let obj = unrealkit::UObject::new(self.0, &sdk.names);
            write!(f, "UObject({})", obj.name())
        } else {
            write!(f, "UObject({:#x})", self.0 as usize)
        }
    }
}

#[derive(Facet, Clone)]
#[facet(opaque)]
pub(super) struct XurUnrealClass(pub(super) *const u8);

unsafe impl Send for XurUnrealClass {}
unsafe impl Sync for XurUnrealClass {}

impl std::fmt::Display for XurUnrealClass {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Ok(sdk) = get_sdk() {
            let cls = unrealkit::UClass::new(self.0, &sdk.names);
            write!(f, "UClass({})", cls.name())
        } else {
            write!(f, "UClass({:#x})", self.0 as usize)
        }
    }
}

#[derive(Facet, Clone)]
#[facet(opaque)]
pub(super) struct XurUnrealProperty(pub(super) *const u8);

unsafe impl Send for XurUnrealProperty {}
unsafe impl Sync for XurUnrealProperty {}

impl std::fmt::Display for XurUnrealProperty {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Ok(sdk) = get_sdk() {
            let prop = unrealkit::FProperty::new(self.0, &sdk.names);
            write!(f, "UProperty({}: {})", prop.name(), prop.class_name())
        } else {
            write!(f, "UProperty({:#x})", self.0 as usize)
        }
    }
}

#[derive(Facet, Clone)]
#[facet(opaque)]
pub(super) struct XurUnrealFunction(pub(super) *const u8);

unsafe impl Send for XurUnrealFunction {}
unsafe impl Sync for XurUnrealFunction {}

impl std::fmt::Display for XurUnrealFunction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Ok(sdk) = get_sdk() {
            let func = unrealkit::UFunction::new(self.0, &sdk.names);
            write!(f, "UFunction({})", func.name())
        } else {
            write!(f, "UFunction({:#x})", self.0 as usize)
        }
    }
}

pub(super) fn extract_uobject(val: &Value) -> Result<XurUnrealObject, RuntimeError> {
    let Value::Native(n) = val else {
        return Err(err("expected a UObject"));
    };
    n.with(|o: &XurUnrealObject| o.clone())
        .ok_or_else(|| err("expected a UObject"))
}

pub(super) fn extract_uclass(val: &Value) -> Result<XurUnrealClass, RuntimeError> {
    let Value::Native(n) = val else {
        return Err(err("expected a UClass"));
    };
    n.with(|c: &XurUnrealClass| c.clone())
        .ok_or_else(|| err("expected a UClass"))
}

pub(super) fn extract_ufunction(val: &Value) -> Result<XurUnrealFunction, RuntimeError> {
    let Value::Native(n) = val else {
        return Err(err("expected a UFunction"));
    };
    n.with(|f: &XurUnrealFunction| f.clone())
        .ok_or_else(|| err("expected a UFunction"))
}

pub(super) fn extract_uproperty(val: &Value) -> Result<XurUnrealProperty, RuntimeError> {
    let Value::Native(n) = val else {
        return Err(err("expected a UProperty"));
    };
    n.with(|p: &XurUnrealProperty| p.clone())
        .ok_or_else(|| err("expected a UProperty"))
}
