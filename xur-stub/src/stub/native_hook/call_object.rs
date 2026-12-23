//! A script's `Call`: one call of a hooked function, handed to a callback
//! that declares it as its only parameter instead of the function's
//! arguments.
//!
//! The callback reads the arguments (`arg`), replaces them (`set_arg`) and
//! can run the original itself (`original`, `original_unchanged`) to see
//! what it returns. Its `Option` result decides the call as any detour's
//! does: `Some(v)` returns `v`, and `None` lets the original run, with the
//! arguments as they now are. An original the callback has already run is
//! not run again: `None` then returns what it returned.
//!
//! The original the hook lets run is resumed once the detour is off the
//! stack. One the callback runs is beneath the detour's frames, which a
//! managed runtime can't take an exception across; so for a hook on managed
//! code the call is made through the runtime's catching helper (see
//! [`hooked_original`]), and the
//! callback gets the exception as a script error, or as a value from
//! `try_original` and `try_original_unchanged`. What the callback then
//! returns decides the call as ever: `Some(v)` returns `v`, and the
//! exception is gone; with `None`, or when the callback fails, the caller
//! catches the exception the original threw. Of several runs of the
//! original the last is the one that counts.
//!
//! Where no helper can make the call, asking for it is an error before
//! anything runs, and [installing](warn_if_refused) the hook says so.
//!
//! Once the callback has run the original, `set_arg` raises: the original
//! doesn't run again by itself, so the argument would reach nothing.
//!
//! An argument that is a struct of no type xur knows is `()`. It can't be
//! read or replaced; `()` given for it to `original` is the struct the
//! function was called with.
//!
//! The argument values are the script's to keep; the call itself is only
//! usable until the hook returns, and raises after.

use std::sync::{Arc, Mutex};

use facet::Facet;
use hooking::NativeCall;
use hooking::NativeOutcome;
use hooking::native::Value;
use xur_resolve::RtType;
use xur_runtime::convert::{ConvertCx, into_value};
use xur_runtime::registry::{ModuleBuilder, RawSig, TypeBuilder};
use xur_runtime::{RuntimeError, TypeDesc, Value as XurValue, XurCallback};

#[cfg(any(feature = "hao-runtime", feature = "mono"))]
use super::declared::Conversion;
use super::declared::Param;
use super::original_under_hook;
#[cfg(any(feature = "hao-runtime", feature = "mono"))]
use crate::stub::managed::{
    Error,
    hooked_original::{self, Ended, Returned, Route},
};

/// What every call of one hook shares: the hooked function's types, and how
/// its original is called from a callback.
pub(crate) struct Shape {
    pub(super) params: Vec<Param>,
    pub(super) ret: Param,
    /// The hooked address.
    #[cfg(any(feature = "hao-runtime", feature = "mono"))]
    pub(super) address: usize,
    /// For a managed runtime's code, how the callback's call of it is made.
    #[cfg(any(feature = "hao-runtime", feature = "mono"))]
    pub(super) managed: Option<ManagedOriginal>,
}

/// A managed method as the original of a hook.
#[cfg(any(feature = "hao-runtime", feature = "mono"))]
pub(super) struct ManagedOriginal {
    /// The method, when the hook found it by name.
    pub(super) method: Option<&'static crate::stub::native_hook::managed_method::ManagedMethod>,
    pub(super) route: Route,
}

/// Says, when a hook whose callback takes a `Call` is installed on managed
/// code whose original can't be called from it, that it can't.
pub(super) fn warn_if_refused(shape: &Shape) {
    #[cfg(any(feature = "hao-runtime", feature = "mono"))]
    if let Some(ManagedOriginal {
        method,
        route: Route::Refused(why),
    }) = &shape.managed
    {
        let what = match method {
            Some(method) => format!("`{method}`"),
            None => "managed code".to_owned(),
        };
        crate::log_warning(format_args!(
            "hook on {what}: `call.original()` would raise in its callback ({why}); \
             `None` still lets the method run"
        ));
    }
    #[cfg(not(any(feature = "hao-runtime", feature = "mono")))]
    let _ = shape;
}

