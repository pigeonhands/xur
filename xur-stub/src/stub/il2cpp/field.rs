//! Field reads and writes, instance and static, by how the field's type is
//! stored (see [`scalar`](super::scalar)).

use hao_il2cpp_runtime as rt;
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

/// How a field's value is stored.
enum FieldStorage {
    Scalar(Scalar),
    Reference,
    Struct(StructField),
}

fn field_storage(field: &rt::Field) -> Result<FieldStorage, RuntimeError> {
    let il2cpp = super::started::runtime().map_err(RuntimeError::new)?;
    // SAFETY: `field` is a `FieldInfo*` of the loaded runtime.
    let field_type = unsafe { (il2cpp.api().il2cpp_field_get_type)(field.as_ptr()) };
    match storage_of(il2cpp, field_type)? {
        Storage::Struct => StructField::new(il2cpp, *field, field_type).map(FieldStorage::Struct),
        Storage::Void => Err(RuntimeError::new("a field cannot be void")),
        Storage::Scalar(scalar) => Ok(FieldStorage::Scalar(scalar)),
        Storage::Reference => Ok(FieldStorage::Reference),
    }
}

/// A field whose type is a struct. A script reads and writes the struct's
/// first 32 bits as an integer, or all of a smaller struct.
struct StructField {
    il2cpp: &'static rt::Il2Cpp,
    field: rt::Field,
    /// The bytes a value of the struct occupies.
    size: usize,
}

impl StructField {
    fn new(
        il2cpp: &'static rt::Il2Cpp,
        field: rt::Field,
        field_type: rt::Ptr,
    ) -> Result<Self, RuntimeError> {
        let api = il2cpp.api();
        // SAFETY: `field_type` is the field's `Il2CppType*`.
        let class = unsafe { (api.il2cpp_type_get_class_or_element_class)(field_type) };
        let size = if class.is_null() {
            0
        } else {
            let mut alignment = 0;
            // SAFETY: `class` is a non-null `Il2CppClass*` from the runtime.
            unsafe { (api.il2cpp_class_value_size)(class, &mut alignment) }
        };
        match usize::try_from(size) {
            Ok(size) if size > 0 => Ok(Self {
                il2cpp,
                field,
                size,
            }),
            Ok(_) | Err(_) => Err(RuntimeError::new(format!(
                "field `{}`: the size of its struct is unknown",
                field.name()
            ))),
        }
    }

    /// How many of the struct's bytes a script reads and writes.
    fn accessed(&self) -> usize {
        self.size.min(size_of::<u32>())
    }

    /// The whole struct of a static field, which the runtime copies out and
    /// in at its full size, in words for its alignment.
    ///
    /// # Safety
    /// The field is static.
    unsafe fn load_static(&self) -> Vec<u64> {
        let mut value = vec![0u64; self.size.div_ceil(size_of::<u64>())];
        // SAFETY: the field is static, and `value` has room for its struct.
        unsafe {
            (self.il2cpp.api().il2cpp_field_static_get_value)(
                self.field.as_ptr(),
                value.as_mut_ptr().cast(),
            );
        }
        value
    }

    /// Where the struct of an instance field is in `object`.
    ///
    /// # Safety
    /// `object` is an instance of the field's class.
    unsafe fn address_in(&self, object: rt::Object) -> *mut u8 {
        // SAFETY: the field's offset is within the object.
        unsafe { object.as_ptr().cast::<u8>().add(self.field.offset()) }
    }

    /// The struct's first bytes, as the low ones of the result.
    ///
    /// # Safety
    /// `place` passed [`check_place`] and, for an instance, is an object of
    /// the field's class.
    unsafe fn read(&self, place: Place) -> u32 {
        let mut first = [0u8; size_of::<u32>()];
        let copy = |from: *const u8, first: &mut [u8]| {
            // SAFETY: `from` is the struct, of at least as many bytes.
            unsafe { std::ptr::copy_nonoverlapping(from, first.as_mut_ptr(), self.accessed()) };
        };
        match place {
            Place::Instance(object) if !self.field.is_static() => {
                // SAFETY: the caller vouches for the object.
                copy(unsafe { self.address_in(object) }, &mut first);
            }
            Place::Instance(_) | Place::Static => {
                // SAFETY: the field is static: `check_place` saw to it.
                let value = unsafe { self.load_static() };
                copy(value.as_ptr().cast(), &mut first);
            }
        }
        u32::from_le_bytes(first)
    }

    /// Writes the low bytes of `bits` over the struct's first ones, and
    /// leaves the rest of it.
    ///
    /// # Safety
    /// As for [`read`](Self::read).
    unsafe fn write(&self, place: Place, bits: u32) {
        let first = bits.to_le_bytes();
        let copy = |to: *mut u8| {
            // SAFETY: `to` is the struct, of at least as many bytes.
            unsafe { std::ptr::copy_nonoverlapping(first.as_ptr(), to, self.accessed()) };
        };
        match place {
            Place::Instance(object) if !self.field.is_static() => {
                // SAFETY: the caller vouches for the object.
                copy(unsafe { self.address_in(object) });
            }
            Place::Instance(_) | Place::Static => {
                // SAFETY: the field is static: `check_place` saw to it.
                let mut value = unsafe { self.load_static() };
                copy(value.as_mut_ptr().cast());
                // SAFETY: as for the load; `value` is a whole struct.
                unsafe {
                    (self.il2cpp.api().il2cpp_field_static_set_value)(
                        self.field.as_ptr(),
                        value.as_mut_ptr().cast(),
                    );
                }
            }
        }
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
        FieldStorage::Scalar(scalar) => {
            let bits = match scalar.width() {
                1 => u64::from(unsafe { load::<u8>(field, place) }),
                2 => u64::from(unsafe { load::<u16>(field, place) }),
                4 => u64::from(unsafe { load::<u32>(field, place) }),
                _ => unsafe { load::<u64>(field, place) },
            };
            Ok(scalar.decode(bits))
        }
        FieldStorage::Reference => {
            let object: rt::Object = unsafe { load(field, place) };
            into_value(cx, XurUnityObject::from_obj(object))
        }
        FieldStorage::Struct(value) => {
            Ok(Scalar::I32.decode(u64::from(unsafe { value.read(place) })))
        }
    }
}

fn write_field(field: &rt::Field, place: Place, value: &Value) -> Result<(), RuntimeError> {
    check_place(field, place)?;
    let encode = |scalar: Scalar| {
        scalar
            .encode(value)
            .map_err(|e| RuntimeError::new(format!("field `{}`: {}", field.name(), e.message())))
    };
    // SAFETY (each write): as for the reads in `read_field`.
    match field_storage(field)? {
        FieldStorage::Scalar(scalar) => {
            let bits = encode(scalar)?;
            match scalar.width() {
                1 => unsafe { store(field, place, bits as u8) },
                2 => unsafe { store(field, place, bits as u16) },
                4 => unsafe { store(field, place, bits as u32) },
                _ => unsafe { store(field, place, bits) },
            }
        }
        FieldStorage::Reference => {
            let Value::Native(native) = value else {
                return Err(RuntimeError::new("expected an Object"));
            };
            let object = native
                .with(|o: &XurUnityObject| o.obj())
                .ok_or_else(|| RuntimeError::new("expected an Object"))?;
            unsafe { store(field, place, object) };
        }
        FieldStorage::Struct(stored) => {
            let bits = encode(Scalar::I32)?;
            unsafe { stored.write(place, bits as u32) };
        }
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
