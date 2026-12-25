//! Pattern predicates, float helpers and the call-depth guard.

use xur_runtime::Pointee;

use super::*;

/// Pattern-match predicates. Each tests a borrowed `*const Value` and returns
/// its 0/1 result directly (infallible), delegating to the shared `Interp`
/// method the interpreter also uses.
///
/// # Safety
/// `interp` is the live `*mut Interp`; `value` is a live borrowed `*const Value`
/// (a frame register or a live spill slot). Only shared access is taken.
pub(super) extern "C" fn is_ctor(interp: *const u8, value: *const u8, ctor: u32) -> u8 {
    let interp = unsafe { &*(interp as *const Interp) };
    let value = unsafe { &*(value as *const Value) };
    interp.is_ctor(value, DefId::from_u32(ctor)) as u8
}

/// See [`is_ctor`]. # Safety: as in [`is_ctor`].
pub(super) extern "C" fn is_tuple(interp: *const u8, value: *const u8, len: u32) -> u8 {
    let interp = unsafe { &*(interp as *const Interp) };
    let value = unsafe { &*(value as *const Value) };
    interp.is_tuple(value, len) as u8
}

/// See [`is_ctor`]. # Safety: as in [`is_ctor`].
pub(super) extern "C" fn is_list(
    interp: *const u8,
    value: *const u8,
    len: u32,
    at_least: u8,
) -> u8 {
    let interp = unsafe { &*(interp as *const Interp) };
    let value = unsafe { &*(value as *const Value) };
    interp.is_list(value, len, at_least != 0) as u8
}

/// See [`is_ctor`]; `variant` is a `Symbol` id, used only when `has_variant`
/// != 0. # Safety: as in [`is_ctor`].
pub(super) extern "C" fn is_record(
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
pub(super) extern "C" fn record_arity(interp: *const u8, value: *const u8, len: u32) -> u8 {
    let interp = unsafe { &*(interp as *const Interp) };
    let value = unsafe { &*(value as *const Value) };
    interp.record_arity(value, len) as u8
}

/// The address `value` holds if it is a pointer to the struct `def`, or 0,
/// which is no address a field can be read at.
///
/// # Safety
/// `value` is a live borrowed `*const Value`.
pub(super) extern "C" fn pointer_to(value: *const u8, def: u32) -> u64 {
    match unsafe { &*(value as *const Value) } {
        Value::Ptr(pointer) if pointer.pointee == Pointee::Struct(DefId::from_u32(def)) => {
            pointer.address
        }
        _ => 0,
    }
}

/// Rounds `x` half away from zero, matching the `Float::round` builtin
/// (Rust `f64::round`). Cranelift's `nearest` rounds half to even, so the
/// JIT emits a call to this for `x.round()`.
pub(super) extern "C" fn fround(x: f64) -> f64 {
    x.round()
}

/// The float remainder `a % b`, matching the interpreter's `%` on floats
/// (`% 0.0` is NaN, no raise). Cranelift has no native `frem`, so the JIT
/// emits a call to this.
pub(super) extern "C" fn frem(a: f64, b: f64) -> f64 {
    a % b
}

/// Where compiled code finds the fields [`enter`] and [`exit`] work on, to
/// count a call in and out itself: it calls `enter` only when a call must
/// not run, for the error.
pub(crate) fn interp_layout() -> xur_jit::InterpLayout {
    use std::mem::offset_of;
    // The stop request is read through the reference as one byte.
    const _: () = assert!(std::mem::size_of::<std::sync::atomic::AtomicBool>() == 1);
    xur_jit::InterpLayout {
        depth_offset: offset_of!(Interp<'_>, depth) as u32,
        max_depth_offset: offset_of!(Interp<'_>, max_call_depth) as u32,
        interrupt_flag_offset: offset_of!(Interp<'_>, interrupted) as u32,
    }
}

/// Enters a compiled activation: bumps the recursion-depth counter, or (on
/// overflow) writes the "nested too deep" error to `err_out` and returns 0
/// without bumping (so no matching [`exit`] is owed). This is the sole depth
/// guard for compiled code, including native-to-native recursion.
pub(super) extern "C" fn enter(interp: *mut u8, err_out: *mut u8) -> u8 {
    guarded(err_out, 0, || {
        // SAFETY: the VM passes a live `*mut Interp`, not otherwise borrowed
        // during the compiled call.
        let interp = unsafe { &mut *(interp as *mut Interp) };
        // As the interpreter does on entering a function.
        if let Err(stopped) = interp.poll_interrupt() {
            // SAFETY: as for the depth error below.
            unsafe { (err_out as *mut RunResult<Value>).write(Err(stopped)) };
            return 0;
        }
        let max_call_depth = interp.max_call_depth;
        if interp.depth >= max_call_depth {
            // SAFETY: `err_out` is the result slot; the compiled code returns at
            // once after a 0, so it is written exactly once.
            unsafe {
                (err_out as *mut RunResult<Value>)
                    .write(Err(crate::interp::depth_exceeded(max_call_depth)));
            };
            0
        } else {
            interp.depth += 1;
            1
        }
    })
}

/// The address of the byte that is non-zero once the program has been asked
/// to stop. It is the VM's, so it outlives every call into compiled code.
pub(super) extern "C" fn interrupt_flag(interp: *mut u8) -> *const u8 {
    // SAFETY: the VM passes a live `*mut Interp`; only shared access is taken.
    let interp = unsafe { &*(interp as *const Interp) };
    interp.interrupted.as_ptr().cast_const().cast()
}

/// Raises the error of a program that was asked to stop.
pub(super) extern "C" fn interrupted(out: *mut u8) {
    // SAFETY: `out` is the result slot; the compiled code leaves right after,
    // so it is written exactly once.
    unsafe { (out as *mut RunResult<Value>).write(Err(crate::interrupt::interrupted())) };
}

/// Leaves a compiled activation: drops the recursion-depth counter. Called
/// on every return path of an inner function that successfully [`enter`]ed.
pub(super) extern "C" fn exit(interp: *mut u8) {
    // SAFETY: as in `enter`.
    let interp = unsafe { &mut *(interp as *mut Interp) };
    interp.depth -= 1;
}