/// How the last run of the original a callback made ended.
enum OriginalEnd {
    /// It returned this, in both forms.
    Returned {
        /// `None` for a runtime's object, which is only an address at the
        /// moment it is written back.
        native: Option<Value>,
        value: XurValue,
    },
    /// It threw, and nobody has been told but the callback.
    #[cfg(any(feature = "hao-runtime", feature = "mono"))]
    Threw(hao_runtime::CaughtException),
}

/// Why a callback's call of the original gave it nothing.
pub(super) enum OriginalError {
    /// The call could not be made: nothing ran.
    NotCalled(RuntimeError),
    /// The original threw.
    #[cfg(any(feature = "hao-runtime", feature = "mono"))]
    Threw { type_name: String, message: String },
}

impl From<RuntimeError> for OriginalError {
    fn from(error: RuntimeError) -> Self {
        Self::NotCalled(error)
    }
}

impl From<OriginalError> for RuntimeError {
    fn from(error: OriginalError) -> Self {
        match error {
            OriginalError::NotCalled(error) => error,
            #[cfg(any(feature = "hao-runtime", feature = "mono"))]
            OriginalError::Threw { type_name, message } => {
                RuntimeError::new(Error::Managed { type_name, message }.to_string())
            }
        }
    }
}

#[cfg(any(feature = "hao-runtime", feature = "mono"))]
impl From<OriginalError> for Error {
    fn from(error: OriginalError) -> Self {
        match error {
            OriginalError::NotCalled(error) => Error::Clr(error.message().to_owned()),
            OriginalError::Threw { type_name, message } => Error::Managed { type_name, message },
        }
    }
}

/// Whether `callback` takes the call itself: one parameter, declared
/// `Call`.
pub(super) fn takes_call(callback: &XurCallback) -> bool {
    let Some(types) = callback.param_types() else {
        return false;
    };
    let [Some(RtType::Native { id, .. })] = types.as_slice() else {
        return false;
    };
    callback.cx().registry().type_of_shape(XurCall::SHAPE) == Some(*id)
}

/// A running call, by what its hook's detour is.
#[derive(Clone, Copy)]
enum LiveCall {
    Native(*const NativeCall<'static>),
    #[cfg(all(feature = "hao-runtime", target_arch = "x86_64"))]
    Managed(*mut hao_runtime::hook::HookedCall<'static>),
}

struct State {
    /// The call, until its dispatch returns.
    live: Option<LiveCall>,
    /// The arguments as they now are.
    current: Vec<XurValue>,
    /// Whether `set_arg` replaced one.
    changed: bool,
    /// How the original ended, once the callback has run it.
    ended: Option<OriginalEnd>,
}

/// One hooked call, shared by every copy of its `Call`.
pub(super) struct HookedCall {
    shape: Arc<Shape>,
    /// The arguments the function was called with.
    entry: Vec<XurValue>,
    state: Mutex<State>,
}

// SAFETY: the call pointer is only dereferenced under the mutex while
// `live` is set, which the dispatch that owns the call clears (under the
// same mutex) before it returns; the rest is script values and the hook's
// shape, which any thread may hold.
unsafe impl Send for HookedCall {}
// SAFETY: as for `Send`; all access to the state is through the mutex.
unsafe impl Sync for HookedCall {}

/// The script's `Call`.
#[derive(Facet, Clone)]
#[facet(opaque)]
pub(crate) struct XurCall(Arc<HookedCall>);

impl std::fmt::Display for XurCall {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Call({} arguments)", self.0.entry.len())
    }
}

/// Ends a call when dropped, so it is never used after the dispatch that
/// owns it has returned, however it returns.
struct EndOnDrop<'a>(&'a HookedCall);

impl Drop for EndOnDrop<'_> {
    fn drop(&mut self) {
        xur_runtime::lock(&self.0.state).live = None;
    }
}

impl HookedCall {
    fn index(&self, index: i64) -> Result<usize, RuntimeError> {
        usize::try_from(index)
            .ok()
            .filter(|index| *index < self.entry.len())
            .ok_or_else(|| {
                RuntimeError::new(format!(
                    "argument {index} of a call with {}",
                    self.entry.len()
                ))
            })
    }

