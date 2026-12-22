//! `std::stub::il2cpp` — runtime Il2Cpp access for game mods.
//!
//! Exposes class lookup, field read/write (instance and static), and
//! method invocation through the live Il2Cpp runtime.
//!
//! ```text
//! let il2cpp = std::stub::il2cpp::loaded()?;
//! let cls = il2cpp.class("Assembly-CSharp", "Assets.Scripts.Actors.Player", "MyPlayer")?;
//! let player = cls.static_field("Instance");
//! cls.field("isInvincible").write(player, true);
//! ```

use std::ffi::c_void;
use std::sync::{Mutex, OnceLock};

#[cfg(feature = "il2cpp-unity")]
mod bindings;
#[cfg(feature = "il2cpp-unity")]
mod dispatch;
mod proxy;
mod runtime;
#[cfg(any(feature = "egui", feature = "il2cpp-unity"))]
mod unity;

use facet::Facet;
use hao_il2cpp_runtime::{self as rt, Il2Cpp};
use xur_runtime::convert::{ConvertCx, into_value};
use xur_runtime::desc::{Any, ListOf};
use xur_runtime::registry::RawSig;
use xur_runtime::{Dyn, FloatValue, Raise, Registry, RuntimeError, TypeDesc, Value};

// ---------------------------------------------------------------------------
// Static-field API — not in hao's Api struct, loaded from the game binary.
// GameAssembly.so/dll exports all il2cpp_* symbols; hao's Api struct omits
// these two, so we resolve them at runtime via libloading.
// ---------------------------------------------------------------------------

type StaticGetFn = unsafe extern "C" fn(field: *mut c_void, value: *mut c_void);
type StaticSetFn = unsafe extern "C" fn(field: *mut c_void, value: *const c_void);

struct StaticApi {
    get: StaticGetFn,
    set: StaticSetFn,
}

static STATIC_API: OnceLock<Option<StaticApi>> = OnceLock::new();

fn static_api() -> Option<&'static StaticApi> {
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
// Opaque wrappers
// ---------------------------------------------------------------------------

#[derive(Facet, Clone)]
#[facet(opaque)]
struct XurUnitySdk;

impl std::fmt::Display for XurUnitySdk {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Il2Cpp")
    }
}

#[derive(Facet, Clone)]
#[facet(opaque)]
struct XurUnityClass(usize); // rt::Class doesn't impl Clone, store the raw pointer

unsafe impl Send for XurUnityClass {}
unsafe impl Sync for XurUnityClass {}

impl XurUnityClass {
    fn new(class: &rt::Class) -> Self {
        Self(class.as_ptr() as usize)
    }

    fn class(&self) -> rt::Class {
        // Reconstruct the Class from its pointer.
        // SAFETY: Il2Cpp class pointers are valid for the process lifetime.
        let il2cpp = Il2Cpp::get().unwrap();
        // We need to reconstruct a Class from the raw pointer.
        // Since Class { il2cpp, ptr } is the layout, and the fields are
        // an &'static Il2Cpp and a Ptr, we can reconstruct it.
        unsafe { std::mem::transmute((il2cpp as *const Il2Cpp, self.0 as *mut c_void)) }
    }
}

impl std::fmt::Display for XurUnityClass {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let class = self.class();
        write!(f, "Class({}.{})", class.namespace(), class.name())
    }
}

#[derive(Facet, Clone)]
#[facet(opaque)]
struct XurUnityField(usize); // rt::Field raw pointer

unsafe impl Send for XurUnityField {}
unsafe impl Sync for XurUnityField {}

impl XurUnityField {
    fn new(field: &rt::Field) -> Self {
        Self(field.as_ptr() as usize)
    }

    fn field(&self) -> rt::Field {
        let il2cpp = Il2Cpp::get().unwrap();
        unsafe { std::mem::transmute((il2cpp as *const Il2Cpp, self.0 as *mut c_void)) }
    }
}

impl std::fmt::Display for XurUnityField {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let field = self.field();
        write!(f, "Field({})", field.name())
    }
}

#[derive(Facet, Clone)]
#[facet(opaque)]
struct XurUnityMethod(usize); // rt::Method raw pointer

unsafe impl Send for XurUnityMethod {}
unsafe impl Sync for XurUnityMethod {}

impl XurUnityMethod {
    fn new(method: &rt::Method) -> Self {
        Self(method.as_ptr() as usize)
    }

    fn method(&self) -> rt::Method {
        let il2cpp = Il2Cpp::get().unwrap();
        unsafe { std::mem::transmute((il2cpp as *const Il2Cpp, self.0 as *mut c_void)) }
    }
}

impl std::fmt::Display for XurUnityMethod {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let method = self.method();
        write!(f, "Method({})", method.name())
    }
}

#[derive(Facet, Clone)]
#[facet(opaque)]
struct XurUnityImage(usize); // rt::Image raw pointer (the Il2CppImage*)

unsafe impl Send for XurUnityImage {}
unsafe impl Sync for XurUnityImage {}

impl XurUnityImage {
    fn new(image: &rt::Image) -> Self {
        // Image { il2cpp, ptr } — same layout as Class.
        let (_, ptr): (&Il2Cpp, *mut c_void) = unsafe { std::mem::transmute_copy(image) };
        Self(ptr as usize)
    }

    fn image(&self) -> rt::Image {
        let il2cpp = Il2Cpp::get().unwrap();
        unsafe { std::mem::transmute((il2cpp as *const Il2Cpp, self.0 as *mut c_void)) }
    }
}

impl std::fmt::Display for XurUnityImage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let image = self.image();
        write!(f, "Image({})", image.name())
    }
}

#[derive(Facet, Clone)]
#[facet(opaque)]
struct XurVoidBlockHook(&'static std::sync::atomic::AtomicBool);

unsafe impl Send for XurVoidBlockHook {}
unsafe impl Sync for XurVoidBlockHook {}

impl std::fmt::Display for XurVoidBlockHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "VoidBlockHook(blocked={})",
            self.0.load(std::sync::atomic::Ordering::Relaxed)
        )
    }
}

