//! Operators, field, index, pattern and type-check operations on heap values.

use super::*;

/// A binary operator on heap operands (string/list `+`, a heap comparison,
/// …), dispatched to `Interp::binary` — which also produces the exact error
/// for an unsupported combo. `op` is the operator's `BinOpKind` discriminant
/// (`BinOpKind::from_repr`); `lhs`/`rhs` are borrowed `*const Value`. Result
/// and raise are handled as in [`call`].
#[allow(clippy::too_many_arguments)]
pub(super) extern "C" fn binary(
    interp: *mut u8,
    op: u32,
    lhs: *const u8,
    rhs: *const u8,
    result: *mut i64,
    result_kind: u32,
    out: *mut u8,
) -> u8 {
    guarded(out, 0, || {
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
    })
}

/// Like [`binary`] but for an *owned heap* result (string/list `+`
/// concatenation): the result is stored into spill slot `*slot` (bit `bit` of
/// `*mask` set), as in [`method_call_heap`]. A raise leaves the bit clear.
#[allow(clippy::too_many_arguments)]
pub(super) extern "C" fn binary_heap(
    interp: *mut u8,
    op: u32,
    lhs: *const u8,
    rhs: *const u8,
    slot: *mut u8,
    mask: *mut u64,
    bit: u32,
    out: *mut u8,
) -> u8 {
    guarded(out, 0, || {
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
    })
}

/// The field `field` of `base`: straight from its place in a struct of the
/// type the instruction with the cache `slot` last met, else by its name.
fn field_of(
    interp: &mut Interp,
    base: &Value,
    field: xur_span::Symbol,
    slot: &xur_bytecode::FieldSlot,
) -> RunResult<Value> {
    if let Value::Adt(adt) = base
        && let Some(index) = slot.index_for(adt.ctor)
        && let Some(value) = adt.fields.get(index)
    {
        return Ok(value.clone());
    }
    interp.field_filling(base, field, slot)
}

/// A field/tuple-element read `base.field`, dispatched to `Interp::field` —
/// which produces the exact error for an unknown field. `sym` is the field
/// name's interned `Symbol` id; `base` is a borrowed `*const Value`. Result
/// and raise are handled as in [`binary`].
pub(super) extern "C" fn field(
    interp: *mut u8,
    sym: u32,
    base: *const u8,
    result: *mut i64,
    result_kind: u32,
    field_slot: *const u8,
    out: *mut u8,
) -> u8 {
    guarded(out, 0, || {
        // SAFETY: `interp` is the live `*mut Interp`; `Interp::field` takes
        // `&mut self`, and `base` is a live borrowed `*const Value` into the
        // frame or spill area — disjoint from the interpreter's own state.
        let interp = unsafe { &mut *(interp as *mut Interp) };
        let base = unsafe { &*(base as *const Value) };
        // SAFETY: `field_slot` is the instruction's `FieldSlot`, in the function
        // the JIT keeps alive as long as its code.
        let field_slot = unsafe { &*(field_slot as *const xur_bytecode::FieldSlot) };
        match field_of(interp, base, xur_span::Symbol::from_u32(sym), field_slot) {
            Ok(value) => write_native_result(result, result_kind, value, out),
            Err(e) => {
                // SAFETY: `out` is the caller's result slot; it returns at once.
                unsafe { (out as *mut RunResult<Value>).write(Err(e)) };
                0
            }
        }
    })
}

