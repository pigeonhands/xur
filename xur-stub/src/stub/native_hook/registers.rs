//! Hooks on a function whose return type nobody stated.
//!
//! A [native hook](super::declared) calls the original itself, so it must
//! know what the original returns. A hook that doesn't is a `hooking`
//! save-registers hook instead: its detour reads and rewrites the saved
//! argument registers, and to run the original it returns to a trampoline
//! that jumps there with those registers, whatever comes back.
//!
//! The arguments are still the [`DeclaredHook`]'s [`Param`]s: each one's
//! native type says which register it is in, and its conversion makes the
//! xur value. Only what a saved register can hold fits: integers, pointers,
//! floats, and a 16-byte pair of integers. A struct of another shape or an
//! argument on the stack needs the return type, and so a native hook.

use hooking::native::{Struct, Type, Value};
use hooking::{ArgClass, ArgSlot, ArgValue, Outcome, ReturnClass, ReturnValue};
use xur_runtime::Value as XurValue;

use super::declared::{DeclaredHook, Mode, Param, int_native, int_value};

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

/// The signature hooking reads the saved registers through, for arguments of
/// `params`. Fails, naming the argument, if one isn't in a saved register.
pub(super) fn signature(params: &[Param]) -> Result<hooking::Signature, String> {
    let classes = params
        .iter()
        .enumerate()
        .map(|(index, param)| {
            argument_class(&param.native).ok_or_else(|| {
                format!("argument {index} is a struct passed by value, and {DECLARE_THE_RETURN}")
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    // The return class is never read: these detours don't call the
    // original, and an override's register comes from the value returned.
    let signature = hooking::Signature::new(classes, ReturnClass::Int);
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

/// The argument a saved register holds, as a value of the param's native
/// type. An integer register is read at the type's own width.
fn native_argument(param: &Param, argument: Option<ArgValue>) -> Value {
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
fn register_argument(value: &Value) -> Option<ArgValue> {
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

/// What a detour's `Option` result does to a call whose return type is not
/// known: `None` runs the original, and `Some(v)` returns `v` in the
/// register of its own kind: a float in `xmm0` (at its own width), an
/// integer or a bool in `rax`. Any other value returns 0.
fn outcome(result: &XurValue, lang: &xur_resolve::LangItems) -> Outcome {
    let XurValue::Adt(adt) = result else {
        return Outcome::Passthrough;
    };
    if adt.ctor != lang.some {
        return Outcome::Passthrough;
    }
    Outcome::Return(match adt.fields.first() {
        Some(XurValue::Int(value)) => ReturnValue::Int(value.to_i128() as u64),
        Some(XurValue::Bool(value)) => ReturnValue::Int(u64::from(*value)),
        Some(XurValue::Float(xur_runtime::FloatValue::F32(value))) => ReturnValue::F32(*value),
        Some(XurValue::Float(xur_runtime::FloatValue::F64(value))) => ReturnValue::F64(*value),
        Some(_) | None => ReturnValue::Int(0),
    })
}

impl DeclaredHook {
    /// Runs the callback for one call, read from its saved registers.
    fn dispatch_registers(&self, call: &hooking::Call<'_>) -> Outcome {
        let cx = self.callback.cx();
        let arguments: Vec<Value> = self
            .params
            .iter()
            .enumerate()
            .map(|(index, param)| native_argument(param, call.arg(index)))
            .collect();
        let inputs: Vec<XurValue> = self
            .params
            .iter()
            .zip(&arguments)
            .map(|(param, argument)| param.to_xur(cx, argument))
            .collect();
        let result = match self.callback.call(&inputs) {
            Ok(result) => result,
            Err(e) => {
                crate::log_error(format_args!("hook callback error: {}", e.message()));
                return Outcome::Passthrough;
            }
        };
        match self.mode {
            Mode::Detour => outcome(&result, cx.lang()),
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
fn pass_through_on_panic(detour: impl FnOnce() -> Outcome) -> Outcome {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(detour)).unwrap_or_else(|payload| {
        crate::log_error(format_args!(
            "hook dispatch panicked ({}); passing through",
            panic_message(&*payload)
        ));
        Outcome::Passthrough
    })
}

/// Installs `hook`, whose return type is not known, on `builder`'s target.
pub(super) fn install(
    builder: hooking::HookBuilder<'_, 'static>,
    hook: DeclaredHook,
) -> Result<hooking::SavedRegisterHook<'static>, String> {
    let signature = signature(&hook.params)?;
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