/// The context object passed to a `method.hook()` callback in script.
/// Created per-call. Arg values are cloned; the register pointers are
/// only valid for the duration of the callback.
#[derive(Facet, Clone)]
#[facet(opaque)]
struct XurHookContext {
    args: Vec<(String, Value)>,
    modified: std::sync::Arc<Mutex<Vec<(usize, Value)>>>,
    signature: String,
    // For ctx.call() — raw pointers to the trampoline's saved registers.
    // Valid only during the dispatch callback.
    original: usize,
    int_regs: *mut u64,
    sse_regs: *mut [u8; 16],
    params: Vec<rt::GenericParam>,
    return_element: i32,
    handle: xur_vm::SharedHandle,
    /// What `ctx.call()` returned, once it has run the original: the hook
    /// then never lets the original run again.
    returned: std::sync::Arc<Mutex<Option<hooking::ReturnValue>>>,
}

unsafe impl Send for XurHookContext {}
unsafe impl Sync for XurHookContext {}

impl std::fmt::Display for XurHookContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "HookContext({})", self.signature)
    }
}

#[derive(Facet, Clone, Copy)]
#[facet(opaque)]
pub(crate) struct XurUnityObject(usize); // Object raw pointer

unsafe impl Send for XurUnityObject {}
unsafe impl Sync for XurUnityObject {}

impl XurUnityObject {
    pub(crate) fn from_obj(obj: rt::Object) -> Self {
        Self(obj.as_ptr() as usize)
    }

    pub(crate) fn obj(&self) -> rt::Object {
        // SAFETY: the address is null, one the runtime gave the script, or one
        // the script vouches is a live managed object.
        unsafe { rt::Object::from_ptr(self.0 as *mut c_void) }
    }
}

impl std::fmt::Display for XurUnityObject {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.0 == 0 {
            write!(f, "Object(null)")
        } else {
            write!(f, "Object(0x{:x})", self.0)
        }
    }
}

// ---------------------------------------------------------------------------
// Field read/write helpers — dispatch on the Il2Cpp element type
// ---------------------------------------------------------------------------

use rt::ElementType;