    /// Runs `action` on the call's state while the call is running, or
    /// raises if its hook has returned. The call is there for as long as
    /// `action` runs: its dispatch waits for the state before it returns.
    fn while_live<T, E: From<RuntimeError>>(
        &self,
        action: impl FnOnce(&mut State, LiveCall) -> Result<T, E>,
    ) -> Result<T, E> {
        let mut state = xur_runtime::lock(&self.state);
        let Some(live) = state.live else {
            return Err(RuntimeError::new(
                "this Call's hook has returned: it can only be used inside its callback",
            )
            .into());
        };
        action(&mut state, live)
    }

    /// `values` as the arguments of the function `call` is a call of, or
    /// which one isn't one.
    fn natives(
        &self,
        cx: &dyn ConvertCx,
        call: &NativeCall<'_>,
        values: &[XurValue],
    ) -> Result<Vec<Value>, RuntimeError> {
        #[cfg(not(any(feature = "hao-runtime", feature = "mono")))]
        let _ = call;
        let params = &self.shape.params;
        if values.len() != params.len() {
            return Err(wrong_count(params, values));
        }
        params
            .iter()
            .zip(values)
            .enumerate()
            .map(|(index, (param, value))| {
                #[cfg(any(feature = "hao-runtime", feature = "mono"))]
                if matches!(
                    (param.conversion, value),
                    (Conversion::Opaque, XurValue::Unit)
                ) {
                    return Ok(call.args().value(index));
                }
                param
                    .to_native(cx, value)
                    .filter(|native| native.ty() == param.native)
                    .ok_or_else(|| {
                        RuntimeError::new(format!(
                            "argument {index} is not of the function's type for it"
                        ))
                    })
            })
            .collect()
    }

    fn set_arg(
        &self,
        cx: &dyn ConvertCx,
        index: i64,
        value: &XurValue,
    ) -> Result<(), RuntimeError> {
        let index = self.index(index)?;
        let param = &self.shape.params[index];
        if !param
            .to_native(cx, value)
            .is_some_and(|native| native.ty() == param.native)
        {
            return Err(RuntimeError::new(format!(
                "argument {index} is not of the function's type for it"
            )));
        }
        self.while_live(|state, _| {
            if state.ended.is_some() {
                return Err(super::set_after_the_original());
            }
            state.current[index] = value.clone();
            state.changed = true;
            Ok(())
        })
    }

    /// Runs the original with `values`, and gives what it returned.
    fn original(&self, cx: &dyn ConvertCx, values: &[XurValue]) -> Result<XurValue, OriginalError> {
        self.while_live(|state, live| {
            let call = match live {
                // SAFETY: the call is live, so its dispatch is still running,
                // and the mutex keeps it from returning meanwhile.
                LiveCall::Native(call) => unsafe { &*call },
                #[cfg(all(feature = "hao-runtime", target_arch = "x86_64"))]
                // SAFETY: as above, and the mutex makes this the only use.
                LiveCall::Managed(call) => {
                    return self.original_of_managed(state, cx, unsafe { &mut *call }, values);
                }
            };
            let natives = self.natives(cx, call, values)?;
            // An earlier run no longer counts: an exception it ended in is
            // freed here.
            state.ended = None;
            #[cfg(any(feature = "hao-runtime", feature = "mono"))]
            if let Some(managed) = &self.shape.managed {
                return self.managed_original(state, managed, cx, call, values, &natives);
            }
            let returned = original_under_hook::run(|| call.call_original_with(&natives))
                .map_err(|error| RuntimeError::new(format!("calling the original: {error}")))?;
            let value = self.shape.ret.to_xur(cx, &returned);
            state.ended = Some(OriginalEnd::Returned {
                native: Some(returned),
                value: value.clone(),
            });
            Ok(value)
        })
    }

    /// Runs the original through the managed runtime, which catches what it
    /// throws.
    #[cfg(any(feature = "hao-runtime", feature = "mono"))]
    fn managed_original(
        &self,
        state: &mut State,
        managed: &ManagedOriginal,
        cx: &dyn ConvertCx,
        call: &NativeCall<'_>,
        values: &[XurValue],
        natives: &[Value],
    ) -> Result<XurValue, OriginalError> {
        let code = call.original().as_ptr() as usize;
        let ended = managed
            .route
            .call(cx, code, values, natives, &self.shape.params)
            .map_err(RuntimeError::new)?;
        self.note_end(state, cx, ended)
    }

