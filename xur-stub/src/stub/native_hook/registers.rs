//! Hooks that read a call from its saved argument registers.
//!
//! A [native hook](super::declared) calls the original itself, from inside
//! its detour. That needs the original's return type, and it leaves the
//! detour's frames under the original, which a managed exception can't
//! cross (see [`original_under_hook`](super::original_under_hook)). So
//! every hook whose arguments and return are all in registers is a
//! `hooking` save-registers hook instead, whether its types were declared,
//! read from metadata or are the callback's own: its detour reads and
//! rewrites the saved argument registers, and to run the original it
//! returns to a trampoline that jumps there with those registers, whatever
//! comes back.
//!
//! The arguments are still the [`DeclaredHook`]'s [`Param`]s: each one's
//! native type says which register it is in, and its conversion makes the
//! xur value. Only what a saved register can hold fits: integers, pointers,
//! floats, and a 16-byte pair of integers. A struct of another shape, a
//! struct return or an argument on the stack needs a native hook.

use hooking::native::{Struct, Type, Value};
use hooking::{ArgClass, ArgSlot, ArgValue, Outcome, ReturnClass, ReturnValue};
use xur_runtime::Value as XurValue;

use xur_runtime::convert::ConvertCx;

use super::declared::{DeclaredHook, Mode, Param, Returned, int_native, int_value};

/// A 16-byte value of two 64-bit integers, such as `System.Decimal`: the one
/// struct the saved registers hold.
fn integer_pair() -> Type {
    Struct::builder()
        .fields([Type::U64, Type::U64])
        .build()
        .into()
}

/// How the saved registers hold an argument of the native type `native`, or
/// `None` for a type they don't hold.
fn argument_class(native: &Type) -> Option<ArgClass> {
    Some(match native {
        Type::I8
        | Type::U8
        | Type::I16
        | Type::U16
        | Type::I32
        | Type::U32
        | Type::I64
        | Type::U64 => ArgClass::Int,
        Type::Pointer => ArgClass::Ptr,
        Type::F32 => ArgClass::F32,
        Type::F64 => ArgClass::F64,
        Type::Struct(_) if *native == integer_pair() => ArgClass::IntPair,
        Type::Void | Type::Struct(_) => return None,
        // A kind of type `native` adds later.
        _ => return None,
    })
}

/// What to do about an argument the saved registers don't hold.
const DECLARE_THE_RETURN: &str = "a hook that reads it must know what the function returns: \
     declare the callback's return type (`-> Option<R>`), or the whole signature with \
     `hook_as::<fn(..) -> R>` (`create_as` for an address or a symbol)";

/// The register a function returning `native` returns in, or `None` for a
/// struct, which is not returned in one register.
pub(crate) fn return_class(native: &Type) -> Option<ReturnClass> {
    Some(match native {
        Type::Void => ReturnClass::Void,
        Type::I8
        | Type::U8
        | Type::I16
        | Type::U16
        | Type::I32
        | Type::U32
        | Type::I64
        | Type::U64 => ReturnClass::Int,
        Type::Pointer => ReturnClass::Ptr,
        Type::F32 => ReturnClass::F32,
        Type::F64 => ReturnClass::F64,
        Type::Struct(_) => return None,
        // A kind of type `native` adds later.
        _ => return None,
    })
}

