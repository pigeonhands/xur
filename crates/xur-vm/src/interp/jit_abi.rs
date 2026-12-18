//! Runtime helpers the JIT-compiled code calls back into. Their addresses are
//! registered with Cranelift by the `HELPER_*` names in `xur_jit`.

use super::{Frame, Interp};
use crate::records::RecordArgs;
use std::sync::{Arc, Mutex};
use xur_bytecode::DefRef;
use xur_jit::{ScalarConst, UNTYPED_INT_TAG};
use xur_resolve::{DefId, NativeTypeId};
use xur_runtime::{Closure, Record, RunResult, RuntimeError, Value};
use xur_span::{Span, Symbol};

/// Reads register `reg`'s integer as its raw `i64` bit pattern — the value
/// for `i64` and narrower, the low 64 bits for `u64`/`usize`. The compiled
/// code narrows it to the parameter's width. A non-int (which shouldn't
/// occur) reads as 0.
extern "C" fn reg_i64(frame: *mut u8, reg: u32) -> i64 {
    // SAFETY: the VM passes a live `*mut Frame` for the duration of the
    // compiled call; this only reads it.
    let frame = unsafe { &*(frame as *const Frame) };
    match &frame.regs[reg as usize] {
        Value::Int(int) => int.to_i128() as i64,
        Value::Bool(b) => *b as i64,
        _ => 0,
    }
}

/// Reads register `reg` of the frame as an f64. The JIT only emits this for
/// registers its analysis proved hold an f64; a non-float reads as 0.0.
extern "C" fn reg_f64(frame: *mut u8, reg: u32) -> f64 {
    // SAFETY: as in `reg_i64`.
    let frame = unsafe { &*(frame as *const Frame) };
    match &frame.regs[reg as usize] {
        Value::Float(f) => f.as_f64(),
        _ => 0.0,
    }
}

/// Writes `Ok(Value::Int(..))` of the given width and signedness into the
/// uninitialized result slot. `bits` is the inner result sign/zero-extended
/// to i64; `byte_width` ∈ {1,2,4,8} and `signed` pick the `IntValue` variant
/// (via `IntValue::wrap` — so width-8 `usize`/`isize` box as `U64`/`I64`,
/// matching the interpreter's own arithmetic).
extern "C" fn return_int(out: *mut u8, bits: i64, byte_width: u32, signed: u8) {
    let value = if signed != 0 {
        bits as i128
    } else {
        (bits as u64) as i128
    };
    let iv = xur_runtime::IntValue::wrap(value, signed != 0, byte_width as u8);
    // SAFETY: `out` is the uninitialized `RunResult<Value>` slot the VM set
    // up in `run_compiled`; the compiled code initializes it exactly once.
    unsafe { (out as *mut RunResult<Value>).write(Ok(Value::Int(iv))) };
}

/// Writes an untyped integer literal's value into the uninitialized result
/// slot (see `IntValue::Untyped`).
extern "C" fn return_untyped_int(out: *mut u8, bits: i64) {
    // SAFETY: as in `return_int`.
    unsafe { (out as *mut RunResult<Value>).write(Ok(Value::untyped_int(bits))) };
}

/// Writes `Ok(Value::float(v))` into the uninitialized result slot.
extern "C" fn return_float(out: *mut u8, v: f64) {
    // SAFETY: as in `return_int`.
    unsafe { (out as *mut RunResult<Value>).write(Ok(Value::float(v))) };
}

/// Writes `Ok(Value::Float(FloatValue::F32(v)))` into the result slot.
extern "C" fn return_f32(out: *mut u8, v: f32) {
    // SAFETY: as in `return_int`.
    unsafe {
        (out as *mut RunResult<Value>).write(Ok(Value::Float(xur_runtime::FloatValue::F32(v))));
    };
}

/// Writes `Ok(Value::Bool(v != 0))` into the result slot (the JIT holds a
/// bool as a 0/1 i64, but it must box as `Value::Bool`).
extern "C" fn return_bool(out: *mut u8, v: i64) {
    // SAFETY: as in `return_int`.
    unsafe { (out as *mut RunResult<Value>).write(Ok(Value::Bool(v != 0))) };
}

/// Writes `Ok(Value::Unit)` into the result slot, for a function returning `()`.
extern "C" fn return_unit(out: *mut u8) {
    // SAFETY: as in `return_int`.
    unsafe { (out as *mut RunResult<Value>).write(Ok(Value::Unit)) };
}

/// Writes a heap result — `Ok((*value_ptr).clone())` — into the result slot,
/// for a function that returns a heap `Value` (`-> str`). `value_ptr` is the
/// returned register's live `Value`: an owned spill slot or a borrowed frame
/// param, so a clone is correct for both (the owned slot, if any, is still
/// dropped by [`drop_values`] on the same exit path — this only took a copy).
///
/// # Safety
/// `value_ptr` points at a live, initialised `Value`; `out` is the
/// uninitialised result slot, written exactly once (the compiled code returns
/// immediately after).
extern "C" fn return_value(out: *mut u8, value_ptr: *const u8) {
    let value = unsafe { (*(value_ptr as *const Value)).clone() };
    unsafe { (out as *mut RunResult<Value>).write(Ok(value)) };
}

/// Reconstructs the `&str` the compiled code passed as `(ptr, len)`.
///
/// # Safety
/// `ptr`/`len` must describe a live, valid-UTF-8 byte range. The JIT only
/// emits `&'static str` literals from its own rodata, so this holds.
unsafe fn message<'a>(ptr: *const u8, len: usize) -> &'a str {
    // SAFETY: guaranteed by the caller (the JIT passes a `&'static str`).
    unsafe { std::str::from_utf8_unchecked(std::slice::from_raw_parts(ptr, len)) }
}

/// Writes `Err(RuntimeError::new(msg))` into the result slot. `msg` is a
/// `(ptr, len)` pair into the JIT's rodata (see [`message`]).
extern "C" fn raise(out: *mut u8, ptr: *const u8, len: usize) {
    // SAFETY: `out` is the uninitialized result slot; the compiled code
    // returns immediately after this, so it is initialized exactly once.
    let msg = unsafe { message(ptr, len) };
    unsafe { (out as *mut RunResult<Value>).write(Err(RuntimeError::new(msg))) };
}

/// Like [`raise`] but appends `": {n}"`, reproducing messages that quote a
/// runtime value (e.g. `"invalid shift amount: {n}"`).
extern "C" fn raise_int(out: *mut u8, ptr: *const u8, len: usize, n: i64) {
    // SAFETY: as in `raise`.
    let msg = unsafe { message(ptr, len) };
    unsafe {
        (out as *mut RunResult<Value>).write(Err(RuntimeError::new(format!("{msg}: {n}"))));
    };
}

/// Raises the exact out-of-range `as` error the interpreter produces,
/// `` expected `{target}`, found {n} ``. `target_tag` is the target kind's
/// `IntKind` discriminant (`IntKind::from_repr`, kept distinct for
/// `isize`/`usize` so the message names the exact target); `n` is the source
/// value's bits, printed signed iff `src_signed != 0` — reproducing the
/// source `IntValue`'s own decimal.
extern "C" fn raise_cast(out: *mut u8, target_tag: u32, n: i64, src_signed: u8) {
    let target = xur_bytecode::IntKind::from_repr(target_tag).expect("a valid cast target tag");
    let found: i128 = if src_signed != 0 {
        n as i128
    } else {
        (n as u64) as i128
    };
    let msg = format!("expected `{}`, found {found}", target.name());
    // SAFETY: `out` is the uninitialised result slot; the compiled code
    // returns immediately after, so it is written exactly once.
    unsafe { (out as *mut RunResult<Value>).write(Err(RuntimeError::new(msg))) };
}

