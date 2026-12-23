//! A method hook: the script callback it runs, and the `HookContext` the
//! callback receives.
//!
//! The hooked method's [native signature](super::signature), from its
//! metadata, says where each argument is and how it converts. A method
//! whose arguments are all in registers, and that returns in one, is hooked
//! through the saved registers. Any other method (a struct by value, an
//! argument on the stack, a struct returned) is hooked as a `hooking` native
//! hook, which reads each argument where the calling convention puts it.
//! Either way a callback that returns `None` resumes the method once the
//! hook is off the stack, with the arguments the callback replaced; only a
//! callback that asks for the result (`ctx.call()`) has the original called
//! from inside the hook.

use std::sync::{Arc, Mutex};

use facet::Facet;
use hao_il2cpp_runtime::NativeKind;
use hooking::native::{CallConv, StructValue, Type, Value as NativeValue};
use hooking::{NativeCall, NativeOutcome};
use xur_runtime::convert::{ConvertCx, into_value};
use xur_runtime::desc::{Any, ListOf};
use xur_runtime::registry::{ModuleBuilder, RawSig};
use xur_runtime::{Dyn, Raise, RuntimeError, TypeDesc, Value};

use super::signature::MethodDescription;
use super::types::XurVoidBlockHook;
use crate::stub::native_hook::declared::{Conversion, InstalledHook, Param};
#[cfg(target_arch = "x86_64")]
use crate::stub::native_hook::original_under_hook;
use crate::stub::native_hook::registers;
use crate::stub::native_hook::{self, set_after_the_original, value_types};

/// What every call of one hooked method has in common, made once when the
/// hook is installed.
struct HookShape {
    /// The managed signature, for display.
    signature: String,
    /// The name of each argument the callback sees, `this` first for an
    /// instance method.
    names: Vec<String>,
    /// How each of those arguments converts. (The method's compiled code
    /// takes one more, the trailing `MethodInfo*`, which passes through.)
    params: Vec<Param>,
    /// How the return value converts.
    ret: Param,
}

impl HookShape {
    /// The shape of a hook on `method`.
    fn new(method: &MethodDescription) -> Self {
        let (names, params) = method
            .arguments
            .iter()
            .map(|argument| {
                let param = param_of(&argument.native_type, argument.kind);
                (argument.name.clone(), param)
            })
            .unzip();
        Self {
            signature: method.signature.clone(),
            names,
            params,
            ret: param_of(&method.returned.native_type, method.returned.kind),
        }
    }
}

/// How a value passed as `native_type`, which is a `kind` to managed code,
/// converts to and from a xur value.
pub(super) fn param_of(native_type: &Type, kind: NativeKind) -> Param {
    let conversion = match kind {
        NativeKind::Nothing => Conversion::Unit,
        NativeKind::Boolean => Conversion::Bool,
        NativeKind::Integer | NativeKind::Address => Conversion::Int,
        NativeKind::Float => Conversion::Float,
        NativeKind::Object => Conversion::Value(value_types::il2cpp_object()),
        NativeKind::Struct => Conversion::Bytes,
    };
    Param {
        native: native_type.clone(),
        conversion,
    }
}

/// `value` as a native value of `param`'s type, by the loose rules of a
/// hook context, whose values carry no declared type: beside a value of the
/// param's own kind, an integer parameter takes a bool, a float (truncated)
/// or an object (its address), a bool takes an integer, and an object takes
/// an integer address. `None` for a value that is none of those.
pub(super) fn loose_native(
    param: &Param,
    cx: &dyn ConvertCx,
    value: &Value,
) -> Option<NativeValue> {
    match (param.conversion, value) {
        (Conversion::Bool, Value::Int(number)) => {
            NativeValue::from_int(&param.native, i128::from(number.to_i128() != 0))
        }
        (Conversion::Int, Value::Bool(flag)) => {
            NativeValue::from_int(&param.native, i128::from(*flag))
        }
        (Conversion::Int, Value::Float(number)) => {
            NativeValue::from_int(&param.native, number.as_f64() as i128)
        }
        (Conversion::Int, Value::Native(_)) => {
            let mut address = 0usize;
            let object = value_types::il2cpp_object();
            (object.write)(cx, value, (&raw mut address).cast())
                .then(|| NativeValue::from_int(&param.native, address as i128))
                .flatten()
        }
        (Conversion::Value(_), Value::Int(address)) if param.native == Type::Pointer => {
            NativeValue::from_int(&param.native, address.to_i128())
        }
        // Every other value converts as one of the param's own type does.
        (_, value) => param.to_native(cx, value),
    }
}

