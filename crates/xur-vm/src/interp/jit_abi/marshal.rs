//! How values cross between compiled code and the VM: argument cells, result cells and owned slots.

use super::*;

/// The integer type a cell of `kind` holds, `None` for any other kind.
fn cell_int_kind(kind: CellKind) -> Option<IntKind> {
    match kind {
        CellKind::I8 => Some(IntKind::I8),
        CellKind::I16 => Some(IntKind::I16),
        CellKind::I32 => Some(IntKind::I32),
        CellKind::I64 => Some(IntKind::I64),
        CellKind::U8 => Some(IntKind::U8),
        CellKind::U16 => Some(IntKind::U16),
        CellKind::U32 => Some(IntKind::U32),
        CellKind::U64 => Some(IntKind::U64),
        CellKind::Isize => Some(IntKind::Isize),
        CellKind::Usize => Some(IntKind::Usize),
        CellKind::F32
        | CellKind::F64
        | CellKind::Bool
        | CellKind::Heap
        | CellKind::Unit
        | CellKind::UntypedInt => None,
    }
}

/// The kind the compiled code marked a cell with. A number that names none
/// is a fault in the compiler itself, never a program's doing: it stops the
/// process (no helper can read a cell it cannot name).
pub(super) fn cell_kind(tag: u32) -> CellKind {
    CellKind::from_repr(tag).unwrap_or_else(|| panic!("jit: no cell kind {tag}"))
}