/// The `(signed, byte_width)` an integer argument/result kind tag names, or
/// `None` for the float tag. Must match `NativeTy::tag` in xur-jit.
fn jit_int_kind(tag: u32) -> Option<(bool, u8)> {
    match tag {
        0 => Some((true, 1)),
        1 => Some((true, 2)),
        2 => Some((true, 4)),
        3 => Some((true, 8)),
        4 => Some((false, 1)),
        5 => Some((false, 2)),
        6 => Some((false, 4)),
        7 => Some((false, 8)),
        _ => None, // 8/9 = f32/f64, 10 = bool, 11 = heap, 12 = unit, 13 = untyped int
    }
}

/// Rebuilds a `Value` from a trampoline arg cell + its kind tag (see
/// `NativeTy::tag`). A heap cell (tag 11) holds a `*const Value` borrowed
/// from the live frame, which we clone.
///
/// # Safety
/// A heap cell's `raw` must be a live `*const Value` (the JIT emits tag 11
/// only for a register typed `Heap`, borrowed from the frame).
unsafe fn rebuild_value(raw: i64, tag: u32) -> Value {
    match jit_int_kind(tag) {
        Some((signed, byte_width)) => {
            let value = if signed {
                raw as i128
            } else {
                (raw as u64) as i128
            };
            Value::Int(xur_runtime::IntValue::wrap(value, signed, byte_width))
        }
        None if tag == 8 => Value::Float(xur_runtime::FloatValue::F32(
            f64::from_bits(raw as u64) as f32
        )),
        None if tag == 10 => Value::Bool(raw != 0),
        None if tag == 12 => Value::Unit,
        None if tag == UNTYPED_INT_TAG => Value::untyped_int(raw),
        // SAFETY: the caller guarantees a live borrowed `*const Value`.
        None if tag == 11 => unsafe { (*(raw as usize as *const Value)).clone() },
        None => Value::float(f64::from_bits(raw as u64)), // tag 9
    }
}

/// Rebuilds the `n` argument `Value`s of a trampoline call.
///
/// # Safety
/// `args`/`kinds` must point at `n` valid cells, heap cells at live
/// `*const Value`s (the JIT's lowering guarantees this).
unsafe fn rebuild_args(args: *const i64, kinds: *const u32, n: u32) -> Vec<Value> {
    (0..n as usize)
        .map(|i| unsafe { rebuild_value(*args.add(i), *kinds.add(i)) })
        .collect()
}

/// Writes a trampoline call's successful result to `*result` per
/// `result_kind`, or a type-mismatch error to `*out`; returns the `ok` flag.
fn write_native_result(result: *mut i64, result_kind: u32, value: Value, out: *mut u8) -> u8 {
    let is_float = matches!(result_kind, 8 | 9);
    let is_bool = result_kind == 10;
    let is_unit = result_kind == 12;
    match value {
        Value::Unit if is_unit => {
            unsafe { *result = 0 };
            1
        }
        Value::Int(iv) if !is_float && !is_bool && !is_unit => {
            // SAFETY: `result` is the caller's result slot; it narrows the
            // i64 bits to the result width.
            unsafe { *result = iv.to_i128() as i64 };
            1
        }
        Value::Float(fv) if is_float => {
            unsafe { *result = fv.as_f64().to_bits() as i64 };
            1
        }
        Value::Bool(b) if is_bool => {
            unsafe { *result = b as i64 };
            1
        }
        _ => {
            let expected = if is_unit {
                "a unit"
            } else if is_float {
                "a float"
            } else if is_bool {
                "a bool"
            } else {
                "an integer"
            };
            // SAFETY: `out` is the caller's result slot; it returns at once.
            unsafe {
                (out as *mut RunResult<Value>).write(Err(RuntimeError::new(format!(
                    "jit call expected {expected} result"
                ))));
            };
            0
        }
    }
}

/// A borrowed `*const Value` for frame register `reg`, for a heap receiver/
/// arg the compiled code forwards opaquely. Valid while the frame lives (the
/// whole compiled call); the compiled code only hands it to helpers.
extern "C" fn reg_value_ptr(frame: *mut u8, reg: u32) -> *const Value {
    // SAFETY: as in `reg_i64`.
    let frame = unsafe { &*(frame as *const Frame) };
    &frame.regs[reg as usize]
}

/// Calls the Xur function `def` with `n` arguments, reusing the normal VM
/// dispatch (so decorators, the depth guard, and JIT re-entry all apply).
/// Each argument cell holds the value extended to 8 bytes (an int sign/
/// zero-extended to i64, an f64 as its IEEE bits); `kinds[i]` is arg `i`'s
/// native kind tag (see `NativeTy::tag`), so the right `Value` is rebuilt.
/// `result_kind` is the kind the caller expects back. Returns 1 and writes
/// the result's bits to `*result` on success; returns 0 and writes the error
/// to `*out` (the caller then returns immediately).
#[allow(clippy::too_many_arguments)]
extern "C" fn call(
    interp: *mut u8,
    def: u32,
    args: *const i64,
    n: u32,
    kinds: *const u32,
    result: *mut i64,
    result_kind: u32,
    out: *mut u8,
) -> u8 {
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
}

/// Calls the function `def` with the `n` marshalled argument cells.
/// `maybe_decorated` + `call_value` reproduce a bytecode `Def` + `Call` exactly
/// (including decorators), so this matches the interpreter.
///
/// # Safety
/// `args`/`kinds` point at `n` valid cells, any heap cell at a live
/// `*const Value` (as the JIT's lowering guarantees).
unsafe fn do_call(
    interp: &mut Interp,
    def: u32,
    args: *const i64,
    kinds: *const u32,
    n: u32,
) -> RunResult<Value> {
    let args = unsafe { rebuild_args(args, kinds, n) };
    let callee = interp.maybe_decorated(DefId::from_u32(def))?;
    interp.call_value(&callee, &args, Vec::new(), Span::default())
}

/// The trampoline for a call to `def` with an owned heap result, stored into
/// spill slot `*slot` (bit `bit` of `*mask` set).
#[allow(clippy::too_many_arguments)]
extern "C" fn call_heap(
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
}

/// Finishes a direct call to a compiled function returning a heap value. The
/// callee wrote its `RunResult<Value>` (its value, or its error) into
/// `*result`; this moves it out: a value into spill slot `*slot` (bit `bit` of
/// `*mask` set), an error into the caller's result slot `*out`.
extern "C" fn take_call_result(
    result: *mut u8,
    slot: *mut u8,
    mask: *mut u64,
    bit: u32,
    out: *mut u8,
) -> u8 {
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
}

/// Dispatches `recv.<name>(args)` through the VM's method dispatch (the
/// method name is its interned `Symbol` id, re-resolved O(1)). Arg cell 0 is
/// the receiver; the rest are the method arguments.
///
/// # Safety
/// `args`/`kinds` point at `n` valid cells, any heap cell at a live
/// `*const Value` (as the JIT's lowering guarantees).
unsafe fn do_method_call(
    interp: &mut Interp,
    sym: u32,
    args: *const i64,
    kinds: *const u32,
    n: u32,
) -> RunResult<Value> {
    let method = xur_span::Symbol::from_u32(sym);
    let values = unsafe { rebuild_args(args, kinds, n) };
    if values.is_empty() {
        // Every method call has a receiver, so this is unreachable.
        return Err(RuntimeError::new("jit method call with no receiver"));
    }
    // A turbofish method isn't JIT-compiled (see `is_supported`), so no type
    // args reach this trampoline.
    interp.call_method_with_receiver(values, method, Vec::new(), Span::default())
}

