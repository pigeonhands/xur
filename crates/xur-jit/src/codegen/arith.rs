//! Integer and float arithmetic, comparisons, shifts and casts.

use super::*;

/// Emits a zero-arg numeric intrinsic method on the native receiver `x`. The
/// conversions match Rust's `as` (the interpreter's semantics): `to_int` is
/// saturating with `NaN -> 0` (`fcvt_to_sint_sat`), `to_float` is exact for the
/// i64 range. `round` calls a helper because Cranelift's `nearest` rounds half
/// to even while the `Float::round` builtin rounds half away from zero.
pub(super) fn emit_numeric_intrinsic(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    method: &str,
    x: Value,
) -> Value {
    match method {
        "to_float" => b.ins().fcvt_from_sint(types::F64, x),
        "to_int" => b.ins().fcvt_to_sint_sat(types::I64, x),
        "floor" => b.ins().floor(x),
        "ceil" => b.ins().ceil(x),
        "abs" => b.ins().fabs(x),
        "sqrt" => b.ins().sqrt(x),
        "round" => {
            let call = b.ins().call(ctx.helper(Helper::Fround), &[x]);
            b.inst_results(call)[0]
        }
        _ => unreachable!("analysis restricts intrinsics"),
    }
}

/// Builds an `i128` constant from an arbitrary `i128` value (Cranelift's
/// `iconst` only takes i64 immediates, so split into low/high 64-bit halves and
/// recombine). Used for the cast range-check bounds, which include `u64::MAX`
/// (outside the i64 range).
pub(super) fn i128_const(b: &mut FunctionBuilder, v: i128) -> Value {
    let lo = b.ins().iconst(types::I64, (v as u128 as u64) as i64);
    let hi = b
        .ins()
        .iconst(types::I64, ((v as u128 >> 64) as u64) as i64);
    b.ins().iconcat(lo, hi)
}

/// Emits an `as` cast of the native integer `src` (type `src_ty`) to integer
/// kind `target`, reproducing `IntValue::as_type`'s checked semantics: the value
/// is range-checked against the target's range and, if it doesn't fit, the
/// function raises the interpreter's exact `` expected `{target}`, found {src} ``
/// error. The check runs in `i128` (which strictly contains every native int
/// range, so it is exact even at the `u64`/`i64` boundary); an in-range value is
/// `ireduce`d to the target width. Returns the converted value, held in the
/// target's native clif type.
pub(super) fn emit_int_cast(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    src: Value,
    src_ty: NativeTy,
    target: xur_bytecode::IntKind,
) -> Value {
    let tgt = crate::analysis::int_native_ty(target);
    // The target's inclusive range as `i128` bounds.
    let bits = tgt.bits();
    let (lo, hi): (i128, i128) = if tgt.is_signed() {
        (-(1i128 << (bits - 1)), (1i128 << (bits - 1)) - 1)
    } else {
        (0, (1i128 << bits) - 1)
    };
    let lo_v = i128_const(b, lo);
    let hi_v = i128_const(b, hi);
    // The source value widened to `i128` (exact, per the source's signedness).
    let v128 = if src_ty.is_signed() {
        b.ins().sextend(types::I128, src)
    } else {
        b.ins().uextend(types::I128, src)
    };
    let ge = b.ins().icmp(IntCC::SignedGreaterThanOrEqual, v128, lo_v);
    let le = b.ins().icmp(IntCC::SignedLessThanOrEqual, v128, hi_v);
    let in_range = b.ins().band(ge, le);

    let raise_block = b.create_block();
    let cont = b.create_block();
    b.ins().brif(in_range, cont, &[], raise_block, &[]);

    // Out of range: raise `` expected `{target}`, found {src} ``. The VM builds
    // the message from the target kind tag and the source value (printed per the
    // source's signedness, matching the interpreter's `IntValue` Display).
    b.switch_to_block(raise_block);
    let tag = b.ins().iconst(types::I32, target as u32 as i64);
    let src_bits = extend_to_i64(b, src, src_ty);
    let signed = b.ins().iconst(types::I8, src_ty.is_signed() as i64);
    b.ins().call(
        ctx.helper(Helper::RaiseCast),
        &[ctx.err_out, tag, src_bits, signed],
    );
    emit_error_return(b, ctx);

    b.switch_to_block(cont);
    // In range: the low `bits` of the i128 are exactly the value in the target
    // width.
    b.ins().ireduce(tgt.clif(), v128)
}

