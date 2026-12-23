//! Field reads and writes, instance and static, by what the field's type is
//! to managed code (see [`native_value`](super::native_value)).

use hao_il2cpp_runtime::{self as rt, NativeKind};
use hooking::native::Value as NativeValue;
use xur_runtime::registry::{Context, ModuleBuilder, RawSig};
use xur_runtime::{RuntimeError, TypeDesc, Value};

use super::extract_field;
use super::extract_object;
use super::native_value;
use super::rt_err;
use super::types::{XurUnityField, XurUnityObject};

/// Reads `field` of `object`, or of the class for a static field. `None` for
/// the object is the class's own.
fn read_field(
    cx: &mut dyn Context,
    field: &rt::Field,
    object: Option<rt::Object>,
) -> Result<Value, RuntimeError> {
    super::started::attached_runtime().map_err(RuntimeError::new)?;
    let (_, kind) = field.value_type().map_err(rt_err)?;
    // SAFETY: the script vouches the object is an instance of the field's
    // class, and the thread was just attached.
    let value = unsafe { field.read_value(object) }.map_err(rt_err)?;
    native_value::to_script(cx, &value, kind)
}

/// Writes `value` to `field` of `object`, or of the class for a static field.
fn write_field(
    field: &rt::Field,
    object: Option<rt::Object>,
    value: &Value,
) -> Result<(), RuntimeError> {
    super::started::attached_runtime().map_err(RuntimeError::new)?;
    let (native_type, kind) = field.value_type().map_err(rt_err)?;
    let named = |error: RuntimeError| {
        RuntimeError::new(format!("field `{}`: {}", field.name(), error.message()))
    };
    let stored = match kind {
        NativeKind::Object => {
            let Value::Native(native) = value else {
                return Err(RuntimeError::new("expected an Object"));
            };
            let written = native
                .with(|value: &XurUnityObject| value.obj())
                .ok_or_else(|| RuntimeError::new("expected an Object"))?;
            // SAFETY: as in `read_field`; the script vouches that the value
            // is of the field's type, and holds it.
            return unsafe { field.write_object(object, written) }.map_err(rt_err);
        }
        NativeKind::Struct => {
            // SAFETY: as in `read_field`.
            match unsafe { field.read_value(object) }.map_err(rt_err)? {
                NativeValue::Struct(stored) => {
                    native_value::with_first_bits(&stored, value).map_err(named)?
                }
                other => native_value::number(value, &other.ty(), kind).map_err(named)?,
            }
        }
        NativeKind::Boolean
        | NativeKind::Integer
        | NativeKind::Float
        | NativeKind::Address
        | NativeKind::Nothing => native_value::number(value, &native_type, kind).map_err(named)?,
    };
    // SAFETY: as in `read_field`; a number, or the struct that was there but
    // for the bits the script gave.
    unsafe { field.write_value(object, &stored) }.map_err(rt_err)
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
                read_field(cx, &field, Some(object))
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
                write_field(&field, Some(object), value)?;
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
                read_field(cx, &field, None)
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
                write_field(&field, None, value)?;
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
