//! Leaving a compiled function: raising, dropping owned values, writing captures back.

use super::*;

/// For a closure that assigns its captures, stores their current values into
/// the frame it was called with (cloning a heap one), so the caller can write
/// them back to the closure. Runs on every exit, before the owned slots that
/// hold them are dropped. Does nothing for any other function.
pub(super) fn emit_capture_writeback(b: &mut FunctionBuilder, ctx: InnerCtx<'_>) {
    let Some(writeback) = ctx.capture_writeback else {
        return;
    };
    let registers: Vec<Reg> = writeback.registers.iter().map(|&r| Reg(r)).collect();
    let (cells, kinds) = marshal_trampoline_args(b, ctx, writeback.vars, &registers);
    let regs = marshal_symbols(b, ctx, writeback.registers);
    let n = b.ins().iconst(types::I32, registers.len() as i64);
    b.ins().call(
        ctx.helper(Helper::StoreCaptures),
        &[writeback.frame, regs, cells, kinds, n],
    );
}

/// Ends the current block by leaving the function with the error already
/// in `err_out`, which happened at the instruction being lowered
/// ([`InnerCtx::span`]): a jump to the function's one error block (see
/// [`emit_error_block`]).
pub(super) fn emit_error_return(b: &mut FunctionBuilder, ctx: InnerCtx<'_>) {
    let start = b.ins().iconst(types::I64, ctx.span.start as i64);
    let end = b.ins().iconst(types::I64, ctx.span.end as i64);
    b.ins().jump(ctx.error_block, &[start.into(), end.into()]);
}

/// Builds the block every error leaves the function through. Its two
/// parameters are the span of the instruction that failed, which the error
/// takes as its place unless a callee already gave it one (as the interpreter
/// does on its way out of each instruction). Then it leaves as a return does:
/// stores a closure's assigned captures back (the interpreter keeps them when
/// it raises too), drops every live owned slot (the slot of a call that is
/// itself raising never had its bit set, so nothing is dropped twice), lowers
/// the depth counter and returns `(ok = 0, value)`, the value a zero of the
/// signature's type that no caller reads.
pub(super) fn emit_error_block(b: &mut FunctionBuilder, ctx: InnerCtx<'_>) {
    b.switch_to_block(ctx.error_block);
    let start = b.append_block_param(ctx.error_block, types::I64);
    let end = b.append_block_param(ctx.error_block, types::I64);
    b.ins()
        .call(ctx.helper(Helper::ErrorAt), &[ctx.err_out, start, end]);
    emit_capture_writeback(b, ctx);
    emit_drop_values(b, ctx);
    emit_leave(b, ctx);
    let ok = b.ins().iconst(types::I8, 0);
    let value = typed_zero(b, ctx.ret_ty);
    b.ins().return_(&[ok, value]);
}

/// Counts the call out, on every path that leaves a function it was counted
/// into: lowers the interpreter's call depth in place when its layout is
/// known, and calls [`Helper::Exit`] to otherwise.
pub(super) fn emit_leave(b: &mut FunctionBuilder, ctx: InnerCtx<'_>) {
    let Some(interp_layout) = ctx.interp_layout else {
        b.ins().call(ctx.helper(Helper::Exit), &[ctx.interp]);
        return;
    };
    let field = cranelift::codegen::ir::MemFlagsData::new()
        .with_notrap()
        .with_aligned(true);
    let offset = interp_layout.depth_offset as i32;
    let depth = b.ins().load(ctx.ptr_ty, field, ctx.interp, offset);
    let shallower = b.ins().iadd_imm_s(depth, -1);
    b.ins().store(field, shallower, ctx.interp, offset);
}

/// Drops every live owned-heap spill slot (and clears the mask) on an exit path.
/// A no-op when the function holds no owned heap values.
pub(super) fn emit_drop_values(b: &mut FunctionBuilder, ctx: InnerCtx<'_>) {
    if let Some(heap) = ctx.heap {
        let slots = b.ins().iconst(types::I32, i64::from(heap.slot_count));
        b.ins().call(
            ctx.helper(Helper::DropValues),
            &[heap.base, heap.mask, slots],
        );
    }
}

/// Reads the program's stop request and, if it is set, leaves with the error
/// for it; otherwise carries on in a new block. One byte load and a branch.
pub(super) fn emit_interrupt_poll(b: &mut FunctionBuilder, ctx: InnerCtx<'_>) {
    let Some(flag) = ctx.interrupt_flag else {
        return;
    };
    // Another thread sets the byte, so each time round reads it anew.
    let flags = cranelift::codegen::ir::MemFlagsData::new()
        .with_notrap()
        .with_aligned(true)
        .with_volatile(true);
    let requested = b.ins().load(types::I8, flags, flag, 0);
    let stop = b.create_block();
    let carry_on = b.create_block();
    b.set_cold_block(stop);
    b.ins().brif(requested, stop, &[], carry_on, &[]);
    b.switch_to_block(stop);
    b.ins()
        .call(ctx.helper(Helper::Interrupted), &[ctx.err_out]);
    emit_error_return(b, ctx);
    b.switch_to_block(carry_on);
}

/// Emits a call to the raise helper for `error`, with the `value` and
/// `detail` it takes (see [`Raised`]).
pub(super) fn emit_raise(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    error: Raised,
    value: Option<Value>,
    detail: u32,
) {
    let error = b.ins().iconst(types::I32, error as u32 as i64);
    let value = value.unwrap_or_else(|| b.ins().iconst(types::I64, 0));
    let detail = b.ins().iconst(types::I32, detail as i64);
    b.ins().call(
        ctx.helper(Helper::Raise),
        &[ctx.interp, ctx.err_out, error, value, detail],
    );
}
