//! The original called through Mono's own invoke of the method, which takes
//! each argument by address: a struct by value and any number of arguments
//! go like any other.

use std::cell::Cell;
use std::hint::black_box;

use hao_runtime::caught_exception::InvokeMethodOutcome;
use hao_runtime::{InvokeArg, MethodHandle, ObjectHandle, Runtime};
use hooking::native::{Type, Value};
use xur_runtime::Value as XurValue;
use xur_runtime::convert::ConvertCx;

use super::{Ended, HookId, Returned, handle_of, object};
use crate::stub::managed::object::shared;
use crate::stub::native_hook::declared::{Conversion, Param, int_value, struct_of_one_integer};
use crate::stub::native_hook::metadata::{self, ManagedMethod, PassedToInvoke};

thread_local! {
    /// The hook whose original the runtime's invoke is calling on this
    /// thread, until that call has reached the hook.
    static PASSING: Cell<Option<HookId>> = const { Cell::new(None) };
}

/// Whether this entry of `hook` is on the way of the call an [`Invocation`]
/// is making of a hook's original, and so to be let through. The runtime
/// enters the method at its start, where a hook made over the one that calls
/// comes first: that one has seen the call already, and lets it through to
/// the one beneath. Only the first entry of the hook that calls is let
/// through: a call the method makes of itself is a call like any other.
pub(crate) fn pass_through(hook: HookId) -> bool {
    PASSING.with(|passing| match passing.get() {
        Some(calling) if calling == hook => {
            passing.set(None);
            true
        }
        Some(calling) => calling.address == hook.address,
        None => false,
    })
}

/// Puts back what was passing when a call ends, however it ends.
struct Passing(Option<HookId>);

impl Drop for Passing {
    fn drop(&mut self) {
        PASSING.with(|passing| passing.set(self.0));
    }
}

/// The most addresses one call passes: they are held in an array on this
/// thread's stack.
const MAX_ADDRESSES: usize = 64;

/// One argument, as the invoke takes it.
struct Argument {
    /// Its type in the method's metadata.
    ty: Type,
    how: PassedToInvoke,
}

/// A prepared invoke of one method.
pub(crate) struct Invocation {
    method: MethodHandle,
    is_instance: bool,
    /// The declared parameters', not the instance's.
    arguments: Vec<Argument>,
    /// The return type in the method's metadata.
    ret: Type,
    returns_reference: bool,
}

impl Invocation {
    /// The invoke of `method`, whose hook passes `params` and returns
    /// `ret`, or why there is none.
    pub(super) fn new(
        runtime: &Runtime,
        method: &'static ManagedMethod,
        params: &[Param],
        ret: &Param,
    ) -> Result<Self, String> {
        let shape = metadata::shape(method)?;
        let first = usize::from(shape.is_instance);
        let types = shape.signature.args();
        if types.len() != params.len() || types.len() > MAX_ADDRESSES {
            return Err(format!(
                "the method takes {} arguments and the hook has {}",
                types.len(),
                params.len()
            ));
        }
        let mut arguments = Vec::with_capacity(shape.passed_to_invoke.len());
        for (index, how) in shape.passed_to_invoke.iter().enumerate() {
            let (ty, param) = (&types[first + index], &params[first + index]);
            let ty = &as_the_hook_has_it(ty, &param.native);
            if *how == PassedToInvoke::Unsupported || !same_kind(ty, &param.native) {
                return Err(format!(
                    "parameter {} is `{ty:?}` in the method's metadata, which can't be passed from `{:?}`",
                    first + index,
                    param.native
                ));
            }
            arguments.push(Argument {
                ty: ty.clone(),
                how: *how,
            });
        }
        let returned = &as_the_hook_has_it(shape.signature.ret(), &ret.native);
        let is_address = matches!(returned, Type::Pointer) && !shape.returns_reference;
        // A hook that has the method return nothing reads no result.
        let is_read = !matches!(ret.conversion, Conversion::Unit);
        if is_address || (is_read && !same_kind(returned, &ret.native)) {
            return Err(format!(
                "the method returns `{returned:?}`, which can't be read as `{:?}`",
                ret.native
            ));
        }
        let count = i32::try_from(arguments.len()).map_err(|error| error.to_string())?;
        let handle = runtime
            .method_handle(
                &method.assembly,
                &method.type_name,
                &method.method,
                count,
                &[],
            )
            .map_err(|error| error.to_string())?;
        Ok(Self {
            method: handle,
            is_instance: shape.is_instance,
            arguments,
            ret: returned.clone(),
            returns_reference: shape.returns_reference,
        })
    }

