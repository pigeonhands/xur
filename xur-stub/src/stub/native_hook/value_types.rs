//! The native types a hook can pass by value: each one's native layout, and
//! its conversion to and from a xur value. A hooked function's parameter (or
//! return) of one of these types is described by its native type in the
//! hook's signature, and arrives in the detour as the xur type.

use std::ffi::c_void;

#[cfg(any(feature = "hao-runtime", feature = "mono"))]
use crate::stub::managed::object::ObjectValue;
use facet::Shape;
use hooking::native::Type;
use xur_resolve::NativeTypeId;
use xur_runtime::Value;
use xur_runtime::convert::ConvertCx;
#[cfg(feature = "mono")]
use {
    facet::Facet,
    hooking::native::NativeType,
    xur_runtime::convert::{from_value, into_value},
};

/// A native type a hook passes by value.
pub(crate) struct ValueType {
    /// The Rust type's shape, by which the xur type is recognised.
    pub(crate) shape: &'static Shape,
    /// Its native layout.
    pub(crate) native: fn() -> Type,
    /// The module that registers the xur type, for a hook that finds the
    /// type by its layout: its script may name neither.
    #[cfg(any(feature = "hao-runtime", feature = "mono"))]
    registered_in: &'static [&'static str],
    /// Read one from native memory, as a xur value. The pointer holds a
    /// value of [`native`](Self::native)'s type.
    pub(crate) read: fn(&dyn ConvertCx, *const c_void) -> Value,
    /// Write a xur value of this type to native memory, which has room for
    /// [`native`](Self::native)'s type; `false` if the value isn't one.
    pub(crate) write: fn(&dyn ConvertCx, &Value, *mut c_void) -> bool,
    /// For an object of a managed runtime that must be prepared for a hook
    /// passing one (the detour roots the object on the hooked function's own
    /// thread): how the code that passes such objects enters a detour.
    #[cfg(any(feature = "hao-runtime", feature = "mono"))]
    pub(crate) passed_by: Option<fn() -> super::EnteredFrom>,
}

/// A frontend's object: a reference in native code, a handle to the object
/// in a script. The reference is rooted as it is read, on the hooked
/// method's thread, and written back as the object's address of the moment.
#[cfg(any(feature = "hao-runtime", feature = "mono"))]
fn object<O: ObjectValue>(passed_by: fn() -> super::EnteredFrom) -> ValueType {
    ValueType {
        shape: O::SHAPE,
        // A pointer is never told from its layout.
        registered_in: &[],
        passed_by: Some(passed_by),
        native: || Type::Pointer,
        read: |cx, at| {
            // SAFETY: the caller's pointer holds a reference (its native
            // type is a pointer's).
            let address = unsafe { at.cast::<usize>().read_unaligned() };
            super::object_argument::<O>(cx, address)
        },
        write: |cx, value, at| match super::object_address::<O>(cx, value) {
            Some(address) => {
                // SAFETY: the caller's pointer has room for a reference.
                unsafe { at.cast::<usize>().write_unaligned(address) };
                true
            }
            None => false,
        },
    }
}

/// A [`NativeType`] that is also a xur native type, converted as itself.
#[cfg(feature = "mono")]
fn plain<T>(registered_in: &'static [&'static str]) -> ValueType
where
    T: Facet<'static> + NativeType + Copy + Send + 'static,
{
    ValueType {
        shape: T::SHAPE,
        registered_in,
        #[cfg(any(feature = "hao-runtime", feature = "mono"))]
        passed_by: None,
        native: T::native_type,
        read: |cx, at| {
            // The caller's pointer holds a `T` (its native type is T's).
            let value = unsafe { at.cast::<T>().read_unaligned() };
            into_value(cx, value).unwrap_or(Value::Unit)
        },
        write: |cx, value, at| match from_value::<T>(cx, value) {
            Ok(value) => {
                // The caller's pointer has room for a `T`.
                unsafe { at.cast::<T>().write_unaligned(value) };
                true
            }
            Err(_) => false,
        },
    }
}

/// `System.Decimal`: 16 bytes of integers, which xur holds as its own decimal.
#[cfg(all(feature = "hao-runtime", feature = "xur-decimal"))]
fn decimal() -> ValueType {
    use hooking::native::Struct;
    use xur_std::decimal::XurDecimal;
    ValueType {
        shape: XurDecimal::SHAPE,
        registered_in: &["std", "decimal"],
        #[cfg(any(feature = "hao-runtime", feature = "mono"))]
        passed_by: None,
        native: || {
            Struct::builder()
                .field(Type::U64)
                .field(Type::U64)
                .build()
                .into()
        },
        read: |cx, at| {
            // The caller's pointer holds the decimal's 16 bytes.
            let halves = unsafe { at.cast::<[u64; 2]>().read_unaligned() };
            into_value(cx, XurDecimal::from_dotnet_regs(halves)).unwrap_or(Value::Unit)
        },
        write: |cx, value, at| match from_value::<XurDecimal>(cx, value) {
            Ok(decimal) => {
                // The caller's pointer has room for the 16 bytes.
                unsafe {
                    at.cast::<[u64; 2]>()
                        .write_unaligned(decimal.to_dotnet_regs())
                };
                true
            }
            Err(_) => false,
        },
    }
}

