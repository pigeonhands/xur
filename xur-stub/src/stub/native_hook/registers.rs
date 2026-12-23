//! Hooks that read a call from its saved argument registers.
//!
//! A [native hook](super::declared) calls the original itself, from inside
//! its detour. That needs the original's return type, and it leaves the
//! detour's frames under the original, which a managed exception can't
//! cross (see [`original_under_hook`](super::original_under_hook)). So
//! every hook whose arguments and return are all in registers is a
//! `hooking` save-registers hook instead, whether its types were declared,
//! given by the runtime or are the callback's own: its detour reads and
//! rewrites the saved argument registers, and to run the original it
//! returns to a trampoline that jumps there with those registers, whatever
//! comes back.
//!
//! The arguments are still the [`DeclaredHook`]'s [`Param`]s: each one's
//! native type says which register it is in, and its conversion makes the
//! xur value. Only what a saved register can hold fits: integers, pointers,
//! floats, and a 16-byte pair of integers. A struct of another shape, a
//! struct return or an argument on the stack needs a native hook.

use hooking::native::{self, Type, Value};
use hooking::{ArgValue, NotInRegisters, Outcome, ReturnClass, ReturnValue};
use xur_runtime::Value as XurValue;

use xur_runtime::convert::ConvertCx;

use super::declared::{DeclaredHook, Mode, Param, Returned};

/// What to do about an argument the saved registers don't hold.
const DECLARE_THE_RETURN: &str = "a hook that reads it must know what the function returns: \
     declare the callback's return type (`-> Option<R>`), or the whole signature with \
     `hook_as::<fn(..) -> R>` (`create_as` for an address or a symbol)";

/// The signature hooking reads the saved registers through, for arguments of
/// `params` and a return the callback says is `said_return` (if it says).
/// Fails, naming the argument, if one isn't in a saved register, and for a
/// return that isn't in one register.
pub(super) fn signature(
    params: &[Param],
    said_return: Option<&Param>,
) -> Result<hooking::Signature, String> {
    if let Some(Param { native, .. }) = said_return
        && ReturnClass::of(native).is_none()
    {
        return Err(refused(NotInRegisters::Return { ty: native.clone() }));
    }
    // Any return in a register does: these detours don't call the original,
    // and an override's register comes from the value returned.
    let signature = native::Signature::builder()
        .args(params.iter().map(|param| param.native.clone()))
        .ret(Type::U64)
        .build()
        .map_err(|error| error.to_string())?;
    hooking::Signature::from_native(&signature).map_err(refused)
}

/// Why a hook can't read the saved registers, and what a script can do about
/// it.
fn refused(why: NotInRegisters) -> String {
    match why {
        NotInRegisters::Argument { index, .. } => {
            format!("argument {index} is a struct passed by value, and {DECLARE_THE_RETURN}")
        }
        NotInRegisters::ArgumentOnStack { index } => {
            format!("argument {index} is passed on the stack, and {DECLARE_THE_RETURN}")
        }
        NotInRegisters::Return { ty } => format!(
            "a `{ty}` is returned by value, which a hook reading the saved registers can't do"
        ),
        NotInRegisters::Variadic | NotInRegisters::Convention { .. } => why.to_string(),
        // A reason hooking adds later.
        _ => why.to_string(),
    }
}

/// The argument a saved register holds, as a value of its native type `ty`.
/// (Every argument is in a register of its type's class: the hook's
/// signature saw to it.)
pub(crate) fn argument(ty: &Type, register: Option<ArgValue>) -> Value {
    register
        .and_then(|register| register.to_native(ty))
        .unwrap_or(Value::Void)
}

/// `value` as a function returns it in a register. A struct, which no
/// single register returns, gives 0.
pub(crate) fn return_value(value: &Value) -> ReturnValue {
    ReturnValue::from_native(value).unwrap_or(ReturnValue::Int(0))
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
            .map(|(index, param)| param.to_xur(cx, &argument(&param.native, call.arg(index))))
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
                        .and_then(ArgValue::from_native)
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
            hook.entered_from.run(|| hook.dispatch_registers(call))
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
    let signature = hooking::Signature::new([hooking::ArgClass::Ptr], ReturnClass::Int);
    let target = super::code_address(target)?;
    // SAFETY: the caller vouches that `target` is the start of a function
    // whose first argument is a pointer.
    unsafe {
        hooking::HookBuilder::at(target)
            .with_writer(super::hook_writer())
            .detour_save_registers_call(signature, move |call| {
                entered_from.run(|| {
                    if let Some(ArgValue::Ptr(first)) = call.arg(0) {
                        observe(first);
                    }
                    Outcome::Passthrough
                })
            })
    }
    .map_err(|e| e.to_string())
}

#[cfg(all(test, feature = "hao-runtime"))]
mod tests {
    use std::hint::black_box;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use hao_runtime::gc_mode::is_cooperative;

    use super::super::EnteredFrom;
    use super::*;

    #[inline(never)]
    extern "C" fn first_plus(first: usize, second: i64) -> i64 {
        black_box(first as i64 + second)
    }

    #[test]
    fn a_call_whose_detour_panics_runs_the_original_and_leaves_no_mark() {
        let seen = Arc::new(AtomicUsize::new(0));
        let observed = Arc::clone(&seen);
        let mut hook = install_first_argument_observer(
            first_plus as *mut u8,
            EnteredFrom::CoreClrManaged,
            move |first| {
                observed.fetch_add(1, Ordering::SeqCst);
                assert_ne!(first, 40, "a detour that panics");
            },
        )
        .unwrap();
        let call: extern "C" fn(usize, i64) -> i64 = black_box(first_plus);
        // SAFETY: the target is this test's own function.
        unsafe { hooking::HookKind::apply_hook(&mut hook) }.unwrap();
        for (first, result) in [(1, 3), (40, 42), (2, 4)] {
            assert_eq!(call(first, 2), result);
            assert!(!is_cooperative());
        }
        // SAFETY: no call of it is running.
        unsafe { hooking::HookKind::remove_hook(&mut hook) }.unwrap();
        assert_eq!(seen.load(Ordering::SeqCst), 3);
    }
}