/// The signature hooking reads the saved registers through, for a function
/// taking `arguments` and returning in `returned`. Fails, naming the
/// argument, if one isn't in a saved register.
pub(crate) fn signature_of<'a>(
    arguments: impl IntoIterator<Item = &'a Type>,
    returned: ReturnClass,
) -> Result<hooking::Signature, String> {
    let classes = arguments
        .into_iter()
        .enumerate()
        .map(|(index, native)| {
            argument_class(native).ok_or_else(|| {
                format!("argument {index} is a struct passed by value, and {DECLARE_THE_RETURN}")
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    let signature = hooking::Signature::new(classes, returned);
    match signature
        .slots()
        .iter()
        .position(|slot| matches!(slot, ArgSlot::Stack))
    {
        Some(index) => Err(format!(
            "argument {index} is passed on the stack, and {DECLARE_THE_RETURN}"
        )),
        None => Ok(signature),
    }
}

/// The signature hooking reads the saved registers through, for arguments of
/// `params` and a return the callback says is `said_return` (if it says).
/// Fails, naming the argument, if one isn't in a saved register, and for a
/// return that isn't in one register.
pub(super) fn signature(
    params: &[Param],
    said_return: Option<&Param>,
) -> Result<hooking::Signature, String> {
    if let Some(Param { native, .. }) = said_return
        && return_class(native).is_none()
    {
        return Err(format!(
            "a `{native}` is returned by value, which a hook reading the saved registers can't do"
        ));
    }
    // The return class is never read: these detours don't call the
    // original, and an override's register comes from the value returned.
    signature_of(params.iter().map(|param| &param.native), ReturnClass::Int)
}

/// The argument a saved register holds, as a value of the param's native
/// type. An integer register is read at the type's own width.
pub(crate) fn native_argument(param: &Param, argument: Option<ArgValue>) -> Value {
    let integer = |bits: u64| int_native(&param.native, i128::from(bits)).unwrap_or(Value::Void);
    match argument {
        Some(ArgValue::Int(bits)) => integer(bits),
        Some(ArgValue::Ptr(address)) => integer(address as u64),
        Some(ArgValue::F32(value)) => Value::F32(value),
        Some(ArgValue::F64(value)) => Value::F64(value),
        Some(ArgValue::IntPair(halves)) => {
            // SAFETY: an argument is a pair only for a param whose native
            // type is the 16-byte pair, which `halves` holds.
            unsafe { Value::read(&param.native, halves.as_ptr().cast()) }
        }
        // Every argument is in a saved register (`signature` saw to it), in
        // one of the classes above.
        Some(_) | None => Value::Void,
    }
}

/// `value` as the saved register of its argument holds it.
pub(crate) fn register_argument(value: &Value) -> Option<ArgValue> {
    Some(match value {
        Value::F32(value) => ArgValue::F32(*value),
        Value::F64(value) => ArgValue::F64(*value),
        Value::Ptr(address) => ArgValue::Ptr(*address as usize),
        Value::Struct(_) => {
            let mut halves = [0u64; 2];
            // SAFETY: the only struct a param here has is the 16-byte pair
            // (`signature` saw to it), which `halves` has room for.
            unsafe { value.write_to(halves.as_mut_ptr().cast()) };
            ArgValue::IntPair(halves)
        }
        integer => ArgValue::Int(int_value(integer)?.to_i128() as u64),
    })
}

/// `value` as a function returns it in a register. A struct, which no
/// single register returns, gives 0.
pub(crate) fn return_value(value: &Value) -> ReturnValue {
    match value {
        Value::Void => ReturnValue::Void,
        Value::F32(value) => ReturnValue::F32(*value),
        Value::F64(value) => ReturnValue::F64(*value),
        Value::Ptr(address) => ReturnValue::Ptr(*address as usize),
        integer => ReturnValue::Int(int_value(integer).map_or(0, |n| n.to_i128() as u64)),
    }
}

/// What a function returning `native` returned in `returned`'s register,
/// as a value of that type.
#[cfg(feature = "il2cpp-runtime")]
pub(crate) fn returned_value(native: &Type, returned: ReturnValue) -> Value {
    match returned {
        ReturnValue::Void => Value::Void,
        ReturnValue::Int(bits) => int_native(native, i128::from(bits)).unwrap_or(Value::Void),
        ReturnValue::Ptr(address) => int_native(native, address as i128).unwrap_or(Value::Void),
        ReturnValue::F32(value) => Value::F32(value),
        ReturnValue::F64(value) => Value::F64(value),
        // A kind of register hooking adds later.
        _ => Value::Void,
    }
}

/// What a detour's `Option` result does to the call: `None` runs the
/// original, and `Some(v)` returns `v`. A value of the type the callback
/// says the function returns (`said_return`) is returned as that type.
/// Otherwise its own kind picks the register: a float in `xmm0` (at its
/// own width), an integer or a bool in `rax`, and any other value returns 0.
fn outcome(result: &XurValue, said_return: Option<&Param>, cx: &dyn ConvertCx) -> Outcome {
    let XurValue::Adt(adt) = result else {
        return Outcome::Passthrough;
    };
    if adt.ctor != cx.lang().some {
        return Outcome::Passthrough;
    }
    let value = adt.fields.first();
    let as_said = said_return
        .zip(value)
        .and_then(|(ret, value)| ret.to_native(cx, value));
    Outcome::Return(match (as_said, value) {
        (Some(Value::Void), _) => ReturnValue::Int(0),
        (Some(said), _) => return_value(&said),
        (None, Some(XurValue::Int(value))) => ReturnValue::Int(value.to_i128() as u64),
        (None, Some(XurValue::Bool(value))) => ReturnValue::Int(u64::from(*value)),
        (None, Some(XurValue::Float(xur_runtime::FloatValue::F32(value)))) => {
            ReturnValue::F32(*value)
        }
        (None, Some(XurValue::Float(xur_runtime::FloatValue::F64(value)))) => {
            ReturnValue::F64(*value)
        }
        (None, Some(_) | None) => ReturnValue::Int(0),
    })
}

impl DeclaredHook {
    /// Runs the callback for one call, read from its saved registers.
    fn dispatch_registers(&self, call: &hooking::Call<'_>) -> Outcome {
        if self.is_the_original_called() {
            return Outcome::Passthrough;
        }
        let cx = self.callback.cx();
        let inputs: Vec<XurValue> = self
            .params
            .iter()
            .enumerate()
            .map(|(index, param)| param.to_xur(cx, &native_argument(param, call.arg(index))))
            .collect();
        let result = match self.callback.call(&inputs) {
            Ok(result) => result,
            Err(e) => {
                let which = match self.mode {
                    // A hook whose callback takes the call is never one
                    // of these: it is installed with its signature.
                    Mode::Detour | Mode::CallObject => "hook",
                    Mode::RewriteArgs => "hook_args",
                };
                crate::log_error(format_args!("{which} callback error: {}", e.message()));
                return Outcome::Passthrough;
            }
        };
        match self.mode {
            Mode::Detour | Mode::CallObject => {
                let said_return = match &self.ret {
                    Returned::SaidByCallback(said) => said.as_ref(),
                    Returned::Declared(ret) => Some(ret),
                };
                outcome(&result, said_return, cx)
            }
            Mode::RewriteArgs => {
                // The callback returns a tuple of the arguments, or the one
                // argument itself.
                let outputs: &[XurValue] = match &result {
                    XurValue::Tuple(items) => items,
                    other => std::slice::from_ref(other),
                };
                for (index, (param, output)) in self.params.iter().zip(outputs).enumerate() {
                    // An argument returned unchanged keeps its register, bit
                    // for bit; one of another type than declared is left as
                    // it was.
                    if inputs.get(index) == Some(output) {
                        continue;
                    }
                    let Some(rewritten) = param
                        .to_native(cx, output)
                        .as_ref()
                        .and_then(register_argument)
                    else {
                        continue;
                    };
                    if let Err(error) = call.set_arg(index, rewritten) {
                        crate::log_error(format_args!("hook_args: {error}"));
                    }
                }
                Outcome::Passthrough
            }
        }
    }
}

/// `payload` of a caught panic as text.
fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|text| (*text).to_owned())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "<non-string panic>".to_owned())
}

/// Runs `detour` for a call; a panic in it is logged, and the call passes
/// through to the original.
pub(crate) fn pass_through_on_panic(detour: impl FnOnce() -> Outcome) -> Outcome {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(detour)).unwrap_or_else(|payload| {
        crate::log_error(format_args!(
            "hook dispatch panicked ({}); passing through",
            panic_message(&*payload)
        ));
        Outcome::Passthrough
    })
}