/// Stores `value` into owned-heap spill slot `*slot`, dropping any live
/// prior value there, and sets bit `bit` of `*mask`. All the kernel's
/// `Value` construction/drop happens here and in [`drop_values`], never in
/// the compiled code.
///
/// # Safety
/// `slot` points at a `Value`-sized, `Value`-aligned cell and `mask` at the
/// function's live `u64`; if bit `bit` of `*mask` is set, `*slot` holds an
/// initialised `Value`.
unsafe fn jit_store_slot(slot: *mut u8, mask: *mut u64, bit: u32, value: Value) {
    let slot = slot as *mut Value;
    let bitmask = 1u64 << bit;
    let m = unsafe { *mask };
    if m & bitmask != 0 {
        unsafe { std::ptr::drop_in_place(slot) };
    }
    unsafe { std::ptr::write(slot, value) };
    unsafe { *mask = m | bitmask };
}

/// The method trampoline for a method the JIT doesn't inline, with a native
/// result. Result and raise are handled exactly as [`call`].
#[allow(clippy::too_many_arguments)]
extern "C" fn method_call(
    interp: *mut u8,
    sym: u32,
    args: *const i64,
    kinds: *const u32,
    n: u32,
    result: *mut i64,
    result_kind: u32,
    out: *mut u8,
) -> u8 {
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
}

/// Like [`method_call`] but the result is an *owned* heap `Value`: on success
/// it is moved into spill slot `*slot` (bit `bit` of `*mask` set), not a
/// native cell. A raise propagates as usual and leaves the slot's bit clear,
/// so the exit-path drop never touches it.
#[allow(clippy::too_many_arguments)]
extern "C" fn method_call_heap(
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
}

/// Splits the marshalled cells into the callee (first) and its arguments,
/// then dispatches via `Interp::call_value` (closure/fn/ctor/native). The
/// JIT only compiles non-generic functions, so the call's type arguments are
/// empty.
unsafe fn do_dynamic_call(
    interp: &mut Interp,
    args: *const i64,
    kinds: *const u32,
    n: u32,
) -> RunResult<Value> {
    let values = unsafe { rebuild_args(args, kinds, n) };
    let Some((callee, call_args)) = values.split_first() else {
        // Every dynamic call marshals its callee first, so this is unreachable.
        return Err(RuntimeError::new("jit dynamic call with no callee"));
    };
    interp.call_value(&callee.clone(), call_args, Vec::new(), Span::default())
}

/// The trampoline for a dynamic call `callee(args)` with a native result.
/// Result and raise are handled exactly as [`method_call`].
extern "C" fn call_dynamic(
    interp: *mut u8,
    args: *const i64,
    kinds: *const u32,
    n: u32,
    result: *mut i64,
    result_kind: u32,
    out: *mut u8,
) -> u8 {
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
}

/// Like [`call_dynamic`] but the result is an owned heap value, moved into
/// spill slot `*slot` (bit `bit` of `*mask` set), as [`method_call_heap`].
#[allow(clippy::too_many_arguments)]
extern "C" fn call_dynamic_heap(
    interp: *mut u8,
    args: *const i64,
    kinds: *const u32,
    n: u32,
    slot: *mut u8,
    mask: *mut u64,
    bit: u32,
    out: *mut u8,
) -> u8 {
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
}

/// Starts iterating `*iterable` (a non-range `for` loop): builds a
/// `Value::iterator` into spill slot `*slot`. Fallible — `iterate` raises on
/// a non-iterable, exactly as the interpreter's `IterStart`.
extern "C" fn iter_start(
    iterable: *const u8,
    slot: *mut u8,
    mask: *mut u64,
    bit: u32,
    out: *mut u8,
) -> u8 {
    // SAFETY: `iterable` is a live borrowed `*const Value`.
    let iterable = unsafe { &*(iterable as *const Value) };
    match super::exec::iterate(iterable) {
        Ok(iter) => {
            // SAFETY: the JIT passes an owned slot + its mask.
            unsafe { jit_store_slot(slot, mask, bit, Value::iterator(iter)) };
            1
        }
        Err(e) => {
            // SAFETY: `out` is the caller's result slot; it returns at once.
            unsafe { (out as *mut RunResult<Value>).write(Err(e)) };
            0
        }
    }
}

/// Advances an iterator for a native-typed item. Returns 1 and writes the
/// item's bits to `*result` if there is a next value, 0 when exhausted. The
/// item's type matches `result_kind` by construction (the loop variable was
/// inferred from its uses), so the conversion cannot fail.
extern "C" fn iter_next(iter: *const u8, result: *mut i64, _result_kind: u32) -> u8 {
    // SAFETY: `iter` points at the iterator's owned slot (a `Value::Iterator`).
    let Value::Iterator(it) = (unsafe { &*(iter as *const Value) }) else {
        return 0; // unreachable: `Next` only drives iterators
    };
    match it.next() {
        Some(value) => {
            let bits = match value {
                Value::Int(iv) => iv.to_i128() as i64,
                Value::Float(fv) => fv.as_f64().to_bits() as i64,
                Value::Bool(b) => b as i64,
                // Unreachable: a heap item uses `iter_next_heap`.
                _ => 0,
            };
            // SAFETY: `result` is the caller's native item cell.
            unsafe { *result = bits };
            1
        }
        None => 0,
    }
}

/// Like [`iter_next`] but the item is an owned heap value: on a next value it
/// is stored into spill slot `*slot` (returning 1), else returns 0 leaving
/// the slot untouched.
extern "C" fn iter_next_heap(iter: *const u8, slot: *mut u8, mask: *mut u64, bit: u32) -> u8 {
    // SAFETY: `iter` points at the iterator's owned slot (a `Value::Iterator`).
    let Value::Iterator(it) = (unsafe { &*(iter as *const Value) }) else {
        return 0; // unreachable: `Next` only drives iterators
    };
    match it.next() {
        Some(value) => {
            // SAFETY: the JIT passes an owned slot + its mask.
            unsafe { jit_store_slot(slot, mask, bit, value) };
            1
        }
        None => 0,
    }
}

/// A binary operator on heap operands (string/list `+`, a heap comparison,
/// …), dispatched to `Interp::binary` — which also produces the exact error
/// for an unsupported combo. `op` is the operator's `BinOpKind` discriminant
/// (`BinOpKind::from_repr`); `lhs`/`rhs` are borrowed `*const Value`. Result
/// and raise are handled as in [`call`].
#[allow(clippy::too_many_arguments)]
extern "C" fn binary(
    interp: *mut u8,
    op: u32,
    lhs: *const u8,
    rhs: *const u8,
    result: *mut i64,
    result_kind: u32,
    out: *mut u8,
) -> u8 {
    // SAFETY: `interp` is the live `*mut Interp`; `binary` only needs `&self`.
    let interp = unsafe { &*(interp as *const Interp) };
    let op = xur_bytecode::BinOpKind::from_repr(op).expect("a valid binop tag from the JIT");
    // SAFETY: `lhs`/`rhs` are live borrowed `*const Value` (the JIT passes a
    // heap register's slot address or frame pointer).
    let (l, r) = unsafe { (&*(lhs as *const Value), &*(rhs as *const Value)) };
    match interp.binary(op, l, r) {
        Ok(value) => write_native_result(result, result_kind, value, out),
        Err(e) => {
            // SAFETY: `out` is the caller's result slot; it returns at once.
            unsafe { (out as *mut RunResult<Value>).write(Err(e)) };
            0
        }
    }
}

/// Like [`binary`] but for an *owned heap* result (string/list `+`
/// concatenation): the result is stored into spill slot `*slot` (bit `bit` of
/// `*mask` set), as in [`method_call_heap`]. A raise leaves the bit clear.
#[allow(clippy::too_many_arguments)]
extern "C" fn binary_heap(
    interp: *mut u8,
    op: u32,
    lhs: *const u8,
    rhs: *const u8,
    slot: *mut u8,
    mask: *mut u64,
    bit: u32,
    out: *mut u8,
) -> u8 {
    // SAFETY: as in `binary`.
    let interp = unsafe { &*(interp as *const Interp) };
    let op = xur_bytecode::BinOpKind::from_repr(op).expect("a valid binop tag from the JIT");
    let (l, r) = unsafe { (&*(lhs as *const Value), &*(rhs as *const Value)) };
    match interp.binary(op, l, r) {
        Ok(value) => {
            // SAFETY: the JIT passes an owned slot + its mask.
            unsafe { jit_store_slot(slot, mask, bit, value) };
            1
        }
        Err(e) => {
            // SAFETY: as in `binary`.
            unsafe { (out as *mut RunResult<Value>).write(Err(e)) };
            0
        }
    }
}

