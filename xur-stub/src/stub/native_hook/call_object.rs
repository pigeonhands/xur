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
//! code the call is made through the runtime's catching helper where there
//! is one (see [`hooked_original`](crate::stub::managed::hooked_original)),
//! and the callback gets the exception as a script error. A callback that
//! fails lets the original run, so the method then throws to its caller as
//! if there were no hook (having run twice as far as the throw). Where no
//! helper can make the call, [installing](warn_if_uncaught) the hook says
//! so.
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
use xur_runtime::registry::{ModuleBuilder, RawSig};
use xur_runtime::{RuntimeError, TypeDesc, Value as XurValue, XurCallback};

use super::declared::Param;
#[cfg(any(feature = "hao-runtime", feature = "mono"))]
use super::declared::{Conversion, int_native, int_value};
use super::original_under_hook;
#[cfg(any(feature = "hao-runtime", feature = "mono"))]
use crate::stub::managed::hooked_original::{self, Got, Wanted};
#[cfg(any(feature = "hao-runtime", feature = "mono"))]
use hooking::native::Type;

/// What every call of one hook shares: the hooked function's types, and how
/// its original is called from a callback.
pub(crate) struct Shape {
    pub(super) params: Vec<Param>,
    pub(super) ret: Param,
    /// The method the hook is on, when it was found by name.
    #[cfg(any(feature = "hao-runtime", feature = "mono"))]
    pub(super) method: Option<&'static crate::stub::native_hook::metadata::ManagedMethod>,
    /// Whether the hooked function is a managed runtime's code.
    #[cfg(any(feature = "hao-runtime", feature = "mono"))]
    pub(super) managed: bool,
}

#[cfg(any(feature = "hao-runtime", feature = "mono"))]
impl Shape {
    /// What the runtime's catching call reads the original's result as:
    /// `None` when that call can't carry the function's arguments or its
    /// result (a float argument, a struct by value).
    fn wanted(&self) -> Option<Wanted> {
        let is_object = |param: &Param| matches!(param.conversion, Conversion::Value(value_type) if value_type.passed_by.is_some());
        let in_an_integer_slot = |param: &Param| match param.conversion {
            Conversion::Int | Conversion::Bool | Conversion::Pointer => true,
            Conversion::Value(_) => is_object(param),
            Conversion::Unit | Conversion::Float | Conversion::Opaque => false,
            #[cfg(feature = "il2cpp-runtime")]
            Conversion::Bytes => false,
        };
        if !self.params.iter().all(in_an_integer_slot) {
            return None;
        }
        match self.ret.conversion {
            Conversion::Unit | Conversion::Int | Conversion::Bool | Conversion::Pointer => {
                Some(Wanted::Integer)
            }
            Conversion::Float if self.ret.native == Type::F64 => Some(Wanted::Float64),
            Conversion::Value(_) if is_object(&self.ret) => Some(Wanted::Object),
            Conversion::Float | Conversion::Value(_) | Conversion::Opaque => None,
            #[cfg(feature = "il2cpp-runtime")]
            Conversion::Bytes => None,
        }
    }

    /// Whether a callback's call of the original is made so that the
    /// runtime catches what the method throws.
    fn original_is_caught(&self) -> bool {
        self.wanted().is_some() && hooked_original::catches(self.method, self.params.len())
    }
}

