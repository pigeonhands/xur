//! Calls out of compiled code: functions, methods and function values.

use super::*;

/// Calls the Xur function `def` with `n` arguments, reusing the normal VM
/// dispatch (so decorators, the depth guard, and JIT re-entry all apply).
/// Each argument cell holds the value extended to 8 bytes (an int sign/
/// zero-extended to i64, an f64 as its IEEE bits); `kinds[i]` is arg `i`'s
/// native kind tag (see `NativeTy::tag`), so the right `Value` is rebuilt.
/// `result_kind` is the kind the caller expects back. Returns 1 and writes
/// the result's bits to `*result` on success; returns 0 and writes the error
/// to `*out` (the caller then returns immediately).
#[allow(clippy::too_many_arguments)]
pub(super) extern "C" fn call(
    interp: *mut u8,
    def: u32,
    args: *const i64,
    n: u32,
    kinds: *const u32,
    result: *mut i64,
    result_kind: u32,
    out: *mut u8,
) -> u8 {
    guarded(out, 0, || {
        // SAFETY: `interp` is the live `*mut Interp` the VM passed for this
        // compiled call; it is not otherwise borrowed during the call.
        let interp = unsafe { &mut *(interp as *mut Interp) };
        // SAFETY: as the caller guarantees (see the JIT's `Call` lowering).
        match unsafe { do_call(interp, def, args, kinds, n) } {
            Ok(value) => write_native_result(result, result_kind, value, out),
            // SAFETY: `out` is the caller's result slot; it returns at once.
            Err(e) => {
                unsafe { (out as *mut RunResult<Value>).write(Err(e)) };
                0
            }
        }
    })
}

/// Calls the function `def` with the `n` marshalled argument cells, as the
/// interpreter's `CallStatic` does with its arguments as values (see
/// [`Interp::call_static_values`]).
///
/// # Safety
/// `args`/`kinds` point at `n` valid cells, any heap cell at a live
/// `*const Value` (as the JIT's lowering guarantees).
pub(super) unsafe fn do_call(
    interp: &mut Interp,
    def: u32,
    args: *const i64,
    kinds: *const u32,
    n: u32,
) -> RunResult<Value> {
    let call = |args: &[Value]| {
        interp.call_static_values(DefId::from_u32(def), args, Vec::new(), Span::default())
    };
    // SAFETY: by the caller's promise.
    unsafe { with_args(args, kinds, n, call) }
}

/// The trampoline for a call to `def` with an owned heap result, stored into
/// spill slot `*slot` (bit `bit` of `*mask` set).
#[allow(clippy::too_many_arguments)]
pub(super) extern "C" fn call_heap(
    interp: *mut u8,
    def: u32,
    args: *const i64,
    n: u32,
    kinds: *const u32,
    slot: *mut u8,
    mask: *mut u64,
    bit: u32,
    out: *mut u8,
) -> u8 {
    guarded(out, 0, || {
        // SAFETY: as in `call`.
        let interp = unsafe { &mut *(interp as *mut Interp) };
        match unsafe { do_call(interp, def, args, kinds, n) } {
            Ok(value) => {
                // SAFETY: the JIT passes an owned slot + its mask (see `emit_call`).
                unsafe { jit_store_slot(slot, mask, bit, value) };
                1
            }
            Err(e) => {
                // SAFETY: `out` is the caller's result slot; it returns at once.
                unsafe { (out as *mut RunResult<Value>).write(Err(e)) };
                0
            }
        }
    })
}

/// Finishes a direct call to a compiled function returning a heap value. The
/// callee wrote its `RunResult<Value>` (its value, or its error) into
/// `*result`; this moves it out: a value into spill slot `*slot` (bit `bit` of
/// `*mask` set), an error into the caller's result slot `*out`.
pub(super) extern "C" fn take_call_result(
    result: *mut u8,
    slot: *mut u8,
    mask: *mut u64,
    bit: u32,
    out: *mut u8,
) -> u8 {
    guarded(out, 0, || {
        // SAFETY: every exit of a compiled function writes its result slot once
        // (a heap return, a raise, or the depth guard), so `*result` holds an
        // initialised `RunResult<Value>`, read (moved out) exactly once here.
        match unsafe { std::ptr::read(result as *const RunResult<Value>) } {
            Ok(value) => {
                // SAFETY: the JIT passes an owned slot + its mask (see `emit_call`).
                unsafe { jit_store_slot(slot, mask, bit, value) };
                1
            }
            Err(e) => {
                // SAFETY: `out` is the caller's result slot; it returns at once.
                unsafe { (out as *mut RunResult<Value>).write(Err(e)) };
                0
            }
        }
    })
}

/// Dispatches `recv.<name>(args)` through the VM's method dispatch (the
/// method name is its interned `Symbol` id, re-resolved O(1)). Arg cell 0 is
/// the receiver; the rest are the method arguments.
///
/// # Safety
/// `args`/`kinds` point at `n` valid cells, any heap cell at a live
/// `*const Value` (as the JIT's lowering guarantees).
pub(super) unsafe fn do_method_call(
    interp: &mut Interp,
    sym: u32,
    args: *const i64,
    kinds: *const u32,
    n: u32,
) -> RunResult<Value> {
    let method = xur_span::Symbol::from_u32(sym);
    let call = |values: &[Value]| {
        if values.is_empty() {
            // Every method call has a receiver, so this is unreachable.
            return Err(RuntimeError::new("jit method call with no receiver"));
        }
        // A turbofish method isn't JIT-compiled (see `is_supported`), so no type
        // args reach this trampoline.
        interp.call_method_with_receiver(values, method, Vec::new(), Span::default())
    };
    // SAFETY: by the caller's promise.
    unsafe { with_args(args, kinds, n, call) }
}

