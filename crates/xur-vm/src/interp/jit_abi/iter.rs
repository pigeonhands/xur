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
    guarded(out, 0, || {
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
    })
}

/// Advances an iterator for a native-typed item. Returns 1 and writes the
/// item's bits to `*result` if there is a next value, 0 when exhausted, and
/// 2 with the error in `*out`: the list was made longer or shorter under the
/// loop, or the item is not of `result_kind` (the loop variable's type was
/// inferred from its uses, which nothing holds the collection to).
pub(super) extern "C" fn iter_next(
    iter: *const u8,
    result: *mut i64,
    result_kind: u32,
    out: *mut u8,
) -> u8 {
    guarded(out, 2, || {
        // SAFETY: `iter` points at the iterator's owned slot (a `Value::Iterator`).
        let Value::Iterator(it) = (unsafe { &*(iter as *const Value) }) else {
            return 0; // unreachable: `Next` only drives iterators
        };
        match it.next() {
            Ok(Some(value)) => match write_native_result(result, result_kind, value, out) {
                0 => 2,
                _ => 1,
            },
            Ok(None) => 0,
            Err(changed) => {
                // SAFETY: `out` is the caller's result slot; it leaves at once.
                unsafe { (out as *mut RunResult<Value>).write(Err(changed)) };
                2
            }
        }
    })
}

/// Like [`iter_next`] but the item is an owned heap value: on a next value it
/// is stored into spill slot `*slot` (returning 1), else returns 0 leaving
/// the slot untouched. 2 is for an error in `*out`: the list was made longer
/// or shorter under the loop.
pub(super) extern "C" fn iter_next_heap(
    iter: *const u8,
    slot: *mut u8,
    mask: *mut u64,
    bit: u32,
    out: *mut u8,
) -> u8 {
    guarded(out, 2, || {
        // SAFETY: `iter` points at the iterator's owned slot (a `Value::Iterator`).
        let Value::Iterator(it) = (unsafe { &*(iter as *const Value) }) else {
            return 0; // unreachable: `Next` only drives iterators
        };
        match it.next() {
            Ok(Some(value)) => {
                // SAFETY: the JIT passes an owned slot + its mask.
                unsafe { jit_store_slot(slot, mask, bit, value) };
                1
            }
            Ok(None) => 0,
            Err(changed) => {
                // SAFETY: `out` is the caller's result slot; it leaves at once.
                unsafe { (out as *mut RunResult<Value>).write(Err(changed)) };
                2
            }
        }
    })
}
