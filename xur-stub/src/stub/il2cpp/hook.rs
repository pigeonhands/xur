//! Marshalling between saved registers and script values for method hooks,
//! and the `HookContext` a hook callback receives.

use std::ffi::c_void;
use std::sync::Mutex;

use facet::Facet;
use hao_il2cpp_runtime as rt;
use xur_runtime::convert::{ConvertCx, into_value};
use xur_runtime::desc::{Any, ListOf};
use xur_runtime::registry::{ModuleBuilder, RawSig};
use xur_runtime::{Dyn, FloatValue, Raise, RuntimeError, TypeDesc, Value};

use super::types::{XurUnityObject, XurVoidBlockHook};

/// The context object passed to a `method.hook()` callback in script.
/// Created per-call. Arg values are cloned; the register pointers are
/// only valid for the duration of the callback.
#[derive(Facet, Clone)]
#[facet(opaque)]
pub(super) struct XurHookContext {
    pub(super) args: Vec<(String, Value)>,
    pub(super) modified: std::sync::Arc<Mutex<Vec<(usize, Value)>>>,
    pub(super) signature: String,
    // For ctx.call() — raw pointers to the trampoline's saved registers.
    // Valid only during the dispatch callback.
    pub(super) original: usize,
    pub(super) int_regs: *mut u64,
    pub(super) sse_regs: *mut [u8; 16],
    pub(super) params: Vec<rt::GenericParam>,
    pub(super) return_element: i32,
    pub(super) handle: xur_vm::SharedHandle,
    /// What `ctx.call()` returned, once it has run the original: the hook
    /// then never lets the original run again.
    pub(super) returned: std::sync::Arc<Mutex<Option<hooking::ReturnValue>>>,
}

unsafe impl Send for XurHookContext {}
unsafe impl Sync for XurHookContext {}

impl std::fmt::Display for XurHookContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "HookContext({})", self.signature)
    }
}

// ---------------------------------------------------------------------------
// Generic hook marshalling
// ---------------------------------------------------------------------------

#[cfg(target_arch = "x86_64")]
pub(super) fn marshal_arg(
    cx: &dyn ConvertCx,
    regs: &hooking::SavedRegs,
    param: &rt::GenericParam,
) -> Result<Value, RuntimeError> {
    use rt::element;
    match param.slot {
        rt::ParamSlot::IntReg(i) => {
            let raw = regs.read_int(i);
            match param.type_info.element {
                element::VOID => Ok(Value::Unit),
                element::BOOLEAN => Ok(Value::Bool(raw != 0)),
                element::I1 => Ok(Value::Int((raw as i8).into())),
                element::U1 => Ok(Value::Int((raw as u8).into())),
                element::I2 => Ok(Value::Int((raw as i16).into())),
                element::U2 => Ok(Value::Int((raw as u16).into())),
                element::I4 => Ok(Value::Int((raw as i32).into())),
                element::U4 => Ok(Value::Int((raw as u32).into())),
                element::I8 => Ok(Value::Int((raw as i64).into())),
                element::U8 => Ok(Value::Int(raw.into())),
                element::R4 => Ok(Value::Float(f32::from_bits(raw as u32).into())),
                element::R8 => Ok(Value::Float(f64::from_bits(raw).into())),
                element::STRING
                | element::CLASS
                | element::OBJECT
                | element::GENERICINST
                | element::SZARRAY
                | element::ARRAY => into_value(cx, XurUnityObject(raw as usize)),
                _ => Ok(Value::int(raw as i64)),
            }
        }
        rt::ParamSlot::FloatReg(i) => match param.type_info.element {
            element::R4 => Ok(Value::Float(regs.read_f32(i).into())),
            _ => Ok(Value::Float(regs.read_f64(i).into())),
        },
        rt::ParamSlot::Stack { offset } => Err(RuntimeError::new(format!(
            "parameter `{}` is passed on the stack (offset {offset}), not in a saved register",
            param.name
        ))),
        other => Err(RuntimeError::new(format!(
            "parameter `{}` is passed in an unsupported slot: {other:?}",
            param.name
        ))),
    }
}