/// Installs `hook` on `builder`'s target, reading its arguments through
/// `signature` (the [`signature`] of its params).
pub(super) fn install(
    builder: hooking::HookBuilder<'_, 'static>,
    signature: hooking::Signature,
    hook: DeclaredHook,
) -> Result<hooking::SavedRegisterHook<'static>, String> {
    // SAFETY: the script vouches that the target is the start of a function
    // taking the hook's arguments, which are all in registers.
    unsafe {
        builder.detour_save_registers_call(signature, move |call| {
            hook.entered_from
                .run(|| pass_through_on_panic(|| hook.dispatch_registers(call)))
        })
    }
    .map_err(|e| e.to_string())
}

/// Installs a hook on the function at `target` that gives `observe` the
/// first argument, a pointer, of every call, and lets the call run.
/// `entered_from` says how the function's code enters the detour.
#[cfg(feature = "hao-runtime")]
pub(crate) fn install_first_argument_observer(
    target: *mut u8,
    entered_from: super::EnteredFrom,
    observe: impl Fn(usize) + Send + Sync + 'static,
) -> Result<hooking::SavedRegisterHook<'static>, String> {
    let signature = hooking::Signature::new([ArgClass::Ptr], ReturnClass::Int);
    let target = super::code_address(target)?;
    // SAFETY: the caller vouches that `target` is the start of a function
    // whose first argument is a pointer.
    unsafe {
        hooking::HookBuilder::at(target)
            .with_writer(super::hook_writer())
            .detour_save_registers_call(signature, move |call| {
                entered_from.run(|| {
                    pass_through_on_panic(|| {
                        if let Some(ArgValue::Ptr(first)) = call.arg(0) {
                            observe(first);
                        }
                        Outcome::Passthrough
                    })
                })
            })
    }
    .map_err(|e| e.to_string())
}
