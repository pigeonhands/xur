//! Reading a call's registers and writing its result or error.

use super::*;

/// Reads register `reg`'s integer as its raw `i64` bit pattern — the value
/// for `i64` and narrower, the low 64 bits for `u64`/`usize`. The compiled
/// code narrows it to the parameter's width. A non-int (which shouldn't
/// occur) reads as 0.
pub(super) extern "C" fn reg_i64(frame: *mut u8, reg: u32) -> i64 {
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
pub(super) extern "C" fn reg_f64(frame: *mut u8, reg: u32) -> f64 {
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
pub(super) extern "C" fn return_int(out: *mut u8, bits: i64, byte_width: u32, signed: u8) {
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
pub(super) extern "C" fn return_untyped_int(out: *mut u8, bits: i64) {
    // SAFETY: as in `return_int`.
    unsafe { (out as *mut RunResult<Value>).write(Ok(Value::untyped_int(bits))) };
}

/// Writes `Ok(Value::float(v))` into the uninitialized result slot.
pub(super) extern "C" fn return_float(out: *mut u8, v: f64) {
    // SAFETY: as in `return_int`.
    unsafe { (out as *mut RunResult<Value>).write(Ok(Value::float(v))) };
}

/// Writes `Ok(Value::Float(FloatValue::F32(v)))` into the result slot.
pub(super) extern "C" fn return_f32(out: *mut u8, v: f32) {
    // SAFETY: as in `return_int`.
    unsafe {
        (out as *mut RunResult<Value>).write(Ok(Value::Float(xur_runtime::FloatValue::F32(v))));
    };
}

/// Writes `Ok(Value::Bool(v != 0))` into the result slot (the JIT holds a
/// bool as a 0/1 i64, but it must box as `Value::Bool`).
pub(super) extern "C" fn return_bool(out: *mut u8, v: i64) {
    // SAFETY: as in `return_int`.
    unsafe { (out as *mut RunResult<Value>).write(Ok(Value::Bool(v != 0))) };
}

/// Writes `Ok(Value::Unit)` into the result slot, for a function returning `()`.
pub(super) extern "C" fn return_unit(out: *mut u8) {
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
pub(super) extern "C" fn return_value(out: *mut u8, value_ptr: *const u8) {
    let value = unsafe { (*(value_ptr as *const Value)).clone() };
    unsafe { (out as *mut RunResult<Value>).write(Ok(value)) };
}

/// Raises an error the compiled code detected itself: `error` is a
/// [`Raised`](xur_jit::Raised), built by the function the interpreter raises
/// it with, so the two agree on its message and kind.
pub(super) extern "C" fn raise(interp: *mut u8, out: *mut u8, error: u32, value: i64, detail: u32) {
    use xur_jit::Raised;
    // SAFETY: `interp` is the live `*mut Interp`; only shared access is taken.
    let interp = unsafe { &*(interp as *const Interp) };
    let error = match Raised::from_repr(error) {
        Some(Raised::DivideByZero) => crate::ops::division_by_zero(),
        // SAFETY: a shift's count is a native integer, never a heap cell.
        Some(Raised::ShiftAmount) => match unsafe { rebuild_value(value, detail) } {
            Value::Int(count) => crate::ops::invalid_shift_amount(count),
            other => RuntimeError::new(format!("jit: a shift count of kind {}", other.kind())),
        },
        // The interpreter's own error for comparing a NaN.
        Some(Raised::FloatCompare) => xur_bytecode::BinOpKind::from_repr(detail)
            .and_then(|op| {
                let nan = Value::float(f64::NAN);
                interp.binary(op, &nan, &nan).err()
            })
            .unwrap_or_else(|| RuntimeError::new(format!("jit: bad comparison {detail}"))),
        // SAFETY: a range bound is a native integer, never a heap cell.
        Some(Raised::RangeBound) => match unsafe { rebuild_value(value, detail) } {
            Value::Int(bound) => crate::interp::exec::range_bound_too_large(bound),
            other => RuntimeError::new(format!("jit: a range bound of kind {}", other.kind())),
        },
        Some(Raised::NoMatch) => crate::interp::exec::no_pattern_matched(),
        Some(Raised::Unreachable) => crate::interp::exec::reached_unreachable(),
        None => RuntimeError::new(format!("jit: unknown error {error}")),
    };
    // SAFETY: `out` is the uninitialized result slot; the compiled code
    // leaves right after this, so it is initialized exactly once.
    unsafe { (out as *mut RunResult<Value>).write(Err(error)) };
}

/// Records `start..end` as where the error in `*out` happened, unless it has
/// a place already: what the interpreter does as an error leaves each
/// instruction.
pub(super) extern "C" fn error_at(out: *mut u8, start: i64, end: i64) {
    // SAFETY: the compiled code calls this only on an error path, after the
    // helper or callee that failed wrote its `Err` to `*out`.
    let out = unsafe { &mut *(out as *mut RunResult<Value>) };
    if let Err(error) = out {
        let span = Span::new(start as usize, end as usize);
        let located = std::mem::replace(error, RuntimeError::new("")).at(span);
        *error = located;
    }
}

/// Raises the error of an out-of-range `as` cast to the integer type
/// `target_tag` (its `IntKind` discriminant, `isize`/`usize` kept distinct so
/// the message names the exact target). `n` is the source value's bits, read
/// as signed iff `src_signed` != 0.
pub(super) extern "C" fn raise_cast(
    interp: *mut u8,
    out: *mut u8,
    target_tag: u32,
    n: i64,
    src_signed: u8,
) {
    // SAFETY: `interp` is the live `*mut Interp`; only shared access is taken.
    let interp = unsafe { &*(interp as *const Interp) };
    let found: i128 = if src_signed != 0 {
        n as i128
    } else {
        (n as u64) as i128
    };
    let source = Value::Int(xur_runtime::IntValue::wrap(found, src_signed != 0, 8));
    let error = match xur_bytecode::IntKind::from_repr(target_tag) {
        Some(target) => {
            let target = xur_bytecode::RtType::Prim(xur_bytecode::PrimTy::Int(target));
            interp.type_error(&source, &target)
        }
        None => RuntimeError::new(format!("jit: bad cast target {target_tag}")),
    };
    // SAFETY: `out` is the uninitialised result slot; the compiled code
    // leaves right after, so it is written exactly once.
    unsafe { (out as *mut RunResult<Value>).write(Err(error)) };
}

/// A borrowed `*const Value` for frame register `reg`, for a heap receiver/
/// arg the compiled code forwards opaquely. Valid while the frame lives (the
/// whole compiled call); the compiled code only hands it to helpers.
pub(super) extern "C" fn reg_value_ptr(frame: *mut u8, reg: u32) -> *const Value {
    // SAFETY: as in `reg_i64`.
    let frame = unsafe { &*(frame as *const Frame) };
    &frame.regs[reg as usize]
}