#[cfg(target_arch = "x86_64")]
pub(super) fn write_arg_to_regs(regs: &hooking::SavedRegs, param: &rt::GenericParam, val: &Value) {
    match param.slot {
        rt::ParamSlot::IntReg(i) => {
            let raw: u64 = match val {
                Value::Bool(b) => *b as u64,
                Value::Int(n) => n.to_i128() as u64,
                Value::Float(f) => f.as_f64() as u64,
                Value::Native(n) => n.with(|o: &XurUnityObject| o.0 as u64).unwrap_or(0),
                _ => return,
            };
            regs.write_int(i, raw);
        }
        rt::ParamSlot::FloatReg(i) => match val {
            Value::Float(f) => {
                if param.type_info.element == rt::element::R4 {
                    regs.write_f32(i, f.as_f32());
                } else {
                    regs.write_f64(i, f.as_f64());
                }
            }
            Value::Int(n) => {
                if param.type_info.element == rt::element::R4 {
                    regs.write_f32(i, n.as_f64() as f32);
                } else {
                    regs.write_f64(i, n.as_f64());
                }
            }
            _ => {}
        },
        rt::ParamSlot::Stack { offset } => tracing::error!(
            "parameter `{}` is passed on the stack (offset {offset}): not rewritten",
            param.name
        ),
        other => tracing::error!(
            "parameter `{}` is passed in an unsupported slot ({other:?}): not rewritten",
            param.name
        ),
    }
}

/// The register a method with this managed return type returns in.
#[cfg(target_arch = "x86_64")]
pub(super) fn return_class(return_element: i32) -> hooking::ReturnClass {
    use rt::element;
    match return_element {
        element::VOID => hooking::ReturnClass::Void,
        element::R4 => hooking::ReturnClass::F32,
        element::R8 => hooking::ReturnClass::F64,
        element::STRING
        | element::CLASS
        | element::OBJECT
        | element::GENERICINST
        | element::SZARRAY
        | element::ARRAY => hooking::ReturnClass::Ptr,
        _ => hooking::ReturnClass::Int,
    }
}

/// A hook's override value as the method's return value: numbers convert to
/// its return class (an `f32` stays an `f32` in `xmm0`), an object returns its
/// pointer, and `Skip` or `()` return zero. Fails for a return class with no
/// register known here.
#[cfg(target_arch = "x86_64")]
pub(super) fn value_to_return(
    val: Value,
    return_element: i32,
) -> Result<hooking::ReturnValue, String> {
    use hooking::{ReturnClass, ReturnValue};
    let class = return_class(return_element);
    let unsupported = |class: ReturnClass| format!("unsupported return class {class:?}");
    let int = |n: u64| match class {
        ReturnClass::Ptr => Ok(ReturnValue::Ptr(n as usize)),
        ReturnClass::Void | ReturnClass::Int | ReturnClass::F32 | ReturnClass::F64 => {
            Ok(ReturnValue::Int(n))
        }
        other => Err(unsupported(other)),
    };
    match val {
        Value::Unit => int(0),
        Value::Bool(b) => int(b as u64),
        Value::Int(i) => match class {
            ReturnClass::F32 => Ok(ReturnValue::F32(i.as_f64() as f32)),
            ReturnClass::F64 => Ok(ReturnValue::F64(i.as_f64())),
            ReturnClass::Void | ReturnClass::Int | ReturnClass::Ptr => int(i.to_i128() as u64),
            other => Err(unsupported(other)),
        },
        Value::Float(f) => match class {
            ReturnClass::F32 => Ok(ReturnValue::F32(f.as_f32())),
            ReturnClass::Void | ReturnClass::Int | ReturnClass::Ptr | ReturnClass::F64 => {
                Ok(ReturnValue::F64(f.as_f64()))
            }
            other => Err(unsupported(other)),
        },
        Value::Native(ref n) => match n.with(|o: &XurUnityObject| o.0 as u64) {
            Some(ptr) => int(ptr),
            // `Skip`, or another native value: return zero.
            None => int(0),
        },
        _ => int(0),
    }
}

