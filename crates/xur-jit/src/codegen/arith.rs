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
    if tgt == src_ty {
        return src;
    }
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
    let tag = match ctx.named_kind {
        Some(kind) => b.use_var(kind),
        None => int_kind_tag(b, target),
    };
    let src_bits = extend_to_i64(b, src, src_ty);
    let signed = b.ins().iconst(types::I8, src_ty.is_signed() as i64);
    b.ins().call(
        ctx.helper(Helper::RaiseCast),
        &[ctx.interp, ctx.err_out, tag, src_bits, signed],
    );
    emit_error_return(b, ctx);

    b.switch_to_block(cont);
    // In range: the low `bits` of the i128 are exactly the value in the target
    // width.
    b.ins().ireduce(tgt.clif(), v128)
}

/// `kind` as the number an error for a value that isn't of it is given.
pub(super) fn int_kind_tag(b: &mut FunctionBuilder, kind: IntKind) -> Value {
    b.ins().iconst(types::I32, kind as u32 as i64)
}

/// The integer literal `value` as a constant of type `ty`, which holds it.
pub(super) fn int_const(b: &mut FunctionBuilder, ty: NativeTy, value: i64) -> Value {
    let wide = b.ins().iconst(types::I64, value);
    if ty.bits() == 64 {
        wide
    } else {
        b.ins().ireduce(ty.clif(), wide)
    }
}

/// Emits the conversion `cast`: an integer checked to fit the type, a float
/// rounded to it.
pub(super) fn emit_cast(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    vars: &[Variable],
    cast: Cast,
) -> Value {
    let from = ctx.ty(cast.src);
    let ctx = InnerCtx {
        span: cast.check,
        ..ctx
    };
    match cast.target {
        CastTarget::Int(kind) if ctx.untyped_ints.contains(&(cast.src.0 as usize)) => {
            emit_untyped_as(b, ctx, vars, cast.src, kind)
        }
        CastTarget::Int(kind) => {
            let src = b.use_var(vars[cast.src.0 as usize]);
            emit_int_cast(b, ctx, src, from, kind)
        }
        CastTarget::Float(_) => {
            let src = b.use_var(vars[cast.src.0 as usize]);
            emit_float_cast(b, src, from, cast.target.native_ty())
        }
    }
}

/// The float `value` of type `from` as one of type `to`.
fn emit_float_cast(b: &mut FunctionBuilder, value: Value, from: NativeTy, to: NativeTy) -> Value {
    match (from, to) {
        (NativeTy::F32, NativeTy::F64) => b.ins().fpromote(types::F64, value),
        (NativeTy::F64, NativeTy::F32) => b.ins().fdemote(types::F32, value),
        _ => value,
    }
}

/// The untyped integer in `reg` given the type `kind`, raising if it doesn't
/// fit.
pub(super) fn emit_untyped_as(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    vars: &[Variable],
    reg: Reg,
    kind: xur_bytecode::IntKind,
) -> Value {
    let ty = crate::analysis::int_native_ty(kind);
    if let Some(&literal) = ctx.int_literals.get(&(reg.0 as usize))
        && ty.holds(literal)
    {
        return int_const(b, ty, literal);
    }
    let value = b.use_var(vars[reg.0 as usize]);
    emit_int_cast(b, ctx, value, NativeTy::I64, kind)
}

/// Emits a binary op on two native operands, brought to the type they are
/// computed or compared as (see [`operands_type`](crate::untyped_ints)).
pub(super) fn emit_native_binary(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    vars: &[Variable],
    op: BinOpKind,
    lhs: Reg,
    rhs: Reg,
) -> Value {
    let (lhs_ty, rhs_ty) = (ctx.ty(lhs), ctx.ty(rhs));
    let shift = matches!(op, BinOpKind::Shl | BinOpKind::Shr);
    if lhs_ty == rhs_ty || shift {
        let l = b.use_var(vars[lhs.0 as usize]);
        let r = b.use_var(vars[rhs.0 as usize]);
        return if lhs_ty.is_float() {
            emit_float_binary(b, ctx, op, l, r)
        } else {
            emit_int_binary(b, ctx, op, l, r, lhs_ty, rhs_ty)
        };
    }
    let ty = crate::untyped_ints::operands_type(ctx.types, ctx.untyped_ints, lhs, rhs)
        .expect("analysis checks that the operands share a type");
    if ty.is_float() {
        let l = b.use_var(vars[lhs.0 as usize]);
        let l = emit_float_cast(b, l, lhs_ty, ty);
        let r = b.use_var(vars[rhs.0 as usize]);
        let r = emit_float_cast(b, r, rhs_ty, ty);
        return emit_float_binary(b, ctx, op, l, r);
    }
    // One operand is an untyped integer, in an `i64` register.
    let fits = |reg: Reg| {
        ctx.ty(reg) == ty
            || ctx
                .int_literals
                .get(&(reg.0 as usize))
                .is_some_and(|&literal| ty.holds(literal))
    };
    if crate::analysis::is_comparison(op) && !(fits(lhs) && fits(rhs)) {
        // Compared as numbers, whatever the type of either.
        let l = b.use_var(vars[lhs.0 as usize]);
        let r = b.use_var(vars[rhs.0 as usize]);
        if ty.widens_to_i64() {
            let l = extend_to_i64(b, l, lhs_ty);
            let r = extend_to_i64(b, r, rhs_ty);
            return emit_int_binary(b, ctx, op, l, r, NativeTy::I64, NativeTy::I64);
        }
        return emit_mixed_sign_comparison(b, op, (l, lhs_ty), (r, rhs_ty));
    }
    let typed = if ctx.untyped_ints.contains(&(lhs.0 as usize)) {
        rhs
    } else {
        lhs
    };
    let mut ctx = ctx;
    let kind = match ty {
        NativeTy::I8 => IntKind::I8,
        NativeTy::I16 => IntKind::I16,
        NativeTy::I32 => IntKind::I32,
        NativeTy::U8 => IntKind::U8,
        NativeTy::U16 => IntKind::U16,
        NativeTy::U32 => IntKind::U32,
        NativeTy::U64 => match ctx.unsigned_64_kinds.kind(typed) {
            UnsignedKind::Known(kind) => kind,
            UnsignedKind::Changing => {
                ctx.named_kind = ctx.changing_kinds.get(&(typed.0 as usize)).copied();
                IntKind::U64
            }
            // Analysis lets only a literal that fits through here.
            UnsignedKind::Unknown => IntKind::U64,
        },
        NativeTy::I64 => IntKind::I64,
        NativeTy::F32 | NativeTy::F64 | NativeTy::Bool | NativeTy::Unit | NativeTy::Heap => {
            unreachable!("the operands are integers")
        }
    };
    let mut operand = |reg: Reg| {
        if ctx.untyped_ints.contains(&(reg.0 as usize)) {
            emit_untyped_as(b, ctx, vars, reg, kind)
        } else {
            b.use_var(vars[reg.0 as usize])
        }
    };
    let (l, r) = (operand(lhs), operand(rhs));
    emit_int_binary(b, ctx, op, l, r, ty, ty)
}