/// A field/tuple-element read `base.field`, dispatched to `Interp::field` —
/// which produces the exact error for an unknown field. `sym` is the field
/// name's interned `Symbol` id; `base` is a borrowed `*const Value`. Result
/// and raise are handled as in [`binary`].
extern "C" fn field(
    interp: *mut u8,
    sym: u32,
    base: *const u8,
    result: *mut i64,
    result_kind: u32,
    out: *mut u8,
) -> u8 {
    // SAFETY: `interp` is the live `*mut Interp`; `Interp::field` takes
    // `&mut self`, and `base` is a live borrowed `*const Value` into the
    // frame or spill area — disjoint from the interpreter's own state.
    let interp = unsafe { &mut *(interp as *mut Interp) };
    let base = unsafe { &*(base as *const Value) };
    match interp.field(base, xur_span::Symbol::from_u32(sym)) {
        Ok(value) => write_native_result(result, result_kind, value, out),
        Err(e) => {
            // SAFETY: `out` is the caller's result slot; it returns at once.
            unsafe { (out as *mut RunResult<Value>).write(Err(e)) };
            0
        }
    }
}

/// Like [`field`] but for an *owned heap* result (a string/struct field):
/// the owned clone is stored into spill slot `*slot` (bit `bit` of `*mask`
/// set), as in [`method_call_heap`]. A raise leaves the bit clear.
#[allow(clippy::too_many_arguments)]
extern "C" fn field_heap(
    interp: *mut u8,
    sym: u32,
    base: *const u8,
    slot: *mut u8,
    mask: *mut u64,
    bit: u32,
    out: *mut u8,
) -> u8 {
    // SAFETY: as in `field`.
    let interp = unsafe { &mut *(interp as *mut Interp) };
    let base = unsafe { &*(base as *const Value) };
    match interp.field(base, xur_span::Symbol::from_u32(sym)) {
        Ok(value) => {
            // SAFETY: the JIT passes an owned slot + its mask.
            unsafe { jit_store_slot(slot, mask, bit, value) };
            1
        }
        Err(e) => {
            // SAFETY: as in `field`.
            unsafe { (out as *mut RunResult<Value>).write(Err(e)) };
            0
        }
    }
}

/// The value of the `Def` that `(kind, id)` encodes (see `DefRef::to_abi`),
/// via the interpreter's own `Interp::def_value`. An encoding the JIT never
/// produces raises rather than guessing.
fn def_value_from_abi(interp: &mut Interp, kind: u32, id: u32) -> RunResult<Value> {
    let def = DefRef::from_abi(kind, id)
        .ok_or_else(|| RuntimeError::new(format!("jit: bad Def kind {kind}")))?;
    interp.def_value(def)
}

/// A `Def` (an item loaded as a value) with a *native* result: a numeric or
/// bool constant. Result and raise as in [`field`].
extern "C" fn def(
    interp: *mut u8,
    kind: u32,
    id: u32,
    result: *mut i64,
    result_kind: u32,
    out: *mut u8,
) -> u8 {
    // SAFETY: `interp` is the live `*mut Interp` the compiled code was given.
    let interp = unsafe { &mut *(interp as *mut Interp) };
    match def_value_from_abi(interp, kind, id) {
        Ok(value) => write_native_result(result, result_kind, value, out),
        Err(e) => {
            // SAFETY: `out` is the caller's result slot; it returns at once.
            unsafe { (out as *mut RunResult<Value>).write(Err(e)) };
            0
        }
    }
}

/// Like [`def`] but for an *owned heap* result (a function, constructor,
/// module or native-function value, or a heap constant): stored into spill
/// slot `*slot` (bit `bit` of `*mask` set), as in [`field_heap`]. A raise
/// leaves the bit clear.
extern "C" fn def_heap(
    interp: *mut u8,
    kind: u32,
    id: u32,
    slot: *mut u8,
    mask: *mut u64,
    bit: u32,
    out: *mut u8,
) -> u8 {
    // SAFETY: as in `def`.
    let interp = unsafe { &mut *(interp as *mut Interp) };
    match def_value_from_abi(interp, kind, id) {
        Ok(value) => {
            // SAFETY: the JIT passes an owned slot + its mask.
            unsafe { jit_store_slot(slot, mask, bit, value) };
            1
        }
        Err(e) => {
            // SAFETY: as in `def`.
            unsafe { (out as *mut RunResult<Value>).write(Err(e)) };
            0
        }
    }
}

/// A positional projection `*value.index` (a destructuring bind), dispatched to
/// the shared `Interp::project`, with a *native* result. Result and raise as in
/// [`field`].
extern "C" fn project(
    interp: *mut u8,
    value: *const u8,
    index: u32,
    result: *mut i64,
    result_kind: u32,
    out: *mut u8,
) -> u8 {
    // SAFETY: as in `field`.
    let interp = unsafe { &*(interp as *const Interp) };
    let value = unsafe { &*(value as *const Value) };
    match interp.project(value, index) {
        Ok(element) => write_native_result(result, result_kind, element, out),
        Err(e) => {
            // SAFETY: `out` is the caller's result slot; it returns at once.
            unsafe { (out as *mut RunResult<Value>).write(Err(e)) };
            0
        }
    }
}

/// Like [`project`] but for an *owned heap* element: the owned clone is stored
/// into spill slot `*slot` (bit `bit` of `*mask` set), as in [`field_heap`]. A
/// raise leaves the bit clear.
extern "C" fn project_heap(
    interp: *mut u8,
    value: *const u8,
    index: u32,
    slot: *mut u8,
    mask: *mut u64,
    bit: u32,
    out: *mut u8,
) -> u8 {
    // SAFETY: as in `field`.
    let interp = unsafe { &*(interp as *const Interp) };
    let value = unsafe { &*(value as *const Value) };
    match interp.project(value, index) {
        Ok(element) => {
            // SAFETY: the JIT passes an owned slot + its mask.
            unsafe { jit_store_slot(slot, mask, bit, element) };
            1
        }
        Err(e) => {
            // SAFETY: as in `field`.
            unsafe { (out as *mut RunResult<Value>).write(Err(e)) };
            0
        }
    }
}

/// An index read `base[index]`, dispatched to `ops::index` (which produces
/// the exact out-of-range / wrong-key error). The two operands are passed as
/// trampoline cells — `base` at cell 0, `index` at cell 1 — and rebuilt into
/// `Value`s, so any index type works. Result and raise as in [`binary`].
extern "C" fn index(
    args: *const i64,
    kinds: *const u32,
    n: u32,
    result: *mut i64,
    result_kind: u32,
    out: *mut u8,
) -> u8 {
    // SAFETY: `args`/`kinds` point at `n` (== 2) valid cells, a heap cell at
    // a live `*const Value`, as the JIT's marshalling guarantees.
    let vals = unsafe { rebuild_args(args, kinds, n) };
    match crate::ops::index(&vals[0], &vals[1]) {
        Ok(value) => write_native_result(result, result_kind, value, out),
        Err(e) => {
            // SAFETY: `out` is the caller's result slot; it returns at once.
            unsafe { (out as *mut RunResult<Value>).write(Err(e)) };
            0
        }
    }
}

