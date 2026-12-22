//! Marshalling between saved registers and script values for method hooks,
//! and the `HookContext` a hook callback receives.

use std::ffi::c_void;
use std::sync::Mutex;

use facet::Facet;
use hao_il2cpp_runtime as rt;
use xur_runtime::convert::{ConvertCx, into_value};
use xur_runtime::desc::{Any, ListOf};
use xur_runtime::registry::{ModuleBuilder, RawSig};
use xur_runtime::{Dyn, FloatValue, Raise, RuntimeError, TypeDesc, Value};

use super::types::{XurUnityObject, XurVoidBlockHook};

/// What every call of one hooked method has in common.
pub(super) struct HookShape {
    /// The managed signature, for display.
    signature: String,
    /// The parameters, `this` first for an instance method.
    params: Vec<rt::GenericParam>,
    /// The `Il2CppTypeEnum` value of the return type.
    return_element: i32,
}

/// The saved registers of a hooked call that is still running.
struct LiveRegisters {
    /// The hook's original function.
    original: usize,
    int_regs: *mut u64,
    sse_regs: *mut [u8; 16],
}

/// What a hook callback did, and the registers it may still act on.
struct CallState {
    /// The call's saved registers, until its dispatch returns.
    live: Option<LiveRegisters>,
    /// The arguments the callback replaced, by parameter index.
    modified: Vec<(usize, Value)>,
    /// What `ctx.call()` returned, once it has run the original: the hook
    /// then never lets the original run again.
    returned: Option<hooking::ReturnValue>,
}

/// One hooked call, shared by every copy of its `HookContext`. The saved
/// registers are only valid while the hook's dispatch runs, so everything
/// that touches them goes through [`HookCall::while_live`], and the dispatch
/// [retires](HookCall::retire) the call before it returns.
pub(super) struct HookCall {
    state: Mutex<CallState>,
}

// SAFETY: the register pointers are only dereferenced under the mutex while
// `live` is set, which the dispatch that owns them clears (under the same
// mutex) before it returns; nothing else in the state is thread-bound.
unsafe impl Send for HookCall {}
// SAFETY: as for `Send`; all access is through the mutex.
unsafe impl Sync for HookCall {}

/// What a retired call's callback asked for.
pub(super) struct CallOutcome {
    pub(super) modified: Vec<(usize, Value)>,
    pub(super) returned: Option<hooking::ReturnValue>,
}

impl HookCall {
    /// A running call of the hook whose original function is `original`.
    ///
    /// # Safety
    /// `int_regs` and `sse_regs` must be the saved registers a hook dispatch
    /// was given, and stay valid until [`retire`](Self::retire) is called.
    pub(super) unsafe fn begin(
        original: usize,
        int_regs: *mut u64,
        sse_regs: *mut [u8; 16],
    ) -> Self {
        Self {
            state: Mutex::new(CallState {
                live: Some(LiveRegisters {
                    original,
                    int_regs,
                    sse_regs,
                }),
                modified: Vec::new(),
                returned: None,
            }),
        }
    }

    /// Ends the call: the registers are not touched after this returns, and
    /// later `set_arg`/`call` on the context raise. Gives what the callback
    /// asked for; a second call gives nothing.
    pub(super) fn retire(&self) -> CallOutcome {
        let mut state = xur_runtime::lock(&self.state);
        state.live = None;
        CallOutcome {
            modified: std::mem::take(&mut state.modified),
            returned: state.returned.take(),
        }
    }

    /// Runs `action` on the call's state while its registers are valid, or
    /// raises if the hook has already returned.
    fn while_live<T>(
        &self,
        action: impl FnOnce(&mut CallState) -> Result<T, RuntimeError>,
    ) -> Result<T, RuntimeError> {
        let mut state = xur_runtime::lock(&self.state);
        if state.live.is_none() {
            return Err(RuntimeError::new(
                "this HookContext's hook has returned: it can only be used inside its callback",
            ));
        }
        action(&mut state)
    }

    /// Records that the callback replaced argument `index` with `value`.
    fn set_arg(&self, index: usize, value: Value) -> Result<(), RuntimeError> {
        self.while_live(|state| {
            state.modified.push((index, value));
            Ok(())
        })
    }

