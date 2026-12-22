//! Method invocation and the `Method` script type.

use hao_il2cpp_runtime::{self as rt, Il2Cpp};
use xur_runtime::registry::{ModuleBuilder, RawSig};
use xur_runtime::{RuntimeError, TypeDesc, Value};

use super::hook::{ScriptHook, XurHookContext};
use super::invoke::do_invoke;
use super::types::{XurUnityMethod, XurUnityObject, XurVoidBlockHook};
use super::{Error, extract_method, extract_object, rt_err};

// ---------------------------------------------------------------------------
// Invoke helpers
// ---------------------------------------------------------------------------

pub(super) fn ensure_thread_attached() {
    thread_local! {
        static ATTACHED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    ATTACHED.with(|a| {
        if !a.get()
            && let Ok(il2cpp) = Il2Cpp::loaded()
        {
            il2cpp.attach_thread();
            a.set(true);
        }
    });
}

/// `invoke` and `invoke_on_main`: the object (`null()` or left out for a
/// static method), then the method's arguments.
fn invoke_sig() -> RawSig {
    RawSig::new()
        .optional("object", TypeDesc::of::<XurUnityObject>())
        .rest("args", TypeDesc::ANY)
        .returns(TypeDesc::ANY)
}

/// The receiver, the object and the method arguments of an `invoke` call's
/// `args`. The object and the arguments may both be left out.
fn split_invoke_arguments(args: &[Value]) -> Option<(&Value, Option<&Value>, &[Value])> {
    let (receiver, rest) = args.split_first()?;
    Some(match rest.split_first() {
        Some((object, call_args)) => (receiver, Some(object), call_args),
        None => (receiver, None, &[]),
    })
}

/// [`split_invoke_arguments`] with the receiver as a method and the object
/// as one (null when left out).
fn invoke_parts<'a>(
    args: &'a [Value],
    name: &str,
) -> Result<(rt::Method, rt::Object, &'a [Value]), RuntimeError> {
    let (receiver, object, call_args) = split_invoke_arguments(args)
        .ok_or_else(|| RuntimeError::new(format!("`{name}` takes (object, ...args)")))?;
    let object = match object {
        Some(object) => extract_object(object)?,
        None => rt::Object::NULL,
    };
    Ok((extract_method(receiver)?, object, call_args))
}

pub(super) fn register(m: &mut ModuleBuilder<'_>) {
    // --- Method methods ---
    m.ty_named::<XurUnityMethod>("Method")
        .raw_method_sig("invoke", invoke_sig(), |cx, args| {
            let (method, this_obj, call_args) = invoke_parts(args, "invoke")?;
            do_invoke(cx, method, this_obj, call_args)
        })
        .raw_method_sig("invoke_on_main", invoke_sig(), |cx, args| {
            #[cfg(not(feature = "il2cpp-unity"))]
            {
                let _ = (cx, args);
                Err(RuntimeError::new(
                    "invoke_on_main requires the il2cpp-unity feature",
                ))
            }

            #[cfg(feature = "il2cpp-unity")]
            {
                let (method, this_obj, call_args) = invoke_parts(args, "invoke_on_main")?;

                let handle: Box<xur_vm::SharedHandle> = cx
                    .shared_handle()
                    .and_then(|h| h.downcast().ok())
                    .ok_or_else(|| RuntimeError::new("invoke_on_main requires VM support"))?;

                let call_args: Vec<Value> = call_args.to_vec();

                hao_il2cpp_unity::dispatch::call(move || {
                    do_invoke(&*handle, method, this_obj, &call_args)
                })
                .map_err(rt_err)?
            }
        })
        .method("name", |m: &XurUnityMethod| -> String {
            m.method().name().to_owned()
        })
        .method("signature", |m: &XurUnityMethod| -> String {
            m.method().signature()
        })
        .method("code_address", |m: &XurUnityMethod| -> i64 {
            // `code()` became fallible upstream; a failed lookup means no
            // native code is attached yet, which a null address (0) conveys.
            m.method().code().map(|p| p as usize as i64).unwrap_or(0)
        })
        .method(
            "hook_void_block",
            |m: &XurUnityMethod| -> Result<XurVoidBlockHook, Error> {
                let hook = m
                    .method()
                    .hook_void_block()
                    .map_err(|e| Error::HookFailed(e.to_string()))?;
                // Dropping the hook leaves it in place; its flag is static.
                Ok(XurVoidBlockHook(hook.state))
            },
        )
        .raw_method_sig(
            "hook",
            RawSig::new().param(
                "callback",
                TypeDesc::func(
                    [TypeDesc::of::<XurHookContext>()],
                    TypeDesc::option(TypeDesc::ANY),
                ),
            ),
            |cx, args| {
                let [this, callback] = args else {
                    return Err(RuntimeError::new("`hook` takes a callback closure"));
                };
                let method = extract_method(this)?;
                let callback = callback.clone();

                let handle: Box<xur_vm::SharedHandle> = cx
                    .shared_handle()
                    .and_then(|h| h.downcast().ok())
                    .ok_or_else(|| RuntimeError::new("hook requires VM support"))?;
                let handle = *handle;

                let signature = method.signature();
                let return_element = {
                    let il2cpp =
                        Il2Cpp::get().ok_or_else(|| RuntimeError::new("il2cpp not loaded"))?;
                    let ret_ty =
                        unsafe { (il2cpp.api().il2cpp_method_get_return_type)(method.as_ptr()) };
                    unsafe { (il2cpp.api().il2cpp_type_get_type)(ret_ty) }
                };

                let script_hook = ScriptHook::new(handle, callback, signature, return_element);
                // Dropping the returned hook leaves it in place, for good.
                method
                    .hook_generic(move |original, meta, regs| {
                        script_hook.dispatch(original, meta, regs)
                    })
                    .map_err(rt_err)?;
                Ok(Value::Unit)
            },
        );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invoke_with_no_object_has_no_arguments() {
        let only_receiver = [Value::int(1)];
        let (_, object, call_args) = split_invoke_arguments(&only_receiver).unwrap();
        assert!(object.is_none());
        assert!(call_args.is_empty());

        let with_object = [Value::int(1), Value::int(2)];
        let (_, object, call_args) = split_invoke_arguments(&with_object).unwrap();
        assert!(object.is_some());
        assert!(call_args.is_empty());

        let with_arguments = [Value::int(1), Value::int(2), Value::int(3), Value::int(4)];
        let (_, _, call_args) = split_invoke_arguments(&with_arguments).unwrap();
        assert_eq!(call_args.len(), 2);

        assert!(split_invoke_arguments(&[]).is_none());
    }
}
