//! A call of a Mono method through the runtime's own invoke.
//!
//! A call that jumps straight to a Mono method's code has nothing between
//! the method and the script's native frames: an exception the method throws
//! finds no handler, and Mono ends the process. The runtime's invoke runs
//! the method under a handler of its own and hands the exception back, so a
//! call of a method the script resolved by name is made through it, whenever
//! the method's metadata says how its arguments are passed:
//!
//! - a reference is passed as the object's address,
//! - an integer, a boolean, an enum or a pointer as the bytes of its type,
//! - a float only as the call's trailing float.
//!
//! A method with a struct by value, or whose metadata can't be read, has no
//! such plan: its calls go straight to the code, and the first one says so
//! in the log.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use hao_runtime::{
    Backend, HandleCallResult, HandleCallResultKind, InvokeArg, MethodHandle, ObjectHandle, Runtime,
};
use hooking::native::{DataModel, Type};

use crate::stub::native_hook::metadata::{self, ManagedMethod, ManagedShape};

/// One argument of the call: an integer slot, or an object's address.
#[derive(Clone, Copy)]
pub(super) enum Slot {
    Integer(u64),
    Object(usize),
}

/// The float a call passes last.
#[derive(Clone, Copy)]
pub(super) enum LastFloat {
    None,
    Float32(f32),
    Float64(f64),
}

/// How one method is invoked.
struct Plan {
    handle: MethodHandle,
    shape: ManagedShape,
}

/// The plan for `method`, made once: `None` when its calls have to go
/// straight to its code, which is logged the first time.
fn plan(runtime: &Runtime, method: &'static ManagedMethod) -> Option<Arc<Plan>> {
    type Plans = HashMap<&'static ManagedMethod, Option<Arc<Plan>>>;
    static PLANS: Mutex<Option<Plans>> = Mutex::new(None);
    let mut plans = xur_runtime::lock(&PLANS);
    plans
        .get_or_insert_with(HashMap::new)
        .entry(method)
        .or_insert_with(|| match make_plan(runtime, method) {
            Ok(plan) => Some(Arc::new(plan)),
            Err(why) => {
                crate::log_error(format_args!(
                    "calls of `{method}` jump straight to its code ({why}): \
                     an exception it throws there ends the process"
                ));
                None
            }
        })
        .clone()
}

/// Whether `method` is invoked by the runtime (see [`call`]).
pub(super) fn has_plan(runtime: &Runtime, method: &'static ManagedMethod) -> bool {
    runtime.backend() == Backend::Mono && plan(runtime, method).is_some()
}

fn make_plan(runtime: &Runtime, method: &'static ManagedMethod) -> Result<Plan, String> {
    let shape = metadata::shape(method)?;
    let is_struct = |ty: &Type| matches!(ty, Type::Struct(_));
    if shape.signature.args().iter().any(is_struct) || is_struct(shape.signature.ret()) {
        return Err("it takes or returns a struct by value".to_owned());
    }
    let count = i32::try_from(shape.references.len()).map_err(|e| e.to_string())?;
    let handle = runtime
        .method_handle(
            &method.assembly,
            &method.type_name,
            &method.method,
            count,
            &[],
        )
        .map_err(|e| e.to_string())?;
    Ok(Plan { handle, shape })
}

fn refused(why: String) -> hao_runtime::Error {
    hao_runtime::Error::Other(why)
}

/// The bytes of `slot` as a value of the integer type `ty`.
fn integer_bytes(ty: &Type, slot: u64) -> Option<([u8; 8], usize)> {
    let size = match ty {
        Type::I8 | Type::U8 => 1,
        Type::I16 | Type::U16 => 2,
        Type::I32 | Type::U32 => 4,
        Type::I64 | Type::U64 | Type::Pointer => 8,
        _ => return None,
    };
    Some((slot.to_le_bytes(), size))
}

/// Calls `method` through the runtime's invoke with `slots` and then
/// `last`, reading its result as `result_kind`. `None` when the method has
/// no plan, and the call is the caller's to make another way.
///
/// # Safety
/// `runtime` is Mono, attached to this thread; each object slot is the
/// address of a live object, held in a local of this thread since it was
/// read; and the script vouches that the arguments are the method's.
pub(super) unsafe fn call(
    runtime: &Runtime,
    method: &'static ManagedMethod,
    slots: &[Slot],
    last: LastFloat,
    result_kind: HandleCallResultKind,
) -> Option<Result<HandleCallResult, hao_runtime::Error>> {
    if runtime.backend() != Backend::Mono {
        return None;
    }
    let plan = plan(runtime, method)?;
    // SAFETY: the caller's contract.
    Some(unsafe { invoke(runtime, method, &plan, slots, last, result_kind) })
}

