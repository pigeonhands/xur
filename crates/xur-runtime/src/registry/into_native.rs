//! Turning Rust functions into native functions, for each arity.

use facet::{Facet, Shape};
use xur_resolve::NativeTypeId;

use super::{CallFn, Context, Signature};
use crate::convert::type_error;
use crate::marshal::{FromArg, IntoXurValue, TypeDesc};
use crate::{RuntimeError, Value};

fn shape_or_unit(s: Option<&'static Shape>) -> &'static Shape {
    s.unwrap_or(<() as Facet>::SHAPE)
}

/// How many arguments a native function takes, its receiver included.
#[derive(Clone, Copy)]
struct ArgumentCount {
    min: usize,
    /// `None` when the last parameter takes any number of them.
    max: Option<usize>,
}

impl ArgumentCount {
    /// At least `min` arguments, and at most one for each of `parameters`
    /// unless the last of those takes any number (`rest`).
    fn new(min: usize, parameters: usize, rest: bool) -> Self {
        Self {
            min,
            max: (!rest).then_some(parameters),
        }
    }

    /// The error for a call with `found` arguments, if that is a wrong number.
    fn check(self, found: usize) -> Result<(), RuntimeError> {
        let Self { min, max } = self;
        if found >= min && max.is_none_or(|max| found <= max) {
            return Ok(());
        }
        let expected = match max {
            None => format!("at least {min}"),
            Some(max) if max == min => min.to_string(),
            Some(max) => format!("{min} to {max}"),
        };
        Err(type_error(format!(
            "expected {expected} argument(s), found {found}"
        )))
    }
}

/// Whether the last of a function's parameters takes all the remaining
/// arguments, given whether each does.
///
/// # Panics
/// If one before the last does: it would leave the others none.
fn ends_with_rest(parameters: &[bool]) -> bool {
    let Some((&last, before)) = parameters.split_last() else {
        return false;
    };
    assert!(
        !before.contains(&true),
        "a `Rest` parameter must be a native function's last"
    );
    last
}

/// What a method made of its receiver, a native object of type `ty` that
/// should hold a `T`: its result, or why it didn't run.
fn held_receiver<T: Facet<'static>, R>(
    cx: &dyn Context,
    ty: NativeTypeId,
    outcome: Result<Option<R>, RuntimeError>,
) -> Result<R, RuntimeError> {
    match outcome {
        Ok(Some(result)) => Ok(result),
        Ok(None) => Err(type_error(format!(
            "expected `{}`, found another native type",
            T::SHAPE
        ))),
        // The receiver is being used by a method further up this thread's
        // stack, which called back into the program.
        Err(_) => Err(cx.registry().in_use(ty)),
    }
}

/// The receiver of a method taking `&self`, rebuilt from a value that isn't
/// a native object (a record of its fields).
fn receiver_copy<T: Facet<'static>>(cx: &dyn Context, receiver: &Value) -> Result<T, RuntimeError> {
    crate::convert::from_value(cx, receiver)
}

/// [`receiver_copy`] for a method taking `&mut self`, which has nothing to
/// change: always an error, the conversion's own if `receiver` is no `T`.
fn receiver_copy_to_change<T: Facet<'static>>(
    cx: &dyn Context,
    receiver: &Value,
) -> Result<T, RuntimeError> {
    let _: T = receiver_copy(cx, receiver)?;
    Err(RuntimeError::new(format!(
        "a method that changes a `{}` was called on a {} of one: \
         the change would be made to a copy and lost",
        T::SHAPE,
        receiver.kind()
    )))
}

/// Methods taking `&T`, for [`TypeBuilder::method`](super::TypeBuilder::method).
pub trait IntoNativeMethod<T, Marker> {
    fn into_native(self) -> (Signature, Box<CallFn>);
}

/// Methods taking `&mut T`, for [`TypeBuilder::method_mut`](super::TypeBuilder::method_mut).
pub trait IntoNativeMethodMut<T, Marker> {
    fn into_native(self) -> (Signature, Box<CallFn>);
}