fn read_instance_field(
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

fn read_instance_field_by_elem(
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

fn write_instance_field(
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

fn read_static_field(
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

fn write_static_field(field: &rt::Field, value: &Value) -> Result<(), RuntimeError> {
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

// ---------------------------------------------------------------------------
// Invoke helpers
// ---------------------------------------------------------------------------

fn ensure_thread_attached() {
    thread_local! {
        static ATTACHED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    ATTACHED.with(|a| {
        if !a.get()
            && let Ok(il2cpp) = Il2Cpp::loaded()
        {
            il2cpp.attach_thread();
            a.set(true);
        }
    });
}

/// A recoverable il2cpp error. Match it as `Err(il2cpp::Error::NotLoaded)`.
#[derive(Clone, facet::Facet)]
#[repr(C)]
pub enum Error {
    /// il2cpp is not loaded yet.
    NotLoaded,
    /// A hook operation failed, with its message.
    HookFailed(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::NotLoaded => f.write_str("il2cpp not loaded"),
            Error::HookFailed(m) => write!(f, "hook failed: {m}"),
        }
    }
}

fn rt_err(e: rt::Error) -> RuntimeError {
    RuntimeError::new(e.to_string())
}

fn xur_result(cx: &dyn xur_runtime::registry::Context, value: Result<Value, String>) -> Value {
    let lang = cx.lang();
    match value {
        Ok(v) => Value::adt(lang.ok, vec![v]),
        Err(msg) => Value::adt(lang.err, vec![Value::str(&msg)]),
    }
}

/// Core invoke logic shared by `invoke` and `invoke_on_main`.
fn do_invoke(
    cx: &dyn ConvertCx,
    method_ptr: usize,
    this_ptr: usize,
    call_args: &[Value],
) -> Result<Value, RuntimeError> {
    ensure_thread_attached();
    let il2cpp = Il2Cpp::loaded().map_err(rt_err)?;
    let api = il2cpp.api();

    let method_raw = method_ptr as *mut c_void;
    let this_raw = this_ptr as *mut c_void;

    let mut arg_storage: Vec<i64> = Vec::new();
    let mut invoke_args: Vec<*mut c_void> = Vec::new();
    for arg in call_args {
        match arg {
            Value::Int(v) => {
                arg_storage.push(v.to_i64().unwrap_or(v.to_i128() as i64));
                invoke_args.push(arg_storage.last().unwrap() as *const i64 as *mut c_void);
            }
            Value::Float(v) => {
                arg_storage.push(v.as_f64().to_bits() as i64);
                invoke_args.push(arg_storage.last().unwrap() as *const i64 as *mut c_void);
            }
            Value::Bool(v) => {
                arg_storage.push(*v as i64);
                invoke_args.push(arg_storage.last().unwrap() as *const i64 as *mut c_void);
            }
            Value::Native(n) => {
                if let Some(obj) = n.with(|o: &XurUnityObject| o.obj()) {
                    invoke_args.push(obj.as_ptr());
                } else {
                    invoke_args.push(std::ptr::null_mut());
                }
            }
            _ => invoke_args.push(std::ptr::null_mut()),
        }
    }

    let args_ptr = if invoke_args.is_empty() {
        std::ptr::null_mut()
    } else {
        invoke_args.as_mut_ptr()
    };

    let mut exception: *mut c_void = std::ptr::null_mut();
    let result =
        unsafe { (api.il2cpp_runtime_invoke)(method_raw, this_raw, args_ptr, &mut exception) };

    if !exception.is_null() {
        let msg = unsafe { il2cpp.exception_message(exception) };
        return Err(RuntimeError::new(msg));
    }

    if result.is_null() {
        return into_value(cx, XurUnityObject(0));
    }

    let ret_type = unsafe { (api.il2cpp_method_get_return_type)(method_raw) };
    let ret_elem = ElementType::from(unsafe { (api.il2cpp_type_get_type)(ret_type) });
    unmarshal_invoke_result(cx, api, result, ret_elem)
}

fn unmarshal_invoke_result(
    cx: &dyn ConvertCx,
    api: &rt::Api,
    result: *mut c_void,
    ret_elem: ElementType,
) -> Result<Value, RuntimeError> {
    match ret_elem {
        ElementType::Void => Ok(Value::Unit),
        ElementType::Boolean => {
            let ptr = unsafe { (api.il2cpp_object_unbox)(result) };
            Ok(Value::Bool(unsafe { *(ptr as *const bool) }))
        }
        ElementType::I1 => {
            let ptr = unsafe { (api.il2cpp_object_unbox)(result) };
            Ok(Value::Int(unsafe { *(ptr as *const i8) }.into()))
        }
        ElementType::U1 => {
            let ptr = unsafe { (api.il2cpp_object_unbox)(result) };
            Ok(Value::Int(unsafe { *(ptr as *const u8) }.into()))
        }
        ElementType::I2 => {
            let ptr = unsafe { (api.il2cpp_object_unbox)(result) };
            Ok(Value::Int(unsafe { *(ptr as *const i16) }.into()))
        }
        ElementType::U2 => {
            let ptr = unsafe { (api.il2cpp_object_unbox)(result) };
            Ok(Value::Int(unsafe { *(ptr as *const u16) }.into()))
        }
        ElementType::I4 | ElementType::ValueType => {
            let ptr = unsafe { (api.il2cpp_object_unbox)(result) };
            Ok(Value::Int(unsafe { *(ptr as *const i32) }.into()))
        }
        ElementType::U4 => {
            let ptr = unsafe { (api.il2cpp_object_unbox)(result) };
            Ok(Value::Int(unsafe { *(ptr as *const u32) }.into()))
        }
        ElementType::I8 => {
            let ptr = unsafe { (api.il2cpp_object_unbox)(result) };
            Ok(Value::Int(unsafe { *(ptr as *const i64) }.into()))
        }
        ElementType::U8 => {
            let ptr = unsafe { (api.il2cpp_object_unbox)(result) };
            Ok(Value::Int(unsafe { *(ptr as *const u64) }.into()))
        }
        ElementType::R4 => {
            let ptr = unsafe { (api.il2cpp_object_unbox)(result) };
            Ok(Value::Float(unsafe { *(ptr as *const f32) }.into()))
        }
        ElementType::R8 => {
            let ptr = unsafe { (api.il2cpp_object_unbox)(result) };
            Ok(Value::Float(unsafe { *(ptr as *const f64) }.into()))
        }
        _ => into_value(cx, XurUnityObject(result as usize)),
    }
}

// ---------------------------------------------------------------------------
// Generic hook marshalling
// ---------------------------------------------------------------------------

#[cfg(target_arch = "x86_64")]
fn marshal_arg(
    cx: &dyn ConvertCx,
    regs: &hooking::SavedRegs,
    param: &rt::GenericParam,
) -> Result<Value, RuntimeError> {
    use rt::element;
    match param.slot {
        rt::ParamSlot::IntReg(i) => {
            let raw = regs.read_int(i);
            match param.type_info.element {
                element::VOID => Ok(Value::Unit),
                element::BOOLEAN => Ok(Value::Bool(raw != 0)),
                element::I1 => Ok(Value::Int((raw as i8).into())),
                element::U1 => Ok(Value::Int((raw as u8).into())),
                element::I2 => Ok(Value::Int((raw as i16).into())),
                element::U2 => Ok(Value::Int((raw as u16).into())),
                element::I4 => Ok(Value::Int((raw as i32).into())),
                element::U4 => Ok(Value::Int((raw as u32).into())),
                element::I8 => Ok(Value::Int((raw as i64).into())),
                element::U8 => Ok(Value::Int(raw.into())),
                element::R4 => Ok(Value::Float(f32::from_bits(raw as u32).into())),
                element::R8 => Ok(Value::Float(f64::from_bits(raw).into())),
                element::STRING
                | element::CLASS
                | element::OBJECT
                | element::GENERICINST
                | element::SZARRAY
                | element::ARRAY => into_value(cx, XurUnityObject(raw as usize)),
                _ => Ok(Value::int(raw as i64)),
            }
        }
        rt::ParamSlot::FloatReg(i) => match param.type_info.element {
            element::R4 => Ok(Value::Float(regs.read_f32(i).into())),
            _ => Ok(Value::Float(regs.read_f64(i).into())),
        },
        rt::ParamSlot::Stack { offset } => Err(RuntimeError::new(format!(
            "parameter `{}` is passed on the stack (offset {offset}), not in a saved register",
            param.name
        ))),
        other => Err(RuntimeError::new(format!(
            "parameter `{}` is passed in an unsupported slot: {other:?}",
            param.name
        ))),
    }
}

#[cfg(target_arch = "x86_64")]
fn write_arg_to_regs(regs: &hooking::SavedRegs, param: &rt::GenericParam, val: &Value) {
    match param.slot {
        rt::ParamSlot::IntReg(i) => {
            let raw: u64 = match val {
                Value::Bool(b) => *b as u64,
                Value::Int(n) => n.to_i128() as u64,
                Value::Float(f) => f.as_f64() as u64,
                Value::Native(n) => n.with(|o: &XurUnityObject| o.0 as u64).unwrap_or(0),
                _ => return,
            };
            regs.write_int(i, raw);
        }
        rt::ParamSlot::FloatReg(i) => match val {
            Value::Float(f) => {
                if param.type_info.element == rt::element::R4 {
                    regs.write_f32(i, f.as_f32());
                } else {
                    regs.write_f64(i, f.as_f64());
                }
            }
            Value::Int(n) => {
                if param.type_info.element == rt::element::R4 {
                    regs.write_f32(i, n.as_f64() as f32);
                } else {
                    regs.write_f64(i, n.as_f64());
                }
            }
            _ => {}
        },
        rt::ParamSlot::Stack { offset } => tracing::error!(
            "parameter `{}` is passed on the stack (offset {offset}): not rewritten",
            param.name
        ),
        other => tracing::error!(
            "parameter `{}` is passed in an unsupported slot ({other:?}): not rewritten",
            param.name
        ),
    }
}

/// The register a method with this managed return type returns in.
#[cfg(target_arch = "x86_64")]
fn return_class(return_element: i32) -> hooking::ReturnClass {
    use rt::element;
    match return_element {
        element::VOID => hooking::ReturnClass::Void,
        element::R4 => hooking::ReturnClass::F32,
        element::R8 => hooking::ReturnClass::F64,
        element::STRING
        | element::CLASS
        | element::OBJECT
        | element::GENERICINST
        | element::SZARRAY
        | element::ARRAY => hooking::ReturnClass::Ptr,
        _ => hooking::ReturnClass::Int,
    }
}

/// A hook's override value as the method's return value: numbers convert to
/// its return class (an `f32` stays an `f32` in `xmm0`), an object returns its
/// pointer, and `Skip` or `()` return zero. Fails for a return class with no
/// register known here.
#[cfg(target_arch = "x86_64")]
fn value_to_return(val: Value, return_element: i32) -> Result<hooking::ReturnValue, String> {
    use hooking::{ReturnClass, ReturnValue};
    let class = return_class(return_element);
    let unsupported = |class: ReturnClass| format!("unsupported return class {class:?}");
    let int = |n: u64| match class {
        ReturnClass::Ptr => Ok(ReturnValue::Ptr(n as usize)),
        ReturnClass::Void | ReturnClass::Int | ReturnClass::F32 | ReturnClass::F64 => {
            Ok(ReturnValue::Int(n))
        }
        other => Err(unsupported(other)),
    };
    match val {
        Value::Unit => int(0),
        Value::Bool(b) => int(b as u64),
        Value::Int(i) => match class {
            ReturnClass::F32 => Ok(ReturnValue::F32(i.as_f64() as f32)),
            ReturnClass::F64 => Ok(ReturnValue::F64(i.as_f64())),
            ReturnClass::Void | ReturnClass::Int | ReturnClass::Ptr => int(i.to_i128() as u64),
            other => Err(unsupported(other)),
        },
        Value::Float(f) => match class {
            ReturnClass::F32 => Ok(ReturnValue::F32(f.as_f32())),
            ReturnClass::Void | ReturnClass::Int | ReturnClass::Ptr | ReturnClass::F64 => {
                Ok(ReturnValue::F64(f.as_f64()))
            }
            other => Err(unsupported(other)),
        },
        Value::Native(ref n) => match n.with(|o: &XurUnityObject| o.0 as u64) {
            Some(ptr) => int(ptr),
            // `Skip`, or another native value: return zero.
            None => int(0),
        },
        _ => int(0),
    }
}

/// Interprets the hook callback's return value: `Some(v)` overrides the
/// return with `v`; `None` (or a bare `()`) lets the original run — or, if
/// the hook already ran it with `ctx.call()`, returns what that returned.
#[cfg(target_arch = "x86_64")]
fn interpret_hook_result(
    result: Value,
    return_element: i32,
    lang: &xur_resolve::LangItems,
    returned: Option<hooking::ReturnValue>,
) -> hooking::DispatchResult {
    let pass_through = || pass_through_after(returned);
    // An override that can't be returned leaves the call to the original.
    let override_with = |value: Value| match value_to_return(value, return_element) {
        Ok(value) => value.into_dispatch(),
        Err(why) => {
            tracing::error!("hook override: {why}");
            pass_through()
        }
    };
    if let Value::Adt(ref adt) = result {
        if adt.ctor == lang.none {
            return pass_through();
        }
        if adt.ctor == lang.some {
            let inner = adt.fields.first().cloned().unwrap_or(Value::Unit);
            return override_with(inner);
        }
    }
    // Backwards compat: bare Unit still means passthrough
    if matches!(result, Value::Unit) {
        return pass_through();
    }
    override_with(result)
}

/// Passing through: the original runs, unless the hook already ran it with
/// `ctx.call()`, in which case that result is returned (it never runs twice).
#[cfg(target_arch = "x86_64")]
fn pass_through_after(returned: Option<hooking::ReturnValue>) -> hooking::DispatchResult {
    returned
        .map(hooking::ReturnValue::into_dispatch)
        .unwrap_or(hooking::DispatchResult::Passthrough)
}

/// The original's return value as a xur value, by the managed return type.
/// Fails for a return value of a kind not known here.
#[cfg(target_arch = "x86_64")]
fn marshal_call_result(
    cx: &dyn ConvertCx,
    returned: hooking::ReturnValue,
    return_element: i32,
) -> Result<Value, RuntimeError> {
    use hooking::ReturnValue;
    use rt::element;
    let int_val = match returned {
        ReturnValue::Int(n) => n,
        ReturnValue::Ptr(p) => p as u64,
        ReturnValue::Void | ReturnValue::F32(_) | ReturnValue::F64(_) => 0,
        other => {
            return Err(RuntimeError::new(format!(
                "unsupported return value {other:?}"
            )));
        }
    };
    Ok(match (return_element, returned) {
        (_, ReturnValue::Void) => Value::Unit,
        (_, ReturnValue::F32(f)) => Value::Float(FloatValue::F32(f)),
        (_, ReturnValue::F64(f)) => Value::Float(FloatValue::F64(f)),
        (element::BOOLEAN, _) => Value::Bool(int_val != 0),
        (element::I1, _) => Value::Int((int_val as i8).into()),
        (element::U1, _) => Value::Int((int_val as u8).into()),
        (element::I2, _) => Value::Int((int_val as i16).into()),
        (element::U2, _) => Value::Int((int_val as u16).into()),
        (element::I4 | element::VALUETYPE, _) => Value::Int((int_val as i32).into()),
        (element::U4, _) => Value::Int((int_val as u32).into()),
        (element::I8, _) => Value::Int((int_val as i64).into()),
        (element::U8, _) => Value::Int(int_val.into()),
        (_, ReturnValue::Ptr(p)) => {
            into_value(cx, XurUnityObject(p)).unwrap_or_else(|_| Value::int(p as i64))
        }
        _ => Value::int(int_val as i64),
    })
}

// ---------------------------------------------------------------------------
// Registration
// ---------------------------------------------------------------------------

pub(crate) fn register(registry: &Registry) {
    // The reflected-runtime types module (`std::stub::il2cpp_runtime`) is a
    // submodule of this one, so register it here rather than from `stub::`.
    runtime::register(registry);
    // The UnityEngine reflected types + time/egui helpers (`std::stub::il2cpp::unity`).
    #[cfg(any(feature = "egui", feature = "il2cpp-unity"))]
    unity::register(registry);
    // Typed Unity binding classes (`std::stub::il2cpp::bindings`).
    #[cfg(feature = "il2cpp-unity")]
    bindings::register(registry);
    registry.lazy_module("std::stub::il2cpp", |m| {
        m.ty::<Error>();
        #[cfg(feature = "il2cpp-unity")]
        dispatch::register(m);
        m.register_macro("il2cpp_proxy", proxy::Il2CppProxyExpander);

        // --- loaded() ---
        m.raw_function_sig(
            "loaded",
            RawSig::new().returns(result::<XurUnitySdk>()),
            |cx, args| {
                if !args.is_empty() {
                    return Err(RuntimeError::new("`loaded` takes no arguments"));
                }
                match Il2Cpp::loaded() {
                    Ok(_il2cpp) => {
                        ensure_thread_attached();
                        let v = into_value(cx, XurUnitySdk)?;
                        Ok(xur_result(cx, Ok(v)))
                    }
                    Err(e) => Ok(xur_result(cx, Err(e.to_string()))),
                }
            },
        );

        // --- null() ---
        let null = RawSig::new().returns(TypeDesc::of::<XurUnityObject>());
        m.raw_function_sig("null", null, |cx, args| {
            if !args.is_empty() {
                return Err(RuntimeError::new("`null` takes no arguments"));
            }
            into_value(cx, XurUnityObject(0))
        });

        // --- Il2Cpp methods ---
        m.ty_named::<XurUnitySdk>("Runtime")
            .raw_method_sig(
                "class",
                RawSig::new()
                    .param("assembly", TypeDesc::STR)
                    .param("namespace", TypeDesc::STR)
                    .param("name", TypeDesc::STR)
                    .returns(result::<XurUnityClass>()),
                |cx, args| {
                    let [
                        _this,
                        Value::Str(assembly),
                        Value::Str(namespace),
                        Value::Str(name),
                    ] = args
                    else {
                        return Err(RuntimeError::new(
                            "`class` takes (assembly, namespace, name)",
                        ));
                    };
                    let il2cpp = Il2Cpp::loaded().map_err(rt_err)?;
                    match il2cpp.class(assembly, namespace, name) {
                        Ok(cls) => {
                            let v = into_value(cx, XurUnityClass::new(&cls))?;
                            Ok(xur_result(cx, Ok(v)))
                        }
                        Err(e) => Ok(xur_result(cx, Err(e.to_string()))),
                    }
                },
            )
            .raw_method_sig(
                "string",
                RawSig::new()
                    .param("value", TypeDesc::STR)
                    .returns(TypeDesc::of::<XurUnityObject>()),
                |cx, args| {
                    let [_this, Value::Str(value)] = args else {
                        return Err(RuntimeError::new("`string` takes a string"));
                    };
                    let il2cpp = Il2Cpp::loaded().map_err(rt_err)?;
                    match il2cpp.string(value) {
                        Ok(s) => into_value(cx, XurUnityObject::from_obj(s.0)),
                        Err(e) => Err(rt_err(e)),
                    }
                },
            )
            .method(
                "assemblies",
                |_this: &XurUnitySdk| -> Result<Vec<XurUnityImage>, Error> {
                    let il2cpp = Il2Cpp::loaded().map_err(|_| Error::NotLoaded)?;
                    Ok(il2cpp.assemblies().iter().map(XurUnityImage::new).collect())
                },
            );

        // --- Class methods ---
        m.ty_named::<XurUnityClass>("Class")
            .raw_method_sig(
                "field",
                RawSig::new()
                    .param("name", TypeDesc::STR)
                    .returns(result::<XurUnityField>()),
                |cx, args| {
                    let [this, Value::Str(name)] = args else {
                        return Err(RuntimeError::new("`field` takes a field name"));
                    };
                    let Value::Native(obj) = this else {
                        return Err(RuntimeError::new("expected a `Class`"));
                    };
                    let result = obj
                        .with(|c: &XurUnityClass| -> Result<Value, RuntimeError> {
                            let cls = c.class();
                            match cls.field(name) {
                                Ok(f) => {
                                    let v = into_value(cx, XurUnityField::new(&f))?;
                                    Ok(xur_result(cx, Ok(v)))
                                }
                                Err(e) => Ok(xur_result(cx, Err(e.to_string()))),
                            }
                        })
                        .ok_or_else(|| RuntimeError::new("expected a `Class`"))??;
                    Ok(result)
                },
            )
            .raw_method_sig(
                "method",
                RawSig::new()
                    .param("name", TypeDesc::STR)
                    .param("param_count", TypeDesc::of::<i64>())
                    .returns(result::<XurUnityMethod>()),
                |cx, args| {
                    let [this, Value::Str(name), Value::Int(param_count)] = args else {
                        return Err(RuntimeError::new("`method` takes (name, parameter_count)"));
                    };
                    let pc = param_count
                        .to_i64()
                        .ok_or_else(|| RuntimeError::new("param_count out of range"))?
                        as i32;
                    let Value::Native(obj) = this else {
                        return Err(RuntimeError::new("expected a `Class`"));
                    };
                    let result = obj
                        .with(|c: &XurUnityClass| -> Result<Value, RuntimeError> {
                            let cls = c.class();
                            match cls.method(name, pc) {
                                Ok(m) => {
                                    let v = into_value(cx, XurUnityMethod::new(&m))?;
                                    Ok(xur_result(cx, Ok(v)))
                                }
                                Err(e) => Ok(xur_result(cx, Err(e.to_string()))),
                            }
                        })
                        .ok_or_else(|| RuntimeError::new("expected a `Class`"))??;
                    Ok(result)
                },
            )
            .raw_method_sig(
                "new_object",
                RawSig::new().returns(TypeDesc::of::<XurUnityObject>()),
                |cx, args| {
                    let [this] = args else {
                        return Err(RuntimeError::new("`new_object` takes no arguments"));
                    };
                    let Value::Native(obj) = this else {
                        return Err(RuntimeError::new("expected a `Class`"));
                    };
                    let result = obj
                        .with(|c: &XurUnityClass| {
                            let cls = c.class();
                            into_value(cx, XurUnityObject::from_obj(cls.new_object()))
                        })
                        .ok_or_else(|| RuntimeError::new("expected a `Class`"))??;
                    Ok(result)
                },
            )
            .method("fields", |c: &XurUnityClass| -> Vec<XurUnityField> {
                c.class().fields().map(|f| XurUnityField::new(&f)).collect()
            })
            .method("methods", |c: &XurUnityClass| -> Vec<XurUnityMethod> {
                c.class()
                    .methods()
                    .map(|m| XurUnityMethod::new(&m))
                    .collect()
            })
            .method("name", |c: &XurUnityClass| -> String {
                c.class().name().to_owned()
            })
            .method("namespace", |c: &XurUnityClass| -> String {
                c.class().namespace().to_owned()
            });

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

        // --- Method methods ---
        m.ty_named::<XurUnityMethod>("Method")
            .raw_method_sig("invoke", invoke_sig(), |cx, args| {
                if args.is_empty() {
                    return Err(RuntimeError::new("`invoke` takes (object, ...args)"));
                }
                let method = extract_method(&args[0])?;
                let this_obj = if args.len() > 1 {
                    extract_object(&args[1])?
                } else {
                    rt::Object::NULL
                };
                do_invoke(
                    cx,
                    method.as_ptr() as usize,
                    this_obj.as_ptr() as usize,
                    &args[2..],
                )
            })
            .raw_method_sig("invoke_on_main", invoke_sig(), |cx, args| {
                #[cfg(not(feature = "il2cpp-unity"))]
                return Err(RuntimeError::new(
                    "invoke_on_main requires the il2cpp-unity feature",
                ));

                #[cfg(feature = "il2cpp-unity")]
                {
                    if args.is_empty() {
                        return Err(RuntimeError::new(
                            "`invoke_on_main` takes (object, ...args)",
                        ));
                    }
                    let method = extract_method(&args[0])?;
                    let this_obj = if args.len() > 1 {
                        extract_object(&args[1])?
                    } else {
                        rt::Object::NULL
                    };

                    let handle: Box<xur_vm::SharedHandle> = cx
                        .shared_handle()
                        .and_then(|h| h.downcast().ok())
                        .ok_or_else(|| RuntimeError::new("invoke_on_main requires VM support"))?;

                    let method_ptr = method.as_ptr() as usize;
                    let this_ptr = this_obj.as_ptr() as usize;
                    let call_args: Vec<Value> = args[2..].to_vec();

                    hao_il2cpp_unity::dispatch::call(move || {
                        do_invoke(&*handle, method_ptr, this_ptr, &call_args)
                    })
                    .map_err(rt_err)?
                }
            })
            .method("name", |m: &XurUnityMethod| -> String {
                m.method().name().to_owned()
            })
            .method("signature", |m: &XurUnityMethod| -> String {
                m.method().signature()
            })
            .method("code_address", |m: &XurUnityMethod| -> i64 {
                // `code()` became fallible upstream; a failed lookup means no
                // native code is attached yet, which a null address (0) conveys.
                m.method().code().map(|p| p as usize as i64).unwrap_or(0)
            })
            .method(
                "hook_void_block",
                |m: &XurUnityMethod| -> Result<XurVoidBlockHook, Error> {
                    let hook = m
                        .method()
                        .hook_void_block()
                        .map_err(|e| Error::HookFailed(e.to_string()))?;
                    let state = hook.state;
                    std::mem::forget(hook);
                    Ok(XurVoidBlockHook(state))
                },
            )
            .raw_method_sig(
                "hook",
                RawSig::new().param(
                    "callback",
                    TypeDesc::func(
                        [TypeDesc::of::<XurHookContext>()],
                        TypeDesc::option(TypeDesc::ANY),
                    ),
                ),
                |cx, args| {
                    let [this, callback] = args else {
                        return Err(RuntimeError::new("`hook` takes a callback closure"));
                    };
                    let method = extract_method(this)?;
                    let callback = callback.clone();

                    let handle: Box<xur_vm::SharedHandle> = cx
                        .shared_handle()
                        .and_then(|h| h.downcast().ok())
                        .ok_or_else(|| RuntimeError::new("hook requires VM support"))?;
                    let handle = *handle;

                    let signature = method.signature();
                    let return_element = {
                        let il2cpp =
                            Il2Cpp::get().ok_or_else(|| RuntimeError::new("il2cpp not loaded"))?;
                        let ret_ty = unsafe {
                            (il2cpp.api().il2cpp_method_get_return_type)(method.as_ptr())
                        };
                        unsafe { (il2cpp.api().il2cpp_type_get_type)(ret_ty) }
                    };

                    let hook = method
                        .hook_generic(move |original, meta, regs| {
                            let mut arg_pairs = Vec::with_capacity(meta.params.len());
                            for param in &meta.params {
                                let val = match marshal_arg(&handle, regs, param) {
                                    Ok(v) => v,
                                    Err(_) => return hooking::DispatchResult::Passthrough,
                                };
                                arg_pairs.push((param.name.clone(), val));
                            }

                            let returned = std::sync::Arc::new(Mutex::new(None));
                            let ctx = XurHookContext {
                                args: arg_pairs,
                                modified: std::sync::Arc::new(Mutex::new(Vec::new())),
                                signature: signature.clone(),
                                original,
                                int_regs: regs.int_regs(),
                                sse_regs: regs.sse_regs(),
                                params: meta.params.clone(),
                                return_element,
                                handle: handle.clone(),
                                returned: returned.clone(),
                            };
                            let ctx_val = match into_value(&handle, ctx) {
                                Ok(v) => v,
                                Err(_) => return hooking::DispatchResult::Passthrough,
                            };

                            let result = match handle
                                .call_closure(&callback, std::slice::from_ref(&ctx_val))
                            {
                                Ok(v) => v,
                                Err(e) => {
                                    tracing::error!("hook error: {}", e.message());
                                    return hooking::DispatchResult::Passthrough;
                                }
                            };

                            // Write back modified args (unless ctx.call() already did).
                            let returned = *xur_runtime::lock(&returned);
                            if returned.is_none()
                                && let Value::Native(ref n) = ctx_val
                                && let Some(mods) = n.with(|c: &XurHookContext| {
                                    xur_runtime::lock(&c.modified).clone()
                                })
                            {
                                for (idx, val) in mods {
                                    if idx < meta.params.len() {
                                        write_arg_to_regs(regs, &meta.params[idx], &val);
                                    }
                                }
                            }

                            let lang = handle.lang();
                            interpret_hook_result(result, return_element, lang, returned)
                        })
                        .map_err(rt_err)?;

                    std::mem::forget(hook);
                    Ok(Value::Unit)
                },
            );

        m.ty_named::<XurHookContext>("HookContext")
            .raw_method_sig(
                "arg",
                RawSig::new()
                    .param(
                        "index_or_name",
                        TypeDesc::union([TypeDesc::of::<i64>(), TypeDesc::STR]),
                    )
                    .returns(TypeDesc::ANY),
                |_cx, args| {
                    let [this, key] = args else {
                        return Err(RuntimeError::new(
                            "`arg` takes one argument (index or name)",
                        ));
                    };
                    let Value::Native(obj) = this else {
                        return Err(RuntimeError::new("expected a `HookContext`"));
                    };
                    obj.with(|ctx: &XurHookContext| -> Result<Value, RuntimeError> {
                        match key {
                            Value::Int(i) => {
                                let idx = i.to_usize().ok_or_else(|| {
                                    RuntimeError::new(format!("arg index {} out of range", i))
                                })?;
                                ctx.args.get(idx).map(|(_, v)| v.clone()).ok_or_else(|| {
                                    RuntimeError::new(format!("arg index {} out of range", idx))
                                })
                            }
                            Value::Str(name) => ctx
                                .args
                                .iter()
                                .find(|(n, _)| n.as_str() == name.as_ref())
                                .map(|(_, v)| v.clone())
                                .ok_or_else(|| {
                                    RuntimeError::new(format!("no arg named \"{}\"", name))
                                }),
                            _ => Err(RuntimeError::new("`arg` takes an int index or string name")),
                        }
                    })
                    .ok_or_else(|| RuntimeError::new("expected a `HookContext`"))?
                },
            )
            .method("args", |ctx: &XurHookContext| -> Dyn<ListOf<Any>> {
                Dyn::new(Value::list(
                    ctx.args.iter().map(|(_, v)| v.clone()).collect(),
                ))
            })
            .raw_method_sig(
                "set_arg",
                RawSig::new()
                    .param(
                        "index_or_name",
                        TypeDesc::union([TypeDesc::of::<i64>(), TypeDesc::STR]),
                    )
                    .param("value", TypeDesc::ANY),
                |_cx, args| {
                    let [this, key, val] = args else {
                        return Err(RuntimeError::new("`set_arg` takes a key and a value"));
                    };
                    let Value::Native(obj) = this else {
                        return Err(RuntimeError::new("expected a `HookContext`"));
                    };
                    obj.with(|ctx: &XurHookContext| -> Result<(), RuntimeError> {
                        let idx = match key {
                            Value::Int(i) => i.to_usize().ok_or_else(|| {
                                RuntimeError::new(format!("set_arg index {} out of range", i))
                            })?,
                            Value::Str(name) => ctx
                                .args
                                .iter()
                                .position(|(n, _)| n.as_str() == name.as_ref())
                                .ok_or_else(|| {
                                    RuntimeError::new(format!("no arg named \"{}\"", name))
                                })?,
                            _ => {
                                return Err(RuntimeError::new(
                                    "`set_arg` key must be int or string",
                                ));
                            }
                        };
                        if idx >= ctx.args.len() {
                            return Err(RuntimeError::new(format!(
                                "arg index {} out of range",
                                idx
                            )));
                        }
                        xur_runtime::lock(&ctx.modified).push((idx, val.clone()));
                        Ok(())
                    })
                    .ok_or_else(|| RuntimeError::new("expected a `HookContext`"))??;
                    Ok(Value::Unit)
                },
            )
            .method("signature", |ctx: &XurHookContext| -> String {
                ctx.signature.clone()
            })
            .method("call", |ctx: &XurHookContext| -> Raise<Value> {
                Raise((|| {
                    // The original runs at most once: a second call returns
                    // the first one's result.
                    let mut returned = xur_runtime::lock(&ctx.returned);
                    if let Some(earlier) = *returned {
                        return marshal_call_result(&ctx.handle, earlier, ctx.return_element);
                    }

                    // Write back any modified args before calling the original.
                    {
                        let mods = xur_runtime::lock(&ctx.modified);
                        // SAFETY: the pointers are the ones the hook's dispatch
                        // was called with, which hold until it returns; the
                        // script vouches it calls this only from inside its
                        // hook callback, where nothing else uses them.
                        let regs =
                            unsafe { hooking::SavedRegs::from_raw(ctx.int_regs, ctx.sse_regs) };
                        for (idx, val) in mods.iter() {
                            if *idx < ctx.params.len() {
                                write_arg_to_regs(&regs, &ctx.params[*idx], val);
                            }
                        }
                    }

                    let original = std::ptr::NonNull::new(ctx.original as *mut c_void)
                        .ok_or_else(|| RuntimeError::new("the hook has no original function"))?;
                    // SAFETY: `original` is the hook's original function and
                    // the pointers are the saved registers its dispatch was
                    // called with; the script vouches it calls this only from
                    // inside its hook callback, while they hold.
                    let raw = unsafe {
                        hooking::call_with_saved_regs(original, ctx.int_regs, ctx.sse_regs)
                    };
                    let result = hooking::ReturnValue::from_call_result(
                        &raw,
                        return_class(ctx.return_element),
                    );
                    *returned = Some(result);
                    marshal_call_result(&ctx.handle, result, ctx.return_element)
                })())
            });

        m.ty_named::<XurVoidBlockHook>("VoidBlockHook")
            .named_method(
                "set_blocked",
                &["blocked"],
                |h: &XurVoidBlockHook, blocked: bool| {
                    h.0.store(blocked, std::sync::atomic::Ordering::Relaxed);
                },
            )
            .method("is_blocked", |h: &XurVoidBlockHook| -> bool {
                h.0.load(std::sync::atomic::Ordering::Relaxed)
            });

        // --- Image methods ---
        m.ty_named::<XurUnityImage>("Image")
            .method("name", |i: &XurUnityImage| -> String {
                i.image().name().to_owned()
            })
            .method("classes", |i: &XurUnityImage| -> Vec<XurUnityClass> {
                i.image()
                    .classes()
                    .map(|c| XurUnityClass::new(&c))
                    .collect()
            })
            .method("class_count", |i: &XurUnityImage| -> i64 {
                i.image().class_count() as i64
            });

        // --- Object methods ---
        m.ty_named::<XurUnityObject>("Object")
            .method("address", |o: &XurUnityObject| -> i64 { o.0 as i64 })
            .method("is_null", |o: &XurUnityObject| -> bool { o.0 == 0 })
            .raw_method_sig(
                "class",
                RawSig::new().returns(TypeDesc::of::<XurUnityClass>()),
                |cx, args| {
                    let [this] = args else {
                        return Err(RuntimeError::new("`class` takes no arguments"));
                    };
                    let object = extract_object(this)?;
                    if object.is_null() {
                        return Err(RuntimeError::new("cannot get class of null object"));
                    }
                    let il2cpp =
                        rt::Il2Cpp::get().ok_or_else(|| RuntimeError::new("il2cpp not loaded"))?;
                    let cls = unsafe { il2cpp.class_of(object) };
                    into_value(cx, XurUnityClass::new(&cls))
                },
            );
    });
}

/// `Result<T, str>`, what `xur_result` builds.
fn result<T: Facet<'static>>() -> TypeDesc {
    TypeDesc::of::<Result<T, String>>()
}

/// `invoke` and `invoke_on_main`: the object (`null()` or left out for a
/// static method), then the method's arguments.
fn invoke_sig() -> RawSig {
    RawSig::new()
        .optional("object", TypeDesc::of::<XurUnityObject>())
        .rest("args", TypeDesc::ANY)
        .returns(TypeDesc::ANY)
}

// ---------------------------------------------------------------------------
// Extractors
// ---------------------------------------------------------------------------

fn extract_field(val: &Value) -> Result<rt::Field, RuntimeError> {
    let Value::Native(obj) = val else {
        return Err(RuntimeError::new("expected a `Field`"));
    };
    obj.with(|f: &XurUnityField| f.field())
        .ok_or_else(|| RuntimeError::new("expected a `Field`"))
}

fn extract_method(val: &Value) -> Result<rt::Method, RuntimeError> {
    let Value::Native(obj) = val else {
        return Err(RuntimeError::new("expected a `Method`"));
    };
    obj.with(|m: &XurUnityMethod| m.method())
        .ok_or_else(|| RuntimeError::new("expected a `Method`"))
}

fn extract_object(val: &Value) -> Result<rt::Object, RuntimeError> {
    let Value::Native(obj) = val else {
        return Err(RuntimeError::new("expected an `Object`"));
    };
    obj.with(|o: &XurUnityObject| o.obj())
        .ok_or_else(|| RuntimeError::new("expected an `Object`"))
}

#[cfg(all(test, target_arch = "x86_64"))]
mod tests {
    use super::*;
    use hooking::{DispatchResult, ReturnClass, ReturnValue};

    #[test]
    fn return_classes_follow_the_managed_return_type() {
        assert_eq!(return_class(rt::element::VOID), ReturnClass::Void);
        assert_eq!(return_class(rt::element::R4), ReturnClass::F32);
        assert_eq!(return_class(rt::element::R8), ReturnClass::F64);
        assert_eq!(return_class(rt::element::STRING), ReturnClass::Ptr);
        assert_eq!(return_class(rt::element::I4), ReturnClass::Int);
    }

    #[test]
    fn a_float_override_of_a_float_method_keeps_its_width() {
        // An R4 method reads only xmm0's low 32 bits: they must hold the f32.
        let returned = value_to_return(Value::float(1.5), rt::element::R4).unwrap();
        assert_eq!(returned, ReturnValue::F32(1.5));
        let DispatchResult::OverrideFloat(bits) = returned.into_dispatch() else {
            panic!("not a float override");
        };
        assert_eq!(f32::from_bits(bits.to_bits() as u32), 1.5);
        // An integer for a float method converts too.
        assert_eq!(
            value_to_return(Value::int(2), rt::element::R8),
            Ok(ReturnValue::F64(2.0))
        );
    }

    #[test]
    fn integer_and_object_overrides_return_in_rax() {
        assert_eq!(
            value_to_return(Value::int(7), rt::element::I4),
            Ok(ReturnValue::Int(7))
        );
        assert_eq!(
            value_to_return(Value::Bool(true), rt::element::BOOLEAN),
            Ok(ReturnValue::Int(1))
        );
        assert_eq!(
            value_to_return(Value::Unit, rt::element::VOID),
            Ok(ReturnValue::Int(0))
        );
    }

    #[test]
    fn passing_through_after_calling_the_original_returns_its_result() {
        assert_eq!(pass_through_after(None), DispatchResult::Passthrough);
        assert_eq!(
            pass_through_after(Some(ReturnValue::Int(42))),
            DispatchResult::OverrideInt(42)
        );
    }
}