/// An IL2CPP object: a pointer in native code, and in a script an object
/// value that keeps it alive. An integer written in its place is the
/// address of an object.
#[cfg(feature = "il2cpp-runtime")]
pub(crate) fn il2cpp_object() -> &'static ValueType {
    use crate::stub::il2cpp::XurUnityObject;
    use facet::Facet;
    static OBJECT: ValueType = ValueType {
        shape: XurUnityObject::SHAPE,
        #[cfg(any(feature = "hao-runtime", feature = "mono"))]
        registered_in: &[],
        #[cfg(any(feature = "hao-runtime", feature = "mono"))]
        passed_by: None,
        native: || Type::Pointer,
        read: |cx, at| {
            // SAFETY: the caller's pointer holds a reference (its native
            // type is a pointer's).
            let address = unsafe { at.cast::<usize>().read_unaligned() };
            xur_runtime::convert::into_value(cx, XurUnityObject::at(address))
                .unwrap_or_else(|_| Value::int(address as i64))
        },
        write: |_cx, value, at| {
            let Value::Native(native) = value else {
                return false;
            };
            match native.with(|object: &XurUnityObject| object.address()) {
                Some(address) => {
                    // SAFETY: the caller's pointer has room for a reference.
                    unsafe { at.cast::<usize>().write_unaligned(address) };
                    true
                }
                None => false,
            }
        },
    };
    &OBJECT
}

/// Every native type a hook can pass by value.
fn all() -> Vec<ValueType> {
    #[allow(unused_mut)]
    let mut types = Vec::new();
    #[cfg(feature = "hao-runtime")]
    {
        types.push(object::<super::super::coreclr::ManagedObject>(
            super::super::coreclr::entered_from_a_method,
        ));
    }
    #[cfg(all(feature = "hao-runtime", feature = "xur-decimal"))]
    types.push(decimal());
    #[cfg(feature = "mono")]
    {
        types.push(object::<super::super::mono::MonoObject>(|| {
            super::EnteredFrom::Native
        }));
        types.push(plain::<super::super::mono::unity::Vector3>(&[
            "std", "stub", "mono", "unity",
        ]));
    }
    types
}

/// Every native type a hook can pass by value, made once.
fn types() -> &'static [ValueType] {
    static TYPES: std::sync::OnceLock<Vec<ValueType>> = std::sync::OnceLock::new();
    TYPES.get_or_init(all)
}

/// The value type the xur native type `id` is, if it is one.
pub(crate) fn find(cx: &dyn ConvertCx, id: NativeTypeId) -> Option<&'static ValueType> {
    types()
        .iter()
        .find(|ty| cx.registry().type_of_shape(ty.shape) == Some(id))
}

/// The value type laid out exactly as `native`, if there is one, its xur
/// type registered.
#[cfg(any(feature = "hao-runtime", feature = "mono"))]
pub(crate) fn find_native(cx: &dyn ConvertCx, native: &Type) -> Option<&'static ValueType> {
    let found = types().iter().find(|ty| (ty.native)() == *native)?;
    let module: Vec<String> = found
        .registered_in
        .iter()
        .map(|&part| part.to_owned())
        .collect();
    cx.registry().try_expand(&module);
    Some(found)
}

/// Whether `value_type` is a `System.Decimal`: a struct of 16 bytes, all of
/// them integers.
#[cfg(any(feature = "hao-runtime", feature = "mono"))]
pub(crate) fn is_decimal(value_type: &ValueType) -> bool {
    #[cfg(feature = "xur-decimal")]
    {
        use facet::Facet;
        value_type.shape == xur_std::decimal::XurDecimal::SHAPE
    }
    #[cfg(not(feature = "xur-decimal"))]
    {
        let _ = value_type;
        false
    }
}

/// The names of the types [`find`] knows, for error messages.
pub(crate) fn names() -> String {
    let names: Vec<&str> = types().iter().map(|ty| ty.shape.type_identifier).collect();
    if names.is_empty() {
        "none in this build".to_owned()
    } else {
        names.join(", ")
    }
}