    /// Runs the original with the saved registers (after writing the
    /// replaced arguments to them) and gives what it returned. The original
    /// runs at most once: a second call gives the first one's result.
    #[cfg(target_arch = "x86_64")]
    fn call_original(&self, shape: &HookShape) -> Result<hooking::ReturnValue, RuntimeError> {
        self.while_live(|state| {
            if let Some(earlier) = state.returned {
                return Ok(earlier);
            }
            let live = state.live.as_ref().expect("while_live checked it");
            // SAFETY: the call is live, so the pointers are the saved
            // registers its dispatch was given and still hold; the dispatch
            // does not use them while the callback (this) runs, and the
            // mutex keeps it from returning meanwhile.
            let regs = unsafe { hooking::SavedRegs::from_raw(live.int_regs, live.sse_regs) };
            for (index, value) in &state.modified {
                if let Some(param) = shape.params.get(*index) {
                    write_arg_to_regs(&regs, param, value);
                }
            }
            let original = std::ptr::NonNull::new(live.original as *mut c_void)
                .ok_or_else(|| RuntimeError::new("the hook has no original function"))?;
            // SAFETY: `original` is the hook's original function, and the
            // pointers are its live saved registers (see above).
            let raw =
                unsafe { hooking::call_with_saved_regs(original, live.int_regs, live.sse_regs) };
            let result =
                hooking::ReturnValue::from_call_result(&raw, return_class(shape.return_element));
            state.returned = Some(result);
            Ok(result)
        })
    }
}

/// Retires a [`HookCall`] when dropped, so its registers are never used
/// after the dispatch that owns them has returned, however it returns.
struct RetireOnDrop<'a>(&'a HookCall);

impl Drop for RetireOnDrop<'_> {
    fn drop(&mut self) {
        self.0.retire();
    }
}

/// The context object passed to a `method.hook()` callback in script.
/// Created per call. The argument values are the script's to keep; the
/// call itself (`set_arg`, `call`) is only usable until the hook returns.
#[derive(Facet, Clone)]
#[facet(opaque)]
pub(super) struct XurHookContext {
    shape: std::sync::Arc<HookShape>,
    args: Vec<Value>,
    call: std::sync::Arc<HookCall>,
    handle: xur_vm::SharedHandle,
}

impl XurHookContext {
    /// The index of the argument `key` names: its position, or its
    /// parameter's name.
    fn arg_index(&self, key: &Value) -> Result<usize, RuntimeError> {
        let index = match key {
            Value::Int(index) => index
                .to_usize()
                .ok_or_else(|| RuntimeError::new(format!("arg index {index} out of range")))?,
            Value::Str(name) => self
                .shape
                .params
                .iter()
                .position(|param| param.name.as_str() == name.as_ref())
                .ok_or_else(|| RuntimeError::new(format!("no arg named \"{name}\"")))?,
            _ => {
                return Err(RuntimeError::new(
                    "an argument is named by an int index or a string name",
                ));
            }
        };
        if index >= self.args.len() {
            return Err(RuntimeError::new(format!("arg index {index} out of range")));
        }
        Ok(index)
    }
}

impl std::fmt::Display for XurHookContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "HookContext({})", self.shape.signature)
    }
}

/// A script callback installed as a method hook.
#[cfg(target_arch = "x86_64")]
pub(super) struct ScriptHook {
    handle: xur_vm::SharedHandle,
    callback: Value,
    signature: String,
    return_element: i32,
    /// Built from the hook's metadata at the first call.
    shape: std::sync::OnceLock<std::sync::Arc<HookShape>>,
}

#[cfg(target_arch = "x86_64")]
impl ScriptHook {
    /// A hook that calls `callback` on `handle`'s VM, for a method with
    /// this `signature` and return type.
    pub(super) fn new(
        handle: xur_vm::SharedHandle,
        callback: Value,
        signature: String,
        return_element: i32,
    ) -> Self {
        Self {
            handle,
            callback,
            signature,
            return_element,
            shape: std::sync::OnceLock::new(),
        }
    }