/// Like [`index`] but for an *owned heap* result (a list/string element, a
/// slice): the owned clone is stored into spill slot `*slot` (bit `bit` of
/// `*mask` set), as in [`method_call_heap`]. A raise leaves the bit clear.
extern "C" fn index_heap(
    args: *const i64,
    kinds: *const u32,
    n: u32,
    slot: *mut u8,
    mask: *mut u64,
    bit: u32,
    out: *mut u8,
) -> u8 {
    // SAFETY: as in `index`.
    let vals = unsafe { rebuild_args(args, kinds, n) };
    match crate::ops::index(&vals[0], &vals[1]) {
        Ok(value) => {
            // SAFETY: the JIT passes an owned slot + its mask.
            unsafe { jit_store_slot(slot, mask, bit, value) };
            1
        }
        Err(e) => {
            // SAFETY: as in `index`.
            unsafe { (out as *mut RunResult<Value>).write(Err(e)) };
            0
        }
    }
}

/// An index assignment `base[index] = value`, dispatched to `ops::set_index`
/// (which produces the exact out-of-range / immutable-base error). The three
/// operands are passed as trampoline cells — base, index, value — and the
/// base mutates through its shared `Arc`, so there is no result; a raise is
/// handled as in [`binary`].
extern "C" fn set_index(
    interp: *mut u8,
    args: *const i64,
    kinds: *const u32,
    n: u32,
    out: *mut u8,
) -> u8 {
    // SAFETY: `interp` is the live `*mut Interp`; `args`/`kinds` point at
    // `n` (== 3) valid cells, a heap cell at a live `*const Value`, as the
    // JIT's marshalling guarantees.
    let interp = unsafe { &*(interp as *const Interp) };
    let vals = unsafe { rebuild_args(args, kinds, n) };
    match crate::ops::set_index(interp, &vals[0], &vals[1], vals[2].clone()) {
        Ok(()) => 1,
        Err(e) => {
            // SAFETY: `out` is the caller's result slot; it returns at once.
            unsafe { (out as *mut RunResult<Value>).write(Err(e)) };
            0
        }
    }
}

/// Checks the heap value at `value` against the type at `ty`, as a written
/// type is checked in the VM. Compiled code checks only types a check can't
/// coerce into, so a match leaves the value as it is; a mismatch raises as
/// in [`binary`].
extern "C" fn check_type(interp: *mut u8, ty: *const u8, value: *const u8, out: *mut u8) -> u8 {
    // SAFETY: `interp` is the live `*mut Interp`; `ty` points at an
    // `RtType` the JIT keeps as long as its code; `value` is a live borrowed
    // `*const Value`.
    let interp = unsafe { &*(interp as *const Interp) };
    let ty = unsafe { &*(ty as *const xur_resolve::RtType) };
    let value = unsafe { &*(value as *const Value) };
    match interp.strict_check_type(value, ty) {
        Ok(_) => 1,
        Err(e) => {
            // SAFETY: `out` is the caller's result slot; it returns at once.
            unsafe { (out as *mut RunResult<Value>).write(Err(e)) };
            0
        }
    }
}

/// Runs parameter `reg`'s entry check on the frame in place, as the
/// interpreter's `check rN: T` does: the checked value (an int retyped to the
/// parameter's width, a record coerced into the struct) replaces the register.
extern "C" fn check_param(
    interp: *mut u8,
    frame: *mut u8,
    reg: u32,
    ty: *const u8,
    out: *mut u8,
) -> u8 {
    // SAFETY: `interp` is the live `*mut Interp`; `frame` the live `*mut Frame`
    // of this compiled call, not otherwise borrowed while the wrapper runs its
    // checks; `ty` an `RtType` the JIT keeps as long as its code.
    let interp = unsafe { &*(interp as *const Interp) };
    let frame = unsafe { &mut *(frame as *mut Frame) };
    let ty = unsafe { &*(ty as *const xur_resolve::RtType) };
    let value = &mut frame.regs[reg as usize];
    match interp.strict_check_type(value, ty) {
        Ok(Some(checked)) => {
            *value = checked;
            1
        }
        Ok(None) => 1,
        Err(e) => {
            // SAFETY: `out` is the caller's result slot; it returns at once.
            unsafe { (out as *mut RunResult<Value>).write(Err(e)) };
            0
        }
    }
}

/// Builds an owned ADT value `ctor(fields…)` from `n` marshalled field cells
/// into owned-heap spill slot `*slot` (bit `bit` of `*mask` set). Infallible.
///
/// # Safety
/// `args`/`kinds` point at `n` valid cells (a heap cell at a live `*const
/// Value`), as the JIT's marshalling guarantees; `slot`/`mask` as in
/// [`jit_store_slot`].
extern "C" fn build_adt(
    ctor: u32,
    args: *const i64,
    kinds: *const u32,
    n: u32,
    slot: *mut u8,
    mask: *mut u64,
    bit: u32,
) {
    let fields = unsafe { rebuild_args(args, kinds, n) };
    let value = Value::adt(DefId::from_u32(ctor), fields);
    // SAFETY: the JIT passes an owned slot + its mask.
    unsafe { jit_store_slot(slot, mask, bit, value) };
}

/// Reads `n` field-name `Symbol` ids from the parallel `names` array the JIT
/// marshalled alongside a record's value cells.
///
/// # Safety
/// `names` points at `n` valid `u32`s, as the JIT's marshalling guarantees.
unsafe fn rebuild_names(names: *const u32, n: u32) -> Vec<Symbol> {
    (0..n as usize)
        .map(|i| Symbol::from_u32(unsafe { *names.add(i) }))
        .collect()
}

/// Builds an owned anonymous record `@{…}` from `n` field-name `Symbol` ids
/// (`names`) parallel to `n` marshalled value cells, into owned-heap spill slot
/// `*slot` (bit `bit` of `*mask` set). Infallible (`Record::new` never fails).
///
/// # Safety
/// `names`/`args`/`kinds` point at `n` valid cells (a heap cell at a live
/// `*const Value`), as the JIT's marshalling guarantees; `slot`/`mask` as in
/// [`jit_store_slot`].
extern "C" fn build_record_lit(
    names: *const u32,
    args: *const i64,
    kinds: *const u32,
    n: u32,
    slot: *mut u8,
    mask: *mut u64,
    bit: u32,
) {
    let values = unsafe { rebuild_args(args, kinds, n) };
    let names = unsafe { rebuild_names(names, n) };
    let value = Value::record(Record::new(names.into_iter().zip(values).collect()));
    // SAFETY: the JIT passes an owned slot + its mask.
    unsafe { jit_store_slot(slot, mask, bit, value) };
}

/// Builds an owned record of the native type `ty` (of its `variant` when
/// `has_variant` != 0), via [`Interp::build_record`] — which checks the fields
/// against the Rust type's shape and raises a mismatch. A null `names` means the
/// `n` cells are positional; otherwise they pair with the `names` `Symbol` ids.
/// On success the record is stored into owned-heap spill slot `*slot`.
///
/// # Safety
/// `interp` is the live `*mut Interp`; `names` (when non-null)/`args`/`kinds`
/// point at `n` valid cells, as the JIT's marshalling guarantees; `slot`/`mask`
/// as in [`jit_store_slot`]; `out` is the caller's result slot.
#[allow(clippy::too_many_arguments)]
extern "C" fn build_record(
    interp: *mut u8,
    ty: u32,
    variant: u32,
    has_variant: u8,
    names: *const u32,
    args: *const i64,
    kinds: *const u32,
    n: u32,
    slot: *mut u8,
    mask: *mut u64,
    bit: u32,
    out: *mut u8,
) -> u8 {
    let interp = unsafe { &*(interp as *const Interp) };
    let values = unsafe { rebuild_args(args, kinds, n) };
    let args = if names.is_null() {
        RecordArgs::Positional(values)
    } else {
        let names = unsafe { rebuild_names(names, n) };
        RecordArgs::Named(names.into_iter().zip(values).collect())
    };
    let variant = (has_variant != 0).then(|| Symbol::from_u32(variant));
    match interp.build_record(NativeTypeId(ty), variant, args) {
        Ok(value) => {
            // SAFETY: the JIT passes an owned slot + its mask.
            unsafe { jit_store_slot(slot, mask, bit, value) };
            1
        }
        Err(e) => {
            // SAFETY: `out` is the caller's result slot; it returns at once.
            unsafe { (out as *mut RunResult<Value>).write(Err(e)) };
            0
        }
    }
}

