//! Shared native save-registers hook dispatch, used by both `std::stub::coreclr`
//! (managed-method hooks) and `std::stub::hooking` (arbitrary-address / symbol
//! hooks with a xur function as the detour).
//!
//! One generic `extern "C"` trampoline (from the `hooking` crate's
//! `create_save_registers`) serves every hook: it saves the argument registers
//! and calls [`save_registers_dispatch`], which looks the hook up in [`HOOKS`]
//! by the original-function address and runs its [`HookEntry`]. A detour's
//! argument layout is resolved from the xur callback's own declared parameter
//! types ([`classify_params`]), so the callback is called with typed values.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use xur_runtime::Value;
use xur_runtime::convert::ConvertCx;

// Managed-object and System.Decimal marshalling is only meaningful for the
// CoreCLR method hooks (`hao-runtime` feature); the generic address/symbol hooks
// used under `hooking` alone need only the integer/float ABI classes.
#[cfg(feature = "hao-runtime")]
use super::coreclr::ManagedObject;
#[cfg(feature = "hao-runtime")]
use facet::Facet;
#[cfg(feature = "hao-runtime")]
use xur_runtime::convert::{from_value, into_value};
#[cfg(feature = "hao-runtime")]
use xur_std::decimal::XurDecimal;

// ---------------------------------------------------------------------------
// (moved from stub/coreclr.rs — faithful, behaviour-preserving)
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub(crate) enum HookEntry {
    Capture(&'static AtomicUsize),
    Callback {
        closure: Value,
        handle: xur_vm::SharedHandle,
        arg_kinds: Vec<ArgKind>,
    },
    // Argument-rewriting hook. The callback's declared parameter types drive
    // marshalling: each argument is read from its ABI slot into a typed xur value,
    // passed to the callback, and the (possibly modified) values it returns are
    // written back before the original runs. `arg_kinds[i]` is how parameter i
    // maps to the ABI. Fully generic: any arg rewrite lives in the callback.
    RewriteArgs {
        closure: Value,
        handle: xur_vm::SharedHandle,
        arg_kinds: Vec<ArgKind>,
    },
}

/// How one hooked-method parameter maps to the x86-64 SysV ABI, picked from the
/// callback parameter's declared xur type. Integer-class args consume the next
/// integer register (`rdi, rsi, rdx, rcx, r8, r9`); float-class args the next SSE
/// register (`xmm0..`); a `Decimal` is a 16-byte value spanning two int regs.
#[derive(Clone, Copy)]
pub(crate) enum ArgKind {
    Int,     // int reg  <-> xur int / bool / pointer
    Float32, // SSE reg  <-> xur f32
    Float64, // SSE reg  <-> xur f64
    #[cfg(feature = "hao-runtime")]
    Managed, // int reg  <-> coreclr::ManagedObject (a managed pointer)
    #[cfg(feature = "hao-runtime")]
    Decimal, // 2 int regs <-> std::decimal (System.Decimal, by value)
}

/// Maps each declared parameter of `callback` to its ABI slot, from the xur type
/// the parameter was written as. Native types are matched by registry id (robust
/// vs the type's def-path string). Shared by `hook` and `hook_args`.
pub(crate) fn classify_params(handle: &xur_vm::SharedHandle, callback: &Value) -> Vec<ArgKind> {
    // Resolve by the Rust shape, not a display name: a name match fails open
    // (a rename or a same-named type in another module → wrong id or None → the
    // arg silently classifies as `Int`), whereas the shape is the type's identity.
    #[cfg(feature = "hao-runtime")]
    let managed_id = handle.registry().type_of_shape(ManagedObject::SHAPE);
    #[cfg(feature = "hao-runtime")]
    let decimal_id = handle.registry().type_of_shape(XurDecimal::SHAPE);
    handle
        .callee_param_types(callback)
        .map(|types| {
            types
                .iter()
                .map(|t| match t {
                    Some(xur_vm::RtType::Prim(p)) => match p {
                        xur_vm::PrimTy::Float(xur_vm::FloatKind::F32) => ArgKind::Float32,
                        xur_vm::PrimTy::Float(xur_vm::FloatKind::F64) => ArgKind::Float64,
                        // Everything else arrives in an integer register. Listed
                        // exhaustively (no `_`) so a new primitive forces a choice.
                        xur_vm::PrimTy::Bool
                        | xur_vm::PrimTy::Str
                        | xur_vm::PrimTy::Bytes
                        | xur_vm::PrimTy::Int(_)
                        | xur_vm::PrimTy::Map
                        | xur_vm::PrimTy::Record
                        | xur_vm::PrimTy::Type => ArgKind::Int,
                    },
                    #[cfg(feature = "hao-runtime")]
                    Some(xur_vm::RtType::Native { id, .. }) if Some(*id) == managed_id => {
                        ArgKind::Managed
                    }
                    #[cfg(feature = "hao-runtime")]
                    Some(xur_vm::RtType::Native { id, .. }) if Some(*id) == decimal_id => {
                        ArgKind::Decimal
                    }
                    _ => ArgKind::Int,
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Reads each hooked argument from its ABI register into a typed xur value.
#[cfg(target_arch = "x86_64")]
#[cfg_attr(not(feature = "hao-runtime"), allow(unused_variables))]
unsafe fn marshal_in(
    arg_kinds: &[ArgKind],
    int_regs: *mut u64,
    sse_regs: *mut [u8; 16],
    handle: &xur_vm::SharedHandle,
) -> Vec<Value> {
    let read_int = |i: usize| -> u64 {
        if i < 6 {
            unsafe { *int_regs.add(i) }
        } else {
            0
        }
    };
    let read_f64 = |i: usize| -> f64 {
        if i < 8 {
            unsafe { *(sse_regs.add(i) as *const f64) }
        } else {
            0.0
        }
    };
    let read_f32 = |i: usize| -> f32 {
        if i < 8 {
            unsafe { *(sse_regs.add(i) as *const f32) }
        } else {
            0.0
        }
    };
    let mut int_i = 0usize;
    let mut sse_i = 0usize;
    let mut out = Vec::with_capacity(arg_kinds.len());
    for &kind in arg_kinds {
        match kind {
            ArgKind::Int => {
                out.push(Value::int(read_int(int_i) as i64));
                int_i += 1;
            }
            ArgKind::Float32 => {
                out.push(Value::float(read_f32(sse_i) as f64));
                sse_i += 1;
            }
            ArgKind::Float64 => {
                out.push(Value::float(read_f64(sse_i)));
                sse_i += 1;
            }
            #[cfg(feature = "hao-runtime")]
            ArgKind::Managed => {
                let p = read_int(int_i) as usize;
                out.push(into_value(handle, ManagedObject(p)).unwrap_or(Value::int(p as i64)));
                int_i += 1;
            }
            #[cfg(feature = "hao-runtime")]
            ArgKind::Decimal => {
                let d = XurDecimal::from_dotnet_regs([read_int(int_i), read_int(int_i + 1)]);
                out.push(into_value(handle, d).unwrap_or(Value::Unit));
                int_i += 2;
            }
        }
    }
    out
}

/// Writes the callback's returned values back into the ABI argument registers.
/// Only arguments the callback actually CHANGED are written; an argument returned
/// unchanged (the same value it was given) is left untouched, so its register
/// keeps its exact original bits rather than being round-tripped through a xur
/// type (which can be lossy, e.g. a Decimal) and corrupting the original call.
#[cfg(target_arch = "x86_64")]
#[cfg_attr(not(feature = "hao-runtime"), allow(unused_variables))]
unsafe fn marshal_out(
    arg_kinds: &[ArgKind],
    inputs: &[Value],
    rets: &[Value],
    int_regs: *mut u64,
    sse_regs: *mut [u8; 16],
    handle: &xur_vm::SharedHandle,
) {
    let write_int = |i: usize, v: u64| {
        if i < 6 {
            unsafe { *int_regs.add(i) = v }
        }
    };
    let write_f64 = |i: usize, v: f64| {
        if i < 8 {
            unsafe { *(sse_regs.add(i) as *mut f64) = v }
        }
    };
    let write_f32 = |i: usize, v: f32| {
        if i < 8 {
            unsafe { *(sse_regs.add(i) as *mut f32) = v }
        }
    };
    let mut int_i = 0usize;
    let mut sse_i = 0usize;
    for (i, &kind) in arg_kinds.iter().enumerate() {
        let rv = rets.get(i);
        // Unchanged (callback returned the same value it received) -> leave the
        // register alone. Native values (ManagedObject/Decimal) compare by Arc
        // identity, so an untouched arg is recognised and preserved exactly.
        let changed = match (rv, inputs.get(i)) {
            (Some(r), Some(inp)) => r != inp,
            _ => false,
        };
        match kind {
            ArgKind::Int => {
                if changed && let Some(Value::Int(n)) = rv {
                    write_int(int_i, n.to_i128() as u64);
                }
                int_i += 1;
            }
            ArgKind::Float32 => {
                if changed && let Some(Value::Float(f)) = rv {
                    write_f32(sse_i, f.as_f32());
                }
                sse_i += 1;
            }
            ArgKind::Float64 => {
                if changed && let Some(Value::Float(f)) = rv {
                    write_f64(sse_i, f.as_f64());
                }
                sse_i += 1;
            }
            #[cfg(feature = "hao-runtime")]
            ArgKind::Managed => {
                if changed
                    && let Some(v) = rv
                    && let Ok(m) = from_value::<ManagedObject>(handle, v)
                {
                    write_int(int_i, m.0 as u64);
                }
                int_i += 1;
            }
            #[cfg(feature = "hao-runtime")]
            ArgKind::Decimal => {
                if changed
                    && let Some(v) = rv
                    && let Ok(d) = from_value::<XurDecimal>(handle, v)
                {
                    let r = d.to_dotnet_regs();
                    write_int(int_i, r[0]);
                    write_int(int_i + 1, r[1]);
                }
                int_i += 2;
            }
        }
    }
}

static HOOKS: OnceLock<Mutex<HashMap<usize, HookEntry>>> = OnceLock::new();

#[cfg(target_arch = "x86_64")]
static PROTECT_PATCHER: hooking::patch::ProtectPatcher = hooking::patch::ProtectPatcher::new();

#[cfg(target_arch = "x86_64")]
fn hook_writer() -> hooking::HookWriter<'static> {
    hooking::HookWriter::from_static().with_patcher(&PROTECT_PATCHER)
}

fn hooks() -> &'static Mutex<HashMap<usize, HookEntry>> {
    HOOKS.get_or_init(|| Mutex::new(HashMap::new()))
}

#[cfg(target_arch = "x86_64")]
extern "C" fn save_registers_dispatch(
    original: usize,
    int_regs: *mut u64,
    sse_regs: *mut [u8; 16],
) -> hooking::DispatchResult {
    // A panic must never unwind across this extern "C" boundary into the game's
    // JIT code (that is UB and corrupts control flow). Any panic in the argument
    // marshalling or the xur VM is caught here and turned into a safe passthrough,
    // and logged so we can see what failed instead of crashing the game.
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        hook_dispatch_inner(original, int_regs, sse_regs)
    }))
    .unwrap_or_else(|e| {
        let msg = e
            .downcast_ref::<&str>()
            .map(|s| (*s).to_string())
            .or_else(|| e.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "<non-string panic>".to_string());
        tracing::error!("coreclr hook dispatch panicked ({msg}); passing through");
        hooking::DispatchResult::passthrough()
    })
}

#[cfg(target_arch = "x86_64")]
fn hook_dispatch_inner(
    original: usize,
    int_regs: *mut u64,
    sse_regs: *mut [u8; 16],
) -> hooking::DispatchResult {
    let entry = {
        let map = hooks().lock().unwrap_or_else(|e| e.into_inner());
        map.get(&original).cloned()
    };
    let Some(entry) = entry else {
        return hooking::DispatchResult::passthrough();
    };
    match &entry {
        HookEntry::Capture(slot) => {
            let this_ptr = unsafe { *int_regs };
            slot.store(this_ptr as usize, Ordering::Relaxed);
            hooking::DispatchResult::passthrough()
        }
        HookEntry::Callback {
            closure,
            handle,
            arg_kinds,
        } => {
            let args = unsafe { marshal_in(arg_kinds, int_regs, sse_regs, handle) };
            match handle.call_closure(closure, &args) {
                Ok(val) => interpret_hook_result(val, handle.lang(), int_regs),
                Err(e) => {
                    tracing::error!("coreclr hook callback error: {}", e.message());
                    hooking::DispatchResult::passthrough()
                }
            }
        }
        HookEntry::RewriteArgs {
            closure,
            handle,
            arg_kinds,
        } => {
            let call_args = unsafe { marshal_in(arg_kinds, int_regs, sse_regs, handle) };
            match handle.call_closure(closure, &call_args) {
                Ok(ret) => {
                    // The callback returns the (possibly modified) values: a tuple
                    // for several params, or a single value for one.
                    let rets: Vec<Value> = match ret {
                        Value::Tuple(items) => items.to_vec(),
                        other => vec![other],
                    };
                    unsafe {
                        marshal_out(arg_kinds, &call_args, &rets, int_regs, sse_regs, handle)
                    };
                }
                Err(e) => tracing::error!("coreclr hook_args callback error: {}", e.message()),
            }
            hooking::DispatchResult::passthrough()
        }
    }
}

#[cfg(target_arch = "x86_64")]
fn interpret_hook_result(
    result: Value,
    lang: &xur_resolve::LangItems,
    _int_regs: *mut u64,
) -> hooking::DispatchResult {
    if let Value::Adt(ref adt) = result {
        if adt.ctor == lang.none {
            return hooking::DispatchResult::passthrough();
        }
        if adt.ctor == lang.some {
            let val = match adt.fields.first() {
                Some(Value::Int(v)) => v.to_i128() as u64,
                _ => 0,
            };
            return hooking::DispatchResult::override_int(val);
        }
    }
    hooking::DispatchResult::passthrough()
}

/// Installs a signature-agnostic save-registers hook on `target`, dispatched to
/// `entry` (keyed by the hooked function's original address). The returned
/// `Hook` must be applied with `apply_hook()` and kept alive.
#[cfg(target_arch = "x86_64")]
pub(crate) fn install(target: *mut u8, entry: HookEntry) -> Result<hooking::Hook<'static>, String> {
    let hook = unsafe { hook_writer().create_save_registers(target, save_registers_dispatch) }
        .map_err(|e| format!("{e}"))?;
    let orig = hook.original_function().as_ptr() as usize;
    hooks()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(orig, entry);
    Ok(hook)
}

/// Like [`install`], but resolves the target by exported symbol name instead of
/// by address (optionally within `module`).
#[cfg(target_arch = "x86_64")]
pub(crate) fn install_by_name(
    module: Option<&std::ffi::CStr>,
    symbol: &std::ffi::CStr,
    entry: HookEntry,
) -> Result<hooking::Hook<'static>, String> {
    let hook = unsafe {
        hook_writer().create_save_registers_by_name(module, symbol, save_registers_dispatch)
    }
    .map_err(|e| format!("{e}"))?;
    let orig = hook.original_function().as_ptr() as usize;
    hooks()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(orig, entry);
    Ok(hook)
}