    /// Runs the callback for one call of the hooked method and says what
    /// the hook does: pass through to the original, or return a value.
    pub(super) fn dispatch(
        &self,
        original: usize,
        meta: &rt::GenericHookMeta,
        regs: &hooking::SavedRegs,
    ) -> hooking::DispatchResult {
        let shape = self.shape.get_or_init(|| {
            std::sync::Arc::new(HookShape {
                signature: self.signature.clone(),
                params: meta.params.clone(),
                return_element: self.return_element,
            })
        });
        let mut args = Vec::with_capacity(shape.params.len());
        for param in &shape.params {
            match marshal_arg(&self.handle, regs, param) {
                Ok(value) => args.push(value),
                Err(_) => return hooking::DispatchResult::Passthrough,
            }
        }

        // SAFETY: the pointers are this dispatch's saved registers, and
        // `retire` below ends the call before the dispatch returns.
        let call = std::sync::Arc::new(unsafe {
            HookCall::begin(original, regs.int_regs(), regs.sse_regs())
        });
        let retire = RetireOnDrop(&call);
        let context = XurHookContext {
            shape: shape.clone(),
            args,
            call: call.clone(),
            handle: self.handle.clone(),
        };
        let Ok(context) = into_value(&self.handle, context) else {
            return hooking::DispatchResult::Passthrough;
        };

        let result = match self
            .handle
            .call_closure(&self.callback, std::slice::from_ref(&context))
        {
            Ok(value) => value,
            Err(e) => {
                crate::log_error(format_args!("hook error: {}", e.message()));
                return hooking::DispatchResult::Passthrough;
            }
        };

        let outcome = retire.0.retire();
        // Write back the replaced arguments (unless ctx.call() already did).
        if outcome.returned.is_none() {
            for (index, value) in &outcome.modified {
                if let Some(param) = shape.params.get(*index) {
                    write_arg_to_regs(regs, param, value);
                }
            }
        }
        interpret_hook_result(
            result,
            self.return_element,
            self.handle.lang(),
            outcome.returned,
        )
    }
}

// ---------------------------------------------------------------------------
// Generic hook marshalling
// ---------------------------------------------------------------------------