    /// Runs the original from a [managed detour](super::managed_detour).
    #[cfg(all(feature = "hao-runtime", target_arch = "x86_64"))]
    fn original_of_managed(
        &self,
        state: &mut State,
        cx: &dyn ConvertCx,
        call: &mut hao_runtime::hook::HookedCall<'_>,
        values: &[XurValue],
    ) -> Result<XurValue, OriginalError> {
        let Shape { params, ret, .. } = &*self.shape;
        if values.len() != params.len() {
            return Err(wrong_count(params, values).into());
        }
        state.ended = None;
        let ended = super::managed_detour::run_original(params, ret, cx, call, values)
            .map_err(RuntimeError::new)?;
        self.note_end(state, cx, ended)
    }

    /// Keeps how the original ended, and gives what it returned.
    #[cfg(any(feature = "hao-runtime", feature = "mono"))]
    fn note_end(
        &self,
        state: &mut State,
        cx: &dyn ConvertCx,
        ended: Ended,
    ) -> Result<XurValue, OriginalError> {
        let (native, value) = match ended {
            Ended::Threw(caught) => {
                let error = OriginalError::Threw {
                    type_name: caught.type_name.clone(),
                    message: caught.message.clone(),
                };
                state.ended = Some(OriginalEnd::Threw(caught));
                return Err(error);
            }
            Ended::Returned(Returned::Object(object)) => (None, object),
            Ended::Returned(Returned::Native(native)) => {
                let value = self.shape.ret.to_xur(cx, &native);
                (Some(native), value)
            }
        };
        state.ended = Some(OriginalEnd::Returned {
            native,
            value: value.clone(),
        });
        Ok(value)
    }

    /// As [`original`](Self::original), as the `Result` a script matches
    /// on.
    #[cfg(any(feature = "hao-runtime", feature = "mono"))]
    fn try_original(
        &self,
        cx: &dyn ConvertCx,
        values: &[XurValue],
    ) -> Result<XurValue, RuntimeError> {
        // The error's type is registered with the managed frontends: a
        // script that names none of them can still ask what the error is.
        for frontend in ["coreclr", "mono"] {
            cx.registry()
                .try_expand(&["std", "stub", frontend].map(String::from));
        }
        Ok(match self.original(cx, values) {
            Ok(returned) => XurValue::adt(cx.lang().ok, vec![returned]),
            Err(error) => {
                let error = into_value(cx, Error::from(error))?;
                XurValue::adt(cx.lang().err, vec![error])
            }
        })
    }
}

/// The error of a call of the original with too many or too few `values`.
fn wrong_count(params: &[Param], values: &[XurValue]) -> RuntimeError {
    RuntimeError::new(format!(
        "the function takes {} arguments, not {}",
        params.len(),
        values.len()
    ))
}

/// The original's own end of a call whose callback gave none, if the
/// callback ran it: the original has run, and isn't run again.
fn outcome_of(end: OriginalEnd, ret: &Param, cx: &dyn ConvertCx) -> NativeOutcome {
    match end {
        OriginalEnd::Returned {
            native: Some(native),
            ..
        } => NativeOutcome::Return(native),
        OriginalEnd::Returned {
            native: None,
            value,
        } => NativeOutcome::Return(
            ret.to_native(cx, &value)
                .filter(|native| native.ty() == ret.native)
                .unwrap_or_else(|| {
                    crate::log_error(format_args!(
                        "hook: the object the original returned can't be read any more; \
                         its caller gets null"
                    ));
                    Value::Ptr(std::ptr::null_mut())
                }),
        ),
        #[cfg(any(feature = "hao-runtime", feature = "mono"))]
        OriginalEnd::Threw(caught) => hooked_original::rethrown(caught, ret),
    }
}

/// Whether this entry of the hook of `shape` is a callback's call of the
/// original, its own or that of a hook beneath, to be let through.
fn is_the_original_called(shape: &Shape) -> bool {
    #[cfg(any(feature = "hao-runtime", feature = "mono"))]
    {
        let route = shape.managed.as_ref().map(|managed| &managed.route);
        hooked_original::pass_through(shape.address, route)
    }
    #[cfg(not(any(feature = "hao-runtime", feature = "mono")))]
    {
        let _ = shape;
        false
    }
}