/// Emits an integer binary op at the operands' native width `ty` (`rhs_ty`
/// is the right operand's own type, which only a shift's count may differ
/// in). Arithmetic
/// and bitwise ops wrap at that width (Cranelift's ops on `I8`/`I16`/… do), and
/// signedness (`ty.is_signed()`) picks `sdiv`/`udiv`, `sshr`/`ushr`, and signed
/// vs unsigned comparisons. A comparison yields a 0/1 i64.
pub(super) fn emit_int_binary(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    op: BinOpKind,
    l: Value,
    r: Value,
    ty: NativeTy,
    rhs_ty: NativeTy,
) -> Value {
    let signed = ty.is_signed();
    match op {
        BinOpKind::Add => b.ins().iadd(l, r),
        BinOpKind::Sub => b.ins().isub(l, r),
        BinOpKind::Mul => b.ins().imul(l, r),
        BinOpKind::BitAnd => b.ins().band(l, r),
        BinOpKind::BitOr => b.ins().bor(l, r),
        BinOpKind::BitXor => b.ins().bxor(l, r),
        // Trapping/validating ops: a guard raises exactly as the interpreter
        // does, then the arithmetic runs on the safe path.
        BinOpKind::Div | BinOpKind::Rem => emit_div_rem(b, ctx, op, l, r, ty),
        BinOpKind::Shl | BinOpKind::Shr => emit_shift(b, ctx, op, l, r, ty, rhs_ty),
        BinOpKind::Eq
        | BinOpKind::Ne
        | BinOpKind::Lt
        | BinOpKind::Le
        | BinOpKind::Gt
        | BinOpKind::Ge => {
            let cc = match (op, signed) {
                (BinOpKind::Eq, _) => IntCC::Equal,
                (BinOpKind::Ne, _) => IntCC::NotEqual,
                (BinOpKind::Lt, true) => IntCC::SignedLessThan,
                (BinOpKind::Lt, false) => IntCC::UnsignedLessThan,
                (BinOpKind::Le, true) => IntCC::SignedLessThanOrEqual,
                (BinOpKind::Le, false) => IntCC::UnsignedLessThanOrEqual,
                (BinOpKind::Gt, true) => IntCC::SignedGreaterThan,
                (BinOpKind::Gt, false) => IntCC::UnsignedGreaterThan,
                (_, true) => IntCC::SignedGreaterThanOrEqual,
                (_, false) => IntCC::UnsignedGreaterThanOrEqual,
            };
            let bit = b.ins().icmp(cc, l, r);
            b.ins().uextend(types::I64, bit)
        }
        _ => unreachable!("analyze restricts the ops"),
    }
}

/// The signed minimum value of an integer width (`bits` ∈ {8,16,32,64}), as the
/// i64 immediate for an `iconst` of that width.
pub(super) fn signed_min(bits: u8) -> i64 {
    if bits >= 64 {
        i64::MIN
    } else {
        -(1i64 << (bits - 1))
    }
}

/// Emits an f64 binary op. Arithmetic (add/sub/mul/div) is IEEE and never traps.
/// `==`/`!=` follow IEEE (NaN compares unequal). The ordered comparisons match
/// the interpreter, which *raises* on a NaN operand rather than returning false,
/// so they guard the unordered case. The boolean result is a 0/1 i64.
pub(super) fn emit_float_binary(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    op: BinOpKind,
    l: Value,
    r: Value,
) -> Value {
    match op {
        BinOpKind::Add => b.ins().fadd(l, r),
        BinOpKind::Sub => b.ins().fsub(l, r),
        BinOpKind::Mul => b.ins().fmul(l, r),
        BinOpKind::Div => b.ins().fdiv(l, r),
        // No native `frem`; the helper is plain Rust `%` (so `% 0.0` is NaN,
        // matching the interpreter — no zero guard).
        BinOpKind::Rem => {
            let call = b.ins().call(ctx.helper(Helper::Frem), &[l, r]);
            b.inst_results(call)[0]
        }
        BinOpKind::Eq => {
            let bit = b.ins().fcmp(FloatCC::Equal, l, r);
            b.ins().uextend(types::I64, bit)
        }
        BinOpKind::Ne => {
            let bit = b.ins().fcmp(FloatCC::NotEqual, l, r);
            b.ins().uextend(types::I64, bit)
        }
        BinOpKind::Lt | BinOpKind::Le | BinOpKind::Gt | BinOpKind::Ge => {
            emit_float_ordered(b, ctx, op, l, r)
        }
        _ => unreachable!("float ops are restricted by analyze"),
    }
}

/// The error the interpreter raises when an ordered comparison hits a NaN.
pub(super) fn float_cmp_msg(op: BinOpKind) -> &'static str {
    match op {
        BinOpKind::Lt => "cannot apply `<` to float and float",
        BinOpKind::Le => "cannot apply `<=` to float and float",
        BinOpKind::Gt => "cannot apply `>` to float and float",
        _ => "cannot apply `>=` to float and float",
    }
}

