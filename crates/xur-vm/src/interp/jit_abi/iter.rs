//! Collection loops.

use super::*;

/// Starts iterating `*iterable` (a non-range `for` loop): builds a
/// `Value::iterator` into spill slot `*slot`. Fallible — `iterate` raises on
/// a non-iterable, exactly as the interpreter's `IterStart`.
pub(super) extern "C" fn iter_start(
    iterable: *const u8,
    slot: *mut u8,
    mask: *mut u64,
    bit: u32,
    out: *mut u8,
) -> u8 {
    // SAFETY: `iterable` is a live borrowed `*const Value`.
    let iterable = unsafe { &*(iterable as *const Value) };
    match crate::interp::exec::iterate(iterable) {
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
pub(super) extern "C" fn iter_next(iter: *const u8, result: *mut i64, _result_kind: u32) -> u8 {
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
pub(super) extern "C" fn iter_next_heap(
    iter: *const u8,
    slot: *mut u8,
    mask: *mut u64,
    bit: u32,
) -> u8 {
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
