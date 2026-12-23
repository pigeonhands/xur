//! A typed function's remaining arguments.

use std::slice;

use facet::Shape;

use super::{FromArg, FromValue, TypeDesc};
use crate::convert::ConvertCx;
use crate::{RunResult, Value};

/// The **last** typed argument of a function taking any number of them: every
/// argument the caller gave after the ones before it, each a `T`. None is
/// fine; one that isn't a `T` raises.
///
/// The function's signature then has a written type like any other, which the
/// type checker, the docs and the JIT read. Registering a function with a
/// `Rest` anywhere but last panics.
///
/// ```
/// use xur_runtime::Rest;
/// use xur_runtime::registry::Registry;
///
/// let registry = Registry::new();
/// registry
///     .module("demo")
///     .named_function("sum", &["first", "others"], |first: i64, others: Rest<i64>| -> i64 {
///         first + others.0.iter().sum::<i64>()
///     });
/// ```
///
/// To take values of any type, use `Rest<Value>`; of one of several,
/// `Rest<OneOf<..>>`.
#[derive(Debug, Clone, PartialEq)]
pub struct Rest<T>(pub Vec<T>);

impl<T: FromValue> FromArg for Rest<T> {
    const SHAPE: Option<&'static Shape> = <T as FromValue>::SHAPE;
    const REQUIRED: bool = false;
    const REST: bool = true;
    /// The type of each argument.
    fn type_desc() -> TypeDesc {
        <T as FromValue>::type_desc()
    }
    fn from_arg(cx: &dyn ConvertCx, value: Option<&Value>) -> RunResult<Self> {
        value
            .map(|value| T::from_value(cx, value))
            .into_iter()
            .collect::<RunResult<_>>()
            .map(Self)
    }
    fn from_args(cx: &dyn ConvertCx, remaining: &mut slice::Iter<'_, Value>) -> RunResult<Self> {
        remaining
            .map(|value| T::from_value(cx, value))
            .collect::<RunResult<_>>()
            .map(Self)
    }
}