#[cfg(target_arch = "x86_64")]
pub(super) fn marshal_arg(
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
                | element::ARRAY => into_value(cx, XurUnityObject::at(raw as usize)),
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
pub(super) fn write_arg_to_regs(regs: &hooking::SavedRegs, param: &rt::GenericParam, val: &Value) {
    match param.slot {
        rt::ParamSlot::IntReg(i) => {
            let raw: u64 = match val {
                Value::Bool(b) => *b as u64,
                Value::Int(n) => n.to_i128() as u64,
                Value::Float(f) => f.as_f64() as u64,
                Value::Native(n) => n.with(|o: &XurUnityObject| o.address() as u64).unwrap_or(0),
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
        rt::ParamSlot::Stack { offset } => crate::log_error(format_args!(
            "parameter `{}` is passed on the stack (offset {offset}): not rewritten",
            param.name
        )),
        other => crate::log_error(format_args!(
            "parameter `{}` is passed in an unsupported slot ({other:?}): not rewritten",
            param.name
        )),
    }
}

/// The register a method with this managed return type returns in.
#[cfg(target_arch = "x86_64")]
pub(super) fn return_class(return_element: i32) -> hooking::ReturnClass {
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
pub(super) fn value_to_return(
    val: Value,
    return_element: i32,
) -> Result<hooking::ReturnValue, String> {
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
        Value::Native(ref n) => match n.with(|o: &XurUnityObject| o.address() as u64) {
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
pub(super) fn interpret_hook_result(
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
            crate::log_error(format_args!("hook override: {why}"));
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
pub(super) fn pass_through_after(
    returned: Option<hooking::ReturnValue>,
) -> hooking::DispatchResult {
    returned
        .map(hooking::ReturnValue::into_dispatch)
        .unwrap_or(hooking::DispatchResult::Passthrough)
}

/// The original's return value as a xur value, by the managed return type.
/// Fails for a return value of a kind not known here.
#[cfg(target_arch = "x86_64")]
pub(super) fn marshal_call_result(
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
            into_value(cx, XurUnityObject::at(p)).unwrap_or_else(|_| Value::int(p as i64))
        }
        _ => Value::int(int_val as i64),
    })
}

pub(super) fn register(m: &mut ModuleBuilder<'_>) {
    let argument_key = || TypeDesc::union([TypeDesc::of::<i64>(), TypeDesc::STR]);
    m.ty_named::<XurHookContext>("HookContext")
        .raw_method_sig(
            "arg",
            RawSig::new()
                .param("index_or_name", argument_key())
                .returns(TypeDesc::ANY),
            |_cx, args| {
                let [this, key] = args else {
                    return Err(RuntimeError::new(
                        "`arg` takes one argument (index or name)",
                    ));
                };
                with_context(this, |ctx| Ok(ctx.args[ctx.arg_index(key)?].clone()))
            },
        )
        .method("args", |ctx: &XurHookContext| -> Dyn<ListOf<Any>> {
            Dyn::new(Value::list(ctx.args.clone()))
        })
        .raw_method_sig(
            "set_arg",
            RawSig::new()
                .param("index_or_name", argument_key())
                .param("value", TypeDesc::ANY),
            |_cx, args| {
                let [this, key, value] = args else {
                    return Err(RuntimeError::new("`set_arg` takes a key and a value"));
                };
                with_context(this, |ctx| {
                    ctx.call.set_arg(ctx.arg_index(key)?, value.clone())
                })?;
                Ok(Value::Unit)
            },
        )
        .method("signature", |ctx: &XurHookContext| -> String {
            ctx.shape.signature.clone()
        })
        .method("call", |ctx: &XurHookContext| -> Raise<Value> {
            #[cfg(target_arch = "x86_64")]
            let result = ctx.call.call_original(&ctx.shape).and_then(|returned| {
                marshal_call_result(&ctx.handle, returned, ctx.shape.return_element)
            });
            #[cfg(not(target_arch = "x86_64"))]
            let result = Err(RuntimeError::new("call is only supported on x86_64"));
            Raise(result)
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
}

/// Runs `action` on the `HookContext` in `value`.
fn with_context<T>(
    value: &Value,
    action: impl FnOnce(&XurHookContext) -> Result<T, RuntimeError>,
) -> Result<T, RuntimeError> {
    let Value::Native(native) = value else {
        return Err(RuntimeError::new("expected a `HookContext`"));
    };
    native
        .with(action)
        .ok_or_else(|| RuntimeError::new("expected a `HookContext`"))?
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

    static ORIGINAL_CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

    extern "C" fn add_first_two(first: u64, second: u64) -> u64 {
        ORIGINAL_CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        first + second
    }

    fn shape_returning(return_element: i32) -> HookShape {
        HookShape {
            signature: String::new(),
            params: Vec::new(),
            return_element,
        }
    }

    #[test]
    fn a_context_runs_the_original_once_while_its_hook_is_running() {
        let mut int_regs = [0u64; hooking::hooks::INT_ARG_REGS];
        let mut sse_regs = [[0u8; 16]; hooking::hooks::SSE_ARG_REGS];
        // SAFETY: the arrays are as long as the accessors index and outlive
        // the registers made from them.
        let regs =
            unsafe { hooking::SavedRegs::from_raw(int_regs.as_mut_ptr(), sse_regs.as_mut_ptr()) };
        regs.write_int(0, 40);
        regs.write_int(1, 2);
        // SAFETY: the arrays outlive `call`, which is retired below.
        let call = unsafe {
            HookCall::begin(
                add_first_two as *const () as usize,
                int_regs.as_mut_ptr(),
                sse_regs.as_mut_ptr(),
            )
        };
        let shape = shape_returning(rt::element::I8);
        assert_eq!(call.call_original(&shape), Ok(ReturnValue::Int(42)));
        // A second call gives the first result without running it again.
        assert_eq!(call.call_original(&shape), Ok(ReturnValue::Int(42)));
        assert_eq!(ORIGINAL_CALLS.load(std::sync::atomic::Ordering::Relaxed), 1);
        assert_eq!(call.retire().returned, Some(ReturnValue::Int(42)));
    }

    #[test]
    fn a_context_kept_past_its_hook_raises_instead_of_touching_the_registers() {
        let mut int_regs = [0u64; hooking::hooks::INT_ARG_REGS];
        let mut sse_regs = [[0u8; 16]; hooking::hooks::SSE_ARG_REGS];
        // SAFETY: the arrays outlive `call`, which is retired below.
        let call = unsafe { HookCall::begin(0, int_regs.as_mut_ptr(), sse_regs.as_mut_ptr()) };
        assert!(call.set_arg(0, Value::int(1)).is_ok());
        {
            let _retire = RetireOnDrop(&call);
        }
        // The registers are gone: both entry points raise.
        let after = call.set_arg(0, Value::int(2)).unwrap_err();
        assert!(
            after.message().contains("has returned"),
            "{}",
            after.message()
        );
        assert!(
            call.call_original(&shape_returning(rt::element::I8))
                .is_err()
        );
        // Retiring took what the callback asked for; nothing is left.
        assert!(call.retire().modified.is_empty());
    }
}