/// The method trampoline for a method the JIT doesn't inline, with a native
/// result. Result and raise are handled exactly as [`call`].
#[allow(clippy::too_many_arguments)]
pub(super) extern "C" fn method_call(
    interp: *mut u8,
    sym: u32,
    args: *const i64,
    kinds: *const u32,
    n: u32,
    result: *mut i64,
    result_kind: u32,
    out: *mut u8,
) -> u8 {
    guarded(out, 0, || {
        // SAFETY: as in `call`.
        let interp = unsafe { &mut *(interp as *mut Interp) };
        match unsafe { do_method_call(interp, sym, args, kinds, n) } {
            Ok(value) => write_native_result(result, result_kind, value, out),
            Err(e) => {
                // SAFETY: `out` is the caller's result slot; it returns at once.
                unsafe { (out as *mut RunResult<Value>).write(Err(e)) };
                0
            }
        }
    })
}

/// Like [`method_call`] but the result is an *owned* heap `Value`: on success
/// it is moved into spill slot `*slot` (bit `bit` of `*mask` set), not a
/// native cell. A raise propagates as usual and leaves the slot's bit clear,
/// so the exit-path drop never touches it.
#[allow(clippy::too_many_arguments)]
pub(super) extern "C" fn method_call_heap(
    interp: *mut u8,
    sym: u32,
    args: *const i64,
    kinds: *const u32,
    n: u32,
    slot: *mut u8,
    mask: *mut u64,
    bit: u32,
    out: *mut u8,
) -> u8 {
    guarded(out, 0, || {
        // SAFETY: as in `call`.
        let interp = unsafe { &mut *(interp as *mut Interp) };
        match unsafe { do_method_call(interp, sym, args, kinds, n) } {
            Ok(value) => {
                // SAFETY: the JIT passes an owned slot + its mask (see `emit_method_heap`).
                unsafe { jit_store_slot(slot, mask, bit, value) };
                1
            }
            Err(e) => {
                // SAFETY: as in `call`.
                unsafe { (out as *mut RunResult<Value>).write(Err(e)) };
                0
            }
        }
    })
}

/// Splits the marshalled cells into the callee (first) and its arguments,
/// then dispatches via `Interp::call_value` (closure/fn/ctor/native). The
/// JIT only compiles non-generic functions, so the call's type arguments are
/// empty.
pub(super) unsafe fn do_dynamic_call(
    interp: &mut Interp,
    args: *const i64,
    kinds: *const u32,
    n: u32,
) -> RunResult<Value> {
    let call = |values: &[Value]| {
        let Some((callee, call_args)) = values.split_first() else {
            // Every dynamic call marshals its callee first, so this is unreachable.
            return Err(RuntimeError::new("jit dynamic call with no callee"));
        };
        interp.call_value(callee, call_args, Vec::new(), Span::default())
    };
    // SAFETY: by the caller's promise.
    unsafe { with_args(args, kinds, n, call) }
}

/// The trampoline for a dynamic call `callee(args)` with a native result.
/// Result and raise are handled exactly as [`method_call`].
pub(super) extern "C" fn call_dynamic(
    interp: *mut u8,
    args: *const i64,
    kinds: *const u32,
    n: u32,
    result: *mut i64,
    result_kind: u32,
    out: *mut u8,
) -> u8 {
    guarded(out, 0, || {
        // SAFETY: as in `method_call`.
        let interp = unsafe { &mut *(interp as *mut Interp) };
        match unsafe { do_dynamic_call(interp, args, kinds, n) } {
            Ok(value) => write_native_result(result, result_kind, value, out),
            Err(e) => {
                // SAFETY: `out` is the caller's result slot; it returns at once.
                unsafe { (out as *mut RunResult<Value>).write(Err(e)) };
                0
            }
        }
    })
}

/// Like [`call_dynamic`] but the result is an owned heap value, moved into
/// spill slot `*slot` (bit `bit` of `*mask` set), as [`method_call_heap`].
#[allow(clippy::too_many_arguments)]
pub(super) extern "C" fn call_dynamic_heap(
    interp: *mut u8,
    args: *const i64,
    kinds: *const u32,
    n: u32,
    slot: *mut u8,
    mask: *mut u64,
    bit: u32,
    out: *mut u8,
) -> u8 {
    guarded(out, 0, || {
        // SAFETY: as in `method_call_heap`.
        let interp = unsafe { &mut *(interp as *mut Interp) };
        match unsafe { do_dynamic_call(interp, args, kinds, n) } {
            Ok(value) => {
                // SAFETY: the JIT passes an owned slot + its mask (see `emit_call_heap`).
                unsafe { jit_store_slot(slot, mask, bit, value) };
                1
            }
            Err(e) => {
                // SAFETY: as in `method_call_heap`.
                unsafe { (out as *mut RunResult<Value>).write(Err(e)) };
                0
            }
        }
    })
}
