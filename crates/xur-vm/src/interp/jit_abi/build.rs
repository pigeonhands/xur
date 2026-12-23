//! Building heap values and managing the owned slots that hold them.

use super::*;

/// Builds an owned ADT value `ctor(fields…)` from `n` marshalled field cells
/// into owned-heap spill slot `*slot` (bit `bit` of `*mask` set). Infallible.
///
/// # Safety
/// `args`/`kinds` point at `n` valid cells (a heap cell at a live `*const
/// Value`), as the JIT's marshalling guarantees; `slot`/`mask` as in
/// [`jit_store_slot`].
pub(super) extern "C" fn build_adt(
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

/// Builds an owned anonymous record `@{…}` from `n` field-name `Symbol` ids
/// (`names`) parallel to `n` marshalled value cells, into owned-heap spill slot
/// `*slot` (bit `bit` of `*mask` set). Infallible (`Record::new` never fails).
///
/// # Safety
/// `names`/`args`/`kinds` point at `n` valid cells (a heap cell at a live
/// `*const Value`), as the JIT's marshalling guarantees; `slot`/`mask` as in
/// [`jit_store_slot`].
pub(super) extern "C" fn build_record_lit(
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
pub(super) extern "C" fn build_record(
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
    guarded(out, 0, || {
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
    })
}

/// Builds a collection literal — `coll` selects list (0), tuple (1) or map
/// (2) — from `n` item cells into owned-heap spill slot `*slot` (bit `bit` of
/// `*mask` set). A map's cells are interleaved keys and values; a bad map key
/// raises as in [`binary`].
#[allow(clippy::too_many_arguments)]
pub(super) extern "C" fn build_collection(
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
    guarded(out, 0, || {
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
    })
}

/// A list literal with a written element type, built as the interpreter
/// builds one (`Interp::typed_list`: each item checked, an integer retyped).
///
/// # Safety
/// As [`build_collection`]; `elem` is a `*const RtType` the JIT keeps alive.
#[allow(clippy::too_many_arguments)]
pub(super) extern "C" fn build_typed_list(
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
    guarded(out, 0, || {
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
    })
}

/// Builds the value of a string literal into owned-heap spill slot `*slot`,
/// setting bit `bit` of `*mask`: it shares the literal's text, as the
/// interpreter's does. `literal` points at the literal's `Arc<str>`.
pub(super) extern "C" fn new_str(slot: *mut u8, mask: *mut u64, bit: u32, literal: *const u8) {
    // SAFETY: `literal` is the `Arc<str>` of a string constant in the
    // function being run, which the JIT keeps alive as long as its code.
    let text = unsafe { &*(literal as *const Arc<str>) };
    // SAFETY: the JIT passes an owned slot + its mask (see the `Const::Str` lowering).
    unsafe { jit_store_slot(slot, mask, bit, Value::str_shared(Arc::clone(text))) };
}

/// Builds an owned `Value::bytes` by copying `len` bytes from `*src` (the
/// bytes of the literal) into owned-heap spill slot `*slot`, setting bit
/// `bit` of `*mask`. Each evaluation makes a new buffer, so changing one
/// doesn't change the literal.
pub(super) extern "C" fn new_bytes(
    slot: *mut u8,
    mask: *mut u64,
    bit: u32,
    src: *const u8,
    len: u32,
) {
    // SAFETY: `src` points at the `len` bytes of a bytes constant in the
    // function being run, which the JIT keeps alive as long as its code.
    let bytes = unsafe { std::slice::from_raw_parts(src, len as usize) }.to_vec();
    // SAFETY: the JIT passes an owned slot + its mask (see `Const::Bytes`).
    unsafe { jit_store_slot(slot, mask, bit, Value::bytes(bytes)) };
}

/// Builds an owned scalar `Value` for a literal whose register holds heap
/// values, into owned-heap spill slot `*slot`, setting bit `bit` of `*mask`.
/// Matches what the interpreter builds for the same constant.
pub(super) extern "C" fn new_scalar(slot: *mut u8, mask: *mut u64, bit: u32, kind: u32, bits: i64) {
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
pub(super) extern "C" fn closure(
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
pub(super) extern "C" fn build_range(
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
pub(super) extern "C" fn store_captures(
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
pub(super) extern "C" fn clone_slot(slot: *mut u8, mask: *mut u64, bit: u32, src: *const u8) {
    let value = unsafe { (*(src as *const Value)).clone() };
    unsafe { jit_store_slot(slot, mask, bit, value) };
}

/// Drops every live owned-heap spill slot and clears the mask, on a
/// function exit path (return or raise).
///
/// # Safety
/// `spill_base` is the function's spill area of `slots` slots and `mask` its
/// liveness mask, one `u64` for each 64 slots; bit `i % 64` of word `i / 64`
/// set means slot `i` (at `spill_base + i * size_of::<Value>()`) holds an
/// initialised `Value`.
pub(super) extern "C" fn drop_values(spill_base: *mut u8, mask: *mut u64, slots: u32) {
    let size = std::mem::size_of::<Value>();
    for word_index in 0..slots.div_ceil(64) as usize {
        // SAFETY: the mask has a word for each 64 slots.
        let word = unsafe { mask.add(word_index) };
        let mut live = unsafe { *word };
        // Cleared first: no slot is dropped twice, whatever a `Drop` does.
        unsafe { *word = 0 };
        while live != 0 {
            let slot_index = word_index * 64 + live.trailing_zeros() as usize;
            live &= live - 1;
            let slot = unsafe { spill_base.add(slot_index * size) } as *mut Value;
            // A value's `Drop` can be a native type's own code: its panic
            // waits for the compiled function to return, and the other
            // slots are still dropped.
            guarded_infallible(|| unsafe { std::ptr::drop_in_place(slot) });
        }
    }
}
