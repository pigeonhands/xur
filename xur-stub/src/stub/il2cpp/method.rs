//! Method invocation and the `Method` script type.

use std::ffi::c_void;
use std::sync::Mutex;

use hao_il2cpp_runtime::{self as rt, ElementType, Il2Cpp};
use xur_runtime::convert::{ConvertCx, into_value};
use xur_runtime::registry::{ModuleBuilder, RawSig};
use xur_runtime::{RuntimeError, TypeDesc, Value};

use super::hook::{XurHookContext, interpret_hook_result, marshal_arg, write_arg_to_regs};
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

/// Core invoke logic shared by `invoke` and `invoke_on_main`.
pub(super) fn do_invoke(
    cx: &dyn ConvertCx,
    method_ptr: usize,
    this_ptr: usize,
    call_args: &[Value],
) -> Result<Value, RuntimeError> {
    ensure_thread_attached();
    let il2cpp = Il2Cpp::loaded().map_err(rt_err)?;
    let api = il2cpp.api();

    let method_raw = method_ptr as *mut c_void;
    let this_raw = this_ptr as *mut c_void;

    let mut arg_storage: Vec<i64> = Vec::new();
    let mut invoke_args: Vec<*mut c_void> = Vec::new();
    for arg in call_args {
        match arg {
            Value::Int(v) => {
                arg_storage.push(v.to_i64().unwrap_or(v.to_i128() as i64));
                invoke_args.push(arg_storage.last().unwrap() as *const i64 as *mut c_void);
            }
            Value::Float(v) => {
                arg_storage.push(v.as_f64().to_bits() as i64);
                invoke_args.push(arg_storage.last().unwrap() as *const i64 as *mut c_void);
            }
            Value::Bool(v) => {
                arg_storage.push(*v as i64);
                invoke_args.push(arg_storage.last().unwrap() as *const i64 as *mut c_void);
            }
            Value::Native(n) => {
                if let Some(obj) = n.with(|o: &XurUnityObject| o.obj()) {
                    invoke_args.push(obj.as_ptr());
                } else {
                    invoke_args.push(std::ptr::null_mut());
                }
            }
            _ => invoke_args.push(std::ptr::null_mut()),
        }
    }

    let args_ptr = if invoke_args.is_empty() {
        std::ptr::null_mut()
    } else {
        invoke_args.as_mut_ptr()
    };

    let mut exception: *mut c_void = std::ptr::null_mut();
    let result =
        unsafe { (api.il2cpp_runtime_invoke)(method_raw, this_raw, args_ptr, &mut exception) };

    if !exception.is_null() {
        let msg = unsafe { il2cpp.exception_message(exception) };
        return Err(RuntimeError::new(msg));
    }

    if result.is_null() {
        return into_value(cx, XurUnityObject(0));
    }

    let ret_type = unsafe { (api.il2cpp_method_get_return_type)(method_raw) };
    let ret_elem = ElementType::from(unsafe { (api.il2cpp_type_get_type)(ret_type) });
    unmarshal_invoke_result(cx, api, result, ret_elem)
}

pub(super) fn unmarshal_invoke_result(
    cx: &dyn ConvertCx,
    api: &rt::Api,
    result: *mut c_void,
    ret_elem: ElementType,
) -> Result<Value, RuntimeError> {
    match ret_elem {
        ElementType::Void => Ok(Value::Unit),
        ElementType::Boolean => {
            let ptr = unsafe { (api.il2cpp_object_unbox)(result) };
            Ok(Value::Bool(unsafe { *(ptr as *const bool) }))
        }
        ElementType::I1 => {
            let ptr = unsafe { (api.il2cpp_object_unbox)(result) };
            Ok(Value::Int(unsafe { *(ptr as *const i8) }.into()))
        }
        ElementType::U1 => {
            let ptr = unsafe { (api.il2cpp_object_unbox)(result) };
            Ok(Value::Int(unsafe { *(ptr as *const u8) }.into()))
        }
        ElementType::I2 => {
            let ptr = unsafe { (api.il2cpp_object_unbox)(result) };
            Ok(Value::Int(unsafe { *(ptr as *const i16) }.into()))
        }
        ElementType::U2 => {
            let ptr = unsafe { (api.il2cpp_object_unbox)(result) };
            Ok(Value::Int(unsafe { *(ptr as *const u16) }.into()))
        }
        ElementType::I4 | ElementType::ValueType => {
            let ptr = unsafe { (api.il2cpp_object_unbox)(result) };
            Ok(Value::Int(unsafe { *(ptr as *const i32) }.into()))
        }
        ElementType::U4 => {
            let ptr = unsafe { (api.il2cpp_object_unbox)(result) };
            Ok(Value::Int(unsafe { *(ptr as *const u32) }.into()))
        }
        ElementType::I8 => {
            let ptr = unsafe { (api.il2cpp_object_unbox)(result) };
            Ok(Value::Int(unsafe { *(ptr as *const i64) }.into()))
        }
        ElementType::U8 => {
            let ptr = unsafe { (api.il2cpp_object_unbox)(result) };
            Ok(Value::Int(unsafe { *(ptr as *const u64) }.into()))
        }
        ElementType::R4 => {
            let ptr = unsafe { (api.il2cpp_object_unbox)(result) };
            Ok(Value::Float(unsafe { *(ptr as *const f32) }.into()))
        }
        ElementType::R8 => {
            let ptr = unsafe { (api.il2cpp_object_unbox)(result) };
            Ok(Value::Float(unsafe { *(ptr as *const f64) }.into()))
        }
        _ => into_value(cx, XurUnityObject(result as usize)),
    }
}