/// Interprets the hook callback's return value: `Some(v)` overrides the
/// return with `v`; `None` (or a bare `()`) lets the original run — or, if
/// the hook already ran it with `ctx.call()`, returns what that returned.
#[cfg(target_arch = "x86_64")]
pub(super) fn interpret_hook_result(
    result: Value,
    return_element: i32,
    lang: &xur_resolve::LangItems,
    returned: Option<hooking::ReturnValue>,
) -> hooking::DispatchResult {
    let pass_through = || pass_through_after(returned);
    // An override that can't be returned leaves the call to the original.
    let override_with = |value: Value| match value_to_return(value, return_element) {
        Ok(value) => value.into_dispatch(),
        Err(why) => {
            tracing::error!("hook override: {why}");
            pass_through()
        }
    };
    if let Value::Adt(ref adt) = result {
        if adt.ctor == lang.none {
            return pass_through();
        }
        if adt.ctor == lang.some {
            let inner = adt.fields.first().cloned().unwrap_or(Value::Unit);
            return override_with(inner);
        }
    }
    // Backwards compat: bare Unit still means passthrough
    if matches!(result, Value::Unit) {
        return pass_through();
    }
    override_with(result)
}

/// Passing through: the original runs, unless the hook already ran it with
/// `ctx.call()`, in which case that result is returned (it never runs twice).
#[cfg(target_arch = "x86_64")]
pub(super) fn pass_through_after(
    returned: Option<hooking::ReturnValue>,
) -> hooking::DispatchResult {
    returned
        .map(hooking::ReturnValue::into_dispatch)
        .unwrap_or(hooking::DispatchResult::Passthrough)
}

/// The original's return value as a xur value, by the managed return type.
/// Fails for a return value of a kind not known here.
#[cfg(target_arch = "x86_64")]
pub(super) fn marshal_call_result(
    cx: &dyn ConvertCx,
    returned: hooking::ReturnValue,
    return_element: i32,
) -> Result<Value, RuntimeError> {
    use hooking::ReturnValue;
    use rt::element;
    let int_val = match returned {
        ReturnValue::Int(n) => n,
        ReturnValue::Ptr(p) => p as u64,
        ReturnValue::Void | ReturnValue::F32(_) | ReturnValue::F64(_) => 0,
        other => {
            return Err(RuntimeError::new(format!(
                "unsupported return value {other:?}"
            )));
        }
    };
    Ok(match (return_element, returned) {
        (_, ReturnValue::Void) => Value::Unit,
        (_, ReturnValue::F32(f)) => Value::Float(FloatValue::F32(f)),
        (_, ReturnValue::F64(f)) => Value::Float(FloatValue::F64(f)),
        (element::BOOLEAN, _) => Value::Bool(int_val != 0),
        (element::I1, _) => Value::Int((int_val as i8).into()),
        (element::U1, _) => Value::Int((int_val as u8).into()),
        (element::I2, _) => Value::Int((int_val as i16).into()),
        (element::U2, _) => Value::Int((int_val as u16).into()),
        (element::I4 | element::VALUETYPE, _) => Value::Int((int_val as i32).into()),
        (element::U4, _) => Value::Int((int_val as u32).into()),
        (element::I8, _) => Value::Int((int_val as i64).into()),
        (element::U8, _) => Value::Int(int_val.into()),
        (_, ReturnValue::Ptr(p)) => {
            into_value(cx, XurUnityObject(p)).unwrap_or_else(|_| Value::int(p as i64))
        }
        _ => Value::int(int_val as i64),
    })
}

