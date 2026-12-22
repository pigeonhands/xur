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

/// Emits the error-propagation tail: decrement the depth counter and return
/// `(ok = 0, value = <typed zero>)`. The error itself is already in `err_out`;
/// the value is unused by callers but must match the signature's return type.
pub(super) fn emit_error_return(b: &mut FunctionBuilder, ctx: InnerCtx<'_>) {
    // The interpreter keeps a closure's assigned captures when it raises too.
    emit_capture_writeback(b, ctx);
    // A raise is an exit too: drop every live owned-heap slot first. The slot of
    // a method call that is itself raising never had its bit set, so it isn't
    // among them (no double drop).
    emit_drop_values(b, ctx);
    b.ins().call(ctx.helper(Helper::Exit), &[ctx.interp]);
    let ok = b.ins().iconst(types::I8, 0);
    let value = typed_zero(b, ctx.ret_ty);
    b.ins().return_(&[ok, value]);
}

/// Drops every live owned-heap spill slot (and clears the mask) on an exit path.
/// A no-op when the function holds no owned heap values.
pub(super) fn emit_drop_values(b: &mut FunctionBuilder, ctx: InnerCtx<'_>) {
    if let Some(heap) = ctx.heap {
        b.ins()
            .call(ctx.helper(Helper::DropValues), &[heap.base, heap.mask]);
    }
}

/// Emits a call to the raise helper with `msg` (a `&'static str` whose bytes
/// live in this crate's rodata, so its address stays valid for the process).
pub(super) fn emit_raise(b: &mut FunctionBuilder, ctx: InnerCtx<'_>, msg: &'static str) {
    let ptr = b.ins().iconst(ctx.ptr_ty, msg.as_ptr() as usize as i64);
    let len = b.ins().iconst(ctx.ptr_ty, msg.len() as i64);
    b.ins()
        .call(ctx.helper(Helper::Raise), &[ctx.err_out, ptr, len]);
}

/// Like [`emit_raise`], but the helper appends `": {n}"` to the message.
pub(super) fn emit_raise_int(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    msg: &'static str,
    n: Value,
) {
    let ptr = b.ins().iconst(ctx.ptr_ty, msg.as_ptr() as usize as i64);
    let len = b.ins().iconst(ctx.ptr_ty, msg.len() as i64);
    b.ins()
        .call(ctx.helper(Helper::RaiseInt), &[ctx.err_out, ptr, len, n]);
}