/// `invoke` and `invoke_on_main`: the object (`null()` or left out for a
/// static method), then the method's arguments.
fn invoke_sig() -> RawSig {
    RawSig::new()
        .optional("object", TypeDesc::of::<XurUnityObject>())
        .rest("args", TypeDesc::ANY)
        .returns(TypeDesc::ANY)
}

pub(super) fn register(m: &mut ModuleBuilder<'_>) {
    // --- Method methods ---
    m.ty_named::<XurUnityMethod>("Method")
        .raw_method_sig("invoke", invoke_sig(), |cx, args| {
            if args.is_empty() {
                return Err(RuntimeError::new("`invoke` takes (object, ...args)"));
            }
            let method = extract_method(&args[0])?;
            let this_obj = if args.len() > 1 {
                extract_object(&args[1])?
            } else {
                rt::Object::NULL
            };
            do_invoke(
                cx,
                method.as_ptr() as usize,
                this_obj.as_ptr() as usize,
                &args[2..],
            )
        })
        .raw_method_sig("invoke_on_main", invoke_sig(), |cx, args| {
            #[cfg(not(feature = "il2cpp-unity"))]
            return Err(RuntimeError::new(
                "invoke_on_main requires the il2cpp-unity feature",
            ));

            #[cfg(feature = "il2cpp-unity")]
            {
                if args.is_empty() {
                    return Err(RuntimeError::new(
                        "`invoke_on_main` takes (object, ...args)",
                    ));
                }
                let method = extract_method(&args[0])?;
                let this_obj = if args.len() > 1 {
                    extract_object(&args[1])?
                } else {
                    rt::Object::NULL
                };

                let handle: Box<xur_vm::SharedHandle> = cx
                    .shared_handle()
                    .and_then(|h| h.downcast().ok())
                    .ok_or_else(|| RuntimeError::new("invoke_on_main requires VM support"))?;

                let method_ptr = method.as_ptr() as usize;
                let this_ptr = this_obj.as_ptr() as usize;
                let call_args: Vec<Value> = args[2..].to_vec();

                hao_il2cpp_unity::dispatch::call(move || {
                    do_invoke(&*handle, method_ptr, this_ptr, &call_args)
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
                let state = hook.state;
                std::mem::forget(hook);
                Ok(XurVoidBlockHook(state))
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

                let hook = method
                    .hook_generic(move |original, meta, regs| {
                        let mut arg_pairs = Vec::with_capacity(meta.params.len());
                        for param in &meta.params {
                            let val = match marshal_arg(&handle, regs, param) {
                                Ok(v) => v,
                                Err(_) => return hooking::DispatchResult::Passthrough,
                            };
                            arg_pairs.push((param.name.clone(), val));
                        }

                        let returned = std::sync::Arc::new(Mutex::new(None));
                        let ctx = XurHookContext {
                            args: arg_pairs,
                            modified: std::sync::Arc::new(Mutex::new(Vec::new())),
                            signature: signature.clone(),
                            original,
                            int_regs: regs.int_regs(),
                            sse_regs: regs.sse_regs(),
                            params: meta.params.clone(),
                            return_element,
                            handle: handle.clone(),
                            returned: returned.clone(),
                        };
                        let ctx_val = match into_value(&handle, ctx) {
                            Ok(v) => v,
                            Err(_) => return hooking::DispatchResult::Passthrough,
                        };

                        let result =
                            match handle.call_closure(&callback, std::slice::from_ref(&ctx_val)) {
                                Ok(v) => v,
                                Err(e) => {
                                    tracing::error!("hook error: {}", e.message());
                                    return hooking::DispatchResult::Passthrough;
                                }
                            };

                        // Write back modified args (unless ctx.call() already did).
                        let returned = *xur_runtime::lock(&returned);
                        if returned.is_none()
                            && let Value::Native(ref n) = ctx_val
                            && let Some(mods) =
                                n.with(|c: &XurHookContext| xur_runtime::lock(&c.modified).clone())
                        {
                            for (idx, val) in mods {
                                if idx < meta.params.len() {
                                    write_arg_to_regs(regs, &meta.params[idx], &val);
                                }
                            }
                        }

                        let lang = handle.lang();
                        interpret_hook_result(result, return_element, lang, returned)
                    })
                    .map_err(rt_err)?;

                std::mem::forget(hook);
                Ok(Value::Unit)
            },
        );
}
