//! Range and collection `for` loops.

use super::*;

/// Lowers a recognised integer-range loop's `Next` to a counted-loop
/// test-and-advance over the native counter, matching the interpreter's
/// `(start..end)` / `(start..=end)` iteration (step +1, i64 items). The
/// inclusive case keeps an `exhausted` flag so `a..=i64::MAX` stops without the
/// counter wrapping past `i64::MAX`.
pub(super) fn emit_range_next(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    vars: &[Variable],
    iter: Reg,
    item: Reg,
    body: cranelift::prelude::Block,
    done: cranelift::prelude::Block,
) {
    let (current, end_var, exhausted) = ctx.loop_state[&iter.0];
    let inclusive = ctx.range_loops.by_iter[&iter.0].inclusive;
    let cur = b.use_var(current);
    let end = b.use_var(end_var);

    let cont = if inclusive {
        let le = b.ins().icmp(IntCC::SignedLessThanOrEqual, cur, end);
        let exh = b.use_var(exhausted);
        let zero = b.ins().iconst(types::I64, 0);
        let not_exhausted = b.ins().icmp(IntCC::Equal, exh, zero);
        b.ins().band(le, not_exhausted)
    } else {
        b.ins().icmp(IntCC::SignedLessThan, cur, end)
    };
    let yield_block = b.create_block();
    b.ins().brif(cont, yield_block, &[], done, &[]);

    b.switch_to_block(yield_block);
    b.def_var(vars[item.0 as usize], cur);
    let one = b.ins().iconst(types::I64, 1);
    if inclusive {
        // At the top of the range, stop advancing (so `..=i64::MAX` doesn't
        // wrap); set `exhausted` so the next check fails. Otherwise step by 1.
        let at_end = b.ins().icmp(IntCC::Equal, cur, end);
        let next = b.ins().iadd(cur, one);
        let new_cur = b.ins().select(at_end, cur, next);
        b.def_var(current, new_cur);
        let exh = b.use_var(exhausted);
        let new_exhausted = b.ins().select(at_end, one, exh);
        b.def_var(exhausted, new_exhausted);
    } else {
        let next = b.ins().iadd(cur, one);
        b.def_var(current, next);
    }
    b.ins().jump(body, &[]);
}

/// Builds an iterator for a collection `for` loop into `dst`'s owned slot, from
/// the (borrowed) `iterable`. Fallible — iterating a non-iterable raises.
pub(super) fn emit_iter_start(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    vars: &[Variable],
    dst: Reg,
    iterable: Reg,
) {
    let heap = ctx
        .heap
        .expect("a collection loop implies an owned-heap spill area");
    let bit = heap.slots[dst.0 as usize].expect("the iterator dst is an owned slot");
    let iterable_ptr = b.use_var(vars[iterable.0 as usize]);
    let slot_ptr = b.use_var(vars[dst.0 as usize]);
    let bit_v = b.ins().iconst(types::I32, bit as i64);
    let call = b.ins().call(
        ctx.helper(Helper::IterStart),
        &[iterable_ptr, slot_ptr, heap.mask, bit_v, ctx.err_out],
    );
    let ok = b.inst_results(call)[0];
    let cont = b.create_block();
    let bail = b.create_block();
    b.ins().brif(ok, cont, &[], bail, &[]);
    b.switch_to_block(bail);
    emit_error_return(b, ctx);
    b.switch_to_block(cont);
    // No `def_var`: the slot holds the iterator and the variable points at it.
}

/// Advances a collection loop's iterator (held in `iter`'s slot), binding the
/// next item to `item` and branching to `body`, or to `done` when exhausted.
/// The item is marshalled per its native type (a heap item lands in its slot).
/// The helper answers 0 when exhausted, 1 with an item, and 2 when advancing
/// raised (an item of another kind than the register holds, say).
pub(super) fn emit_collection_next(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    vars: &[Variable],
    iter: Reg,
    item: Reg,
    body: cranelift::prelude::Block,
    done: cranelift::prelude::Block,
) {
    let iter_ptr = b.use_var(vars[iter.0 as usize]);
    let state = if let Some(bit) = ctx.heap.and_then(|h| h.slots[item.0 as usize]) {
        // A heap item: the helper stores it into the item's own slot.
        let heap = ctx
            .heap
            .expect("a heap item implies an owned-heap spill area");
        let slot_ptr = b.use_var(vars[item.0 as usize]);
        let bit_v = b.ins().iconst(types::I32, bit as i64);
        let call = b.ins().call(
            ctx.helper(Helper::IterNextHeap),
            &[iter_ptr, slot_ptr, heap.mask, bit_v, ctx.err_out],
        );
        b.inst_results(call)[0]
    } else {
        // A native item: the helper writes its bits to a result cell.
        let item_ty = ctx.ty(item);
        let result_slot =
            b.create_sized_stack_slot(StackSlotData::new(StackSlotKind::ExplicitSlot, 8, 3));
        let result_addr = b.ins().stack_addr(ctx.ptr_ty, result_slot, 0);
        let rk_v = b.ins().iconst(types::I32, item_ty.tag() as i64);
        let call = b.ins().call(
            ctx.helper(Helper::IterNext),
            &[iter_ptr, result_addr, rk_v, ctx.err_out],
        );
        let state = b.inst_results(call)[0];
        // Bind the item before branching; on the other paths it is unread.
        let value = read_native_result(b, ctx, result_slot, item_ty);
        b.def_var(vars[item.0 as usize], value);
        state
    };
    let ended = b.create_block();
    let failed = b.create_block();
    let has_item = b.ins().icmp_imm_s(IntCC::Equal, state, 1);
    b.ins().brif(has_item, body, &[], ended, &[]);
    b.switch_to_block(ended);
    b.ins().brif(state, failed, &[], done, &[]);
    b.switch_to_block(failed);
    emit_error_return(b, ctx);
}
