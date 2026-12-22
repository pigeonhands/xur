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

/// Reconstructs the `&str` the compiled code passed as `(ptr, len)`.
///
/// # Safety
/// `ptr`/`len` must describe a live, valid-UTF-8 byte range. The JIT only
/// emits `&'static str` literals from its own rodata, so this holds.
pub(super) unsafe fn message<'a>(ptr: *const u8, len: usize) -> &'a str {
    // SAFETY: guaranteed by the caller (the JIT passes a `&'static str`).
    unsafe { std::str::from_utf8_unchecked(std::slice::from_raw_parts(ptr, len)) }
}

/// Writes `Err(RuntimeError::new(msg))` into the result slot. `msg` is a
/// `(ptr, len)` pair into the JIT's rodata (see [`message`]).
pub(super) extern "C" fn raise(out: *mut u8, ptr: *const u8, len: usize) {
    // SAFETY: `out` is the uninitialized result slot; the compiled code
    // returns immediately after this, so it is initialized exactly once.
    let msg = unsafe { message(ptr, len) };
    unsafe { (out as *mut RunResult<Value>).write(Err(RuntimeError::new(msg))) };
}

/// Like [`raise`] but appends `": {n}"`, reproducing messages that quote a
/// runtime value (e.g. `"invalid shift amount: {n}"`).
pub(super) extern "C" fn raise_int(out: *mut u8, ptr: *const u8, len: usize, n: i64) {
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
pub(super) extern "C" fn raise_cast(out: *mut u8, target_tag: u32, n: i64, src_signed: u8) {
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

/// A borrowed `*const Value` for frame register `reg`, for a heap receiver/
/// arg the compiled code forwards opaquely. Valid while the frame lives (the
/// whole compiled call); the compiled code only hands it to helpers.
pub(super) extern "C" fn reg_value_ptr(frame: *mut u8, reg: u32) -> *const Value {
    // SAFETY: as in `reg_i64`.
    let frame = unsafe { &*(frame as *const Frame) };
    &frame.regs[reg as usize]
}
