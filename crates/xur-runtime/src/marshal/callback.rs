//! Typed callback parameters. A native function/method can take a script callable
//! (a `Value::Fn`/closure) as a typed argument and invoke it — no `raw` registration
//! needed. [`XurFn`]`<fn(A, B) -> R>` gives a typed `.call(a, b) -> RunResult<R>` with
//! a real `fn(A, B) -> R` signature for hovers/docs; the dynamic [`XurCallback`] is for
//! callers that build the argument list at runtime (e.g. native hook detours).
//!
//! Both capture a thread-safe [`CallHandle`] during conversion (from the
//! `ConvertCx`), so they can be stored and invoked later and from other threads —
//! the storable counterpart to `Context::call`.

use std::fmt;
use std::marker::PhantomData;
use std::sync::Arc;

use crate::convert::{CallHandle, ConvertCx};
use crate::{RunResult, RuntimeError, Value};

use super::{FromValue, IntoXurValue, TypeDesc};

/// A script callback captured as a typed parameter. `Sig` is the Rust function type
/// it presents, e.g. `fn(i64) -> bool`; the matching `call` is generated per arity.
pub struct XurFn<Sig> {
    callee: Value,
    handle: Arc<dyn CallHandle>,
    _sig: PhantomData<fn() -> Sig>,
}

impl<Sig> fmt::Debug for XurFn<Sig> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("XurFn")
            .field("callee", &self.callee)
            .finish_non_exhaustive()
    }
}

impl<Sig> Clone for XurFn<Sig> {
    fn clone(&self) -> Self {
        XurFn {
            callee: self.callee.clone(),
            handle: Arc::clone(&self.handle),
            _sig: PhantomData,
        }
    }
}

/// A script callback with a runtime-determined argument list, for callers that can't
/// name a fixed arity (e.g. native hook detours). Prefer [`XurFn`] when the signature
/// is known.
#[derive(Clone)]
pub struct XurCallback {
    callee: Value,
    handle: Arc<dyn CallHandle>,
}

impl fmt::Debug for XurCallback {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("XurCallback")
            .field("callee", &self.callee)
            .finish_non_exhaustive()
    }
}

/// `error` with its script location and `?`-trace notes, as
/// `message (at main.xur:42:9)` followed by one indented line per note.
pub fn describe_error(cx: &dyn ConvertCx, error: &RuntimeError) -> String {
    let mut text = error.message().to_owned();
    if let Some(span) = error.span() {
        let location = cx.describe_span(span);
        if !location.is_empty() {
            text.push_str(&format!(" (at {location})"));
        }
    }
    for note in error.notes() {
        text.push_str("\n  ");
        text.push_str(note);
    }
    text
}

impl<Sig> XurFn<Sig> {
    /// An error the callback raised, with its script location and notes, for
    /// reporting it where the native caller can't return it (a log, a UI label).
    pub fn describe_error(&self, error: &RuntimeError) -> String {
        describe_error(&*self.handle, error)
    }
}

/// Validates `value` is callable and grabs an invocation handle from `cx`.
fn capture(cx: &dyn ConvertCx, value: &Value) -> RunResult<(Value, Arc<dyn CallHandle>)> {
    if !value.is_callable() {
        return Err(RuntimeError::new(format!(
            "expected a function, got {}",
            value.kind()
        )));
    }
    let handle = cx
        .call_handle()
        .ok_or_else(|| RuntimeError::new("a callback here requires a running interpreter"))?;
    Ok((value.clone(), handle))
}

impl XurCallback {
    /// Invokes the callback with `args`.
    pub fn call(&self, args: &[Value]) -> RunResult<Value> {
        Arc::clone(&self.handle).call(&self.callee, args)
    }

    /// Invokes the callback with `args`, as [`call`](Self::call) does. An
    /// `Err(..)` it returns is an error too, with its `?` trace.
    pub fn call_raising_err(&self, args: &[Value]) -> RunResult<Value> {
        Arc::clone(&self.handle).call_raising_err(&self.callee, args)
    }

    /// The callback's declared parameter types, when known (for building arguments).
    pub fn param_types(&self) -> Option<Vec<Option<xur_resolve::RtType>>> {
        self.handle.param_types(&self.callee)
    }

    /// The callback's declared return type, when it declares one.
    pub fn return_type(&self) -> Option<xur_resolve::RtType> {
        self.handle.return_type(&self.callee)
    }

    /// The type `T` of a callback declared to return `Option<T>`; `None` if
    /// it declares no return type, or another one.
    pub fn returned_option_item_type(&self) -> Option<xur_resolve::RtType> {
        self.handle.option_item_type(&self.return_type()?)
    }

    /// The underlying callable value.
    pub fn value(&self) -> &Value {
        &self.callee
    }

    /// An error the callback raised, with its script location and notes, for
    /// reporting it where the native caller can't return it (a log, a UI label).
    pub fn describe_error(&self, error: &RuntimeError) -> String {
        describe_error(&*self.handle, error)
    }

    /// Reports an error the callback raised where nothing takes it: to the
    /// host, as it takes the errors of threads nothing joined, or on the
    /// program's standard error.
    pub fn report_error(&self, error: &RuntimeError) {
        self.handle.report_error(error);
    }

    /// The conversion context the callback was captured with, for converting
    /// its arguments and result (it outlives the call that captured it).
    pub fn cx(&self) -> &dyn ConvertCx {
        &*self.handle
    }
}

impl FromValue for XurCallback {
    fn type_desc() -> TypeDesc {
        TypeDesc::Name("fn")
    }
    fn from_value(cx: &dyn ConvertCx, value: &Value) -> RunResult<Self> {
        let (callee, handle) = capture(cx, value)?;
        Ok(XurCallback { callee, handle })
    }
}

macro_rules! xur_fn_arity {
    ($($T:ident $v:ident),*) => {
        impl<$($T: IntoXurValue,)* R: FromValue> FromValue for XurFn<fn($($T),*) -> R> {
            fn type_desc() -> TypeDesc {
                TypeDesc::Fn {
                    params: vec![$(<$T as IntoXurValue>::type_desc()),*],
                    ret: Box::new(<R as FromValue>::type_desc()),
                }
            }
            fn from_value(cx: &dyn ConvertCx, value: &Value) -> RunResult<Self> {
                let (callee, handle) = capture(cx, value)?;
                Ok(XurFn { callee, handle, _sig: PhantomData })
            }
        }

        impl<$($T: IntoXurValue,)* R: FromValue> XurFn<fn($($T),*) -> R> {
            /// Invokes the callback, marshalling the arguments in and the result out.
            pub fn call(&self, $($v: $T),*) -> RunResult<R> {
                let cx: &dyn ConvertCx = &*self.handle;
                let args = [$(<$T as IntoXurValue>::into_xur_value($v, cx)?),*];
                let ret = Arc::clone(&self.handle).call(&self.callee, &args)?;
                <R as FromValue>::from_value(cx, &ret)
            }
        }
    };
}

xur_fn_arity!();
xur_fn_arity!(A a);
xur_fn_arity!(A a, B b);
xur_fn_arity!(A a, B b, C c);
xur_fn_arity!(A a, B b, C c, D d);
xur_fn_arity!(A a, B b, C c, D d, E e);
xur_fn_arity!(A a, B b, C c, D d, E e, F f);
