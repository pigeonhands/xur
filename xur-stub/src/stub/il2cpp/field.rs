//! Field reads and writes, instance and static, by Il2Cpp element type.

use std::ffi::c_void;
use std::sync::OnceLock;

use hao_il2cpp_runtime::{self as rt, Il2Cpp};
use xur_runtime::convert::into_value;
use xur_runtime::registry::{ModuleBuilder, RawSig};
use xur_runtime::{RuntimeError, TypeDesc, Value};

use super::extract_field;
use super::extract_object;
use super::types::{XurUnityField, XurUnityObject};

// ---------------------------------------------------------------------------
// Static-field API — not in hao's Api struct, loaded from the game binary.
// GameAssembly.so/dll exports all il2cpp_* symbols; hao's Api struct omits
// these two, so we resolve them at runtime via libloading.
// ---------------------------------------------------------------------------

pub(super) type StaticGetFn = unsafe extern "C" fn(field: *mut c_void, value: *mut c_void);
pub(super) type StaticSetFn = unsafe extern "C" fn(field: *mut c_void, value: *const c_void);

pub(super) struct StaticApi {
    get: StaticGetFn,
    set: StaticSetFn,
}

pub(super) static STATIC_API: OnceLock<Option<StaticApi>> = OnceLock::new();

pub(super) fn static_api() -> Option<&'static StaticApi> {
    STATIC_API
        .get_or_init(|| {
            let path = rt::loaded_game_assembly()?;
            let lib = unsafe { libloading::Library::new(&path) }.ok()?;
            let get: libloading::Symbol<StaticGetFn> =
                unsafe { lib.get(b"il2cpp_field_static_get_value") }.ok()?;
            let set: libloading::Symbol<StaticSetFn> =
                unsafe { lib.get(b"il2cpp_field_static_set_value") }.ok()?;
            let api = StaticApi {
                get: *get,
                set: *set,
            };
            // The game assembly stays loaded for the process lifetime.
            std::mem::forget(lib);
            Some(api)
        })
        .as_ref()
}

// ---------------------------------------------------------------------------
// Field read/write helpers — dispatch on the Il2Cpp element type
// ---------------------------------------------------------------------------

use rt::ElementType;

pub(super) fn read_instance_field(
    cx: &mut dyn xur_runtime::registry::Context,
    field: &rt::Field,
    object: rt::Object,
) -> Result<Value, RuntimeError> {
    let elem = field.element_type();
    match elem {
        ElementType::Boolean => {
            let v: bool = unsafe { field.read(object) };
            Ok(Value::Bool(v))
        }
        ElementType::I1 => {
            let v: i8 = unsafe { field.read(object) };
            Ok(Value::Int(v.into()))
        }
        ElementType::U1 => {
            let v: u8 = unsafe { field.read(object) };
            Ok(Value::Int(v.into()))
        }
        ElementType::I2 => {
            let v: i16 = unsafe { field.read(object) };
            Ok(Value::Int(v.into()))
        }
        ElementType::U2 => {
            let v: u16 = unsafe { field.read(object) };
            Ok(Value::Int(v.into()))
        }
        ElementType::I4 => {
            let v: i32 = unsafe { field.read(object) };
            Ok(Value::Int(v.into()))
        }
        ElementType::U4 => {
            let v: u32 = unsafe { field.read(object) };
            Ok(Value::Int(v.into()))
        }
        ElementType::I8 => {
            let v: i64 = unsafe { field.read(object) };
            Ok(Value::Int(v.into()))
        }
        ElementType::U8 => {
            let v: u64 = unsafe { field.read(object) };
            Ok(Value::Int(v.into()))
        }
        ElementType::R4 => {
            let v: f32 = unsafe { field.read(object) };
            Ok(Value::Float(v.into()))
        }
        ElementType::R8 => {
            let v: f64 = unsafe { field.read(object) };
            Ok(Value::Float(v.into()))
        }
        ElementType::String
        | ElementType::Class
        | ElementType::Object
        | ElementType::GenericInst
        | ElementType::SzArray => {
            let v: rt::Object = unsafe { field.read(object) };
            Ok(into_value(cx, XurUnityObject::from_obj(v))?)
        }
        ElementType::ValueType => {
            let il2cpp_r = Il2Cpp::get().unwrap();
            let api = il2cpp_r.api();
            let ty = unsafe { (api.il2cpp_field_get_type)(field.as_ptr()) };
            let class = unsafe { (api.il2cpp_type_get_class_or_element_class)(ty) };
            if !class.is_null() && unsafe { (api.il2cpp_class_is_enum)(class) } {
                let base_ty = unsafe { (api.il2cpp_class_enum_basetype)(class) };
                let base_elem = unsafe { (api.il2cpp_type_get_type)(base_ty) };
                return read_instance_field_by_elem(field, object, ElementType::from(base_elem));
            }
            let v: i32 = unsafe { field.read(object) };
            Ok(Value::Int(v.into()))
        }
        _ => Err(RuntimeError::new(format!(
            "unsupported field type (element {elem})",
        ))),
    }
}