pub(super) fn register(m: &mut ModuleBuilder<'_>) {
    m.ty_named::<XurHookContext>("HookContext")
        .raw_method_sig(
            "arg",
            RawSig::new()
                .param(
                    "index_or_name",
                    TypeDesc::union([TypeDesc::of::<i64>(), TypeDesc::STR]),
                )
                .returns(TypeDesc::ANY),
            |_cx, args| {
                let [this, key] = args else {
                    return Err(RuntimeError::new(
                        "`arg` takes one argument (index or name)",
                    ));
                };
                let Value::Native(obj) = this else {
                    return Err(RuntimeError::new("expected a `HookContext`"));
                };
                obj.with(|ctx: &XurHookContext| -> Result<Value, RuntimeError> {
                    match key {
                        Value::Int(i) => {
                            let idx = i.to_usize().ok_or_else(|| {
                                RuntimeError::new(format!("arg index {} out of range", i))
                            })?;
                            ctx.args.get(idx).map(|(_, v)| v.clone()).ok_or_else(|| {
                                RuntimeError::new(format!("arg index {} out of range", idx))
                            })
                        }
                        Value::Str(name) => ctx
                            .args
                            .iter()
                            .find(|(n, _)| n.as_str() == name.as_ref())
                            .map(|(_, v)| v.clone())
                            .ok_or_else(|| RuntimeError::new(format!("no arg named \"{}\"", name))),
                        _ => Err(RuntimeError::new("`arg` takes an int index or string name")),
                    }
                })
                .ok_or_else(|| RuntimeError::new("expected a `HookContext`"))?
            },
        )
        .method("args", |ctx: &XurHookContext| -> Dyn<ListOf<Any>> {
            Dyn::new(Value::list(
                ctx.args.iter().map(|(_, v)| v.clone()).collect(),
            ))
        })
        .raw_method_sig(
            "set_arg",
            RawSig::new()
                .param(
                    "index_or_name",
                    TypeDesc::union([TypeDesc::of::<i64>(), TypeDesc::STR]),
                )
                .param("value", TypeDesc::ANY),
            |_cx, args| {
                let [this, key, val] = args else {
                    return Err(RuntimeError::new("`set_arg` takes a key and a value"));
                };
                let Value::Native(obj) = this else {
                    return Err(RuntimeError::new("expected a `HookContext`"));
                };
                obj.with(|ctx: &XurHookContext| -> Result<(), RuntimeError> {
                    let idx = match key {
                        Value::Int(i) => i.to_usize().ok_or_else(|| {
                            RuntimeError::new(format!("set_arg index {} out of range", i))
                        })?,
                        Value::Str(name) => ctx
                            .args
                            .iter()
                            .position(|(n, _)| n.as_str() == name.as_ref())
                            .ok_or_else(|| {
                                RuntimeError::new(format!("no arg named \"{}\"", name))
                            })?,
                        _ => {
                            return Err(RuntimeError::new("`set_arg` key must be int or string"));
                        }
                    };
                    if idx >= ctx.args.len() {
                        return Err(RuntimeError::new(format!("arg index {} out of range", idx)));
                    }
                    xur_runtime::lock(&ctx.modified).push((idx, val.clone()));
                    Ok(())
                })
                .ok_or_else(|| RuntimeError::new("expected a `HookContext`"))??;
                Ok(Value::Unit)
            },
        )
        .method("signature", |ctx: &XurHookContext| -> String {
            ctx.signature.clone()
        })
        .method("call", |ctx: &XurHookContext| -> Raise<Value> {
            Raise((|| {
                // The original runs at most once: a second call returns
                // the first one's result.
                let mut returned = xur_runtime::lock(&ctx.returned);
                if let Some(earlier) = *returned {
                    return marshal_call_result(&ctx.handle, earlier, ctx.return_element);
                }

                // Write back any modified args before calling the original.
                {
                    let mods = xur_runtime::lock(&ctx.modified);
                    // SAFETY: the pointers are the ones the hook's dispatch
                    // was called with, which hold until it returns; the
                    // script vouches it calls this only from inside its
                    // hook callback, where nothing else uses them.
                    let regs = unsafe { hooking::SavedRegs::from_raw(ctx.int_regs, ctx.sse_regs) };
                    for (idx, val) in mods.iter() {
                        if *idx < ctx.params.len() {
                            write_arg_to_regs(&regs, &ctx.params[*idx], val);
                        }
                    }
                }

                let original = std::ptr::NonNull::new(ctx.original as *mut c_void)
                    .ok_or_else(|| RuntimeError::new("the hook has no original function"))?;
                // SAFETY: `original` is the hook's original function and
                // the pointers are the saved registers its dispatch was
                // called with; the script vouches it calls this only from
                // inside its hook callback, while they hold.
                let raw =
                    unsafe { hooking::call_with_saved_regs(original, ctx.int_regs, ctx.sse_regs) };
                let result =
                    hooking::ReturnValue::from_call_result(&raw, return_class(ctx.return_element));
                *returned = Some(result);
                marshal_call_result(&ctx.handle, result, ctx.return_element)
            })())
        });

    m.ty_named::<XurVoidBlockHook>("VoidBlockHook")
        .named_method(
            "set_blocked",
            &["blocked"],
            |h: &XurVoidBlockHook, blocked: bool| {
                h.0.store(blocked, std::sync::atomic::Ordering::Relaxed);
            },
        )
        .method("is_blocked", |h: &XurVoidBlockHook| -> bool {
            h.0.load(std::sync::atomic::Ordering::Relaxed)
        });
}

