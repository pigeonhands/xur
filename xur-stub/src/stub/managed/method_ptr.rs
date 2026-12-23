//! The method-pointer script type both managed frontends register
//! (`coreclr::MethodPtr`, `mono::MethodPtr`): calling the method with
//! integer and object arguments (see [`call`](super::call)) and hooking it.

use std::marker::PhantomData;

use facet::Facet;
use xur_runtime::convert::into_value;
use xur_runtime::registry::{Context, RawSig, TypeBuilder};
use xur_runtime::{
    ConvertCx, FromValue, Raise, Rest, RunResult, RuntimeError, TypeDesc, Value, XurCallback,
};
use xur_std::native::FnSig;

use super::call::Arguments;
use super::kept_code::code_to_hook;
use super::object::ObjectValue;
use super::{Error, PtrVal, extract_ptr};
use crate::stub::hooking::XurHook;
use crate::stub::native_hook::{
    self, EnteredFrom, applied,
    declared::{DeclaredHook, Mode},
    metadata,
};

/// A frontend's method-pointer type: a native code address and, when the
/// script resolved the method by name, the method it is.
pub(crate) trait MethodPointer:
    PtrVal + Facet<'static> + Clone + Send + Sync + 'static
{
    /// The frontend's object type, which arguments and results are.
    type Object: ObjectValue;

    /// The method the script resolved this pointer from by name, whose
    /// metadata gives a hook its signature.
    fn method(&self) -> Option<&'static metadata::ManagedMethod>;

    /// The method's entry point as the runtime gave it, where this pointer
    /// may be of the code behind it.
    fn entry(&self) -> usize {
        self.ptr()
    }

    /// How a hook on a method of this frontend's runtime is entered.
    fn entered_from() -> EnteredFrom;

    /// The method a `call*` of this pointer is told to the runtime as, for
    /// one that checks and converts the arguments by what it knows of the
    /// method. `None` for a call of the pointer's address alone.
    fn invoked_method(&self) -> Option<&'static metadata::ManagedMethod> {
        None
    }
}

/// One argument of a `call*` method: a script value of a type
/// [`call_argument_types`](super::call_argument_types) lists. It is marshalled
/// with the call's others, not by itself (see [`Arguments::marshal`]).
pub(crate) struct CallArgument<O>(Value, PhantomData<fn() -> O>);

impl<O: ObjectValue> FromValue for CallArgument<O> {
    fn type_desc() -> TypeDesc {
        super::call_argument_types::<O>()
    }
    fn from_value(_cx: &dyn ConvertCx, value: &Value) -> RunResult<Self> {
        Ok(Self(value.clone(), PhantomData))
    }
}

/// The arguments a `call*` method was given for the managed method.
type CallArguments<P> = Rest<CallArgument<<P as MethodPointer>::Object>>;

/// The code address of `pointer`, or the error for calling a null one.
fn code_to_call<P: MethodPointer>(pointer: P) -> RunResult<usize> {
    match pointer.ptr() {
        0 => Err(RuntimeError::new("null MethodPtr")),
        address => Ok(address),
    }
}

/// Calls the method at `pointer`: `call` makes the call at its address with
/// the marshalled `arguments`.
fn call_method<P: MethodPointer, R>(
    pointer: P,
    arguments: &[CallArgument<P::Object>],
    call: impl FnOnce(Arguments, usize) -> RunResult<R>,
) -> Raise<R> {
    let invoked = pointer.invoked_method();
    Raise(code_to_call(pointer).and_then(|address| {
        let values = arguments.iter().map(|argument| &argument.0);
        let arguments = Arguments::marshal::<P::Object>(values)?;
        call(arguments.of_method(invoked), address)
    }))
}