/// The zero of the native type `native`.
fn zero(native: &Type) -> NativeValue {
    match native {
        Type::Struct(layout) => StructValue::zeroed(layout.clone()).into(),
        scalar => NativeValue::from_int(scalar, 0).unwrap_or(NativeValue::Void),
    }
}

/// A hook's override `value` as the method's return value: a value the
/// return type takes (see [`loose_native`]) is returned, and anything else
/// (`Skip`, `()`) returns zero.
pub(super) fn override_value(ret: &Param, cx: &dyn ConvertCx, value: &Value) -> NativeValue {
    loose_native(ret, cx, value).unwrap_or_else(|| zero(&ret.native))
}

/// The running call of a hook, as its dispatch was given it. The lifetimes
/// are erased: a pointer is only used while the call is live.
#[derive(Clone, Copy)]
enum LiveCall {
    /// A call read from its saved registers.
    #[cfg(target_arch = "x86_64")]
    Registers(*const hooking::Call<'static>),
    /// A call read through its native signature.
    Native(*const NativeCall<'static>),
}

impl LiveCall {
    #[cfg(target_arch = "x86_64")]
    fn registers(call: &hooking::Call<'_>) -> Self {
        Self::Registers(std::ptr::from_ref(call).cast())
    }

    fn native(call: &NativeCall<'_>) -> Self {
        Self::Native(std::ptr::from_ref(call).cast())
    }

    /// Argument `index` of the call, which converts as `param`.
    ///
    /// # Safety
    /// The dispatch the call was given to must still be running.
    unsafe fn argument(self, index: usize, param: &Param) -> NativeValue {
        match self {
            #[cfg(target_arch = "x86_64")]
            // SAFETY: the caller says the call's dispatch is still running.
            Self::Registers(call) => {
                registers::argument(&param.native, unsafe { &*call }.arg(index))
            }
            // SAFETY: as above.
            Self::Native(call) => unsafe { &*call.cast::<NativeCall<'_>>() }
                .args()
                .value(index),
        }
    }

    /// Runs the original with the call's arguments, those in `modified`
    /// replaced, and gives what it returned.
    ///
    /// # Safety
    /// The dispatch the call was given to must still be running.
    unsafe fn run_original(
        self,
        shape: &HookShape,
        cx: &dyn ConvertCx,
        modified: &[(usize, Value)],
    ) -> NativeValue {
        match self {
            #[cfg(target_arch = "x86_64")]
            Self::Registers(call) => {
                // SAFETY: the caller says the call's dispatch is still running.
                let call = unsafe { &*call };
                rewrite_registers(call, shape, cx, modified);
                call.call_original_forwarded_raw()
                    .to_native(&shape.ret.native)
                    .unwrap_or(NativeValue::Void)
            }
            Self::Native(call) => {
                // SAFETY: as above.
                run_native_original(
                    unsafe { &*call.cast::<NativeCall<'_>>() },
                    shape,
                    cx,
                    modified,
                )
            }
        }
    }
}

/// The arguments of `shape`'s method that `modified` replaces, each as a
/// native value of its parameter's type. A replacement of no kind its
/// parameter takes is logged, and left out.
fn replacements<'a>(
    shape: &'a HookShape,
    cx: &'a dyn ConvertCx,
    modified: &'a [(usize, Value)],
) -> impl Iterator<Item = (usize, NativeValue)> + 'a {
    modified.iter().filter_map(move |(index, value)| {
        let param = shape.params.get(*index)?;
        let native = loose_native(param, cx, value);
        if native.is_none() {
            crate::log_error(format_args!(
                "parameter `{}` can't be set to a value of kind {}: not rewritten",
                shape.names[*index],
                value.kind()
            ));
        }
        Some((*index, native?))
    })
}

/// Writes the arguments `modified` replaces to the saved registers of
/// `call`, which the original then runs with.
#[cfg(target_arch = "x86_64")]
fn rewrite_registers(
    call: &hooking::Call<'_>,
    shape: &HookShape,
    cx: &dyn ConvertCx,
    modified: &[(usize, Value)],
) {
    for (index, native) in replacements(shape, cx, modified) {
        let written = hooking::ArgValue::from_native(&native)
            .ok_or_else(|| "it is in no register".to_owned())
            .and_then(|argument| call.set_arg(index, argument).map_err(|e| e.to_string()));
        if let Err(why) = written {
            crate::log_error(format_args!(
                "parameter `{}` was not rewritten: {why}",
                shape.names[index]
            ));
        }
    }
}

/// The arguments of `call` with those in `modified` replaced: one value of
/// each argument's type, as the original takes them. `None` when nothing is
/// replaced.
fn native_arguments(
    call: &NativeCall<'_>,
    shape: &HookShape,
    cx: &dyn ConvertCx,
    modified: &[(usize, Value)],
) -> Option<Vec<NativeValue>> {
    if modified.is_empty() {
        return None;
    }
    let arguments = call.args();
    let mut values: Vec<NativeValue> = (0..arguments.len())
        .map(|index| arguments.value(index))
        .collect();
    for (index, native) in replacements(shape, cx, modified) {
        // A value not of its argument's type would make the hook drop every
        // replacement: that one argument keeps the caller's value instead.
        if native.ty() == shape.params[index].native {
            values[index] = native;
        } else {
            crate::log_error(format_args!(
                "parameter `{}` was set to a value not of its native type: not rewritten",
                shape.names[index]
            ));
        }
    }
    Some(values)
}

/// Runs the original of `call` from inside its detour with its arguments,
/// those in `modified` replaced, and gives what it returned: what a
/// callback that asks for the result gets.
fn run_native_original(
    call: &NativeCall<'_>,
    shape: &HookShape,
    cx: &dyn ConvertCx,
    modified: &[(usize, Value)],
) -> NativeValue {
    match native_arguments(call, shape, cx, modified) {
        None => call.call_original(),
        Some(values) => call.call_original_with(&values).unwrap_or_else(|error| {
            crate::log_error(format_args!(
                "hook: calling the original with the replaced arguments failed ({error}); \
                 calling it with its own"
            ));
            call.call_original()
        }),
    }
}

/// What a hook callback did, and the call it may still act on.
struct CallState {
    /// The call, until its dispatch returns.
    live: Option<LiveCall>,
    /// The arguments the callback replaced, by index.
    modified: Vec<(usize, Value)>,
    /// What `ctx.call()` returned, once it has run the original: the hook
    /// then never lets the original run again.
    returned: Option<NativeValue>,
}

/// One hooked call, shared by every copy of its `HookContext`. The call is
/// only valid while the hook's dispatch runs, so everything that touches it
/// goes through [`HookCall::while_live`], and the dispatch
/// [retires](HookCall::retire) the call before it returns.
pub(super) struct HookCall {
    state: Mutex<CallState>,
}

// SAFETY: the call pointer is only dereferenced under the mutex while
// `live` is set, which the dispatch that owns the call clears (under the
// same mutex) before it returns; nothing else in the state is thread-bound.
unsafe impl Send for HookCall {}
// SAFETY: as for `Send`; all access is through the mutex.
unsafe impl Sync for HookCall {}

/// What a retired call's callback asked for.
struct CallOutcome {
    modified: Vec<(usize, Value)>,
    returned: Option<NativeValue>,
}

impl HookCall {
    /// A running call.
    ///
    /// # Safety
    /// `call` must stay valid until [`retire`](Self::retire) is called.
    unsafe fn begin(call: LiveCall) -> Self {
        Self {
            state: Mutex::new(CallState {
                live: Some(call),
                modified: Vec::new(),
                returned: None,
            }),
        }
    }

    /// Ends the call: it is not touched after this returns, and later
    /// `set_arg`/`call` on the context raise. Gives what the callback asked
    /// for; a second call gives nothing.
    fn retire(&self) -> CallOutcome {
        let mut state = xur_runtime::lock(&self.state);
        state.live = None;
        CallOutcome {
            modified: std::mem::take(&mut state.modified),
            returned: state.returned.take(),
        }
    }

    /// Runs `action` on the call's state while the call is valid, or raises
    /// if the hook has already returned.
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
    /// Raises once the original has run, which is never run again.
    fn set_arg(&self, index: usize, value: Value) -> Result<(), RuntimeError> {
        self.while_live(|state| {
            if state.returned.is_some() {
                return Err(set_after_the_original());
            }
            state.modified.push((index, value));
            Ok(())
        })
    }

    /// Runs the original with the call's arguments, the replaced ones
    /// replaced, and gives what it returned. The original runs at most
    /// once: a second call gives the first one's result.
    fn call_original(
        &self,
        shape: &HookShape,
        cx: &dyn ConvertCx,
    ) -> Result<NativeValue, RuntimeError> {
        self.while_live(|state| {
            if let Some(earlier) = &state.returned {
                return Ok(earlier.clone());
            }
            let Some(live) = state.live else {
                return Err(RuntimeError::new("this HookContext's hook has returned"));
            };
            // SAFETY: the call is live, so its dispatch is still running,
            // and the mutex keeps it from returning meanwhile.
            let returned = original_under_hook::run(|| unsafe {
                live.run_original(shape, cx, &state.modified)
            });
            state.returned = Some(returned.clone());
            Ok(returned)
        })
    }
}

/// Retires a [`HookCall`] when dropped, so the call is never used after the
/// dispatch that owns it has returned, however it returns.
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
    shape: Arc<HookShape>,
    args: Vec<Value>,
    call: Arc<HookCall>,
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
                .names
                .iter()
                .position(|parameter| parameter.as_str() == name.as_ref())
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
struct ScriptHook {
    handle: xur_vm::SharedHandle,
    callback: Value,
    shape: Arc<HookShape>,
}

/// What a callback's result asks for: `Some(v)` (or a bare value) overrides
/// the return with `v`; `None` (or a bare `()`) doesn't.
fn override_of(result: Value, lang: &xur_resolve::LangItems) -> Option<Value> {
    match result {
        Value::Adt(adt) if adt.ctor == lang.none => None,
        Value::Adt(adt) if adt.ctor == lang.some => {
            Some(adt.fields.first().cloned().unwrap_or(Value::Unit))
        }
        // A callback with no result lets the method run.
        Value::Unit => None,
        other => Some(other),
    }
}

impl ScriptHook {
    /// A hook that calls `callback` on `handle`'s VM, for a method of this
    /// `shape`.
    fn new(handle: xur_vm::SharedHandle, callback: Value, shape: HookShape) -> Self {
        Self {
            handle,
            callback,
            shape: Arc::new(shape),
        }
    }

    /// Runs the callback for the call `live` of the hooked method, and says
    /// how the call ends.
    ///
    /// # Safety
    /// `live` must be the call of the dispatch this runs in.
    unsafe fn dispatch(&self, live: LiveCall) -> Ending {
        let shape = &self.shape;
        let cx: &dyn ConvertCx = &self.handle;
        let args = shape
            .params
            .iter()
            .enumerate()
            // SAFETY: the caller's dispatch is running.
            .map(|(index, param)| param.to_xur(cx, &unsafe { live.argument(index, param) }))
            .collect();

        // SAFETY: `retire` below ends the call before this dispatch, which
        // `live` outlives, returns.
        let hook_call = Arc::new(unsafe { HookCall::begin(live) });
        let retire = RetireOnDrop(&hook_call);
        let context = XurHookContext {
            shape: Arc::clone(shape),
            args,
            call: Arc::clone(&hook_call),
            handle: self.handle.clone(),
        };
        let result = into_value(cx, context).and_then(|context| {
            self.handle
                .call_closure(&self.callback, std::slice::from_ref(&context))
        });
        let outcome = retire.0.retire();
        let overridden = match result {
            Ok(result) => override_of(result, cx.lang()),
            Err(e) => {
                crate::log_error(format_args!("hook error: {}", e.message()));
                // The original runs with its own arguments, unless the
                // callback ran it before it failed.
                return match outcome.returned {
                    Some(returned) => Ending::Return(returned),
                    None => Ending::Original(Vec::new()),
                };
            }
        };
        match (overridden, outcome.returned) {
            (Some(value), _) => Ending::Return(override_value(&shape.ret, cx, &value)),
            (None, Some(returned)) => Ending::Return(returned),
            (None, None) => Ending::Original(outcome.modified),
        }
    }
}

/// How a hooked call ends.
enum Ending {
    /// It returns this value, and the original doesn't run (again).
    Return(NativeValue),
    /// The original runs, with these arguments replaced.
    Original(Vec<(usize, Value)>),
}

/// Makes a hook on the compiled code at `target` of `method`, running
/// `callback` on `handle`'s VM for every call. The returned hook owns it; it
/// must be applied, and stays applied when it is dropped.
pub(super) fn install(
    target: *mut u8,
    method: &MethodDescription,
    handle: xur_vm::SharedHandle,
    callback: Value,
) -> Result<InstalledHook, String> {
    let hook = ScriptHook::new(handle, callback, HookShape::new(method));
    let target = native_hook::code_address(target)?;
    let builder = hooking::HookBuilder::at(target).with_writer(native_hook::hook_writer());
    let signature = method.native_signature(CallConv::default())?;

    #[cfg(target_arch = "x86_64")]
    if let Ok(in_registers) = hooking::Signature::from_native(&signature) {
        let detour = move |call: &hooking::Call<'_>| {
            // SAFETY: `call` is this dispatch's.
            match unsafe { hook.dispatch(LiveCall::registers(call)) } {
                Ending::Return(value) => hooking::Outcome::Return(registers::return_value(&value)),
                Ending::Original(modified) => {
                    rewrite_registers(call, &hook.shape, &hook.handle, &modified);
                    hooking::Outcome::Passthrough
                }
            }
        };
        // SAFETY: the caller vouches that `target` is the code of a method
        // whose metadata gave `method`, whose arguments are all in
        // registers.
        return unsafe { builder.detour_save_registers_call(in_registers, detour) }
            .map(InstalledHook::Registers)
            .map_err(|e| e.to_string());
    }

    let detour = move |call: &NativeCall<'_>| {
        // SAFETY: `call` is this dispatch's.
        match unsafe { hook.dispatch(LiveCall::native(call)) } {
            Ending::Return(value) => NativeOutcome::Return(value),
            // The original runs once the hook is off the stack.
            Ending::Original(modified) => {
                match native_arguments(call, &hook.shape, &hook.handle, &modified) {
                    Some(values) => NativeOutcome::ResumeWith(values),
                    None => NativeOutcome::Resume,
                }
            }
        }
    };
    // SAFETY: the caller vouches that `target` is the code of a method whose
    // metadata gave `signature`.
    unsafe { builder.detour_native_resumable(signature, detour) }
        .map(InstalledHook::Native)
        .map_err(|e| e.to_string())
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
            // Said once: the original this runs is beneath the hook's
            // frames, which nothing unwinds an exception through.
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| {
                crate::log_error(format_args!(
                    "`ctx.call()` runs the hooked method beneath its hook: an exception the \
                     method throws there ends the process (a hook that returns without it \
                     lets the method run once the hook is off the stack)"
                ));
            });
            Raise(
                ctx.call
                    .call_original(&ctx.shape, &ctx.handle)
                    .map(|returned| ctx.shape.ret.to_xur(&ctx.handle, &returned)),
            )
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