/// Runs `callback` for one call of the hooked function of `shape`, and says
/// what becomes of the call.
pub(super) fn dispatch(
    shape: &Arc<Shape>,
    callback: &XurCallback,
    call: &NativeCall<'_>,
) -> NativeOutcome {
    if is_the_original_called(shape) {
        return NativeOutcome::Resume;
    }
    let cx = callback.cx();
    let args = call.args();
    let entry: Vec<XurValue> = shape
        .params
        .iter()
        .enumerate()
        .map(|(index, param)| param.to_xur(cx, &args.value(index)))
        .collect();
    // The lifetime is erased: the pointer is used only while the call is
    // live, which ends before this function returns.
    let live = LiveCall::Native(std::ptr::from_ref(call).cast());
    let (hooked, result) = run_callback(shape, callback, live, entry);
    let overridden = result.and_then(|result| super::declared::returned(&shape.ret, cx, result));
    // Taken out of the call, which the script may keep. An exception the
    // callback answered for is freed with it, outside the call's lock.
    let ended = xur_runtime::lock(&hooked.state).ended.take();
    if let Some(value) = overridden {
        return NativeOutcome::Return(value);
    }
    if let Some(ended) = ended {
        return outcome_of(ended, &shape.ret, cx);
    }
    let mut state = xur_runtime::lock(&hooked.state);
    if !state.changed {
        return NativeOutcome::Resume;
    }
    // Each replaced argument was checked when it was set; one that no
    // longer converts (an object since freed) stays the caller's.
    let rewritten = shape
        .params
        .iter()
        .zip(std::mem::take(&mut state.current))
        .enumerate()
        .map(|(index, (param, value))| {
            param
                .to_native(cx, &value)
                .filter(|native| native.ty() == param.native)
                .unwrap_or_else(|| args.value(index))
        })
        .collect();
    NativeOutcome::ResumeWith(rewritten)
}

/// Runs `callback` for the running call `live` with the arguments `entry`,
/// and gives the call and the callback's result; a failure is logged.
fn run_callback(
    shape: &Arc<Shape>,
    callback: &XurCallback,
    live: LiveCall,
    entry: Vec<XurValue>,
) -> (Arc<HookedCall>, Option<XurValue>) {
    let hooked = Arc::new(HookedCall {
        shape: shape.clone(),
        state: Mutex::new(State {
            live: Some(live),
            current: entry.clone(),
            changed: false,
            ended: None,
        }),
        entry,
    });
    let result = {
        let _ended = EndOnDrop(&hooked);
        match into_value(callback.cx(), XurCall(hooked.clone())) {
            Ok(value) => callback.call(&[value]),
            Err(error) => Err(error),
        }
    };
    let result = result
        .inspect_err(|error| {
            crate::log_error(format_args!("hook callback error: {}", error.message()));
        })
        .ok();
    (hooked, result)
}

/// [`dispatch`] for a call of a method hooked through a
/// [managed detour](super::managed_detour).
#[cfg(all(feature = "hao-runtime", target_arch = "x86_64"))]
pub(super) fn dispatch_managed(
    shape: &Arc<Shape>,
    callback: &XurCallback,
    call: &mut hao_runtime::hook::HookedCall<'_>,
) -> hao_runtime::hook::CallOutcome {
    use super::managed_detour;
    use hao_runtime::hook::CallOutcome;

    let cx = callback.cx();
    let entry = managed_detour::arguments(&shape.params, cx, call);
    // As in `dispatch`.
    let live = LiveCall::Managed(std::ptr::from_mut(call).cast());
    let (hooked, result) = run_callback(shape, callback, live, entry);
    let overridden = result
        .and_then(|result| super::declared::overriding(cx, result))
        .and_then(|value| managed_detour::returning(&shape.ret, cx, call, &value));
    let ended = xur_runtime::lock(&hooked.state).ended.take();
    if let Some(outcome) = overridden {
        return outcome;
    }
    match ended {
        // The detour still has it.
        Some(OriginalEnd::Returned { .. }) => return CallOutcome::ReturnOriginal,
        Some(OriginalEnd::Threw(caught)) => return CallOutcome::Throw(caught),
        None => {}
    }
    let mut state = xur_runtime::lock(&hooked.state);
    if state.changed {
        let current = std::mem::take(&mut state.current);
        for (index, (param, value)) in shape.params.iter().zip(&current).enumerate() {
            if hooked.entry[index] == *value {
                continue;
            }
            if let Err(why) = managed_detour::set_argument(param, cx, call, index, value) {
                crate::log_error(format_args!("hook: {why}; it stays the caller's"));
            }
        }
    }
    CallOutcome::Resume
}