/// Compares two integers of any types as the numbers they are, in `i128`,
/// which holds them all.
fn emit_mixed_sign_comparison(
    b: &mut FunctionBuilder,
    op: BinOpKind,
    lhs: (Value, NativeTy),
    rhs: (Value, NativeTy),
) -> Value {
    let mut wide = |(value, ty): (Value, NativeTy)| {
        if ty.is_signed() {
            b.ins().sextend(types::I128, value)
        } else {
            b.ins().uextend(types::I128, value)
        }
    };
    let (l, r) = (wide(lhs), wide(rhs));
    let bit = b.ins().icmp(int_condition(op, true), l, r);
    b.ins().uextend(types::I64, bit)
}

/// The condition a comparison of integers tests.
fn int_condition(op: BinOpKind, signed: bool) -> IntCC {
    match (op, signed) {
        (BinOpKind::Eq, _) => IntCC::Equal,
        (BinOpKind::Ne, _) => IntCC::NotEqual,
        (BinOpKind::Lt, true) => IntCC::SignedLessThan,
        (BinOpKind::Lt, false) => IntCC::UnsignedLessThan,
        (BinOpKind::Le, true) => IntCC::SignedLessThanOrEqual,
        (BinOpKind::Le, false) => IntCC::UnsignedLessThanOrEqual,
        (BinOpKind::Gt, true) => IntCC::SignedGreaterThan,
        (BinOpKind::Gt, false) => IntCC::UnsignedGreaterThan,
        (BinOpKind::Ge, true) => IntCC::SignedGreaterThanOrEqual,
        (BinOpKind::Ge, false) => IntCC::UnsignedGreaterThanOrEqual,
        (other, _) => unreachable!("{other:?} is no comparison"),
    }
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
            let cc = int_condition(op, signed);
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
    emit_raise(b, ctx, Raised::FloatCompare, None, op as u32);
    emit_error_return(b, ctx);

    b.switch_to_block(cont);
    let cc = match op {
        BinOpKind::Lt => FloatCC::LessThan,
        BinOpKind::Le => FloatCC::LessThanOrEqual,
        BinOpKind::Gt => FloatCC::GreaterThan,
        BinOpKind::Ge => FloatCC::GreaterThanOrEqual,
        other => unreachable!("{other:?} is no ordered comparison"),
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
    emit_raise(b, ctx, Raised::DivideByZero, None, 0);
    emit_error_return(b, ctx);

    b.switch_to_block(cont);
    if !ty.is_signed() {
        return match op {
            BinOpKind::Div => b.ins().udiv(lhs, rhs),
            BinOpKind::Rem => b.ins().urem(lhs, rhs),
            other => unreachable!("{other:?} is no division"),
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
        BinOpKind::Rem => b.ins().srem(lhs, divisor),
        other => unreachable!("{other:?} is no division"),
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
    emit_raise(b, ctx, Raised::ShiftAmount, Some(count_i64), count_ty.tag());
    emit_error_return(b, ctx);

    b.switch_to_block(cont);
    match op {
        BinOpKind::Shl => b.ins().ishl(lhs, count),
        BinOpKind::Shr if ty.is_signed() => b.ins().sshr(lhs, count),
        BinOpKind::Shr => b.ins().ushr(lhs, count),
        other => unreachable!("{other:?} is no shift"),
    }
}