/// Functions that can be registered with
/// [`ModuleBuilder::function`](super::ModuleBuilder::function): any
/// `Fn(A, B, ...) -> R` (up to six arguments) whose types implement
/// [`Facet`]. `Marker` only distinguishes the implementations.
///
/// # Taking a registered native type as an argument
///
/// Each argument is marshaled with [`from_value::<Arg>`](crate::convert::from_value),
/// which matches a value against the argument type's *shape*. A registered
/// native type (`ty::<T>(..)`) must therefore be taken **by value** (`|x: T|`),
/// so its own registered shape resolves and the native fast-path applies — e.g.
/// `|tex: ManagedObject|`, `|obj: XurUnityObject|`.
///
/// Taking one **by reference** (`|x: &T|`) does *not* work: the `&T` reference
/// shape is not a registered type, so `from_value` skips the native path and the
/// call fails at runtime with `expected `&T`, found native object`. Only method
/// receivers (`&self` in [`IntoNativeMethod`]) borrow a native by reference,
/// because the receiver is pulled from the `NativeObject` directly (see the
/// `@method` arm below). Registered native types are typically cheap `Copy`
/// handles, so by-value is also the right default.
///
// TODO: support `&T` arguments for registered native types by borrowing the
// `NativeObject` in-scope for the call (as the `@method` arm does for `&self`),
// instead of routing `&T` through `from_value`. Would make the arg API
// symmetric with receivers; low priority since by-value already works.
pub trait IntoNativeFn<Marker> {
    fn into_native(self) -> (Signature, Box<CallFn>);
}

macro_rules! impl_into_native_fn {
    ($($arg:ident),*) => {
        impl<F, R, $($arg),*> IntoNativeFn<fn($($arg),*) -> R> for F
        where
            F: Fn($($arg),*) -> R + Send + Sync + 'static,
            R: IntoXurValue,
            $($arg: FromArg,)*
        {
            fn into_native(self) -> (Signature, Box<CallFn>) {
                let min = 0usize $(+ <$arg as FromArg>::REQUIRED as usize)*;
                let signature = Signature {
                    params: vec![$(shape_or_unit(<$arg as FromArg>::SHAPE)),*],
                    ret: shape_or_unit(<R as IntoXurValue>::SHAPE),
                    param_names: Vec::new(),
                    param_types: vec![$(<$arg as FromArg>::type_desc()),*],
                    ret_type: <R as IntoXurValue>::type_desc(),
                    required: min,
                    receiver_first: false,
                    rest: ends_with_rest(&[$(<$arg as FromArg>::REST),*]),
                };
                let count = ArgumentCount::new(min, signature.params.len(), signature.rest);
                let call = move |cx: &mut dyn Context, args: &[Value]| {
                    count.check(args.len())?;
                    #[allow(non_snake_case, unused_mut, unused_variables)]
                    let mut remaining = args.iter();
                    $(
                        #[allow(non_snake_case)]
                        let $arg = <$arg as FromArg>::from_args(cx, &mut remaining)?;
                    )*
                    let result = self($($arg),*);
                    result.into_xur_value(cx)
                };
                (signature, Box::new(call))
            }
        }

        impl<F, T, R, $($arg),*> IntoNativeMethod<T, fn($($arg),*) -> R> for F
        where
            F: Fn(&T, $($arg),*) -> R + Send + Sync + 'static,
            T: Facet<'static> + Send + 'static,
            R: IntoXurValue,
            $($arg: FromArg,)*
        {
            #[allow(non_snake_case)]
            fn into_native(self) -> (Signature, Box<CallFn>) {
                impl_into_native_fn!(@method self, T, R, try_with, receiver_copy, $($arg),*)
            }
        }

        impl<F, T, R, $($arg),*> IntoNativeMethodMut<T, fn($($arg),*) -> R> for F
        where
            F: Fn(&mut T, $($arg),*) -> R + Send + Sync + 'static,
            T: Facet<'static> + Send + 'static,
            R: IntoXurValue,
            $($arg: FromArg,)*
        {
            #[allow(non_snake_case)]
            fn into_native(self) -> (Signature, Box<CallFn>) {
                impl_into_native_fn!(@method self, T, R, try_with_mut, receiver_copy_to_change, $($arg),*)
            }
        }
    };
    (@method $f:ident, $ty:ident, $ret:ident, $with:ident, $copy:ident, $($arg:ident),*) => {{
        let min = 1usize $(+ <$arg as FromArg>::REQUIRED as usize)*;
        let signature = Signature {
            params: vec![$ty::SHAPE, $(shape_or_unit(<$arg as FromArg>::SHAPE)),*],
            ret: shape_or_unit(<$ret as IntoXurValue>::SHAPE),
            param_names: Vec::new(),
            param_types: vec![TypeDesc::Shape($ty::SHAPE), $(<$arg as FromArg>::type_desc()),*],
            ret_type: <$ret as IntoXurValue>::type_desc(),
            required: min,
            receiver_first: false,
            rest: ends_with_rest(&[$(<$arg as FromArg>::REST),*]),
        };
        let count = ArgumentCount::new(min, signature.params.len(), signature.rest);
        let call = move |cx: &mut dyn Context, args: &[Value]| {
            count.check(args.len())?;
            #[allow(unused_mut)]
            let mut remaining = args.iter();
            let receiver = remaining.next().expect("min >= 1 guarantees a receiver");
            $(
                #[allow(non_snake_case)]
                let $arg = <$arg as FromArg>::from_args(cx, &mut remaining)?;
            )*
            let result = match receiver {
                Value::Native(object) => {
                    held_receiver::<$ty, _>(cx, object.ty, object.$with(|this| $f(this, $($arg),*)))?
                }
                Value::NativeEnum(ne) => {
                    let object = &ne.object;
                    held_receiver::<$ty, _>(cx, object.ty, object.$with(|this| $f(this, $($arg),*)))?
                }
                // A reflected record carries no owned native object to borrow, so
                // a method taking `&self` gets a transient `T` rebuilt from its
                // fields. This is what lets a reflected type held as a record
                // carry `.method`s. A method taking `&mut self` is refused:
                // it would change the transient value and nothing else.
                // `&mut owned` reborrows to `&T`, so one arm serves both.
                other => {
                    #[allow(unused_mut)]
                    let mut owned: $ty = $copy(cx, other)?;
                    $f(&mut owned, $($arg),*)
                }
            };
            result.into_xur_value(cx)
        };
        (signature, Box::new(call) as Box<CallFn>)
    }};
}

