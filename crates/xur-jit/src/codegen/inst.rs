//! Lowering one bytecode instruction.

use super::*;

/// `value`, an integer of type `ty`, as an i64: sign-extended if `ty` is
/// signed, zero-extended if not, and unchanged if it already is 64 bits.
pub(super) fn widen_to_i64(b: &mut FunctionBuilder, value: Value, ty: NativeTy) -> Value {
    match ty.bits() {
        64 => value,
        _ if ty.is_signed() => b.ins().sextend(types::I64, value),
        _ => b.ins().uextend(types::I64, value),
    }
}

/// Builds a scalar literal as an owned `Value` in `dst`'s spill slot, for a
/// literal whose register holds heap values (see [`Helper::NewScalar`]).
pub(super) fn emit_heap_scalar_const(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    vars: &[Variable],
    dst: Reg,
    value: &Constant,
) {
    let (kind, bits) = match value {
        Constant::Unit => (ScalarConst::Unit, 0),
        Constant::Bool(x) => (ScalarConst::Bool, *x as i64),
        Constant::Int(n) => (ScalarConst::Int, *n),
        Constant::Float(f) => (ScalarConst::Float, f.to_bits() as i64),
        Constant::Str(_) | Constant::Bytes(_) => {
            unreachable!("string and bytes literals have their own helpers")
        }
        Constant::UInt(_) => unreachable!("the analysis rejects literals above `i64::MAX`"),
    };
    let heap = ctx
        .heap
        .expect("a heap scalar const implies an owned-heap spill area");
    let bit = heap.slots[dst.0 as usize].expect("a heap scalar const dst is an owned slot");
    let slot_ptr = b.use_var(vars[dst.0 as usize]);
    let bit_v = b.ins().iconst(types::I32, bit as i64);
    let kind_v = b.ins().iconst(types::I32, kind as i64);
    let bits_v = b.ins().iconst(types::I64, bits);
    b.ins().call(
        ctx.helper(Helper::NewScalar),
        &[slot_ptr, heap.mask, bit_v, kind_v, bits_v],
    );
}