    /// See [`Route::call`](super::Route::call).
    pub(super) fn call(
        &self,
        cx: &dyn ConvertCx,
        hook: HookId,
        values: &[XurValue],
        natives: &[Value],
        ret: &Param,
    ) -> Result<Ended, String> {
        let runtime = crate::stub::managed::runtime().map_err(|error| error.to_string())?;
        let first = usize::from(self.is_instance);
        // Each value's bytes, kept until the call is over.
        let mut bytes: Vec<Vec<u8>> = Vec::with_capacity(self.arguments.len());
        for (index, argument) in self.arguments.iter().enumerate() {
            let native = &natives[first + index];
            bytes.push(match argument.how {
                PassedToInvoke::ByAddress => to_bytes(native, &argument.ty)
                    .ok_or_else(|| format!("argument {} is not of its type", first + index))?,
                PassedToInvoke::AsItself | PassedToInvoke::Unsupported => Vec::new(),
            });
        }
        // An object is passed by its address. This thread runs the hooked
        // method, so the collector scans its stack, and neither moves nor
        // frees what an address in this array names.
        let mut addresses = [0usize; MAX_ADDRESSES];
        for (address, (value, native)) in addresses.iter_mut().zip(values.iter().zip(natives)) {
            *address = match (handle_of(value), native) {
                (Some(object), _) => object.target_address().map_err(|error| error.to_string())?,
                (None, native) => int_value(native).map_or(0, |integer| integer.to_i128() as usize),
            };
        }
        let this = if self.is_instance { addresses[0] } else { 0 };
        if self.is_instance && this == 0 {
            return Err("the method's instance is null".to_owned());
        }
        let arguments: Vec<InvokeArg<'_>> = self
            .arguments
            .iter()
            .zip(&bytes)
            .enumerate()
            .map(|(index, (argument, bytes))| match argument.how {
                PassedToInvoke::ByAddress => InvokeArg::Value(bytes),
                PassedToInvoke::AsItself | PassedToInvoke::Unsupported => {
                    InvokeArg::Object(addresses[first + index])
                }
            })
            .collect();
        let outcome = {
            let _passing = Passing(PASSING.with(|passing| passing.replace(Some(hook))));
            // SAFETY: the handle is the method's, whose metadata says how
            // each argument is passed; the objects are held in place by
            // `addresses`.
            unsafe { runtime.invoke_method_keeping_exception(self.method, this, &arguments) }
        };
        black_box(&addresses);
        let returned = match outcome.map_err(|error| error.to_string())? {
            InvokeMethodOutcome::Threw(caught) => return Ok(Ended::Threw(caught)),
            InvokeMethodOutcome::Returned(returned) => returned,
        };
        Ok(Ended::Returned(self.result(cx, runtime, returned, ret)?))
    }

    /// What the invoke returned (an object's address: the result itself, or
    /// the box of a value) as the hook's `ret`.
    fn result(
        &self,
        cx: &dyn ConvertCx,
        runtime: &Runtime,
        returned: usize,
        ret: &Param,
    ) -> Result<Returned, String> {
        if matches!(ret.conversion, Conversion::Unit) || matches!(self.ret, Type::Void) {
            return Ok(Returned::Native(Value::Void));
        }
        if self.returns_reference {
            return match ret.conversion {
                Conversion::Value(value_type) if value_type.passed_by.is_some() => {
                    // SAFETY: the runtime just returned the address to this
                    // thread, which it scans.
                    let handle = unsafe { ObjectHandle::from_object_address(runtime, returned) }
                        .map_err(|error| error.to_string())?;
                    object(cx, runtime, shared(handle)).map(Returned::Object)
                }
                _ => ret
                    .native
                    .is_integer()
                    .then(|| Value::from_int(&ret.native, returned as i128))
                    .flatten()
                    .map(Returned::Native)
                    .ok_or_else(|| "the result is not an address".to_owned()),
            };
        }
        // SAFETY: `returned` is the box the runtime just made of the value.
        let data = unsafe { runtime.unbox(returned) }.map_err(|error| error.to_string())?;
        // SAFETY: the box holds a value of the method's return type.
        let value = unsafe { Value::read(&self.ret, data as *const std::ffi::c_void) };
        convert(value, &ret.native)
            .map(Returned::Native)
            .ok_or_else(|| "the result is not of the hook's return type".to_owned())
    }
}

/// Whether a value of the native type `first` can be read as `second`.
fn same_kind(first: &Type, second: &Type) -> bool {
    let is_float = |ty: &Type| matches!(ty, Type::F32 | Type::F64);
    match (first, second) {
        (Type::Struct(_), Type::Struct(_)) => first.size() == second.size(),
        (Type::Struct(_), _) | (_, Type::Struct(_)) => false,
        (Type::Void, _) | (_, Type::Void) => matches!((first, second), (Type::Void, Type::Void)),
        (first, second) => is_float(first) == is_float(second),
    }
}

/// `ty`, a type in the method's metadata: as an integer if it is a struct of
/// one and the hook declares it so.
fn as_the_hook_has_it(ty: &Type, in_hook: &Type) -> Type {
    match in_hook {
        Type::Struct(_) => ty.clone(),
        _ => struct_of_one_integer(ty).unwrap_or_else(|| ty.clone()),
    }
}

/// `value` as one of `ty`, a type of the [same kind](same_kind).
fn convert(value: Value, ty: &Type) -> Option<Value> {
    if value.ty() == *ty {
        return Some(value);
    }
    match (&value, ty) {
        (Value::F32(number), Type::F64) => Some(Value::F64(f64::from(*number))),
        (Value::F64(number), Type::F32) => Some(Value::F32(*number as f32)),
        (Value::Struct(_), Type::Struct(_)) => {
            let mut bytes = vec![0u8; ty.size().max(value.ty().size())];
            // SAFETY: `bytes` has room for either type.
            unsafe {
                value.write_to(bytes.as_mut_ptr().cast());
                Some(Value::read(ty, bytes.as_ptr().cast()))
            }
        }
        (value, ty) if ty.is_integer() => Value::from_int(ty, int_value(value)?.to_i128()),
        (_, _) => None,
    }
}

/// The bytes of `value` as one of `ty`.
fn to_bytes(value: &Value, ty: &Type) -> Option<Vec<u8>> {
    let value = convert(value.clone(), ty)?;
    let mut bytes = vec![0u8; ty.size()];
    // SAFETY: `bytes` has room for the value's type.
    unsafe { value.write_to(bytes.as_mut_ptr().cast()) };
    Some(bytes)
}