/// Records a `?` early-return at source span `[start, end)` in the current
/// frame (`Interp::record_try`), so a JIT-propagated error carries the same
/// trace as the interpreter. A no-op unless tracing is on.
///
/// # Safety
/// `interp` is the live `*mut Interp` the VM passed for this compiled call.
extern "C" fn record_try(interp: *mut u8, start: i64, end: i64) {
    let interp = unsafe { &mut *(interp as *mut Interp) };
    interp.record_try(Span::new(start as usize, end as usize));
}

/// The `?` test for a *native* unwrapped inner (`Interp::is_try_unwrap`):
/// writes the 0/1 flag to `*bool_out`, and when it holds the inner value's bits
/// to `*inner_out` per `inner_kind`. Raises when `?` is applied to a value whose
/// type has no `#[try(unwrap)]`.
///
/// # Safety
/// `interp`/`value`/`bool_out`/`inner_out`/`out` are valid as the JIT's `?`
/// lowering guarantees; `value` is a borrowed `*const Value`.
#[allow(clippy::too_many_arguments)]
extern "C" fn is_try_unwrap(
    interp: *mut u8,
    value: *const Value,
    bool_out: *mut i64,
    inner_out: *mut i64,
    inner_kind: u32,
    out: *mut u8,
) -> u8 {
    let interp = unsafe { &*(interp as *const Interp) };
    let value = unsafe { &*value };
    match interp.is_try_unwrap(value) {
        Ok((is, inner)) => {
            // SAFETY: `bool_out` is the JIT's 0/1 flag slot.
            unsafe { *bool_out = is as i64 };
            match inner {
                Some(v) => write_native_result(inner_out, inner_kind, v, out),
                None => 1,
            }
        }
        Err(e) => {
            // SAFETY: `out` is the caller's result slot; it returns at once.
            unsafe { (out as *mut RunResult<Value>).write(Err(e)) };
            0
        }
    }
}

/// Like [`is_try_unwrap`] but for an *owned heap* inner: when the flag holds the
/// inner is stored into owned-heap spill slot `*slot` (bit `bit` of `*mask`
/// set); a false flag leaves the slot's bit clear.
///
/// # Safety
/// As [`is_try_unwrap`]; `slot`/`mask` as in [`jit_store_slot`].
#[allow(clippy::too_many_arguments)]
extern "C" fn is_try_unwrap_heap(
    interp: *mut u8,
    value: *const Value,
    bool_out: *mut i64,
    slot: *mut u8,
    mask: *mut u64,
    bit: u32,
    out: *mut u8,
) -> u8 {
    let interp = unsafe { &*(interp as *const Interp) };
    let value = unsafe { &*value };
    match interp.is_try_unwrap(value) {
        Ok((is, inner)) => {
            // SAFETY: `bool_out` is the JIT's 0/1 flag slot.
            unsafe { *bool_out = is as i64 };
            if let Some(v) = inner {
                // SAFETY: the JIT passes an owned slot + its mask.
                unsafe { jit_store_slot(slot, mask, bit, v) };
            }
            1
        }
        Err(e) => {
            // SAFETY: `out` is the caller's result slot; it returns at once.
            unsafe { (out as *mut RunResult<Value>).write(Err(e)) };
            0
        }
    }
}

/// Builds a collection literal — `coll` selects list (0), tuple (1) or map
/// (2) — from `n` item cells into owned-heap spill slot `*slot` (bit `bit` of
/// `*mask` set). A map's cells are interleaved keys and values; a bad map key
/// raises as in [`binary`].
#[allow(clippy::too_many_arguments)]
extern "C" fn build_collection(
    interp: *mut u8,
    coll: u32,
    args: *const i64,
    kinds: *const u32,
    n: u32,
    slot: *mut u8,
    mask: *mut u64,
    bit: u32,
    out: *mut u8,
) -> u8 {
    // SAFETY: `interp` is the live `*mut Interp`; `args`/`kinds` point at
    // `n` valid cells, a heap cell at a live `*const Value`, as the JIT's
    // marshalling guarantees.
    let interp = unsafe { &*(interp as *const Interp) };
    let items = unsafe { rebuild_args(args, kinds, n) };
    let built = match coll {
        0 => Ok(Value::list_with(interp.infer_elem(&items), items)),
        3 => Ok(Value::list(items)),
        1 => Ok(Value::tuple(items)),
        // A map: the cells are interleaved keys and values.
        _ => {
            let pairs: Vec<(Value, Value)> = items
                .chunks(2)
                .map(|chunk| (chunk[0].clone(), chunk[1].clone()))
                .collect();
            Value::map(pairs)
        }
    };
    match built {
        Ok(value) => {
            // SAFETY: the JIT passes an owned slot + its mask.
            unsafe { jit_store_slot(slot, mask, bit, value) };
            1
        }
        Err(e) => {
            // SAFETY: `out` is the caller's result slot; it returns at once.
            unsafe { (out as *mut RunResult<Value>).write(Err(e)) };
            0
        }
    }
}

/// A list literal with a written element type, built as the interpreter
/// builds one (`Interp::typed_list`: each item checked, an integer retyped).
///
/// # Safety
/// As [`build_collection`]; `elem` is a `*const RtType` the JIT keeps alive.
#[allow(clippy::too_many_arguments)]
extern "C" fn build_typed_list(
    interp: *mut u8,
    elem: *const u8,
    args: *const i64,
    kinds: *const u32,
    n: u32,
    slot: *mut u8,
    mask: *mut u64,
    bit: u32,
    out: *mut u8,
) -> u8 {
    // SAFETY: as in `build_collection`; `elem` is a pinned `RtType`.
    let interp = unsafe { &*(interp as *const Interp) };
    let elem = unsafe { &*(elem as *const xur_resolve::RtType) };
    let items = unsafe { rebuild_args(args, kinds, n) };
    match interp.typed_list(items, elem) {
        Ok(value) => {
            // SAFETY: the JIT passes an owned slot + its mask.
            unsafe { jit_store_slot(slot, mask, bit, value) };
            1
        }
        Err(e) => {
            // SAFETY: `out` is the caller's result slot; it returns at once.
            unsafe { (out as *mut RunResult<Value>).write(Err(e)) };
            0
        }
    }
}

/// A field assignment `base.field = value`, via `Interp::set_field` — which
/// returns the *updated* struct (leaving `base` untouched) and raises the
/// exact no-such-field error. `base` is a borrowed `*const Value`; `value`
/// is one trampoline cell. The updated struct is stored into spill slot
/// `*slot` (bit `bit` of `*mask` set), which is base's own slot when
/// dst == base — so the store drops the old struct, after `set_field` has
/// already produced the independent new one.
#[allow(clippy::too_many_arguments)]
extern "C" fn set_field(
    interp: *mut u8,
    sym: u32,
    base: *const u8,
    val_args: *const i64,
    val_kinds: *const u32,
    slot: *mut u8,
    mask: *mut u64,
    bit: u32,
    out: *mut u8,
) -> u8 {
    // SAFETY: `interp` is the live `*mut Interp` (`set_field` takes `&self`);
    // `base` is a live borrowed `*const Value`; `val_args`/`val_kinds` point
    // at one valid cell, as the JIT's marshalling guarantees.
    let interp = unsafe { &*(interp as *const Interp) };
    let base = unsafe { &*(base as *const Value) };
    let value = unsafe { rebuild_args(val_args, val_kinds, 1) }
        .pop()
        .expect("one value cell");
    match interp.set_field(base, xur_span::Symbol::from_u32(sym), value) {
        Ok(updated) => {
            // SAFETY: the JIT passes an owned slot + its mask. `set_field`
            // has returned, so the `&base` borrow is over before any drop of
            // the (possibly same) slot.
            unsafe { jit_store_slot(slot, mask, bit, updated) };
            1
        }
        Err(e) => {
            // SAFETY: `out` is the caller's result slot; it returns at once.
            unsafe { (out as *mut RunResult<Value>).write(Err(e)) };
            0
        }
    }
}