/// Hooks the method at `pointer` with its declared `signature`, and applies
/// the hook.
fn hook_as<P: MethodPointer>(
    pointer: &P,
    signature: FnSig,
    callback: XurCallback,
    mode: Mode,
) -> Result<XurHook, Error> {
    if pointer.ptr() == 0 {
        return Err(Error::NullPointer);
    }
    super::warm_try_call()?;
    let code = code_to_hook(pointer.ptr(), pointer.entry());
    native_hook::declared::hook_method(
        code.address as *mut u8,
        callback,
        mode,
        &signature,
        P::entered_from(),
        pointer.method(),
    )
    .map(|hook| XurHook::of_method(hook, pointer.entry()))
    .map_err(|why| Error::Clr(format!("hook failed: {why}")))
}

/// As [`try_install_hook`]. A failure is logged as well as raised: a raise
/// that ends a script's thread is shown to nobody, and a hook that is not
/// there looks like one that is never called.
fn install_hook<P: MethodPointer>(
    cx: &mut dyn Context,
    args: &[Value],
    mode: Mode,
) -> Result<Value, RuntimeError> {
    try_install_hook::<P>(cx, args, mode).inspect_err(|error| {
        let method = args.first().and_then(|this| extract_ptr::<P>(this).ok());
        let on = match method
            .as_ref()
            .map(|pointer| (pointer.method(), pointer.ptr()))
        {
            Some((Some(method), address)) => format!("`{method}` at {address:#x}"),
            Some((None, address)) => format!("the method at {address:#x}"),
            None => "a method".to_owned(),
        };
        crate::log_error(format_args!("no hook on {on}: {}", error.message()));
    })
}

/// Installs and applies a native hook on the method pointer in `args[0]`,
/// running the callback in `args[1]` as `mode` says: with the method's
/// signature from metadata when it has one, and the one the callback's own
/// types describe otherwise. Gives the script's handle to the hook.
fn try_install_hook<P: MethodPointer>(
    cx: &mut dyn Context,
    args: &[Value],
    mode: Mode,
) -> Result<Value, RuntimeError> {
    let [this, callback] = args else {
        return Err(RuntimeError::new("a hook takes a callback closure"));
    };
    let pointer = extract_ptr::<P>(this)?;
    let callback = <XurCallback as FromValue>::from_value(cx, callback)?;
    let failed = |why: String| RuntimeError::new(format!("hook failed: {why}"));
    // The detour wraps each object argument in a handle, and frees and calls
    // through handles, from the hooked method's own thread.
    super::warm_try_call().map_err(|error| failed(error.to_string()))?;

    let code = code_to_hook(pointer.ptr(), pointer.entry());
    match metadata::hook(
        code.address,
        pointer.method(),
        &callback,
        mode,
        P::entered_from(),
    )
    .map_err(|failure| failed(failure.to_string()))?
    {
        metadata::FromMetadata::Hooked(hook) => {
            return into_value(cx, XurHook::of_method(*hook, pointer.entry()));
        }
        metadata::FromMetadata::NoSignature => {}
    }
    // No metadata to read the signature from: the callback's own types
    // are the method's.
    let hook = DeclaredHook::from_callback(callback, mode)
        .map_err(failed)?
        .returning_as_a_method(None)
        .entered_from(P::entered_from());
    let hook = native_hook::declared::apply(code.address as *mut u8, hook)
        .map_err(|failure| failed(failure.to_string()))?;
    into_value(cx, XurHook::of_method(hook, pointer.entry()))
}

/// [`call_method`] for a method whose last argument is a float, which `call`
/// is given apart from the arguments before it. `name` is the script's name
/// for the call.
fn call_method_with_float<P: MethodPointer>(
    name: &str,
    pointer: P,
    arguments: &[CallArgument<P::Object>],
    call: impl FnOnce(Arguments, usize, f64) -> RunResult<()>,
) -> Raise<()> {
    match arguments.split_last() {
        Some((CallArgument(Value::Float(value), _), leading)) => {
            call_method(pointer, leading, |arguments, address| {
                call(arguments, address, value.as_f64())
            })
        }
        Some(_) | None => Raise(Err(RuntimeError::new(format!(
            "`{name}`: the last argument must be the float value"
        )))),
    }
}

