//! Fields of structs and items of lists that are numbers or bools, by the
//! helpers that do only that ([`Helper::ReadField`] and the others).
//!
//! Each function here emits a call of one, and leaves the builder in the
//! block run when the helper answers no, for the caller to emit the full
//! access in. It gives the block both ways lead to, or `None`, with nothing
//! emitted, when the access isn't of that sort.

use super::*;
use crate::list_push::ListPush;
use cranelift::codegen::ir::MemFlagsData;

/// `dst = base.field`.
pub(super) fn emit_read_field(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    vars: &[Variable],
    dst: Reg,
    base: Reg,
    field_slot: &xur_bytecode::FieldSlot,
) -> Option<Block> {
    let base = b.use_var(vars[base.0 as usize]);
    let field_slot = address_of(b, ctx, field_slot);
    emit_read(b, ctx, vars, dst, Helper::ReadField, base, field_slot)
}

/// `dst = base[index]`.
pub(super) fn emit_read_item(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    vars: &[Variable],
    dst: Reg,
    base: Reg,
    index: Reg,
) -> Option<Block> {
    let index = integer_index(b, ctx, vars, base, index)?;
    let base = b.use_var(vars[base.0 as usize]);
    emit_read(b, ctx, vars, dst, Helper::ReadItem, base, index)
}

/// `base.field = value`, where `base` is a register's own slot.
pub(super) fn emit_write_field(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    vars: &[Variable],
    base: Reg,
    value: Reg,
    field_slot: &xur_bytecode::FieldSlot,
) -> Option<Block> {
    if ctx.ty(value).is_heap() {
        return None;
    }
    let base = b.use_var(vars[base.0 as usize]);
    let field_slot = address_of(b, ctx, field_slot);
    let (cell, kind) = emit_bits(b, ctx, vars, value);
    let args = [ctx.interp, base, field_slot, cell, kind];
    let call = b.ins().call(ctx.helper(Helper::WriteField), &args);
    Some(unless_done(b, call))
}

/// `base[index] = value`.
pub(super) fn emit_write_item(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    vars: &[Variable],
    base: Reg,
    index: Reg,
    value: Reg,
) -> Option<Block> {
    if ctx.ty(value).is_heap() {
        return None;
    }
    let index = integer_index(b, ctx, vars, base, index)?;
    let base = b.use_var(vars[base.0 as usize]);
    let (cell, kind) = emit_bits(b, ctx, vars, value);
    let call = b
        .ins()
        .call(ctx.helper(Helper::WriteItem), &[base, index, cell, kind]);
    Some(unless_done(b, call))
}

/// `push.list.push(push.item)`.
pub(super) fn emit_push_item(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    vars: &[Variable],
    push: &ListPush,
) -> Block {
    let list = b.use_var(vars[push.list.0 as usize]);
    let (cell, kind) = emit_bits(b, ctx, vars, push.item);
    let method = b.ins().iconst(types::I32, i64::from(push.method.as_u32()));
    let args = [ctx.interp, list, method, cell, kind];
    let call = b.ins().call(ctx.helper(Helper::PushItem), &args);
    let answer = b.inst_results(call)[0];
    let direct = b.create_block();
    let full = b.create_block();
    let done = b.create_block();
    b.set_cold_block(full);
    b.ins().brif(answer, direct, &[], full, &[]);
    b.switch_to_block(direct);
    match push.result {
        Some(result) if ctx.ty(result).is_heap() => {
            emit_heap_scalar_const(b, ctx, vars, result, &Constant::Unit);
        }
        Some(result) => {
            let unit = typed_zero(b, ctx.ty(result));
            b.def_var(vars[result.0 as usize], unit);
        }
        None => {}
    }
    b.ins().jump(done, &[]);
    b.switch_to_block(full);
    done
}

/// Ends the full access begun after one of the above, leaving the builder
/// where both ways meet.
pub(super) fn emit_done(b: &mut FunctionBuilder, done: Option<Block>) {
    if let Some(done) = done {
        b.ins().jump(done, &[]);
        b.switch_to_block(done);
    }
}

/// The bits of the cell the value of `reg` crosses as, and its kind.
fn emit_bits(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    vars: &[Variable],
    reg: Reg,
) -> (Value, Value) {
    let (cell, kind) = emit_cell(b, ctx, vars, reg);
    let bits = if ctx.ty(reg).is_float() {
        b.ins().bitcast(types::I64, MemFlagsData::new(), cell)
    } else {
        cell
    };
    (bits, kind)
}

/// Goes on to a new block if the write `call` made answered no. Gives the
/// block it goes to otherwise.
fn unless_done(b: &mut FunctionBuilder, call: cranelift::codegen::ir::Inst) -> Block {
    let answer = b.inst_results(call)[0];
    let done = b.create_block();
    let full = b.create_block();
    b.set_cold_block(full);
    b.ins().brif(answer, done, &[], full, &[]);
    b.switch_to_block(full);
    done
}

fn emit_read(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    vars: &[Variable],
    dst: Reg,
    helper: Helper,
    base: Value,
    place: Value,
) -> Option<Block> {
    let ty = ctx.ty(dst);
    // A result declared as an integer type is converted to it: one that is of
    // that type already needs no converting.
    let kind = match ctx.declared {
        Some(declared) => CellKind::of_int(declared.kind),
        None => ty.cell_kind(),
    };
    let cell = b.create_sized_stack_slot(StackSlotData::new(StackSlotKind::ExplicitSlot, 8, 3));
    let result = b.ins().stack_addr(ctx.ptr_ty, cell, 0);
    let kind = b.ins().iconst(types::I32, i64::from(kind as u32));
    let call = b
        .ins()
        .call(ctx.helper(helper), &[base, place, result, kind]);
    let answer = b.inst_results(call)[0];
    let direct = b.create_block();
    let full = b.create_block();
    let done = b.create_block();
    b.set_cold_block(full);
    b.ins().brif(answer, direct, &[], full, &[]);
    b.switch_to_block(direct);
    let value = read_native_result(b, ctx, cell, ty);
    b.def_var(vars[dst.0 as usize], value);
    b.ins().jump(done, &[]);
    b.switch_to_block(full);
    Some(done)
}

/// The index of an item of `base`, if `index` holds an integer and not, say,
/// a range.
fn integer_index(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    vars: &[Variable],
    base: Reg,
    index: Reg,
) -> Option<Value> {
    let ty = ctx.ty(index);
    if !ctx.ty(base).is_heap() || !ty.is_integer() {
        return None;
    }
    let index = b.use_var(vars[index.0 as usize]);
    Some(extend_to_i64(b, index, ty))
}

fn address_of(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    field_slot: &xur_bytecode::FieldSlot,
) -> Value {
    b.ins()
        .iconst(ctx.ptr_ty, std::ptr::from_ref(field_slot) as i64)
}