pub(super) fn read_instance_field_by_elem(
    field: &rt::Field,
    object: rt::Object,
    elem: ElementType,
) -> Result<Value, RuntimeError> {
    match elem {
        ElementType::I1 => Ok(Value::Int(unsafe { field.read::<i8>(object) }.into())),
        ElementType::U1 => Ok(Value::Int(unsafe { field.read::<u8>(object) }.into())),
        ElementType::I2 => Ok(Value::Int(unsafe { field.read::<i16>(object) }.into())),
        ElementType::U2 => Ok(Value::Int(unsafe { field.read::<u16>(object) }.into())),
        ElementType::I4 => Ok(Value::Int(unsafe { field.read::<i32>(object) }.into())),
        ElementType::U4 => Ok(Value::Int(unsafe { field.read::<u32>(object) }.into())),
        ElementType::I8 => Ok(Value::Int(unsafe { field.read::<i64>(object) }.into())),
        ElementType::U8 => Ok(Value::Int(unsafe { field.read::<u64>(object) }.into())),
        _ => Ok(Value::Int(unsafe { field.read::<i32>(object) }.into())),
    }
}

pub(super) fn write_instance_field(
    field: &rt::Field,
    object: rt::Object,
    value: &Value,
) -> Result<(), RuntimeError> {
    let elem = field.element_type();
    match (elem, value) {
        (ElementType::Boolean, Value::Bool(v)) => unsafe { field.write(object, *v) },
        (ElementType::I1, Value::Int(v)) => unsafe { field.write(object, v.to_i128() as i8) },
        (ElementType::U1, Value::Int(v)) => unsafe { field.write(object, v.to_i128() as u8) },
        (ElementType::I2, Value::Int(v)) => unsafe { field.write(object, v.to_i128() as i16) },
        (ElementType::U2, Value::Int(v)) => unsafe { field.write(object, v.to_i128() as u16) },
        (ElementType::I4, Value::Int(v)) => unsafe { field.write(object, v.to_i128() as i32) },
        (ElementType::U4, Value::Int(v)) => unsafe { field.write(object, v.to_i128() as u32) },
        (ElementType::I8, Value::Int(v)) => unsafe { field.write(object, v.to_i128() as i64) },
        (ElementType::U8, Value::Int(v)) => unsafe { field.write(object, v.to_i128() as u64) },
        (ElementType::R4, Value::Float(v)) => unsafe { field.write(object, v.as_f32()) },
        (ElementType::R4, Value::Int(v)) => unsafe { field.write(object, v.as_f64() as f32) },
        (ElementType::R8, Value::Float(v)) => unsafe { field.write(object, v.as_f64()) },
        (ElementType::R8, Value::Int(v)) => unsafe { field.write(object, v.as_f64()) },
        (ElementType::Boolean, Value::Int(v)) => unsafe { field.write(object, !v.is_zero()) },
        (
            ElementType::String
            | ElementType::Class
            | ElementType::Object
            | ElementType::GenericInst
            | ElementType::SzArray,
            Value::Native(n),
        ) => {
            if let Some(obj) = n.with(|o: &XurUnityObject| o.obj()) {
                unsafe { field.write(object, obj) };
            } else {
                return Err(RuntimeError::new("expected an Object"));
            }
        }
        (ElementType::ValueType, Value::Int(v)) => unsafe {
            field.write(object, v.to_i128() as i32)
        },
        _ => {
            return Err(RuntimeError::new(format!(
                "cannot write value to field with element type {elem}",
            )));
        }
    }
    Ok(())
}