/// Rebuilds a `Value` from a trampoline arg cell and the [`CellKind`] it is
/// marked with. A heap cell holds a `*const Value` borrowed from the live
/// frame, which we clone.
///
/// # Safety
/// A heap cell's `raw` must be a live `*const Value` (the JIT marks a cell
/// as heap only for a register typed `Heap`, borrowed from the frame).
pub(super) unsafe fn rebuild_value(raw: i64, tag: u32) -> Value {
    let kind = cell_kind(tag);
    if let Some(int) = cell_int_kind(kind) {
        // The cell is the integer extended by its own signedness, so its
        // low bits are the value whatever the width.
        let value = if int.is_signed() {
            raw as i128
        } else {
            (raw as u64) as i128
        };
        let bytes = match int {
            IntKind::I8 | IntKind::U8 => 1,
            IntKind::I16 | IntKind::U16 => 2,
            IntKind::I32 | IntKind::U32 => 4,
            IntKind::I64 | IntKind::U64 => 8,
            IntKind::Isize => return Value::Int(IntValue::Isize(raw as isize)),
            IntKind::Usize => return Value::Int(IntValue::Usize(raw as usize)),
        };
        return Value::Int(IntValue::wrap(value, int.is_signed(), bytes));
    }
    match kind {
        CellKind::F32 => Value::Float(xur_runtime::FloatValue::F32(
            f64::from_bits(raw as u64) as f32
        )),
        CellKind::F64 => Value::float(f64::from_bits(raw as u64)),
        CellKind::Bool => Value::Bool(raw != 0),
        CellKind::Unit => Value::Unit,
        CellKind::UntypedInt => Value::untyped_int(raw),
        // SAFETY: the caller guarantees a live borrowed `*const Value`.
        CellKind::Heap => unsafe { (*(raw as usize as *const Value)).clone() },
        CellKind::I8
        | CellKind::I16
        | CellKind::I32
        | CellKind::I64
        | CellKind::U8
        | CellKind::U16
        | CellKind::U32
        | CellKind::U64
        | CellKind::Isize
        | CellKind::Usize => unreachable!("integer kinds are rebuilt above"),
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

/// Calls `f` with the `n` argument `Value`s of a trampoline call, which a
/// call of few arguments keeps off the heap.
///
/// # Safety
/// As for [`rebuild_args`].
pub(super) unsafe fn with_args<R>(
    args: *const i64,
    kinds: *const u32,
    n: u32,
    f: impl FnOnce(&[Value]) -> R,
) -> R {
    const FEW: usize = 4;
    let mut few = [const { Value::Unit }; FEW];
    let Some(held) = few.get_mut(..n as usize) else {
        // SAFETY: by the caller's promise.
        return f(&unsafe { rebuild_args(args, kinds, n) });
    };
    for (i, value) in held.iter_mut().enumerate() {
        // SAFETY: by the caller's promise, as `i` is less than `n`.
        *value = unsafe { rebuild_value(*args.add(i), *kinds.add(i)) };
    }
    f(held)
}

/// The bits a cell of `kind` holds `value` as, or `None` when `value` is not
/// of that kind. Compiled code computes with a register at one fixed type,
/// so a value of another (a `u8` where it works in `i64`) cannot enter it:
/// the interpreter would compute at the value's own width. A float converts,
/// as it does wherever a float type is declared.
///
/// An integer literal with no type yet takes the register's, as it would
/// meeting a typed integer. `isize` and `usize` are held as the 64-bit types.
pub(super) fn native_bits(value: &Value, kind: CellKind) -> Option<i64> {
    match (value, kind) {
        (Value::Unit, CellKind::Unit) => Some(0),
        (Value::Bool(b), CellKind::Bool) => Some(*b as i64),
        // Compiled code works in `f32` only where one is declared, which
        // rounds.
        (Value::Float(float), CellKind::F32) => Some((float.as_f32() as f64).to_bits() as i64),
        (Value::Float(float), CellKind::F64) => Some(float.as_f64().to_bits() as i64),
        (Value::Int(int), kind) => {
            let held = cell_int_kind(kind)?;
            let same = match int.kind() {
                _ if int.is_untyped() => IntValue::as_type(int.to_i128(), held).is_some(),
                IntKind::Isize => matches!(held, IntKind::I64 | IntKind::Isize),
                IntKind::Usize => matches!(held, IntKind::U64 | IntKind::Usize),
                own => own == held,
            };
            same.then(|| int.to_i128() as i64)
        }
        _ => None,
    }
}

/// How a cell kind reads in an error.
fn cell_kind_name(kind: CellKind) -> &'static str {
    match cell_int_kind(kind) {
        Some(int) => int.name(),
        None => match kind {
            CellKind::F32 => "f32",
            CellKind::F64 => "f64",
            CellKind::Bool => "bool",
            CellKind::Unit => "()",
            CellKind::Heap => "value",
            _ => "integer",
        },
    }
}

/// The error for a `value` that isn't of the integer type it is declared as,
/// as the interpreter's check words it (but a struct or a native object is
/// only called that, its type's name being the interpreter's to know).
fn declared_type_error(value: &Value, declared: IntKind) -> RuntimeError {
    let found = match value {
        Value::Int(int) => int.to_string(),
        other => other.kind().to_owned(),
    };
    RuntimeError::of_kind(
        xur_runtime::RuntimeErrorKind::Type,
        format!("expected `{}`, found {found}", declared.name()),
    )
}

/// Writes `value` to the native cell `*result` as `result_kind` (a
/// [`ResultKind`]), converting an integer to the type it is declared as. The
/// error for a value of another kind goes to `*out`. Returns the `ok` flag.
pub(super) fn write_native_result(
    result: *mut i64,
    result_kind: u32,
    value: Value,
    out: *mut u8,
) -> u8 {
    let ResultKind {
        cell: kind,
        declared,
    } = ResultKind::from_abi(result_kind)
        .unwrap_or_else(|| panic!("jit: no result kind {result_kind}"));
    let bits = match (declared, &value) {
        (Some(declared), Value::Int(int)) => {
            IntValue::as_type(int.to_i128(), declared).map(|converted| converted.to_i128() as i64)
        }
        (Some(_), _) => None,
        (None, value) => native_bits(value, kind),
    };
    match (bits, declared) {
        (Some(bits), _) => {
            // SAFETY: `result` is the caller's result cell; it narrows the
            // bits to the register's width.
            unsafe { *result = bits };
            1
        }
        (None, Some(declared)) => {
            // SAFETY: a declared result's cell is followed by the start and
            // end of the declaration (see `ResultKind::declared`).
            let (start, end) = unsafe { (*result.add(1), *result.add(2)) };
            let place = Span::new(start as usize, end as usize);
            let error = declared_type_error(&value, declared).at(place);
            // SAFETY: `out` is the caller's result slot; it leaves at once.
            unsafe { (out as *mut RunResult<Value>).write(Err(error)) };
            0
        }
        (None, None) => {
            let error = RuntimeError::of_kind(
                xur_runtime::RuntimeErrorKind::Type,
                format!(
                    "compiled code holds this value as `{}`, found `{}`; declare its type, or \
                     mark the function `#[jit(never)]`",
                    cell_kind_name(kind),
                    match &value {
                        Value::Int(int) if !int.is_untyped() => int.kind().name(),
                        Value::Float(xur_runtime::FloatValue::F32(_)) => "f32",
                        Value::Float(xur_runtime::FloatValue::F64(_)) => "f64",
                        other => other.kind(),
                    },
                ),
            );
            // SAFETY: `out` is the caller's result slot; it leaves at once.
            unsafe { (out as *mut RunResult<Value>).write(Err(error)) };
            0
        }
    }
}

/// Where slot `bit` is in a function's liveness mask at `mask`: its word,
/// and its bit there.
///
/// # Safety
/// `mask` points at the mask of a function with more than `bit` slots: one
/// `u64` for each 64 of them.
pub(super) unsafe fn mask_bit(mask: *mut u64, bit: u32) -> (*mut u64, u64) {
    // SAFETY: the mask has a word for slot `bit`, by the caller's promise.
    (unsafe { mask.add((bit / 64) as usize) }, 1u64 << (bit % 64))
}

/// Stores `value` into owned-heap spill slot `*slot`, dropping any live
/// prior value there, and sets bit `bit` of the mask at `mask`. All the
/// kernel's `Value` construction/drop happens here and in [`drop_values`],
/// never in the compiled code.
///
/// # Safety
/// `slot` points at a `Value`-sized, `Value`-aligned cell and `mask` at the
/// function's liveness mask (see [`mask_bit`]); if bit `bit` of it is set,
/// `*slot` holds an initialised `Value`.
pub(super) unsafe fn jit_store_slot(slot: *mut u8, mask: *mut u64, bit: u32, value: Value) {
    let slot = slot as *mut Value;
    // SAFETY: `mask` is the function's mask and `bit` one of its slots.
    let (word, bitmask) = unsafe { mask_bit(mask, bit) };
    let m = unsafe { *word };
    if m & bitmask != 0 {
        // Marked empty while the old value drops: its `Drop` can panic.
        unsafe { *word = m & !bitmask };
        guarded_infallible(|| unsafe { std::ptr::drop_in_place(slot) });
    }
    unsafe { std::ptr::write(slot, value) };
    unsafe { *word = m | bitmask };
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