/// Registers the methods every frontend's method pointer has: `call`,
/// `call_ptr`, `call_float`, `call_string`, `call_void_f`, `call_void_f64`,
/// the hooks, `address`,
/// `looks_jitted` and `read_bytes`.
pub(crate) fn register_method_ptr<P: MethodPointer>(ty: &mut TypeBuilder<'_, P>) {
    // Each call takes the pointer by value: a method taking `&self` keeps the
    // script's object in use until it returns, and the managed method can run
    // a hook that calls through the same pointer.
    ty.named_function(
        "call",
        &["self", "args"],
        |pointer: P, args: CallArguments<P>| -> Raise<i64> {
            call_method(pointer, &args.0, |arguments, address| {
                Ok(arguments.call_integer(address)? as i64)
            })
        },
    )
    .named_function(
        "call_ptr",
        &["self", "args"],
        |pointer: P, args: CallArguments<P>| -> Raise<P::Object> {
            call_method(pointer, &args.0, |arguments, address| {
                Ok(P::Object::from_handle(arguments.call_object(address)?))
            })
        },
    )
    .named_function(
        "call_float",
        &["self", "args"],
        |pointer: P, args: CallArguments<P>| -> Raise<f64> {
            call_method(pointer, &args.0, |arguments, address| {
                Ok(arguments.call_float(address)?)
            })
        },
    )
    .named_function(
        "call_string",
        &["self", "args"],
        |pointer: P, args: CallArguments<P>| -> Raise<String> {
            call_method(pointer, &args.0, |arguments, address| {
                arguments
                    .call_string(address)?
                    .ok_or_else(|| RuntimeError::new("call_string: the method returned null"))
            })
        },
    )
    // The calls above, with what the method throws as a value: the
    // exception's type and message in `Error::Managed`, to match on, where
    // the plain calls raise a script error.
    .named_function(
        "try_call",
        &["self", "args"],
        |pointer: P, args: CallArguments<P>| -> Raise<Result<i64, Error>> {
            call_method(pointer, &args.0, |arguments, address| {
                let result = arguments.call_integer(address);
                Ok(result.map(|value| value as i64).map_err(Error::from))
            })
        },
    )
    .named_function(
        "try_call_ptr",
        &["self", "args"],
        |pointer: P, args: CallArguments<P>| -> Raise<Result<P::Object, Error>> {
            call_method(pointer, &args.0, |arguments, address| {
                let result = arguments.call_object(address);
                Ok(result.map(P::Object::from_handle).map_err(Error::from))
            })
        },
    )
    .named_function(
        "try_call_float",
        &["self", "args"],
        |pointer: P, args: CallArguments<P>| -> Raise<Result<f64, Error>> {
            call_method(pointer, &args.0, |arguments, address| {
                Ok(arguments.call_float(address).map_err(Error::from))
            })
        },
    )
    .named_function(
        "try_call_string",
        &["self", "args"],
        |pointer: P, args: CallArguments<P>| -> Raise<Result<String, Error>> {
            call_method(pointer, &args.0, |arguments, address| {
                Ok(match arguments.call_string(address) {
                    Ok(Some(text)) => Ok(text),
                    Ok(None) => Err(Error::Clr(
                        "try_call_string: the method returned null".to_owned(),
                    )),
                    Err(error) => Err(Error::from(error)),
                })
            })
        },
    )
    // Calls a void method whose LAST argument is a `float`, placing it in
    // the vector register the C ABI expects (the integer `call`/`call_ptr`
    // paths truncate a float into an integer register, which no
    // float-taking method accepts). Preceding arguments (e.g. a `this`
    // receiver) marshal as integers. Used for property setters like
    // `Time.set_timeScale(float)`.
    .named_function(
        "call_void_f",
        &["self", "args"],
        |pointer: P, args: CallArguments<P>| -> Raise<()> {
            call_method_with_float(
                "call_void_f",
                pointer,
                &args.0,
                |arguments, address, value| Ok(arguments.call_void_f32(address, value as f32)?),
            )
        },
    )
    // As `call_void_f`, for a method whose last argument is a `double`.
    .named_function(
        "call_void_f64",
        &["self", "args"],
        |pointer: P, args: CallArguments<P>| -> Raise<()> {
            call_method_with_float(
                "call_void_f64",
                pointer,
                &args.0,
                |arguments, address, value| Ok(arguments.call_void_f64(address, value)?),
            )
        },
    )
    // Overrides the method's RETURN value: the callback returns `Some(v)` to
    // force the result (and skip the body) or `None` to run it unchanged.
    // Like the other hooks here it is applied at once and gives the hook's
    // handle, a `std::stub::hooking` `Hook`: `remove()` takes the hook off
    // the method and `apply()` puts it back; dropped, the hook stays.
    .raw_method_sig(
        "hook",
        RawSig::new()
            .param(
                "callback",
                TypeDesc::callback(TypeDesc::option(TypeDesc::of::<i64>())),
            )
            .returns(TypeDesc::of::<XurHook>()),
        |cx, args| install_hook::<P>(cx, args, Mode::Detour),
    )
    // Argument-rewriting hook. The callback receives the arguments and
    // returns them (possibly changed); the changed ones are written back
    // before the original runs. Unlike `hook` (which overrides the RETURN
    // value), this rewrites ARGUMENTS and lets the original run normally,
    // so the method still returns a valid result.
    .raw_method_sig(
        "hook_args",
        RawSig::new()
            .param("callback", TypeDesc::callback(TypeDesc::ARGS))
            .returns(TypeDesc::of::<XurHook>()),
        |cx, args| install_hook::<P>(cx, args, Mode::RewriteArgs),
    )
    // Hooks with the method's signature declared as a turbofish,
    // `hook_as::<fn(A, ..) -> R>`: for a struct by value
    // (`unity::Vector3`, …), an argument past the registers, or a return
    // type of its own. Like `hook` and `hook_args` otherwise.
    .named_method(
        "hook_as",
        &["callback", "signature"],
        |pointer: &P, callback: XurCallback, signature: FnSig| -> Result<XurHook, Error> {
            hook_as(pointer, signature, callback, Mode::Detour)
        },
    )
    .named_method(
        "hook_args_as",
        &["callback", "signature"],
        |pointer: &P, callback: XurCallback, signature: FnSig| -> Result<XurHook, Error> {
            hook_as(pointer, signature, callback, Mode::RewriteArgs)
        },
    )
    .method("address", |pointer: &P| -> i64 { pointer.ptr() as i64 })
    // True when the code at this address looks like a real JIT'd method body
    // (a normal prologue), not a precode or a shared fixup thunk for a
    // method that hasn't been compiled yet. Those start with a jump/call
    // (e9/eb/e8/ff) or int3 padding (cc); hooking them is unsafe because the
    // thunk is shared and fires for unrelated methods. Use this to gate hook
    // installation until a method's JIT body actually exists. A body a script
    // hooked is judged by what the hook wrote its jump over.
    .method("looks_jitted", |pointer: &P| -> bool {
        let hooked = applied::original_first_byte(pointer.ptr());
        let first = match hooked {
            Some(original) => Ok(original),
            // SAFETY: the address is null or unmapped (both an error here)
            // or code, whose first byte is a `u8`.
            None => unsafe { hao_runtime::memory::read_at::<u8>(pointer.ptr()) },
        };
        match first {
            Ok(first) => !matches!(first, 0xe9 | 0xeb | 0xe8 | 0xff | 0xcc),
            Err(_) => false,
        }
    })
    .named_method(
        "read_bytes",
        &["count"],
        |pointer: &P, count: i64| -> Result<Vec<u8>, Error> {
            if pointer.ptr() == 0 {
                return Err(Error::NullPointer);
            }
            super::read_bytes_at(pointer.ptr(), 0, count)
        },
    );
}
