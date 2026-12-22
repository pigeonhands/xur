//! Field reads and writes, instance and static, by how the field's type is
//! stored (see [`scalar`](super::scalar)).

use hao_il2cpp_runtime::{self as rt, Il2Cpp};
use xur_runtime::convert::into_value;
use xur_runtime::registry::{ModuleBuilder, RawSig};
use xur_runtime::{RuntimeError, TypeDesc, Value};

use super::extract_field;
use super::extract_object;
use super::scalar::{Scalar, Storage, storage_of};
use super::types::{XurUnityField, XurUnityObject};

/// Where a field's value lives.
#[derive(Clone, Copy)]
enum Place {
    /// In this object, for an instance field.
    Instance(rt::Object),
    /// With the class, for a static field.
    Static,
}

/// Checks that `field` can be accessed at `place`: a static field through
/// either, an instance field only through a non-null object.
fn check_place(field: &rt::Field, place: Place) -> Result<(), RuntimeError> {
    match place {
        Place::Static if !field.is_static() => Err(RuntimeError::new(format!(
            "field `{}` is not static: read or write it on an object",
            field.name()
        ))),
        Place::Instance(object) if object.is_null() && !field.is_static() => Err(
            RuntimeError::new(format!("field `{}` of a null object", field.name())),
        ),
        Place::Static | Place::Instance(_) => Ok(()),
    }
}

/// How `field`'s value is stored. A struct is accessed as its first 32-bit
/// member.
fn field_storage(field: &rt::Field) -> Result<Storage, RuntimeError> {
    let il2cpp = Il2Cpp::get().ok_or_else(|| RuntimeError::new("il2cpp not loaded"))?;
    // SAFETY: `field` is a `FieldInfo*` of the loaded runtime.
    let field_type = unsafe { (il2cpp.api().il2cpp_field_get_type)(field.as_ptr()) };
    match storage_of(il2cpp, field_type)? {
        Storage::Struct => Ok(Storage::Scalar(Scalar::I32)),
        Storage::Void => Err(RuntimeError::new("a field cannot be void")),
        storage @ (Storage::Scalar(_) | Storage::Reference) => Ok(storage),
    }
}

/// Reads a `T` from `field` at `place`.
///
/// # Safety
/// `place` passed [`check_place`] and, for an instance, is an object of the
/// field's class; `T` is no wider than the field.
unsafe fn load<T: Copy>(field: &rt::Field, place: Place) -> T {
    match place {
        // SAFETY: the caller's contract is `Field::read`'s.
        Place::Instance(object) => unsafe { field.read(object) },
        // SAFETY: `check_place` made sure the field is static.
        Place::Static => unsafe { field.read_static() },
    }
}

/// Writes a `T` to `field` at `place`.
///
/// # Safety
/// As for [`load`].
unsafe fn store<T: Copy>(field: &rt::Field, place: Place, value: T) {
    match place {
        // SAFETY: the caller's contract is `Field::write`'s.
        Place::Instance(object) => unsafe { field.write(object, value) },
        // SAFETY: `check_place` made sure the field is static.
        Place::Static => unsafe { field.write_static(value) },
    }
}

fn read_field(
    cx: &mut dyn xur_runtime::registry::Context,
    field: &rt::Field,
    place: Place,
) -> Result<Value, RuntimeError> {
    check_place(field, place)?;
    // SAFETY (each read): `check_place` passed, the script vouches the object
    // is an instance of the field's class, and the width read is the width
    // the field's type is stored with.
    match field_storage(field)? {
        Storage::Scalar(scalar) => {
            let bits = match scalar.width() {
                1 => u64::from(unsafe { load::<u8>(field, place) }),
                2 => u64::from(unsafe { load::<u16>(field, place) }),
                4 => u64::from(unsafe { load::<u32>(field, place) }),
                _ => unsafe { load::<u64>(field, place) },
            };
            Ok(scalar.decode(bits))
        }
        Storage::Reference => {
            let object: rt::Object = unsafe { load(field, place) };
            into_value(cx, XurUnityObject::from_obj(object))
        }
        Storage::Struct | Storage::Void => unreachable!("field_storage maps these away"),
    }
}

fn write_field(field: &rt::Field, place: Place, value: &Value) -> Result<(), RuntimeError> {
    check_place(field, place)?;
    // SAFETY (each write): as for the reads in `read_field`.
    match field_storage(field)? {
        Storage::Scalar(scalar) => {
            let bits = scalar.encode(value).map_err(|e| {
                RuntimeError::new(format!("field `{}`: {}", field.name(), e.message()))
            })?;
            match scalar.width() {
                1 => unsafe { store(field, place, bits as u8) },
                2 => unsafe { store(field, place, bits as u16) },
                4 => unsafe { store(field, place, bits as u32) },
                _ => unsafe { store(field, place, bits) },
            }
        }
        Storage::Reference => {
            let Value::Native(native) = value else {
                return Err(RuntimeError::new("expected an Object"));
            };
            let object = native
                .with(|o: &XurUnityObject| o.obj())
                .ok_or_else(|| RuntimeError::new("expected an Object"))?;
            unsafe { store(field, place, object) };
        }
        Storage::Struct | Storage::Void => unreachable!("field_storage maps these away"),
    }
    Ok(())
}

pub(super) fn register(m: &mut ModuleBuilder<'_>) {
    // --- Field methods ---
    m.ty_named::<XurUnityField>("Field")
        .raw_method_sig(
            "read",
            RawSig::new()
                .param("object", TypeDesc::of::<XurUnityObject>())
                .returns(TypeDesc::ANY),
            |cx, args| {
                let [this, obj_val] = args else {
                    return Err(RuntimeError::new("`read` takes an object"));
                };
                let field = extract_field(this)?;
                let object = extract_object(obj_val)?;
                read_field(cx, &field, Place::Instance(object))
            },
        )
        .raw_method_sig(
            "write",
            RawSig::new()
                .param("object", TypeDesc::of::<XurUnityObject>())
                .param("value", TypeDesc::ANY),
            |_cx, args| {
                let [this, obj_val, value] = args else {
                    return Err(RuntimeError::new("`write` takes (object, value)"));
                };
                let field = extract_field(this)?;
                let object = extract_object(obj_val)?;
                write_field(&field, Place::Instance(object), value)?;
                Ok(Value::Unit)
            },
        )
        .raw_method_sig(
            "read_static",
            RawSig::new().returns(TypeDesc::ANY),
            |cx, args| {
                let [this] = args else {
                    return Err(RuntimeError::new("`read_static` takes no arguments"));
                };
                let field = extract_field(this)?;
                read_field(cx, &field, Place::Static)
            },
        )
        .raw_method_sig(
            "write_static",
            RawSig::new().param("value", TypeDesc::ANY),
            |_cx, args| {
                let [this, value] = args else {
                    return Err(RuntimeError::new("`write_static` takes a value"));
                };
                let field = extract_field(this)?;
                write_field(&field, Place::Static, value)?;
                Ok(Value::Unit)
            },
        )
        .method("name", |f: &XurUnityField| -> String {
            f.field().name().to_owned()
        })
        .method("type_name", |f: &XurUnityField| -> String {
            f.field().type_name()
        })
        .method("offset", |f: &XurUnityField| -> i64 {
            f.field().offset() as i64
        })
        .method("is_static", |f: &XurUnityField| -> bool {
            f.field().is_static()
        });
}