/// Builds an owned `Value::str` from an interned `Symbol` id into owned-heap
/// spill slot `*slot`, setting bit `bit` of `*mask`.
extern "C" fn new_str(slot: *mut u8, mask: *mut u64, bit: u32, sym: u32) {
    let s = xur_span::Symbol::from_u32(sym).as_str();
    // SAFETY: the JIT passes an owned slot + its mask (see the `Const::Str` lowering).
    unsafe { jit_store_slot(slot, mask, bit, Value::str(s)) };
}

/// Builds an owned `Value::bytes` by copying `len` bytes from `*src` (a stack
/// buffer the JIT filled with the literal's bytes) into owned-heap spill slot
/// `*slot`, setting bit `bit` of `*mask`.
extern "C" fn new_bytes(slot: *mut u8, mask: *mut u64, bit: u32, src: *const u8, len: u32) {
    // SAFETY: `src` points at `len` valid bytes (the JIT's stack buffer).
    let bytes = unsafe { std::slice::from_raw_parts(src, len as usize) }.to_vec();
    // SAFETY: the JIT passes an owned slot + its mask (see `Const::Bytes`).
    unsafe { jit_store_slot(slot, mask, bit, Value::bytes(bytes)) };
}

/// Builds an owned scalar `Value` for a literal whose register holds heap
/// values, into owned-heap spill slot `*slot`, setting bit `bit` of `*mask`.
/// Matches what the interpreter builds for the same constant.
extern "C" fn new_scalar(slot: *mut u8, mask: *mut u64, bit: u32, kind: u32, bits: i64) {
    let value = match ScalarConst::from_u32(kind) {
        Some(ScalarConst::Unit) => Value::Unit,
        Some(ScalarConst::Bool) => Value::Bool(bits != 0),
        Some(ScalarConst::Int) => Value::untyped_int(bits),
        Some(ScalarConst::Float) => Value::float(f64::from_bits(bits as u64)),
        None => unreachable!("the JIT passes a ScalarConst kind, got {kind}"),
    };
    // SAFETY: the JIT passes an owned slot + its mask (see the heap `Const` lowering).
    unsafe { jit_store_slot(slot, mask, bit, value) };
}

/// Builds an owned `Value::closure` for `closures[idx]` of the function
/// `def` (its body is already cached — the JIT is running it), capturing the
/// `n` marshalled values, into owned-heap spill slot `*slot`. The JIT only
/// compiles non-generic functions, so the closure's type arguments are empty.
#[allow(clippy::too_many_arguments)]
extern "C" fn closure(
    owner: *const u8,
    idx: u32,
    cap_args: *const i64,
    cap_kinds: *const u32,
    n: u32,
    slot: *mut u8,
    mask: *mut u64,
    bit: u32,
) {
    // SAFETY: `owner` is the compiled function's body, which the JIT keeps
    // alive as long as its code; the capture cells are valid as the JIT's
    // marshalling guarantees.
    let function = unsafe { &*(owner as *const xur_bytecode::Function) };
    let code = Arc::clone(&function.closures[idx as usize]);
    let captures = unsafe { rebuild_args(cap_args, cap_kinds, n) };
    let closure = Closure {
        code,
        captures: Mutex::new(captures),
        type_args: Vec::new(),
    };
    // SAFETY: the JIT passes an owned slot + its mask.
    unsafe { jit_store_slot(slot, mask, bit, Value::closure(closure)) };
}

/// Builds an owned `Value::range` (a slice bound) into owned-heap spill slot
/// `*slot`. A bound is present when its `has_*` flag is non-zero; the bounds
/// are already native i64, so this cannot fail.
#[allow(clippy::too_many_arguments)]
extern "C" fn build_range(
    start: i64,
    has_start: u32,
    end: i64,
    has_end: u32,
    inclusive: u32,
    slot: *mut u8,
    mask: *mut u64,
    bit: u32,
) {
    let range = xur_runtime::Range {
        start: (has_start != 0).then_some(start),
        end: (has_end != 0).then_some(end),
        inclusive: inclusive != 0,
    };
    // SAFETY: the JIT passes an owned slot + its mask.
    unsafe { jit_store_slot(slot, mask, bit, Value::range(range)) };
}

/// Stores a compiled closure's assigned captures back into the frame it was
/// called with: register `regs[i]` becomes the value rebuilt from cell `i`.
/// The caller then writes the frame's captures back to the closure.
extern "C" fn store_captures(
    frame: *mut u8,
    regs: *const u32,
    cells: *const i64,
    kinds: *const u32,
    n: u32,
) {
    // SAFETY: the JIT passes the live `*mut Frame` it was called with, `n`
    // register indices, and `n` marshalled cells. Every cell is rebuilt (a
    // heap one cloned from the value it points at, which may be one of these
    // very registers) before any register is overwritten.
    let values = unsafe { rebuild_args(cells, kinds, n) };
    let frame = unsafe { &mut *(frame as *mut Frame) };
    for (i, value) in values.into_iter().enumerate() {
        let reg = unsafe { *regs.add(i) } as usize;
        frame.regs[reg] = value;
    }
}

/// Clones the `Value` at `*src` into owned-heap spill slot `*slot` (bit `bit`
/// of `*mask` set). Lowers a heap `Copy`, so each owned register holds an
/// independent value.
///
/// # Safety
/// `src` points at a live `Value` (a frame register or another live slot);
/// `slot`/`mask` as in [`jit_store_slot`].
extern "C" fn clone_slot(slot: *mut u8, mask: *mut u64, bit: u32, src: *const u8) {
    let value = unsafe { (*(src as *const Value)).clone() };
    unsafe { jit_store_slot(slot, mask, bit, value) };
}

/// Drops every live owned-heap spill slot and clears the mask, on a
/// function exit path (return or raise).
///
/// # Safety
/// `spill_base` is the function's spill area and `mask` its live `u64`; each
/// set bit `i` means slot `i` (at `spill_base + i * size_of::<Value>()`)
/// holds an initialised `Value`.
extern "C" fn drop_values(spill_base: *mut u8, mask: *mut u64) {
    let m = unsafe { *mask };
    if m == 0 {
        return;
    }
    let size = std::mem::size_of::<Value>();
    for i in 0..64usize {
        if m & (1u64 << i) != 0 {
            let slot = unsafe { spill_base.add(i * size) } as *mut Value;
            unsafe { std::ptr::drop_in_place(slot) };
        }
    }
    unsafe { *mask = 0 };
}

/// Pattern-match predicates. Each tests a borrowed `*const Value` and returns
/// its 0/1 result directly (infallible), delegating to the shared `Interp`
/// method the interpreter also uses.
///
/// # Safety
/// `interp` is the live `*mut Interp`; `value` is a live borrowed `*const Value`
/// (a frame register or a live spill slot). Only shared access is taken.
extern "C" fn is_ctor(interp: *const u8, value: *const u8, ctor: u32) -> u8 {
    let interp = unsafe { &*(interp as *const Interp) };
    let value = unsafe { &*(value as *const Value) };
    interp.is_ctor(value, DefId::from_u32(ctor)) as u8
}

