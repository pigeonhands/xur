//! The method-pointer script type both managed frontends register
//! (`coreclr::MethodPtr`, `mono::MethodPtr`): calling the method with
//! integer and object arguments (see [`call`](super::call)) and hooking it.

use facet::Facet;
use xur_runtime::convert::into_value;
use xur_runtime::registry::{Context, RawSig, TypeBuilder};
use xur_runtime::{FromValue, RuntimeError, TypeDesc, Value, XurCallback};
use xur_std::native::FnSig;

use super::call::Arguments;
use super::object::ObjectValue;
use super::{Error, PtrVal, call_sig, extract_ptr};
use crate::stub::native_hook::{self, EnteredFrom, declared::Mode, metadata};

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

    /// How a hook on a method of this frontend's runtime is entered.
    fn entered_from() -> EnteredFrom;
}

/// The receiver and the marshalled arguments of a `call*` method's `args`.
pub(crate) fn call_parts<P: MethodPointer>(
    args: &[Value],
    name: &str,
) -> Result<(P, Arguments), RuntimeError> {
    let (receiver, arguments) = args
        .split_first()
        .ok_or_else(|| RuntimeError::new(format!("`{name}` takes at least self")))?;
    Ok((
        extract_ptr::<P>(receiver)?,
        Arguments::marshal::<P::Object>(arguments)?,
    ))
}

/// Hooks the method at `pointer` with its declared `signature`, for good.
fn hook_as<P: MethodPointer>(
    pointer: &P,
    signature: FnSig,
    callback: XurCallback,
    mode: Mode,
) -> Result<(), Error> {
    if pointer.ptr() == 0 {
        return Err(Error::NullPointer);
    }
    super::warm_try_call()?;
    native_hook::declared::hook_method_for_good(
        pointer.ptr() as *mut u8,
        callback,
        mode,
        &signature,
        P::entered_from(),
    )
    .map_err(|e| Error::Clr(format!("hook failed: {e}")))
}

/// Installs a native hook, for good, on the method pointer in `args[0]`,
/// running the callback in `args[1]` as `mode` says: with the method's
/// signature from metadata when it has one, through the registers otherwise.
fn install_hook<P: MethodPointer>(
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

    match metadata::hook_for_good(
        pointer.ptr(),
        pointer.method(),
        &callback,
        mode,
        P::entered_from(),
    )
    .map_err(failed)?
    {
        metadata::FromMetadata::Hooked => return Ok(Value::Unit),
        metadata::FromMetadata::NoSignature => {}
    }
    #[cfg(target_arch = "x86_64")]
    {
        let entry = match mode {
            Mode::Detour => native_hook::HookEntry::callback(callback),
            Mode::RewriteArgs => native_hook::HookEntry::rewrite_args(callback),
        }
        .map_err(failed)?;
        let mut hook = native_hook::install(pointer.ptr() as *mut u8, entry, P::entered_from())
            .map_err(failed)?;
        // SAFETY: the script vouches that the pointer is the start of a
        // method taking the callback's parameters, all in registers.
        unsafe { hook.apply_hook() }
            .map_err(|e| RuntimeError::new(format!("apply hook failed: {e:?}")))?;
        hook.leak();
        Ok(Value::Unit)
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = callback;
        Err(RuntimeError::new("hook only supported on x86_64"))
    }
}

/// Splits a float-taking call's `args` into the trailing float and the
/// arguments before it (the receiver first).
fn trailing_float<'a>(args: &'a [Value], name: &str) -> Result<(f64, &'a [Value]), RuntimeError> {
    match args.split_last() {
        Some((Value::Float(value), leading)) => Ok((value.as_f64(), leading)),
        Some(_) | None => Err(RuntimeError::new(format!(
            "`{name}`: the last argument must be the float value"
        ))),
    }
}