#[cfg(all(test, target_arch = "x86_64"))]
mod tests {
    use super::*;
    use hooking::{DispatchResult, ReturnClass, ReturnValue};

    #[test]
    fn return_classes_follow_the_managed_return_type() {
        assert_eq!(return_class(rt::element::VOID), ReturnClass::Void);
        assert_eq!(return_class(rt::element::R4), ReturnClass::F32);
        assert_eq!(return_class(rt::element::R8), ReturnClass::F64);
        assert_eq!(return_class(rt::element::STRING), ReturnClass::Ptr);
        assert_eq!(return_class(rt::element::I4), ReturnClass::Int);
    }

    #[test]
    fn a_float_override_of_a_float_method_keeps_its_width() {
        // An R4 method reads only xmm0's low 32 bits: they must hold the f32.
        let returned = value_to_return(Value::float(1.5), rt::element::R4).unwrap();
        assert_eq!(returned, ReturnValue::F32(1.5));
        let DispatchResult::OverrideFloat(bits) = returned.into_dispatch() else {
            panic!("not a float override");
        };
        assert_eq!(f32::from_bits(bits.to_bits() as u32), 1.5);
        // An integer for a float method converts too.
        assert_eq!(
            value_to_return(Value::int(2), rt::element::R8),
            Ok(ReturnValue::F64(2.0))
        );
    }

    #[test]
    fn integer_and_object_overrides_return_in_rax() {
        assert_eq!(
            value_to_return(Value::int(7), rt::element::I4),
            Ok(ReturnValue::Int(7))
        );
        assert_eq!(
            value_to_return(Value::Bool(true), rt::element::BOOLEAN),
            Ok(ReturnValue::Int(1))
        );
        assert_eq!(
            value_to_return(Value::Unit, rt::element::VOID),
            Ok(ReturnValue::Int(0))
        );
    }

    #[test]
    fn passing_through_after_calling_the_original_returns_its_result() {
        assert_eq!(pass_through_after(None), DispatchResult::Passthrough);
        assert_eq!(
            pass_through_after(Some(ReturnValue::Int(42))),
            DispatchResult::OverrideInt(42)
        );
    }
}