/// Says, when a hook whose callback takes a `Call` is installed on managed
/// code and nothing can catch for it, that the original the callback runs
/// must not throw. `name` is what the hook is on.
pub(super) fn warn_if_uncaught(shape: &Shape) {
    #[cfg(any(feature = "hao-runtime", feature = "mono"))]
    if shape.managed && !shape.original_is_caught() {
        let what = match shape.method {
            Some(method) => format!("`{method}`"),
            None => "managed code".to_owned(),
        };
        crate::log_error(format_args!(
            "hook on {what}: `call.original()` runs the method beneath the hook, where \
             nothing catches for it: an exception it throws there ends the process \
             (returning `None` to let the method run is safe)"
        ));
    }
    #[cfg(not(any(feature = "hao-runtime", feature = "mono")))]
    let _ = shape;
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

struct State {
    /// The call, until its dispatch returns.
    live: Option<*const NativeCall<'static>>,
    /// The arguments as they now are.
    current: Vec<XurValue>,
    /// Whether `set_arg` replaced one.
    changed: bool,
    /// What the original returned, once the callback has run it.
    returned: Option<XurValue>,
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
    /// raises if its hook has returned.
    fn while_live<T>(
        &self,
        action: impl FnOnce(&mut State, &NativeCall<'_>) -> Result<T, RuntimeError>,
    ) -> Result<T, RuntimeError> {
        let mut state = xur_runtime::lock(&self.state);
        let Some(live) = state.live else {
            return Err(RuntimeError::new(
                "this Call's hook has returned: it can only be used inside its callback",
            ));
        };
        // SAFETY: the call is live, so its dispatch is still running, and
        // the mutex keeps it from returning meanwhile.
        action(&mut state, unsafe { &*live })
    }

    /// `values` as the function's arguments, or which one isn't one.
    fn natives(&self, cx: &dyn ConvertCx, values: &[XurValue]) -> Result<Vec<Value>, RuntimeError> {
        let params = &self.shape.params;
        if values.len() != params.len() {
            return Err(RuntimeError::new(format!(
                "the function takes {} arguments, not {}",
                params.len(),
                values.len()
            )));
        }
        params
            .iter()
            .zip(values)
            .enumerate()
            .map(|(index, (param, value))| {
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
            state.current[index] = value.clone();
            state.changed = true;
            Ok(())
        })
    }

    /// Runs the original with `values`, and gives what it returned.
    fn original(&self, cx: &dyn ConvertCx, values: &[XurValue]) -> Result<XurValue, RuntimeError> {
        let natives = self.natives(cx, values)?;
        self.while_live(|state, call| {
            #[cfg(any(feature = "hao-runtime", feature = "mono"))]
            if let Some(returned) = self.caught_original(cx, call, values, &natives) {
                let returned = returned?;
                state.returned = Some(returned.clone());
                return Ok(returned);
            }
            let returned = original_under_hook::run(|| call.call_original_with(&natives))
                .map_err(|error| RuntimeError::new(format!("calling the original: {error}")))?;
            let returned = self.shape.ret.to_xur(cx, &returned);
            state.returned = Some(returned.clone());
            Ok(returned)
        })
    }

    /// The original run through the managed runtime's catching call:
    /// `None` when the function is not managed code, or no such call can be
    /// made of it.
    #[cfg(any(feature = "hao-runtime", feature = "mono"))]
    fn caught_original(
        &self,
        cx: &dyn ConvertCx,
        call: &NativeCall<'_>,
        values: &[XurValue],
        natives: &[Value],
    ) -> Option<Result<XurValue, RuntimeError>> {
        let shape = &self.shape;
        if !shape.managed {
            return None;
        }
        let wanted = shape.wanted()?;
        // An integer, a bool or a pointer goes as the integer it is; an
        // object as the script's value of it.
        let passed: Vec<XurValue> = natives
            .iter()
            .zip(values)
            .map(|(native, value)| match int_value(native) {
                Some(integer) => XurValue::Int(integer),
                None => value.clone(),
            })
            .collect();
        let code = call.original().as_ptr() as usize;
        let hook = Arc::as_ptr(shape) as usize;
        let got = hooked_original::call(cx, hook, code, shape.method, &passed, wanted)?;
        Some(got.map(|got| match got {
            Got::Integer(bits) => match int_native(&shape.ret.native, i128::from(bits)) {
                Some(native) => shape.ret.to_xur(cx, &native),
                None => XurValue::Unit,
            },
            Got::Float64(value) => shape.ret.to_xur(cx, &Value::F64(value)),
            Got::Object(object) => object,
        }))
    }
}

/// Whether this entry of the hook of `shape` is its own callback's call of
/// the original, to be let through to it.
pub(super) fn is_the_original_called(shape: &Arc<Shape>) -> bool {
    #[cfg(any(feature = "hao-runtime", feature = "mono"))]
    {
        hooked_original::pass_through(Arc::as_ptr(shape) as usize)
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
    let hooked = Arc::new(HookedCall {
        shape: shape.clone(),
        state: Mutex::new(State {
            // The lifetime is erased: the pointer is used only while
            // `live` is set, which ends before this function returns.
            live: Some(std::ptr::from_ref(call).cast()),
            current: entry.clone(),
            changed: false,
            returned: None,
        }),
        entry,
    });
    let result = {
        let _ended = EndOnDrop(&hooked);
        match into_value(cx, XurCall(hooked.clone())) {
            Ok(value) => callback.call(&[value]),
            Err(error) => Err(error),
        }
    };
    let mut state = xur_runtime::lock(&hooked.state);
    let overridden = match result {
        Ok(result) => super::declared::returned(&shape.ret, cx, result),
        Err(error) => {
            crate::log_error(format_args!("hook callback error: {}", error.message()));
            None
        }
    };
    // What the original returned to the callback stands when the callback
    // gives nothing else: the original has run, and isn't run again.
    let returned = overridden.or_else(|| {
        let returned = state.returned.take()?;
        shape
            .ret
            .to_native(cx, &returned)
            .filter(|native| native.ty() == shape.ret.native)
    });
    if let Some(value) = returned {
        return NativeOutcome::Return(value);
    }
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
    m.ty_named::<XurCall>("Call")
        .named_method(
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
                with_call(this, |call| call.original(cx, values))
            },
        )
        .raw_method_sig(
            "original_unchanged",
            RawSig::new().returns(TypeDesc::ANY),
            |cx, args| {
                let [this] = args else {
                    return Err(RuntimeError::new("`original_unchanged` takes nothing"));
                };
                with_call(this, |call| call.original(cx, &call.entry))
            },
        );
}