/// Emits an ordered float comparison with the interpreter's NaN behaviour: if
/// either operand is NaN (the operands are *unordered*), raise; otherwise the
/// 0/1 i64 result of the comparison.
pub(super) fn emit_float_ordered(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    op: BinOpKind,
    l: Value,
    r: Value,
) -> Value {
    let unordered = b.ins().fcmp(FloatCC::Unordered, l, r);
    let raise_block = b.create_block();
    let cont = b.create_block();
    b.ins().brif(unordered, raise_block, &[], cont, &[]);

    b.switch_to_block(raise_block);
    emit_raise(b, ctx, float_cmp_msg(op));
    emit_error_return(b, ctx);

    b.switch_to_block(cont);
    let cc = match op {
        BinOpKind::Lt => FloatCC::LessThan,
        BinOpKind::Le => FloatCC::LessThanOrEqual,
        BinOpKind::Gt => FloatCC::GreaterThan,
        _ => FloatCC::GreaterThanOrEqual,
    };
    let bit = b.ins().fcmp(cc, l, r);
    b.ins().uextend(types::I64, bit)
}

/// Emits integer division or remainder at width `ty` with the interpreter's
/// semantics: a zero divisor raises "attempt to divide by zero"; for signed
/// division `MIN / -1` (and `% -1`) wrap instead of trapping (`MIN / -1 == MIN`,
/// `MIN % -1 == 0`). Unsigned division uses `udiv`/`urem` and has no such
/// overflow case.
pub(super) fn emit_div_rem(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    op: BinOpKind,
    lhs: Value,
    rhs: Value,
    ty: NativeTy,
) -> Value {
    let clif = ty.clif();
    // Guard the zero divisor (Cranelift's div/rem trap on it), at the op width.
    let zero = b.ins().iconst(clif, 0);
    let is_zero = b.ins().icmp(IntCC::Equal, rhs, zero);
    let raise_block = b.create_block();
    let cont = b.create_block();
    b.ins().brif(is_zero, raise_block, &[], cont, &[]);

    b.switch_to_block(raise_block);
    emit_raise(b, ctx, DIV_BY_ZERO_MSG);
    emit_error_return(b, ctx);

    b.switch_to_block(cont);
    if !ty.is_signed() {
        return match op {
            BinOpKind::Div => b.ins().udiv(lhs, rhs),
            _ => b.ins().urem(lhs, rhs),
        };
    }
    // Signed `sdiv`/`srem` also trap on `MIN / -1`; dividing by 1 in exactly
    // that case reproduces the interpreter's wrap without trapping.
    let min = b.ins().iconst(clif, signed_min(ty.bits()));
    let neg1 = b.ins().iconst(clif, -1);
    let lhs_is_min = b.ins().icmp(IntCC::Equal, lhs, min);
    let rhs_is_neg1 = b.ins().icmp(IntCC::Equal, rhs, neg1);
    let overflow = b.ins().band(lhs_is_min, rhs_is_neg1);
    let one = b.ins().iconst(clif, 1);
    let divisor = b.ins().select(overflow, one, rhs);
    match op {
        BinOpKind::Div => b.ins().sdiv(lhs, divisor),
        _ => b.ins().srem(lhs, divisor),
    }
}

/// Emits a left or right shift of a value of type `ty` by a count of type
/// `count_ty`, with the interpreter's semantics: a count that doesn't fit in
/// `u32` (negative or too large) raises "invalid shift amount: {count}";
/// otherwise the count is masked modulo the shifted value's bit width (which
/// Cranelift's shift ops do, matching Rust's `wrapping_shl`). `>>` is
/// arithmetic (`sshr`) for signed types, logical (`ushr`) for unsigned.
pub(super) fn emit_shift(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    op: BinOpKind,
    lhs: Value,
    count: Value,
    ty: NativeTy,
    count_ty: NativeTy,
) -> Value {
    // Extend the count to i64 (per its signedness) so the `> u32::MAX` guard,
    // which as an unsigned compare also catches negatives, matches
    // `IntValue::to_u32` for every width.
    let count_i64 = extend_to_i64(b, count, count_ty);
    let max_u32 = b.ins().iconst(types::I64, 0xFFFF_FFFF);
    let bad = b.ins().icmp(IntCC::UnsignedGreaterThan, count_i64, max_u32);
    let raise_block = b.create_block();
    let cont = b.create_block();
    b.ins().brif(bad, raise_block, &[], cont, &[]);

    b.switch_to_block(raise_block);
    emit_raise_int(b, ctx, BAD_SHIFT_MSG, count_i64);
    emit_error_return(b, ctx);

    b.switch_to_block(cont);
    match op {
        BinOpKind::Shl => b.ins().ishl(lhs, count),
        _ if ty.is_signed() => b.ins().sshr(lhs, count),
        _ => b.ins().ushr(lhs, count),
    }
}