pub(super) fn translate_inst(
    b: &mut FunctionBuilder,
    kind: &InstKind,
    vars: &[Variable],
    ctx: InnerCtx<'_>,
) {
    match kind {
        // A callee the compiler can't fetch: never one compiled with this
        // function, so the call goes through the VM.
        InstKind::CallStatic { dst, def, args, .. } => {
            emit_call(b, ctx, vars, *dst, def.as_u32(), args, true)
        }
        InstKind::Const { dst, value } => match value {
            // A string literal is an owned heap value: build it into this
            // register's spill slot (interned to a `Symbol`, so its bytes are
            // `'static` — the bytecode's `Arc<str>` may not outlive the code).
            Constant::Str(s) => {
                let heap = ctx
                    .heap
                    .expect("a Str const implies an owned-heap spill area");
                let bit = heap.slots[dst.0 as usize].expect("a Str const dst is an owned slot");
                let slot_ptr = b.use_var(vars[dst.0 as usize]);
                let sym_v = b
                    .ins()
                    .iconst(types::I32, Symbol::intern(s).as_u32() as i64);
                let bit_v = b.ins().iconst(types::I32, bit as i64);
                b.ins().call(
                    ctx.helper(Helper::NewStr),
                    &[slot_ptr, heap.mask, bit_v, sym_v],
                );
            }
            // A bytes literal is an owned heap value. Its bytes are compile-time
            // constants, so emit them as immediate stores into a stack buffer and
            // have the VM copy them out — no pointer into the bytecode's `Arc`
            // (which may not outlive the code), no rodata data object.
            Constant::Bytes(bytes) => {
                let heap = ctx
                    .heap
                    .expect("a Bytes const implies an owned-heap spill area");
                let bit = heap.slots[dst.0 as usize].expect("a Bytes const dst is an owned slot");
                let slot_ptr = b.use_var(vars[dst.0 as usize]);
                let buf = b.create_sized_stack_slot(StackSlotData::new(
                    StackSlotKind::ExplicitSlot,
                    bytes.len().max(1) as u32,
                    0,
                ));
                for (i, &byte) in bytes.iter().enumerate() {
                    let v = b.ins().iconst(types::I8, byte as i64);
                    b.ins().stack_store(ctx.ptr_ty, v, buf, i as i32);
                }
                let buf_ptr = b.ins().stack_addr(ctx.ptr_ty, buf, 0);
                let bit_v = b.ins().iconst(types::I32, bit as i64);
                let len_v = b.ins().iconst(types::I32, bytes.len() as i64);
                b.ins().call(
                    ctx.helper(Helper::NewBytes),
                    &[slot_ptr, heap.mask, bit_v, buf_ptr, len_v],
                );
            }
            // A scalar literal in a heap register: build the `Value` the
            // interpreter would into the register's owned slot.
            Constant::Unit | Constant::Bool(_) | Constant::Int(_) | Constant::Float(_)
                if ctx.ty(*dst).is_heap() =>
            {
                emit_heap_scalar_const(b, ctx, vars, *dst, value)
            }
            _ => {
                let v = match value {
                    Constant::Float(f) => b.ins().f64const(*f),
                    // An integer literal's register may now be any int width
                    // (its type was inferred from how the literal is used, not
                    // fixed at i64). Emit the value at i64 and narrow it to the
                    // register's clif type so it matches the variable Cranelift
                    // declared for it.
                    Constant::Int(n) => {
                        let wide = b.ins().iconst(types::I64, *n);
                        match ctx.types[dst.0 as usize].clif() {
                            t if t == types::I64 => wide,
                            t => b.ins().ireduce(t, wide),
                        }
                    }
                    Constant::Bool(x) => b.ins().iconst(types::I64, *x as i64),
                    // Unit is a dead placeholder here; 0 is never read as a value.
                    _ => b.ins().iconst(types::I64, 0),
                };
                b.def_var(vars[dst.0 as usize], v);
            }
        },
        InstKind::Copy { dst, src } => {
            if let Some(cast) = ctx.casts.get(&dst.0) {
                // The dst of an `as` cast (this `Copy` is immediately followed by
                // its `CheckType`): lower the pair as one checked int→int
                // conversion. `cast.src == *src`; read it, range-check, convert.
                let src_val = b.use_var(vars[cast.src.0 as usize]);
                let converted = emit_int_cast(b, ctx, src_val, ctx.ty(cast.src), cast.target);
                b.def_var(vars[dst.0 as usize], converted);
            } else if ctx.ty(*dst).is_heap() {
                // A heap `Copy` (a `let` binding of a heap value) clones into the
                // dst's own spill slot, so each owned register is independent.
                let heap = ctx
                    .heap
                    .expect("a heap Copy implies an owned-heap spill area");
                let bit = heap.slots[dst.0 as usize].expect("a heap Copy dst is an owned slot");
                let dst_ptr = b.use_var(vars[dst.0 as usize]);
                let src_ptr = b.use_var(vars[src.0 as usize]);
                let bit_v = b.ins().iconst(types::I32, bit as i64);
                b.ins().call(
                    ctx.helper(Helper::CloneSlot),
                    &[dst_ptr, heap.mask, bit_v, src_ptr],
                );
            } else {
                let v = b.use_var(vars[src.0 as usize]);
                b.def_var(vars[dst.0 as usize], v);
            }
        }
        // A method call: a zero-arg numeric intrinsic on a native receiver
        // (`x.to_float()`, `x.sqrt()`, …) lowers to a native instruction; every
        // other method dispatches through the VM trampoline.
        InstKind::MethodCall {
            dst,
            receiver,
            method,
            args,
            // Empty here: `analyze` sends a turbofish method to the interpreter.
            type_args: _,
        } => {
            if ctx.heap.and_then(|h| h.slots[dst.0 as usize]).is_some() {
                // The result is an owned heap value: dispatch it into the dst's
                // spill slot. (A heap result is never a numeric intrinsic.)
                emit_method_heap(b, ctx, vars, *dst, *receiver, *method, args);
            } else if args.is_empty()
                && crate::analysis::numeric_intrinsic(ctx.ty(*receiver), method.as_str()).is_some()
            {
                let x = b.use_var(vars[receiver.0 as usize]);
                let v = emit_numeric_intrinsic(b, ctx, method.as_str(), x);
                b.def_var(vars[dst.0 as usize], v);
            } else {
                emit_method(b, ctx, vars, *dst, *receiver, *method, args);
            }
        }
        InstKind::Call {
            dst, callee, args, ..
        } => {
            if ctx.heap.and_then(|h| h.slots[dst.0 as usize]).is_some() {
                // The result is an owned heap value: land it in the dst's slot.
                emit_dynamic_call_heap(b, ctx, vars, *dst, *callee, args);
            } else {
                emit_dynamic_call(b, ctx, vars, *dst, *callee, args);
            }
        }
        InstKind::Field {
            dst, base, field, ..
        } => {
            if ctx.heap.and_then(|h| h.slots[dst.0 as usize]).is_some() {
                // The field is itself a heap value: land it in the dst's slot.
                emit_field_heap(b, ctx, vars, *dst, *base, *field);
            } else {
                emit_field_native(b, ctx, vars, *dst, *base, *field);
            }
        }
        InstKind::Def { dst, def } => {
            if ctx.heap.and_then(|h| h.slots[dst.0 as usize]).is_some() {
                // A function/constructor/module/native value or heap constant:
                // land it in the dst's slot.
                emit_def_heap(b, ctx, vars, *dst, *def);
            } else {
                emit_def_native(b, ctx, vars, *dst, *def);
            }
        }
        InstKind::Project { dst, value, index } => {
            if ctx.heap.and_then(|h| h.slots[dst.0 as usize]).is_some() {
                // The element is itself a heap value: land it in the dst's slot.
                emit_project_heap(b, ctx, vars, *dst, *value, *index);
            } else {
                emit_project_native(b, ctx, vars, *dst, *value, *index);
            }
        }
        InstKind::Index { dst, base, index } => {
            if ctx.heap.and_then(|h| h.slots[dst.0 as usize]).is_some() {
                // The element is itself a heap value: land it in the dst's slot.
                emit_index_heap(b, ctx, vars, *dst, *base, *index);
            } else {
                emit_index_native(b, ctx, vars, *dst, *base, *index);
            }
        }
        InstKind::SetIndex { base, index, value } => {
            emit_set_index(b, ctx, vars, *base, *index, *value);
        }
        InstKind::SetField {
            dst,
            base,
            field,
            value,
            slot,
        } => emit_set_field(b, ctx, vars, *dst, *base, *field, *value, slot),
        // Collection literals: `coll` selects the kind (0 list, 1 tuple, 2 map);
        // a map's `entries` are interleaved keys and values.
        // (3 is a list of integer literals, its width left undecided.)
        InstKind::List {
            dst,
            items,
            elem: LitElem::Written(elem),
        } => emit_build_typed_list(b, ctx, vars, *dst, elem, items),
        InstKind::List { dst, items, elem } => {
            let coll = if *elem == LitElem::Ints { 3 } else { 0 };
            emit_build_collection(b, ctx, vars, *dst, coll, items)
        }
        InstKind::Tuple { dst, items } => emit_build_collection(b, ctx, vars, *dst, 1, items),
        InstKind::Map { dst, entries } => emit_build_collection(b, ctx, vars, *dst, 2, entries),
        InstKind::Closure {
            dst,
            function,
            captures,
        } => emit_closure(b, ctx, vars, *dst, *function, captures),
        InstKind::Adt { dst, ctor, fields } => {
            emit_build_adt(b, ctx, vars, *dst, ctor.as_u32(), fields)
        }
        InstKind::RecordLit { dst, fields } => emit_build_record_lit(b, ctx, vars, *dst, fields),
        InstKind::Record {
            dst,
            ty,
            variant,
            fields,
        } => emit_build_record(b, ctx, vars, *dst, ty.0, *variant, fields),
        // A heap value's type is checked by the VM. In a slot this function
        // owns, the check also stores what it converts the value to; a
        // borrowed input is only checked against the types nothing converts
        // to (the analysis rejects any other). Every other `check` is
        // against the register's own native type, a no-op natively.
        InstKind::CheckType { value, ty, .. }
            if ctx.ty(*value).is_heap() && !ctx.casts.contains_key(&value.0) =>
        {
            let pinned = *ctx
                .checked_types
                .get(&(ty as *const RtType))
                .expect("a heap check's type is pinned with the checked types");
            match ctx.heap.and_then(|heap| heap.slots[value.0 as usize]) {
                Some(slot) => emit_check_slot(b, ctx, vars, *value, slot, pinned),
                None => emit_check_type(b, ctx, vars, *value, pinned),
            }
        }
        InstKind::CheckType { .. } => {}
        // A recognised integer-range loop: seed its native counter/bound here
        // (the `Range`'s dst maps to the loop). The following `IterStart` and
        // the `Next` terminator complete the loop; the heap iterator is folded
        // away. Analysis guarantees these only reach here when recognised.
        InstKind::Range {
            dst,
            start,
            end,
            inclusive,
        } => {
            if ctx.range_loops.iterable_to_iter.contains_key(&dst.0) {
                let iter = ctx.range_loops.iterable_to_iter[&dst.0];
                let lp = &ctx.range_loops.by_iter[&iter];
                let (current, end_var, exhausted) = ctx.loop_state[&iter];
                // The counter is i64: widen a narrower bound (analysis only
                // accepts bounds whose values all fit).
                let start = b.use_var(vars[lp.start.0 as usize]);
                let end = b.use_var(vars[lp.end.0 as usize]);
                let s = widen_to_i64(b, start, ctx.ty(lp.start));
                let e = widen_to_i64(b, end, ctx.ty(lp.end));
                let zero = b.ins().iconst(types::I64, 0);
                b.def_var(current, s);
                b.def_var(end_var, e);
                b.def_var(exhausted, zero);
            } else {
                // A range used as a value (a slice bound): build `Value::range`.
                emit_build_range(b, ctx, vars, *dst, *start, *end, *inclusive);
            }
        }
        InstKind::IterStart { dst, iterable } => {
            if ctx.range_loops.by_iter.contains_key(&dst.0) {
                // Folded into the range counter: the `Range` seeded it.
            } else {
                // A collection iterator: build a `Value::iterator` into the slot.
                emit_iter_start(b, ctx, vars, *dst, *iterable);
            }
        }
        InstKind::Unary { dst, op, src } => {
            let s = b.use_var(vars[src.0 as usize]);
            let v = match op {
                UnOp::Neg if ctx.ty(*src).is_float() => b.ins().fneg(s),
                UnOp::Neg => b.ins().ineg(s),
                UnOp::BitNot => b.ins().bnot(s),
                // Logical negation of a 0/1 bool: `s == 0` gives 1 when false,
                // 0 otherwise, widened back to the i64 a bool register holds.
                UnOp::Not => {
                    let bit = b.ins().icmp_imm_u(IntCC::Equal, s, 0);
                    b.ins().uextend(types::I64, bit)
                }
            };
            b.def_var(vars[dst.0 as usize], v);
        }
        InstKind::Binary { dst, op, lhs, rhs } => {
            if ctx.ty(*lhs).is_heap() {
                // A heap operator (string/list `+`, a heap comparison, …): the
                // operands are borrowed `*const Value`, the op dispatches to the
                // VM. An owned-heap result (concat) lands in `dst`'s spill slot;
                // a native result (a comparison → bool) in `dst`'s register.
                if ctx.ty(*dst).is_heap() {
                    emit_binary_heap_owned(b, ctx, vars, *dst, *op, *lhs, *rhs);
                } else {
                    let v = emit_binary_heap_native(b, ctx, vars, *op, *lhs, *rhs, ctx.ty(*dst));
                    b.def_var(vars[dst.0 as usize], v);
                }
            } else {
                let l = b.use_var(vars[lhs.0 as usize]);
                let r = b.use_var(vars[rhs.0 as usize]);
                let v = if ctx.ty(*lhs).is_float() {
                    emit_float_binary(b, ctx, *op, l, r)
                } else {
                    emit_int_binary(b, ctx, *op, l, r, ctx.ty(*lhs), ctx.ty(*rhs))
                };
                b.def_var(vars[dst.0 as usize], v);
            }
        }
        // Pattern-match predicates: a native bool over a borrowed heap receiver,
        // each dispatching to an infallible VM helper that returns 0/1.
        InstKind::IsCtor { dst, value, ctor } => {
            let c = b.ins().iconst(types::I32, ctor.as_u32() as i64);
            emit_predicate(b, ctx, vars, *dst, *value, Helper::IsCtor, &[c]);
        }
        InstKind::IsTuple { dst, value, len } => {
            let l = b.ins().iconst(types::I32, *len as i64);
            emit_predicate(b, ctx, vars, *dst, *value, Helper::IsTuple, &[l]);
        }
        InstKind::IsList {
            dst,
            value,
            len,
            at_least,
        } => {
            let l = b.ins().iconst(types::I32, *len as i64);
            let al = b.ins().iconst(types::I8, *at_least as i64);
            emit_predicate(b, ctx, vars, *dst, *value, Helper::IsList, &[l, al]);
        }
        InstKind::IsRecord {
            dst,
            value,
            ty,
            variant,
        } => {
            let ty_v = b.ins().iconst(types::I32, ty.0 as i64);
            let (var_v, has) = match variant {
                Some(sym) => (sym.as_u32() as i64, 1),
                None => (0, 0),
            };
            let var_v = b.ins().iconst(types::I32, var_v);
            let has_v = b.ins().iconst(types::I8, has);
            emit_predicate(
                b,
                ctx,
                vars,
                *dst,
                *value,
                Helper::IsRecord,
                &[ty_v, var_v, has_v],
            );
        }
        InstKind::RecordArity { dst, value, len } => {
            let l = b.ins().iconst(types::I32, *len as i64);
            emit_predicate(b, ctx, vars, *dst, *value, Helper::RecordArity, &[l]);
        }
        // The `?` test: writes the 0/1 unwrap flag to `dst` and, when it holds,
        // the unwrapped inner to `inner` (native or owned-heap).
        InstKind::IsTryUnwrap { dst, inner, value } => {
            if ctx.heap.and_then(|h| h.slots[inner.0 as usize]).is_some() {
                emit_is_try_unwrap_heap(b, ctx, vars, *dst, *inner, *value);
            } else {
                emit_is_try_unwrap_native(b, ctx, vars, *dst, *inner, *value);
            }
        }
        _ => unreachable!("analyze restricts the instructions"),
    }
}

/// Emits a pattern-match predicate: calls `helper` with `(interp, value_ptr,
/// extra…)` and writes its 0/1 result into `dst`'s bool register (widened to the
/// i64 a bool register holds). `value` is a heap register, so its variable holds
/// a borrowed `*const Value`. The helper is infallible, so there is no error
/// path.
pub(super) fn emit_predicate(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    vars: &[Variable],
    dst: Reg,
    value: Reg,
    helper: Helper,
    extra: &[Value],
) {
    let value_ptr = b.use_var(vars[value.0 as usize]);
    let mut args = vec![ctx.interp, value_ptr];
    args.extend_from_slice(extra);
    let call = b.ins().call(ctx.helper(helper), &args);
    let bit = b.inst_results(call)[0];
    let v = b.ins().uextend(types::I64, bit);
    b.def_var(vars[dst.0 as usize], v);
}