/// Like [`field`] but for an *owned heap* result (a string/struct field):
/// the owned clone is stored into spill slot `*slot` (bit `bit` of `*mask`
/// set), as in [`method_call_heap`]. A raise leaves the bit clear.
#[allow(clippy::too_many_arguments)]
pub(super) extern "C" fn field_heap(
    interp: *mut u8,
    sym: u32,
    base: *const u8,
    slot: *mut u8,
    mask: *mut u64,
    bit: u32,
    field_slot: *const u8,
    out: *mut u8,
) -> u8 {
    guarded(out, 0, || {
        // SAFETY: as in `field`.
        let interp = unsafe { &mut *(interp as *mut Interp) };
        let base = unsafe { &*(base as *const Value) };
        // SAFETY: `field_slot` is the instruction's `FieldSlot`, in the function
        // the JIT keeps alive as long as its code.
        let field_slot = unsafe { &*(field_slot as *const xur_bytecode::FieldSlot) };
        match field_of(interp, base, xur_span::Symbol::from_u32(sym), field_slot) {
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
    })
}

/// The value of the `Def` that `(kind, id)` encodes (see `DefRef::to_abi`),
/// via the interpreter's own `Interp::def_value`. An encoding the JIT never
/// produces raises rather than guessing.
pub(super) fn def_value_from_abi(interp: &mut Interp, kind: u32, id: u32) -> RunResult<Value> {
    let def = DefRef::from_abi(kind, id)
        .ok_or_else(|| RuntimeError::new(format!("jit: bad Def kind {kind}")))?;
    interp.def_value(def)
}

/// A `Def` (an item loaded as a value) with a *native* result: a numeric or
/// bool constant. Result and raise as in [`field`].
pub(super) extern "C" fn def(
    interp: *mut u8,
    kind: u32,
    id: u32,
    result: *mut i64,
    result_kind: u32,
    out: *mut u8,
) -> u8 {
    guarded(out, 0, || {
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
    })
}

/// Like [`def`] but for an *owned heap* result (a function, constructor,
/// module or native-function value, or a heap constant): stored into spill
/// slot `*slot` (bit `bit` of `*mask` set), as in [`field_heap`]. A raise
/// leaves the bit clear.
pub(super) extern "C" fn def_heap(
    interp: *mut u8,
    kind: u32,
    id: u32,
    slot: *mut u8,
    mask: *mut u64,
    bit: u32,
    out: *mut u8,
) -> u8 {
    guarded(out, 0, || {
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
    })
}

/// A positional projection `*value.index` (a destructuring bind), dispatched to
/// the shared `Interp::project`, with a *native* result. Result and raise as in
/// [`field`].
pub(super) extern "C" fn project(
    interp: *mut u8,
    value: *const u8,
    index: u32,
    result: *mut i64,
    result_kind: u32,
    out: *mut u8,
) -> u8 {
    guarded(out, 0, || {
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
    })
}

/// Like [`project`] but for an *owned heap* element: the owned clone is stored
/// into spill slot `*slot` (bit `bit` of `*mask` set), as in [`field_heap`]. A
/// raise leaves the bit clear.
pub(super) extern "C" fn project_heap(
    interp: *mut u8,
    value: *const u8,
    index: u32,
    slot: *mut u8,
    mask: *mut u64,
    bit: u32,
    out: *mut u8,
) -> u8 {
    guarded(out, 0, || {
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
    })
}

/// An index read `base[index]`, dispatched to `ops::index` (which produces
/// the exact out-of-range / wrong-key error). The two operands are passed as
/// trampoline cells — `base` at cell 0, `index` at cell 1 — and rebuilt into
/// `Value`s, so any index type works. Result and raise as in [`binary`].
pub(super) extern "C" fn index(
    args: *const i64,
    kinds: *const u32,
    n: u32,
    result: *mut i64,
    result_kind: u32,
    out: *mut u8,
) -> u8 {
    guarded(out, 0, || {
        // SAFETY: `args`/`kinds` point at `n` (== 2) valid cells, a heap cell at
        // a live `*const Value`, as the JIT's marshalling guarantees.
        let read = |operands: &[Value]| crate::ops::index(&operands[0], &operands[1]);
        match unsafe { with_args(args, kinds, n, read) } {
            Ok(value) => write_native_result(result, result_kind, value, out),
            Err(e) => {
                // SAFETY: `out` is the caller's result slot; it returns at once.
                unsafe { (out as *mut RunResult<Value>).write(Err(e)) };
                0
            }
        }
    })
}

/// Like [`index`] but for an *owned heap* result (a list/string element, a
/// slice): the owned clone is stored into spill slot `*slot` (bit `bit` of
/// `*mask` set), as in [`method_call_heap`]. A raise leaves the bit clear.
pub(super) extern "C" fn index_heap(
    args: *const i64,
    kinds: *const u32,
    n: u32,
    slot: *mut u8,
    mask: *mut u64,
    bit: u32,
    out: *mut u8,
) -> u8 {
    guarded(out, 0, || {
        // SAFETY: as in `index`.
        let read = |operands: &[Value]| crate::ops::index(&operands[0], &operands[1]);
        match unsafe { with_args(args, kinds, n, read) } {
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
    })
}

/// An index assignment `base[index] = value`, dispatched to `ops::set_index`
/// (which produces the exact out-of-range / immutable-base error). The three
/// operands are passed as trampoline cells — base, index, value — and the
/// base mutates through its shared `Arc`, so there is no result; a raise is
/// handled as in [`binary`].
pub(super) extern "C" fn set_index(
    interp: *mut u8,
    args: *const i64,
    kinds: *const u32,
    n: u32,
    out: *mut u8,
) -> u8 {
    guarded(out, 0, || {
        // SAFETY: `interp` is the live `*mut Interp`; `args`/`kinds` point at
        // `n` (== 3) valid cells, a heap cell at a live `*const Value`, as the
        // JIT's marshalling guarantees.
        let interp = unsafe { &*(interp as *const Interp) };
        let assign = |operands: &[Value]| {
            crate::ops::set_index(interp, &operands[0], &operands[1], operands[2].clone())
        };
        match unsafe { with_args(args, kinds, n, assign) } {
            Ok(()) => 1,
            Err(e) => {
                // SAFETY: `out` is the caller's result slot; it returns at once.
                unsafe { (out as *mut RunResult<Value>).write(Err(e)) };
                0
            }
        }
    })
}

/// Checks the heap value at `value` against the type at `ty`, as a written
/// type is checked in the VM. Compiled code checks only types a check can't
/// coerce into, so a match leaves the value as it is; a mismatch raises as
/// in [`binary`].
pub(super) extern "C" fn check_type(
    interp: *mut u8,
    ty: *const u8,
    value: *const u8,
    out: *mut u8,
) -> u8 {
    guarded(out, 0, || {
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
    })
}

/// Assigns the value at `src` to the variable in owned spill slot `*slot`, as
/// the interpreter's `assign` does: it takes the type of the value there, or
/// raises. A slot holding nothing (bit `bit` of `*mask` clear) raises.
pub(super) extern "C" fn assign_slot(
    interp: *mut u8,
    slot: *mut u8,
    mask: *mut u64,
    bit: u32,
    src: *const u8,
    may_be_unset: u32,
    out: *mut u8,
) -> u8 {
    guarded(out, 0, || {
        // SAFETY: `interp` is the live `*mut Interp`; `src` is a live
        // `*const Value`; `mask` is the function's live mask.
        let interp = unsafe { &*(interp as *const Interp) };
        let value = unsafe { (*(src as *const Value)).clone() };
        let (word, bitmask) = unsafe { mask_bit(mask, bit) };
        let assigned = if unsafe { *word } & bitmask != 0 {
            // SAFETY: the set bit says `*slot` holds an initialised `Value`.
            interp.keep_type(
                unsafe { &*(slot as *const Value) },
                value,
                may_be_unset != 0,
            )
        } else {
            Err(RuntimeError::new(
                "jit: an assignment to a variable not yet made",
            ))
        };
        match assigned {
            Ok(value) => {
                // SAFETY: an owned slot and its mask; the borrow of the old value
                // ended when `keep_type` returned.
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

/// Checks the value in owned spill slot `*slot` against the type at `ty`, as
/// the interpreter's `check rN: T` does: the value the check converts it to
/// (a record made the struct, a struct made a record) replaces it. A slot
/// holding nothing (bit `bit` of `*mask` clear) raises.
pub(super) extern "C" fn check_slot(
    interp: *mut u8,
    ty: *const u8,
    slot: *mut u8,
    mask: *mut u64,
    bit: u32,
    out: *mut u8,
) -> u8 {
    guarded(out, 0, || {
        // SAFETY: `interp` is the live `*mut Interp`; `ty` points at an `RtType`
        // the JIT keeps as long as its code; `mask` is the function's live mask.
        let interp = unsafe { &*(interp as *const Interp) };
        let ty = unsafe { &*(ty as *const xur_resolve::RtType) };
        let (word, bitmask) = unsafe { mask_bit(mask, bit) };
        let live = unsafe { *word } & bitmask != 0;
        let checked = if live {
            // SAFETY: the set bit says `*slot` holds an initialised `Value`.
            interp.strict_check_type(unsafe { &*(slot as *const Value) }, ty)
        } else {
            Err(RuntimeError::new(
                "jit: a type check of a value not yet made",
            ))
        };
        match checked {
            Ok(Some(converted)) => {
                // SAFETY: an owned slot and its mask; the borrow of the old value
                // ended when the check returned.
                unsafe { jit_store_slot(slot, mask, bit, converted) };
                1
            }
            Ok(None) => 1,
            Err(e) => {
                // SAFETY: `out` is the caller's result slot; it returns at once.
                unsafe { (out as *mut RunResult<Value>).write(Err(e)) };
                0
            }
        }
    })
}

/// Runs parameter `reg`'s entry check on the frame in place, as the
/// interpreter's `check rN: T` does: the checked value (an int retyped to the
/// parameter's width, a record coerced into the struct) replaces the register.
pub(super) extern "C" fn check_param(
    interp: *mut u8,
    frame: *mut u8,
    reg: u32,
    ty: *const u8,
    out: *mut u8,
) -> u8 {
    guarded(out, 0, || {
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
    })
}

/// Records a `?` early-return at source span `[start, end)` in the current
/// frame (`Interp::record_try`), so a JIT-propagated error carries the same
/// trace as the interpreter. A no-op unless tracing is on.
///
/// # Safety
/// `interp` is the live `*mut Interp` the VM passed for this compiled call.
pub(super) extern "C" fn record_try(interp: *mut u8, start: i64, end: i64) {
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
pub(super) extern "C" fn is_try_unwrap(
    interp: *mut u8,
    value: *const Value,
    bool_out: *mut i64,
    inner_out: *mut i64,
    inner_kind: u32,
    out: *mut u8,
) -> u8 {
    guarded(out, 0, || {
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
    })
}

/// Like [`is_try_unwrap`] but for an *owned heap* inner: when the flag holds the
/// inner is stored into owned-heap spill slot `*slot` (bit `bit` of `*mask`
/// set); a false flag leaves the slot's bit clear.
///
/// # Safety
/// As [`is_try_unwrap`]; `slot`/`mask` as in [`jit_store_slot`].
#[allow(clippy::too_many_arguments)]
pub(super) extern "C" fn is_try_unwrap_heap(
    interp: *mut u8,
    value: *const Value,
    bool_out: *mut i64,
    slot: *mut u8,
    mask: *mut u64,
    bit: u32,
    out: *mut u8,
) -> u8 {
    guarded(out, 0, || {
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
    })
}

/// A field assignment `base.field = value`. `base` is a borrowed
/// `*const Value`; `value` is one trampoline cell; the result is in spill
/// slot `*slot` (bit `bit` of `*mask` set).
///
/// When `slot` is `base` itself (an assignment to a local's field), the
/// struct is changed where it is by [`Interp::set_field_of`], which the
/// interpreter runs for the same assignment: copied first only if something
/// else shares it. Otherwise `Interp::set_field` makes a changed copy,
/// leaving `base` untouched, and the copy is stored. Both raise the exact
/// no-such-field error, with the slot as it was. `field_slot` is the
/// assignment's cache of where the field is.
#[allow(clippy::too_many_arguments)]
pub(super) extern "C" fn set_field(
    interp: *mut u8,
    sym: u32,
    base: *const u8,
    val_args: *const i64,
    val_kinds: *const u32,
    slot: *mut u8,
    mask: *mut u64,
    bit: u32,
    field_slot: *const u8,
    out: *mut u8,
) -> u8 {
    guarded(out, 0, || {
        // SAFETY: `interp` is the live `*mut Interp` (both setters take
        // `&self`); `val_args`/`val_kinds` point at one valid cell, as the
        // JIT's marshalling guarantees.
        let interp = unsafe { &*(interp as *const Interp) };
        let field = xur_span::Symbol::from_u32(sym);
        // Rebuilt (a heap cell cloned) before the struct is touched, so a
        // value read from the struct itself is its own by now.
        let value = unsafe { rebuild_value(*val_args, *val_kinds) };
        let updated = if std::ptr::eq(base, slot) {
            // SAFETY: `base` is this register's own live slot, which nothing
            // else refers to during the call (`value` was cloned out above);
            // `field_slot` is the instruction's `FieldSlot`, in the function
            // the JIT keeps alive as long as its code.
            let target = unsafe { &mut *(slot as *mut Value) };
            let field_slot = unsafe { &*(field_slot as *const xur_bytecode::FieldSlot) };
            interp.set_field_of(target, field, field_slot, value)
        } else {
            // SAFETY: `base` is a live borrowed `*const Value`.
            let base = unsafe { &*(base as *const Value) };
            interp.set_field(base, field, value).map(|updated| {
                // SAFETY: the JIT passes an owned slot + its mask. `set_field`
                // has returned, so the `&base` borrow is over.
                unsafe { jit_store_slot(slot, mask, bit, updated) };
            })
        };
        match updated {
            Ok(()) => 1,
            Err(e) => {
                // SAFETY: `out` is the caller's result slot; it returns at once.
                unsafe { (out as *mut RunResult<Value>).write(Err(e)) };
                0
            }
        }
    })
}