pub(super) fn read_static_field(
    cx: &mut dyn xur_runtime::registry::Context,
    field: &rt::Field,
) -> Result<Value, RuntimeError> {
    let api = static_api()
        .ok_or_else(|| RuntimeError::new("il2cpp_field_static_get_value not available"))?;

    let elem = field.element_type();
    match elem {
        ElementType::Boolean => {
            let mut v: bool = false;
            unsafe { (api.get)(field.as_ptr(), &mut v as *mut bool as *mut c_void) };
            Ok(Value::Bool(v))
        }
        ElementType::I4 | ElementType::ValueType => {
            let mut v: i32 = 0;
            unsafe { (api.get)(field.as_ptr(), &mut v as *mut i32 as *mut c_void) };
            Ok(Value::Int(v.into()))
        }
        ElementType::U4 => {
            let mut v: u32 = 0;
            unsafe { (api.get)(field.as_ptr(), &mut v as *mut u32 as *mut c_void) };
            Ok(Value::Int(v.into()))
        }
        ElementType::I8 => {
            let mut v: i64 = 0;
            unsafe { (api.get)(field.as_ptr(), &mut v as *mut i64 as *mut c_void) };
            Ok(Value::Int(v.into()))
        }
        ElementType::R4 => {
            let mut v: f32 = 0.0;
            unsafe { (api.get)(field.as_ptr(), &mut v as *mut f32 as *mut c_void) };
            Ok(Value::Float(v.into()))
        }
        ElementType::R8 => {
            let mut v: f64 = 0.0;
            unsafe { (api.get)(field.as_ptr(), &mut v as *mut f64 as *mut c_void) };
            Ok(Value::Float(v.into()))
        }
        ElementType::String
        | ElementType::Class
        | ElementType::Object
        | ElementType::GenericInst
        | ElementType::SzArray => {
            let mut v: *mut c_void = std::ptr::null_mut();
            unsafe {
                (api.get)(field.as_ptr(), &mut v as *mut *mut c_void as *mut c_void);
            }
            Ok(into_value(cx, XurUnityObject(v as usize))?)
        }
        _ => Err(RuntimeError::new(format!(
            "unsupported static field type (element {elem})",
        ))),
    }
}

pub(super) fn write_static_field(field: &rt::Field, value: &Value) -> Result<(), RuntimeError> {
    let api = static_api()
        .ok_or_else(|| RuntimeError::new("il2cpp_field_static_set_value not available"))?;

    let elem = field.element_type();
    match (elem, value) {
        (ElementType::Boolean, Value::Bool(v)) => unsafe {
            (api.set)(field.as_ptr(), v as *const bool as *const c_void);
        },
        (ElementType::I4 | ElementType::ValueType, Value::Int(v)) => {
            let v = v.to_i128() as i32;
            unsafe { (api.set)(field.as_ptr(), &v as *const i32 as *const c_void) };
        }
        (ElementType::R4, Value::Float(v)) => {
            let v = v.as_f32();
            unsafe { (api.set)(field.as_ptr(), &v as *const f32 as *const c_void) };
        }
        (ElementType::R8, Value::Float(v)) => {
            let v = v.as_f64();
            unsafe { (api.set)(field.as_ptr(), &v as *const f64 as *const c_void) };
        }
        (
            ElementType::String
            | ElementType::Class
            | ElementType::Object
            | ElementType::GenericInst
            | ElementType::SzArray,
            Value::Native(n),
        ) => {
            if let Some(obj) = n.with(|o: &XurUnityObject| o.obj()) {
                let ptr = obj.as_ptr();
                unsafe { (api.set)(field.as_ptr(), &ptr as *const *mut c_void as *const c_void) };
            } else {
                return Err(RuntimeError::new("expected an Object"));
            }
        }
        _ => {
            return Err(RuntimeError::new(format!(
                "cannot write value to static field with element type {elem}",
            )));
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
                read_instance_field(cx, &field, object)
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
                write_instance_field(&field, object, value)?;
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
                read_static_field(cx, &field)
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
                write_static_field(&field, value)?;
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