/// Registers `try_original` and `try_original_unchanged`: the original's
/// exception as a value, `Error::Managed`, to match on.
#[cfg(any(feature = "hao-runtime", feature = "mono"))]
fn register_try_original(ty: &mut TypeBuilder<'_, XurCall>) {
    let ended = || TypeDesc::result(TypeDesc::ANY, TypeDesc::of::<Error>());
    ty.raw_method_sig(
        "try_original",
        RawSig::new().rest("args", TypeDesc::ANY).returns(ended()),
        |cx, args| {
            let Some((this, values)) = args.split_first() else {
                return Err(RuntimeError::new("`try_original` takes self"));
            };
            with_call(this, |call| call.try_original(cx, values))
        },
    )
    .raw_method_sig(
        "try_original_unchanged",
        RawSig::new().returns(ended()),
        |cx, args| {
            let [this] = args else {
                return Err(RuntimeError::new("`try_original_unchanged` takes nothing"));
            };
            with_call(this, |call| call.try_original(cx, &call.entry))
        },
    );
}

#[cfg(not(any(feature = "hao-runtime", feature = "mono")))]
fn register_try_original(_ty: &mut TypeBuilder<'_, XurCall>) {}

/// Runs `action` on the `Call` in `value`.
fn with_call<T>(
    value: &XurValue,
    action: impl FnOnce(&HookedCall) -> Result<T, RuntimeError>,
) -> Result<T, RuntimeError> {
    let XurValue::Native(native) = value else {
        return Err(RuntimeError::new("expected a `Call`"));
    };
    native
        .with(|call: &XurCall| action(&call.0))
        .ok_or_else(|| RuntimeError::new("expected a `Call`"))?
}

pub(crate) fn register(m: &mut ModuleBuilder<'_>) {
    let mut ty = m.ty_named::<XurCall>("Call");
    register_try_original(&mut ty);
    ty.named_method(
        "arg",
        &["index"],
        |call: &XurCall, index: i64| -> xur_runtime::Raise<XurValue> {
            xur_runtime::Raise(call.0.index(index).map(|index| {
                xur_runtime::lock(&call.0.state)
                    .current
                    .get(index)
                    .unwrap_or(&call.0.entry[index])
                    .clone()
            }))
        },
    )
    .method("arg_count", |call: &XurCall| -> i64 {
        call.0.entry.len() as i64
    })
    .method("is_live", |call: &XurCall| -> bool {
        xur_runtime::lock(&call.0.state).live.is_some()
    })
    .raw_method_sig(
        "set_arg",
        RawSig::new()
            .param("index", TypeDesc::of::<i64>())
            .param("value", TypeDesc::ANY),
        |cx, args| {
            let [this, XurValue::Int(index), value] = args else {
                return Err(RuntimeError::new("`set_arg` takes an index and a value"));
            };
            let index = index.to_i64().unwrap_or(-1);
            with_call(this, |call| call.set_arg(cx, index, value))?;
            Ok(XurValue::Unit)
        },
    )
    .raw_method_sig(
        "original",
        RawSig::new()
            .rest("args", TypeDesc::ANY)
            .returns(TypeDesc::ANY),
        |cx, args| {
            let Some((this, values)) = args.split_first() else {
                return Err(RuntimeError::new("`original` takes self"));
            };
            with_call(this, |call| Ok(call.original(cx, values)?))
        },
    )
    .raw_method_sig(
        "original_unchanged",
        RawSig::new().returns(TypeDesc::ANY),
        |cx, args| {
            let [this] = args else {
                return Err(RuntimeError::new("`original_unchanged` takes nothing"));
            };
            with_call(this, |call| Ok(call.original(cx, &call.entry)?))
        },
    );
}
