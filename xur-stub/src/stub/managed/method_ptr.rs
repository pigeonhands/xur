//! The method-pointer script type both managed frontends register
//! (`coreclr::MethodPtr`, `mono::MethodPtr`): calling the method with
//! integer arguments and hooking it.

use facet::Facet;
use xur_runtime::convert::into_value;
use xur_runtime::registry::{Context, RawSig, TypeBuilder};
use xur_runtime::{FromValue, RuntimeError, TypeDesc, Value, XurCallback};
use xur_std::native::FnSig;

use super::{
    Error, ObjAddr, PtrVal, call_sig, extract_ptr, marshal_int_args, safe_call_native,
    safe_call_native_float,
};
use crate::stub::native_hook::{self, EnteredFrom, declared::Mode, metadata};

/// A frontend's method-pointer type: a native code address and, when the
/// script resolved the method by name, the method it is.
pub(crate) trait MethodPointer:
    PtrVal + Facet<'static> + Clone + Send + Sync + 'static
{
    /// The frontend's object type, which arguments and results are.
    type Object: ObjAddr + Facet<'static> + Clone + Send + Sync + 'static;

    /// The method the script resolved this pointer from by name, whose
    /// metadata gives a hook its signature.
    fn method(&self) -> Option<&'static metadata::ManagedMethod>;

    /// How a hook on a method of this frontend's runtime is entered.
    fn entered_from() -> EnteredFrom;
}

/// The receiver and the marshalled arguments of a `call*` method's `args`.
fn call_parts<P: MethodPointer>(args: &[Value], name: &str) -> Result<(P, Vec<u64>), RuntimeError> {
    let (receiver, arguments) = args
        .split_first()
        .ok_or_else(|| RuntimeError::new(format!("`{name}` takes at least self")))?;
    Ok((
        extract_ptr::<P>(receiver)?,
        marshal_int_args::<P::Object>(arguments)?,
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

/// Registers the methods every frontend's method pointer has: `call`,
/// `call_ptr`, `call_float`, `call_string`, the hooks, `address`,
/// `looks_jitted` and `read_bytes`.
pub(crate) fn register_method_ptr<P: MethodPointer>(ty: &mut TypeBuilder<'_, P>) {
    ty.raw_method_sig(
        "call",
        call_sig::<P::Object>(TypeDesc::of::<i64>()),
        |_cx, args| {
            let (pointer, arguments) = call_parts::<P>(args, "call")?;
            let result = safe_call_native(pointer.ptr(), &arguments)?;
            Ok(Value::int(result as i64))
        },
    )
    .raw_method_sig(
        "call_ptr",
        call_sig::<P::Object>(TypeDesc::of::<P::Object>()),
        |cx, args| {
            let (pointer, arguments) = call_parts::<P>(args, "call_ptr")?;
            let result = safe_call_native(pointer.ptr(), &arguments)?;
            into_value(cx, <P::Object as ObjAddr>::at(result as usize))
        },
    )
    .raw_method_sig(
        "call_float",
        call_sig::<P::Object>(TypeDesc::of::<f64>()),
        |_cx, args| {
            let (pointer, arguments) = call_parts::<P>(args, "call_float")?;
            let result = safe_call_native_float(pointer.ptr(), &arguments)?;
            Ok(Value::float(result))
        },
    )
    .raw_method_sig(
        "call_string",
        call_sig::<P::Object>(TypeDesc::STR),
        |_cx, args| {
            let (pointer, arguments) = call_parts::<P>(args, "call_string")?;
            let text = super::safe_call_native_string(pointer.ptr(), &arguments)?
                .ok_or_else(|| RuntimeError::new("call_string: the method returned null"))?;
            Ok(Value::str(&text))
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