/// Registers the methods every frontend's method pointer has: `call`,
/// `call_ptr`, `call_float`, `call_string`, `call_void_f`, `call_void_f64`,
/// the hooks, `address`,
/// `looks_jitted` and `read_bytes`.
pub(crate) fn register_method_ptr<P: MethodPointer>(ty: &mut TypeBuilder<'_, P>) {
    ty.raw_method_sig(
        "call",
        call_sig::<P::Object>(TypeDesc::of::<i64>()),
        |_cx, args| {
            let (pointer, arguments) = call_parts::<P>(args, "call")?;
            let result = arguments.call_integer(pointer.ptr())?;
            Ok(Value::int(result as i64))
        },
    )
    .raw_method_sig(
        "call_ptr",
        call_sig::<P::Object>(TypeDesc::of::<P::Object>()),
        |cx, args| {
            let (pointer, arguments) = call_parts::<P>(args, "call_ptr")?;
            let result = arguments.call_object(pointer.ptr())?;
            into_value(cx, <P::Object as ObjectValue>::from_rooted(result))
        },
    )
    .raw_method_sig(
        "call_float",
        call_sig::<P::Object>(TypeDesc::of::<f64>()),
        |_cx, args| {
            let (pointer, arguments) = call_parts::<P>(args, "call_float")?;
            let result = arguments.call_float(pointer.ptr())?;
            Ok(Value::float(result))
        },
    )
    .raw_method_sig(
        "call_string",
        call_sig::<P::Object>(TypeDesc::STR),
        |_cx, args| {
            let (pointer, arguments) = call_parts::<P>(args, "call_string")?;
            let text = arguments
                .call_string(pointer.ptr())?
                .ok_or_else(|| RuntimeError::new("call_string: the method returned null"))?;
            Ok(Value::str(&text))
        },
    )
    // Calls a void method whose LAST argument is a `float`, placing it in
    // the vector register the C ABI expects (the integer `call`/`call_ptr`
    // paths truncate a float into an integer register, which no
    // float-taking method accepts). Preceding arguments (e.g. a `this`
    // receiver) marshal as integers. Used for property setters like
    // `Time.set_timeScale(float)`.
    .raw_method_sig(
        "call_void_f",
        RawSig::new().rest("args", super::call_argument_types::<P::Object>()),
        |_cx, args| {
            let (value, leading) = trailing_float(args, "call_void_f")?;
            let (pointer, arguments) = call_parts::<P>(leading, "call_void_f")?;
            arguments.call_void_f32(pointer.ptr(), value as f32)?;
            Ok(Value::Unit)
        },
    )
    // As `call_void_f`, for a method whose last argument is a `double`.
    .raw_method_sig(
        "call_void_f64",
        RawSig::new().rest("args", super::call_argument_types::<P::Object>()),
        |_cx, args| {
            let (value, leading) = trailing_float(args, "call_void_f64")?;
            let (pointer, arguments) = call_parts::<P>(leading, "call_void_f64")?;
            arguments.call_void_f64(pointer.ptr(), value)?;
            Ok(Value::Unit)
        },
    )
    // Overrides the method's RETURN value: the callback returns `Some(v)` to
    // force the result (and skip the body) or `None` to run it unchanged.
    .raw_method_sig(
        "hook",
        RawSig::new().param(
            "callback",
            TypeDesc::callback(TypeDesc::option(TypeDesc::of::<i64>())),
        ),
        |cx, args| install_hook::<P>(cx, args, Mode::Detour),
    )
    // Argument-rewriting hook. The callback receives the arguments and
    // returns them (possibly changed); the changed ones are written back
    // before the original runs. Unlike `hook` (which overrides the RETURN
    // value), this rewrites ARGUMENTS and lets the original run normally,
    // so the method still returns a valid result.
    .raw_method_sig(
        "hook_args",
        RawSig::new().param("callback", TypeDesc::callback(TypeDesc::ARGS)),
        |cx, args| install_hook::<P>(cx, args, Mode::RewriteArgs),
    )
    // Hooks with the method's signature declared as a turbofish,
    // `hook_as::<fn(A, ..) -> R>`: for a struct by value
    // (`unity::Vector3`, …), an argument past the registers, or a return
    // type of its own. Like `hook` and `hook_args` otherwise.
    .named_method(
        "hook_as",
        &["callback", "signature"],
        |pointer: &P, callback: XurCallback, signature: FnSig| -> Result<(), Error> {
            hook_as(pointer, signature, callback, Mode::Detour)
        },
    )
    .named_method(
        "hook_args_as",
        &["callback", "signature"],
        |pointer: &P, callback: XurCallback, signature: FnSig| -> Result<(), Error> {
            hook_as(pointer, signature, callback, Mode::RewriteArgs)
        },
    )
    .method("address", |pointer: &P| -> i64 { pointer.ptr() as i64 })
    // True when the code at this address looks like a real JIT'd method body
    // (a normal prologue), not a precode or a shared fixup thunk for a
    // method that hasn't been compiled yet. Those start with a jump/call
    // (e9/eb/e8/ff) or int3 padding (cc); hooking them is unsafe because the
    // thunk is shared and fires for unrelated methods. Use this to gate hook
    // installation until a method's JIT body actually exists.
    .method("looks_jitted", |pointer: &P| -> bool {
        // SAFETY: the address is null or unmapped (both an error here) or
        // code, whose first byte is a `u8`.
        match unsafe { hao_runtime::memory::read_at::<u8>(pointer.ptr()) } {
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