impl_into_native_fn!();
impl_into_native_fn!(A);
impl_into_native_fn!(A, B);
impl_into_native_fn!(A, B, C);
impl_into_native_fn!(A, B, C, D);
impl_into_native_fn!(A, B, C, D, E);
impl_into_native_fn!(A, B, C, D, E, G);

// ---------------------------------------------------------------------------
// Builtin-type methods: borrow the receiver from a Value without cloning.
// ---------------------------------------------------------------------------

use crate::value::lock;
use std::sync::Arc;

/// A type that can be borrowed from a [`Value`] variant without cloning.
///
/// Implementations exist for `[u8]` (from `Value::Bytes`) and `str`
/// (from `Value::Str`), letting `BuiltinBuilder::method` register
/// closures like `|bytes: &[u8], i: i64| -> Option<i64>` that work on
/// the data in place.
pub trait BuiltinRecv {
    /// Borrows `self` from `value` and passes it to `f`.
    fn with<R>(value: &Value, f: impl FnOnce(&Self) -> R) -> Result<R, RuntimeError>;
}

impl BuiltinRecv for [u8] {
    fn with<R>(value: &Value, f: impl FnOnce(&[u8]) -> R) -> Result<R, RuntimeError> {
        let Value::Bytes(bytes) = value else {
            return Err(type_error(format!(
                "expected bytes, found {}",
                value.kind()
            )));
        };
        Ok(f(&lock(bytes)))
    }
}

impl BuiltinRecv for str {
    fn with<R>(value: &Value, f: impl FnOnce(&str) -> R) -> Result<R, RuntimeError> {
        let Value::Str(s) = value else {
            return Err(type_error(format!(
                "expected string, found {}",
                value.kind()
            )));
        };
        Ok(f(s))
    }
}

impl BuiltinRecv for [Value] {
    fn with<R>(value: &Value, f: impl FnOnce(&[Value]) -> R) -> Result<R, RuntimeError> {
        let Value::List(list) = value else {
            return Err(type_error(format!("expected list, found {}", value.kind())));
        };
        Ok(f(&lock(list)))
    }
}

impl BuiltinRecv for crate::XurList {
    fn with<R>(value: &Value, f: impl FnOnce(&Self) -> R) -> Result<R, RuntimeError> {
        let Value::List(list) = value else {
            return Err(type_error(format!("expected list, found {}", value.kind())));
        };
        Ok(f(&crate::XurList(Arc::clone(list))))
    }
}

impl BuiltinRecv for crate::XurBytes {
    fn with<R>(value: &Value, f: impl FnOnce(&Self) -> R) -> Result<R, RuntimeError> {
        let Value::Bytes(bytes) = value else {
            return Err(type_error(format!(
                "expected bytes, found {}",
                value.kind()
            )));
        };
        Ok(f(&crate::XurBytes(Arc::clone(bytes))))
    }
}

/// A type that can be mutably borrowed from a [`Value`] variant.
pub trait BuiltinRecvMut {
    fn with_mut<R>(value: &Value, f: impl FnOnce(&mut Self) -> R) -> Result<R, RuntimeError>;
}

impl BuiltinRecvMut for Vec<u8> {
    fn with_mut<R>(value: &Value, f: impl FnOnce(&mut Vec<u8>) -> R) -> Result<R, RuntimeError> {
        let Value::Bytes(bytes) = value else {
            return Err(type_error(format!(
                "expected bytes, found {}",
                value.kind()
            )));
        };
        Ok(f(&mut lock(bytes)))
    }
}

impl BuiltinRecvMut for Vec<Value> {
    fn with_mut<R>(value: &Value, f: impl FnOnce(&mut Vec<Value>) -> R) -> Result<R, RuntimeError> {
        let Value::List(list) = value else {
            return Err(type_error(format!("expected list, found {}", value.kind())));
        };
        Ok(f(&mut lock(list)))
    }
}

