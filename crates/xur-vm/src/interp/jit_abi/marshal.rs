//! How values cross between compiled code and the VM: argument cells, result cells and owned slots.

use super::*;

/// The `(signed, byte_width)` an integer argument/result kind tag names, or
/// `None` for the float tag. Must match `NativeTy::tag` in xur-jit.
pub(super) fn jit_int_kind(tag: u32) -> Option<(bool, u8)> {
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
pub(super) unsafe fn rebuild_value(raw: i64, tag: u32) -> Value {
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
pub(super) unsafe fn rebuild_args(args: *const i64, kinds: *const u32, n: u32) -> Vec<Value> {
    (0..n as usize)
        .map(|i| unsafe { rebuild_value(*args.add(i), *kinds.add(i)) })
        .collect()
}

/// Writes a trampoline call's successful result to `*result` per
/// `result_kind`, or a type-mismatch error to `*out`; returns the `ok` flag.
pub(super) fn write_native_result(
    result: *mut i64,
    result_kind: u32,
    value: Value,
    out: *mut u8,
) -> u8 {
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

/// Stores `value` into owned-heap spill slot `*slot`, dropping any live
/// prior value there, and sets bit `bit` of `*mask`. All the kernel's
/// `Value` construction/drop happens here and in [`drop_values`], never in
/// the compiled code.
///
/// # Safety
/// `slot` points at a `Value`-sized, `Value`-aligned cell and `mask` at the
/// function's live `u64`; if bit `bit` of `*mask` is set, `*slot` holds an
/// initialised `Value`.
pub(super) unsafe fn jit_store_slot(slot: *mut u8, mask: *mut u64, bit: u32, value: Value) {
    let slot = slot as *mut Value;
    let bitmask = 1u64 << bit;
    let m = unsafe { *mask };
    if m & bitmask != 0 {
        unsafe { std::ptr::drop_in_place(slot) };
    }
    unsafe { std::ptr::write(slot, value) };
    unsafe { *mask = m | bitmask };
}

/// Reads `n` field-name `Symbol` ids from the parallel `names` array the JIT
/// marshalled alongside a record's value cells.
///
/// # Safety
/// `names` points at `n` valid `u32`s, as the JIT's marshalling guarantees.
pub(super) unsafe fn rebuild_names(names: *const u32, n: u32) -> Vec<Symbol> {
    (0..n as usize)
        .map(|i| Symbol::from_u32(unsafe { *names.add(i) }))
        .collect()
}