/// See [`is_ctor`]. # Safety: as in [`is_ctor`].
extern "C" fn is_tuple(interp: *const u8, value: *const u8, len: u32) -> u8 {
    let interp = unsafe { &*(interp as *const Interp) };
    let value = unsafe { &*(value as *const Value) };
    interp.is_tuple(value, len) as u8
}

/// See [`is_ctor`]. # Safety: as in [`is_ctor`].
extern "C" fn is_list(interp: *const u8, value: *const u8, len: u32, at_least: u8) -> u8 {
    let interp = unsafe { &*(interp as *const Interp) };
    let value = unsafe { &*(value as *const Value) };
    interp.is_list(value, len, at_least != 0) as u8
}

/// See [`is_ctor`]; `variant` is a `Symbol` id, used only when `has_variant`
/// != 0. # Safety: as in [`is_ctor`].
extern "C" fn is_record(
    interp: *const u8,
    value: *const u8,
    ty: u32,
    variant: u32,
    has_variant: u8,
) -> u8 {
    let interp = unsafe { &*(interp as *const Interp) };
    let value = unsafe { &*(value as *const Value) };
    let variant = (has_variant != 0).then(|| xur_span::Symbol::from_u32(variant));
    interp.is_record(value, xur_resolve::NativeTypeId(ty), variant) as u8
}

/// See [`is_ctor`]. # Safety: as in [`is_ctor`].
extern "C" fn record_arity(interp: *const u8, value: *const u8, len: u32) -> u8 {
    let interp = unsafe { &*(interp as *const Interp) };
    let value = unsafe { &*(value as *const Value) };
    interp.record_arity(value, len) as u8
}

/// Rounds `x` half away from zero, matching the `Float::round` builtin
/// (Rust `f64::round`). Cranelift's `nearest` rounds half to even, so the
/// JIT emits a call to this for `x.round()`.
extern "C" fn fround(x: f64) -> f64 {
    x.round()
}

/// The float remainder `a % b`, matching the interpreter's `%` on floats
/// (`% 0.0` is NaN, no raise). Cranelift has no native `frem`, so the JIT
/// emits a call to this.
extern "C" fn frem(a: f64, b: f64) -> f64 {
    a % b
}

/// Enters a compiled activation: bumps the recursion-depth counter, or (on
/// overflow) writes the "nested too deep" error to `err_out` and returns 0
/// without bumping (so no matching [`exit`] is owed). This is the sole depth
/// guard for compiled code, including native-to-native recursion.
extern "C" fn enter(interp: *mut u8, err_out: *mut u8) -> u8 {
    // SAFETY: the VM passes a live `*mut Interp`, not otherwise borrowed
    // during the compiled call.
    let interp = unsafe { &mut *(interp as *mut Interp) };
    if interp.depth >= super::MAX_DEPTH {
        // SAFETY: `err_out` is the result slot; the compiled code returns at
        // once after a 0, so it is written exactly once.
        unsafe {
            (err_out as *mut RunResult<Value>).write(Err(RuntimeError::new(format!(
                "calls nested more than {} deep; is there infinite recursion?",
                super::MAX_DEPTH
            ))));
        };
        0
    } else {
        interp.depth += 1;
        1
    }
}

/// Leaves a compiled activation: drops the recursion-depth counter. Called
/// on every return path of an inner function that successfully [`enter`]ed.
extern "C" fn exit(interp: *mut u8) {
    // SAFETY: as in `enter`.
    let interp = unsafe { &mut *(interp as *mut Interp) };
    interp.depth -= 1;
}

/// The runtime helpers available to compiled code, by name and address.
pub(crate) fn symbols() -> Vec<(&'static str, *const u8)> {
    use xur_jit::Helper;
    // Each helper's name comes from its `Helper` variant (shared with the
    // JIT's import declarations); the body must match the variant's ABI.
    vec![
        (Helper::RegI64.name(), reg_i64 as *const u8),
        (Helper::RegF64.name(), reg_f64 as *const u8),
        (Helper::RegValuePtr.name(), reg_value_ptr as *const u8),
        (Helper::ReturnInt.name(), return_int as *const u8),
        (Helper::ReturnFloat.name(), return_float as *const u8),
        (
            Helper::ReturnUntypedInt.name(),
            return_untyped_int as *const u8,
        ),
        (Helper::ReturnF32.name(), return_f32 as *const u8),
        (Helper::ReturnBool.name(), return_bool as *const u8),
        (Helper::ReturnUnit.name(), return_unit as *const u8),
        (Helper::ReturnValue.name(), return_value as *const u8),
        (Helper::Raise.name(), raise as *const u8),
        (Helper::RaiseInt.name(), raise_int as *const u8),
        (Helper::RaiseCast.name(), raise_cast as *const u8),
        (Helper::Call.name(), call as *const u8),
        (Helper::CallHeap.name(), call_heap as *const u8),
        (Helper::TakeCallResult.name(), take_call_result as *const u8),
        (Helper::MethodCall.name(), method_call as *const u8),
        (Helper::CallDynamic.name(), call_dynamic as *const u8),
        (
            Helper::CallDynamicHeap.name(),
            call_dynamic_heap as *const u8,
        ),
        (Helper::IterStart.name(), iter_start as *const u8),
        (Helper::IterNext.name(), iter_next as *const u8),
        (Helper::IterNextHeap.name(), iter_next_heap as *const u8),
        (Helper::MethodCallHeap.name(), method_call_heap as *const u8),
        (Helper::Binary.name(), binary as *const u8),
        (Helper::BinaryHeap.name(), binary_heap as *const u8),
        (Helper::Field.name(), field as *const u8),
        (Helper::FieldHeap.name(), field_heap as *const u8),
        (Helper::Def.name(), def as *const u8),
        (Helper::DefHeap.name(), def_heap as *const u8),
        (Helper::Index.name(), index as *const u8),
        (Helper::IndexHeap.name(), index_heap as *const u8),
        (Helper::SetIndex.name(), set_index as *const u8),
        (Helper::CheckType.name(), check_type as *const u8),
        (Helper::CheckParam.name(), check_param as *const u8),
        (
            Helper::BuildCollection.name(),
            build_collection as *const u8,
        ),
        (Helper::SetField.name(), set_field as *const u8),
        (Helper::NewStr.name(), new_str as *const u8),
        (Helper::NewBytes.name(), new_bytes as *const u8),
        (Helper::NewScalar.name(), new_scalar as *const u8),
        (Helper::Closure.name(), closure as *const u8),
        (Helper::BuildRange.name(), build_range as *const u8),
        (Helper::CloneSlot.name(), clone_slot as *const u8),
        (Helper::BuildTypedList.name(), build_typed_list as *const u8),
        (Helper::StoreCaptures.name(), store_captures as *const u8),
        (Helper::DropValues.name(), drop_values as *const u8),
        (Helper::Project.name(), project as *const u8),
        (Helper::ProjectHeap.name(), project_heap as *const u8),
        (Helper::BuildAdt.name(), build_adt as *const u8),
        (Helper::BuildRecordLit.name(), build_record_lit as *const u8),
        (Helper::BuildRecord.name(), build_record as *const u8),
        (Helper::IsCtor.name(), is_ctor as *const u8),
        (Helper::IsTuple.name(), is_tuple as *const u8),
        (Helper::IsList.name(), is_list as *const u8),
        (Helper::IsRecord.name(), is_record as *const u8),
        (Helper::RecordArity.name(), record_arity as *const u8),
        (Helper::RecordTry.name(), record_try as *const u8),
        (Helper::IsTryUnwrap.name(), is_try_unwrap as *const u8),
        (
            Helper::IsTryUnwrapHeap.name(),
            is_try_unwrap_heap as *const u8,
        ),
        (Helper::Fround.name(), fround as *const u8),
        (Helper::Frem.name(), frem as *const u8),
        (Helper::Enter.name(), enter as *const u8),
        (Helper::Exit.name(), exit as *const u8),
    ]
}