/// # Safety
/// As for [`call`].
unsafe fn invoke(
    runtime: &Runtime,
    method: &ManagedMethod,
    plan: &Plan,
    slots: &[Slot],
    last: LastFloat,
    result_kind: HandleCallResultKind,
) -> Result<HandleCallResult, hao_runtime::Error> {
    let shape = &plan.shape;
    let first = usize::from(shape.is_instance);
    let given = slots.len() + usize::from(!matches!(last, LastFloat::None));
    let taken = first + shape.references.len();
    if given != taken {
        return Err(refused(format!(
            "`{method}` takes {taken} arguments (its instance included), and was called with {given}"
        )));
    }
    let this = match (shape.is_instance, slots.first()) {
        (true, Some(Slot::Object(address))) => *address,
        (true, Some(Slot::Integer(address))) => *address as usize,
        (true, None) | (false, _) => 0,
    };
    if shape.is_instance && this == 0 {
        return Err(refused(format!("`{method}` was called on a null object")));
    }
    // Each value's bytes, kept until the call is over.
    let mut values: Vec<Option<([u8; 8], usize)>> = Vec::with_capacity(shape.references.len());
    for (index, is_reference) in shape.references.iter().enumerate() {
        let ty = &shape.signature.args()[first + index];
        let value = match (slots.get(first + index), is_reference) {
            (Some(_), true) => None,
            (Some(Slot::Integer(slot)), false) => Some(integer_bytes(ty, *slot).ok_or_else(|| {
                refused(format!(
                    "argument {index} of `{method}` is a float: only the last argument can be one \
                     (call_void_f, call_void_f64)"
                ))
            })?),
            (Some(Slot::Object(_)), false) => {
                return Err(refused(format!(
                    "argument {index} of `{method}` is a value, and was given an object"
                )));
            }
            (None, _) => Some(match (ty, last) {
                (Type::F32, LastFloat::Float32(value)) => float_bytes(value),
                (Type::F32, LastFloat::Float64(value)) => float_bytes(value as f32),
                (Type::F64, LastFloat::Float32(value)) => (f64::from(value).to_le_bytes(), 8),
                (Type::F64, LastFloat::Float64(value)) => (value.to_le_bytes(), 8),
                _ => {
                    return Err(refused(format!(
                        "the last argument of `{method}` is not a float"
                    )));
                }
            }),
        };
        values.push(value);
    }
    let arguments: Vec<InvokeArg<'_>> = values
        .iter()
        .enumerate()
        .map(|(index, value)| match (value, slots.get(first + index)) {
            (Some((bytes, size)), _) => InvokeArg::Value(&bytes[..*size]),
            (None, Some(Slot::Object(address))) => InvokeArg::Object(*address),
            (None, Some(Slot::Integer(address))) => InvokeArg::Object(*address as usize),
            (None, None) => InvokeArg::Object(0),
        })
        .collect();
    // SAFETY: the plan's handle is the method's, and the caller vouches for
    // `this` and the arguments.
    let returned = unsafe { runtime.invoke_method(plan.handle, this, &arguments) }?;
    // SAFETY: the runtime just returned `returned` to this attached thread.
    unsafe { result(runtime, shape, returned, result_kind) }
}

fn float_bytes(value: f32) -> ([u8; 8], usize) {
    let mut bytes = [0; 8];
    bytes[..4].copy_from_slice(&value.to_le_bytes());
    (bytes, 4)
}

/// What the invoke returned (an object's address: the result itself, or the
/// box of a value) as a result of `result_kind`.
///
/// # Safety
/// `returned` is 0 or the address the runtime just returned to this thread.
unsafe fn result(
    runtime: &Runtime,
    shape: &ManagedShape,
    returned: usize,
    result_kind: HandleCallResultKind,
) -> Result<HandleCallResult, hao_runtime::Error> {
    let ret = shape.signature.ret();
    let wrong_kind = || {
        refused(format!(
            "the method returns {ret:?}, not what the call asks for"
        ))
    };
    if shape.returns_reference || matches!(ret, Type::Void) {
        return match result_kind {
            HandleCallResultKind::Nothing => Ok(HandleCallResult::Nothing),
            HandleCallResultKind::Integer => Ok(HandleCallResult::Integer(returned as u64)),
            HandleCallResultKind::Handle if returned == 0 => {
                // SAFETY: 0 is the handle for `null`, which owns nothing.
                Ok(HandleCallResult::Handle(unsafe {
                    ObjectHandle::from_raw(runtime, 0)
                }))
            }
            HandleCallResultKind::Handle => {
                // SAFETY: the caller's contract.
                unsafe { ObjectHandle::from_object_address(runtime, returned) }
                    .map(HandleCallResult::Handle)
            }
            HandleCallResultKind::String if returned == 0 => Ok(HandleCallResult::String(None)),
            HandleCallResultKind::String => {
                // SAFETY: the script vouches the method returns a string.
                unsafe { hao_runtime::memory::read_managed_string(returned, Backend::Mono) }
                    .map(|text| HandleCallResult::String(Some(text)))
            }
            HandleCallResultKind::Float32 | HandleCallResultKind::Float64 => Err(wrong_kind()),
        };
    }
    // A value comes back boxed.
    // SAFETY: `returned` is the box the runtime just made.
    let data = unsafe { runtime.unbox(returned) }?;
    let size = ret.layout(DataModel::host()).size.min(8);
    let mut bytes = [0u8; 8];
    // SAFETY: the box holds a value of the return type, `size` bytes of it.
    unsafe { std::ptr::copy_nonoverlapping(data as *const u8, bytes.as_mut_ptr(), size) };
    let bits = u64::from_le_bytes(bytes);
    let integer = match ret {
        Type::I8 => bits as u8 as i8 as i64 as u64,
        Type::I16 => bits as u16 as i16 as i64 as u64,
        Type::I32 => bits as u32 as i32 as i64 as u64,
        _ => bits,
    };
    match (result_kind, ret) {
        (HandleCallResultKind::Float64, Type::F32) => Ok(HandleCallResult::Float64(f64::from(
            f32::from_bits(bits as u32),
        ))),
        (HandleCallResultKind::Float64, Type::F64) => {
            Ok(HandleCallResult::Float64(f64::from_bits(bits)))
        }
        (HandleCallResultKind::Nothing, _) => Ok(HandleCallResult::Nothing),
        (HandleCallResultKind::Integer, _) => Ok(HandleCallResult::Integer(integer)),
        (
            HandleCallResultKind::Float32
            | HandleCallResultKind::Float64
            | HandleCallResultKind::String
            | HandleCallResultKind::Handle,
            _,
        ) => Err(wrong_kind()),
    }
}