/// Methods taking `&Recv` where `Recv: BuiltinRecv`, for
/// [`BuiltinBuilder::method`](super::BuiltinBuilder::method).
pub trait IntoBuiltinMethod<Recv: ?Sized, Marker> {
    fn into_native(self) -> (Signature, Box<CallFn>);
}

/// Methods taking `&mut Recv` where `Recv: BuiltinRecvMut`, for
/// [`BuiltinBuilder::method_mut`](super::BuiltinBuilder::method_mut).
pub trait IntoBuiltinMethodMut<Recv, Marker> {
    fn into_native(self) -> (Signature, Box<CallFn>);
}

macro_rules! impl_builtin_method {
    ($($arg:ident),*) => {
        impl<F, Recv, R, $($arg),*> IntoBuiltinMethod<Recv, fn($($arg),*) -> R> for F
        where
            F: Fn(&Recv, $($arg),*) -> R + Send + Sync + 'static,
            Recv: BuiltinRecv + ?Sized + 'static,
            R: IntoXurValue,
            $($arg: FromArg,)*
        {
            #[allow(non_snake_case)]
            fn into_native(self) -> (Signature, Box<CallFn>) {
                let min = 1usize $(+ <$arg as FromArg>::REQUIRED as usize)*;
                let signature = Signature {
                    params: vec![$(shape_or_unit(<$arg as FromArg>::SHAPE)),*],
                    ret: shape_or_unit(<R as IntoXurValue>::SHAPE),
                    param_names: Vec::new(),
                    param_types: vec![$(<$arg as FromArg>::type_desc()),*],
                    ret_type: <R as IntoXurValue>::type_desc(),
                    // The receiver isn't in `params` for builtin methods.
                    required: min - 1,
                    receiver_first: false,
                    rest: ends_with_rest(&[$(<$arg as FromArg>::REST),*]),
                };
                let count = ArgumentCount::new(min, signature.params.len() + 1, signature.rest);
                let call = move |cx: &mut dyn Context, args: &[Value]| {
                    count.check(args.len())?;
                    #[allow(unused_mut)]
                    let mut remaining = args.iter();
                    let receiver = remaining.next().expect("min >= 1 guarantees a receiver");
                    $(
                        #[allow(non_snake_case)]
                        let $arg = <$arg as FromArg>::from_args(cx, &mut remaining)?;
                    )*
                    let result = Recv::with(receiver, |recv| self(recv, $($arg),*))?;
                    result.into_xur_value(cx)
                };
                (signature, Box::new(call))
            }
        }

        impl<F, Recv, R, $($arg),*> IntoBuiltinMethodMut<Recv, fn($($arg),*) -> R> for F
        where
            F: Fn(&mut Recv, $($arg),*) -> R + Send + Sync + 'static,
            Recv: BuiltinRecvMut + 'static,
            R: IntoXurValue,
            $($arg: FromArg,)*
        {
            #[allow(non_snake_case)]
            fn into_native(self) -> (Signature, Box<CallFn>) {
                let min = 1usize $(+ <$arg as FromArg>::REQUIRED as usize)*;
                let signature = Signature {
                    params: vec![$(shape_or_unit(<$arg as FromArg>::SHAPE)),*],
                    ret: shape_or_unit(<R as IntoXurValue>::SHAPE),
                    param_names: Vec::new(),
                    param_types: vec![$(<$arg as FromArg>::type_desc()),*],
                    ret_type: <R as IntoXurValue>::type_desc(),
                    // The receiver isn't in `params` for builtin methods.
                    required: min - 1,
                    receiver_first: false,
                    rest: ends_with_rest(&[$(<$arg as FromArg>::REST),*]),
                };
                let count = ArgumentCount::new(min, signature.params.len() + 1, signature.rest);
                let call = move |cx: &mut dyn Context, args: &[Value]| {
                    count.check(args.len())?;
                    #[allow(unused_mut)]
                    let mut remaining = args.iter();
                    let receiver = remaining.next().expect("min >= 1 guarantees a receiver");
                    $(
                        #[allow(non_snake_case)]
                        let $arg = <$arg as FromArg>::from_args(cx, &mut remaining)?;
                    )*
                    let result = Recv::with_mut(receiver, |recv| self(recv, $($arg),*))?;
                    result.into_xur_value(cx)
                };
                (signature, Box::new(call))
            }
        }
    };
}

impl_builtin_method!();
impl_builtin_method!(A);
impl_builtin_method!(A, B);
impl_builtin_method!(A, B, C);
impl_builtin_method!(A, B, C, D);
impl_builtin_method!(A, B, C, D, E);
impl_builtin_method!(A, B, C, D, E, G);
