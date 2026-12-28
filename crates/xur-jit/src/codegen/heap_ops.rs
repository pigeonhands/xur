//! Operators, field, index and pattern operations on heap values, which the VM performs.

use super::*;

/// Emits a heap binary operator (`lhs <op> rhs` where both operands are heap)
/// with a *native* result — a comparison's bool, say — dispatched to the VM's
/// `Interp::binary`. The operands cross as borrowed `*const Value` (each heap
/// register's variable is a slot address or a frame pointer); the op crosses as
/// its `BinOpKind` discriminant. Returns the native result value; a raise (an
/// unsupported combo, e.g. `str - str`) propagates like a call.
pub(super) fn emit_binary_heap_native(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    vars: &[Variable],
    op: BinOpKind,
    lhs: Reg,
    rhs: Reg,
    result_ty: NativeTy,
) -> Value {
    let lhs_ptr = b.use_var(vars[lhs.0 as usize]);
    let rhs_ptr = b.use_var(vars[rhs.0 as usize]);
    let op_v = b.ins().iconst(types::I32, op as u32 as i64);
    let (result_slot, result_addr, rk_v) = emit_result_cell(b, ctx, result_ty);
    let call = b.ins().call(
        ctx.helper(Helper::Binary),
        &[
            ctx.interp,
            op_v,
            lhs_ptr,
            rhs_ptr,
            result_addr,
            rk_v,
            ctx.err_out,
        ],
    );
    let ok = b.inst_results(call)[0];
    let value = read_native_result(b, ctx, result_slot, result_ty);

    let cont = b.create_block();
    let bail = b.create_block();
    b.ins().brif(ok, cont, &[], bail, &[]);
    b.switch_to_block(bail);
    emit_error_return(b, ctx);
    b.switch_to_block(cont);
    value
}

/// Emits a heap binary operator whose result is an *owned heap* `Value` (string/
/// list `+` concatenation): like [`emit_binary_heap_native`] but the VM stores
/// the result into `dst`'s spill slot (setting its liveness bit), mirroring
/// [`emit_method_heap`]. A raise leaves the slot's bit clear.
pub(super) fn emit_binary_heap_owned(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    vars: &[Variable],
    dst: Reg,
    op: BinOpKind,
    lhs: Reg,
    rhs: Reg,
) {
    let heap = ctx
        .heap
        .expect("a heap-result binary implies an owned-heap spill area");
    let bit = heap.slots[dst.0 as usize].expect("a heap binary dst is an owned slot");
    let lhs_ptr = b.use_var(vars[lhs.0 as usize]);
    let rhs_ptr = b.use_var(vars[rhs.0 as usize]);
    let slot_ptr = b.use_var(vars[dst.0 as usize]);
    let op_v = b.ins().iconst(types::I32, op as u32 as i64);
    let bit_v = b.ins().iconst(types::I32, bit as i64);
    let call = b.ins().call(
        ctx.helper(Helper::BinaryHeap),
        &[
            ctx.interp,
            op_v,
            lhs_ptr,
            rhs_ptr,
            slot_ptr,
            heap.mask,
            bit_v,
            ctx.err_out,
        ],
    );
    let ok = b.inst_results(call)[0];
    let cont = b.create_block();
    let bail = b.create_block();
    b.ins().brif(ok, cont, &[], bail, &[]);
    b.switch_to_block(bail);
    emit_error_return(b, ctx);
    b.switch_to_block(cont);
    // No `def_var`: the slot holds the value and the variable points at the slot.
}

/// Emits a field/tuple-element read `base.field` with a *native* result (a
/// numeric or bool field), dispatched to `Interp::field`. `base` crosses as a
/// borrowed `*const Value` (its heap register is a slot address or frame
/// pointer); the field name crosses as its interned `Symbol` id. Returns the
/// native result; a raise (no such field, …) propagates like a call.
pub(super) fn emit_field_native(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    vars: &[Variable],
    dst: Reg,
    base: Reg,
    field: Symbol,
    field_slot: &xur_bytecode::FieldSlot,
) {
    let done = direct::emit_read_field(b, ctx, vars, dst, base, field_slot);
    let base_ptr = b.use_var(vars[base.0 as usize]);
    let sym_v = b.ins().iconst(types::I32, field.as_u32() as i64);
    let result_ty = ctx.ty(dst);
    let (result_slot, result_addr, rk_v) = emit_result_cell(b, ctx, result_ty);
    let field_slot = b
        .ins()
        .iconst(ctx.ptr_ty, std::ptr::from_ref(field_slot) as i64);
    let call = b.ins().call(
        ctx.helper(Helper::Field),
        &[
            ctx.interp,
            sym_v,
            base_ptr,
            result_addr,
            rk_v,
            field_slot,
            ctx.err_out,
        ],
    );
    let ok = b.inst_results(call)[0];
    let value = read_native_result(b, ctx, result_slot, result_ty);

    let cont = b.create_block();
    let bail = b.create_block();
    b.ins().brif(ok, cont, &[], bail, &[]);
    b.switch_to_block(bail);
    emit_error_return(b, ctx);
    b.switch_to_block(cont);
    b.def_var(vars[dst.0 as usize], value);
    direct::emit_done(b, done);
}

/// Emits a field read whose result is itself an *owned heap* `Value` (a string
/// or struct field): like [`emit_field_native`] but the VM stores the owned
/// clone into `dst`'s spill slot, mirroring [`emit_method_heap`]. A raise leaves
/// the slot's bit clear.
pub(super) fn emit_field_heap(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    vars: &[Variable],
    dst: Reg,
    base: Reg,
    field: Symbol,
    field_slot: &xur_bytecode::FieldSlot,
) {
    let heap = ctx
        .heap
        .expect("a heap-result field implies an owned-heap spill area");
    let bit = heap.slots[dst.0 as usize].expect("a heap field dst is an owned slot");
    let base_ptr = b.use_var(vars[base.0 as usize]);
    let slot_ptr = b.use_var(vars[dst.0 as usize]);
    let sym_v = b.ins().iconst(types::I32, field.as_u32() as i64);
    let bit_v = b.ins().iconst(types::I32, bit as i64);
    let field_slot = b
        .ins()
        .iconst(ctx.ptr_ty, std::ptr::from_ref(field_slot) as i64);
    let call = b.ins().call(
        ctx.helper(Helper::FieldHeap),
        &[
            ctx.interp,
            sym_v,
            base_ptr,
            slot_ptr,
            heap.mask,
            bit_v,
            field_slot,
            ctx.err_out,
        ],
    );
    let ok = b.inst_results(call)[0];
    let cont = b.create_block();
    let bail = b.create_block();
    b.ins().brif(ok, cont, &[], bail, &[]);
    b.switch_to_block(bail);
    emit_error_return(b, ctx);
    b.switch_to_block(cont);
    // No `def_var`: the slot holds the value and the variable points at the slot.
}

/// Emits a `Def` (an item loaded as a value) with a *native* result: a numeric
/// or bool constant. Like [`emit_field_native`], with the `DefRef` passed as
/// its `(kind, id)` ABI encoding instead of a field name and base.
pub(super) fn emit_def_native(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    vars: &[Variable],
    dst: Reg,
    def: DefRef,
) {
    let (kind, id) = def.to_abi();
    let kind_v = b.ins().iconst(types::I32, kind as i64);
    let id_v = b.ins().iconst(types::I32, id as i64);
    let result_ty = ctx.ty(dst);
    let (result_slot, result_addr, rk_v) = emit_result_cell(b, ctx, result_ty);
    let call = b.ins().call(
        ctx.helper(Helper::Def),
        &[ctx.interp, kind_v, id_v, result_addr, rk_v, ctx.err_out],
    );
    let ok = b.inst_results(call)[0];
    let value = read_native_result(b, ctx, result_slot, result_ty);

    let cont = b.create_block();
    let bail = b.create_block();
    b.ins().brif(ok, cont, &[], bail, &[]);
    b.switch_to_block(bail);
    emit_error_return(b, ctx);
    b.switch_to_block(cont);
    b.def_var(vars[dst.0 as usize], value);
}

/// Emits a `Def` whose result is an *owned heap* `Value` (a function,
/// constructor, module or native-function value, or a heap constant): like
/// [`emit_field_heap`], the VM stores it into `dst`'s spill slot. A raise (a
/// failing decorator or constant) leaves the slot's bit clear.
pub(super) fn emit_def_heap(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    vars: &[Variable],
    dst: Reg,
    def: DefRef,
) {
    let heap = ctx
        .heap
        .expect("a heap-result def implies an owned-heap spill area");
    let bit = heap.slots[dst.0 as usize].expect("a heap def dst is an owned slot");
    let (kind, id) = def.to_abi();
    let slot_ptr = b.use_var(vars[dst.0 as usize]);
    let kind_v = b.ins().iconst(types::I32, kind as i64);
    let id_v = b.ins().iconst(types::I32, id as i64);
    let bit_v = b.ins().iconst(types::I32, bit as i64);
    let call = b.ins().call(
        ctx.helper(Helper::DefHeap),
        &[
            ctx.interp,
            kind_v,
            id_v,
            slot_ptr,
            heap.mask,
            bit_v,
            ctx.err_out,
        ],
    );
    let ok = b.inst_results(call)[0];
    let cont = b.create_block();
    let bail = b.create_block();
    b.ins().brif(ok, cont, &[], bail, &[]);
    b.switch_to_block(bail);
    emit_error_return(b, ctx);
    b.switch_to_block(cont);
    // No `def_var`: the slot holds the value and the variable points at the slot.
}

/// Emits a positional projection `value.index` (a destructuring bind) with a
/// *native* result: like [`emit_field_native`] but the discriminant is the
/// integer `index` and it dispatches to [`Helper::Project`].
pub(super) fn emit_project_native(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    vars: &[Variable],
    dst: Reg,
    value: Reg,
    index: u32,
) {
    let value_ptr = b.use_var(vars[value.0 as usize]);
    let idx_v = b.ins().iconst(types::I32, index as i64);
    let result_ty = ctx.ty(dst);
    let (result_slot, result_addr, rk_v) = emit_result_cell(b, ctx, result_ty);
    let call = b.ins().call(
        ctx.helper(Helper::Project),
        &[ctx.interp, value_ptr, idx_v, result_addr, rk_v, ctx.err_out],
    );
    let ok = b.inst_results(call)[0];
    let result = read_native_result(b, ctx, result_slot, result_ty);

    let cont = b.create_block();
    let bail = b.create_block();
    b.ins().brif(ok, cont, &[], bail, &[]);
    b.switch_to_block(bail);
    emit_error_return(b, ctx);
    b.switch_to_block(cont);
    b.def_var(vars[dst.0 as usize], result);
}

/// Emits a positional projection whose element is itself an *owned heap* value:
/// like [`emit_field_heap`] but keyed by the integer `index`, dispatching to
/// [`Helper::ProjectHeap`]. A raise leaves the slot's bit clear.
pub(super) fn emit_project_heap(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    vars: &[Variable],
    dst: Reg,
    value: Reg,
    index: u32,
) {
    let heap = ctx
        .heap
        .expect("a heap-result projection implies an owned-heap spill area");
    let bit = heap.slots[dst.0 as usize].expect("a heap projection dst is an owned slot");
    let value_ptr = b.use_var(vars[value.0 as usize]);
    let slot_ptr = b.use_var(vars[dst.0 as usize]);
    let idx_v = b.ins().iconst(types::I32, index as i64);
    let bit_v = b.ins().iconst(types::I32, bit as i64);
    let call = b.ins().call(
        ctx.helper(Helper::ProjectHeap),
        &[
            ctx.interp,
            value_ptr,
            idx_v,
            slot_ptr,
            heap.mask,
            bit_v,
            ctx.err_out,
        ],
    );
    let ok = b.inst_results(call)[0];
    let cont = b.create_block();
    let bail = b.create_block();
    b.ins().brif(ok, cont, &[], bail, &[]);
    b.switch_to_block(bail);
    emit_error_return(b, ctx);
    b.switch_to_block(cont);
    // No `def_var`: the slot holds the value and the variable points at the slot.
}

/// Emits the `?` test with a *native* unwrapped inner. The helper writes the
/// 0/1 flag and the inner's bits into two stack slots; a raise (``?`` on a
/// non-`#[try]` value) bails like a call. On a false flag the `inner` slot is
/// garbage, but the `?` desugaring only reads `inner` on the true branch (it
/// `TryReturn`s otherwise), so defining it unconditionally is safe.
pub(super) fn emit_is_try_unwrap_native(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    vars: &[Variable],
    dst: Reg,
    inner: Reg,
    value: Reg,
) {
    let value_ptr = b.use_var(vars[value.0 as usize]);
    let bool_slot =
        b.create_sized_stack_slot(StackSlotData::new(StackSlotKind::ExplicitSlot, 8, 3));
    let inner_slot =
        b.create_sized_stack_slot(StackSlotData::new(StackSlotKind::ExplicitSlot, 8, 3));
    let bool_addr = b.ins().stack_addr(ctx.ptr_ty, bool_slot, 0);
    let inner_addr = b.ins().stack_addr(ctx.ptr_ty, inner_slot, 0);
    let inner_ty = ctx.ty(inner);
    let ik_v = b.ins().iconst(types::I32, inner_ty.tag() as i64);
    let call = b.ins().call(
        ctx.helper(Helper::IsTryUnwrap),
        &[
            ctx.interp,
            value_ptr,
            bool_addr,
            inner_addr,
            ik_v,
            ctx.err_out,
        ],
    );
    let ok = b.inst_results(call)[0];
    let flag = b.ins().stack_load(ctx.ptr_ty, types::I64, bool_slot, 0);
    let inner_val = read_native_result(b, ctx, inner_slot, inner_ty);
    let cont = b.create_block();
    let bail = b.create_block();
    b.ins().brif(ok, cont, &[], bail, &[]);
    b.switch_to_block(bail);
    emit_error_return(b, ctx);
    b.switch_to_block(cont);
    b.def_var(vars[dst.0 as usize], flag);
    b.def_var(vars[inner.0 as usize], inner_val);
}

/// Emits the `?` test with an *owned heap* inner: the helper stores the inner
/// into `inner`'s owned slot when the flag holds; a false flag leaves the slot's
/// bit clear (the `?` desugaring never reads `inner` on that branch).
pub(super) fn emit_is_try_unwrap_heap(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    vars: &[Variable],
    dst: Reg,
    inner: Reg,
    value: Reg,
) {
    let heap = ctx
        .heap
        .expect("a heap `?`-inner implies an owned-heap spill area");
    let bit = heap.slots[inner.0 as usize].expect("a heap `?`-inner is an owned slot");
    let value_ptr = b.use_var(vars[value.0 as usize]);
    let slot_ptr = b.use_var(vars[inner.0 as usize]);
    let bool_slot =
        b.create_sized_stack_slot(StackSlotData::new(StackSlotKind::ExplicitSlot, 8, 3));
    let bool_addr = b.ins().stack_addr(ctx.ptr_ty, bool_slot, 0);
    let bit_v = b.ins().iconst(types::I32, bit as i64);
    let call = b.ins().call(
        ctx.helper(Helper::IsTryUnwrapHeap),
        &[
            ctx.interp,
            value_ptr,
            bool_addr,
            slot_ptr,
            heap.mask,
            bit_v,
            ctx.err_out,
        ],
    );
    let ok = b.inst_results(call)[0];
    let flag = b.ins().stack_load(ctx.ptr_ty, types::I64, bool_slot, 0);
    let cont = b.create_block();
    let bail = b.create_block();
    b.ins().brif(ok, cont, &[], bail, &[]);
    b.switch_to_block(bail);
    emit_error_return(b, ctx);
    b.switch_to_block(cont);
    b.def_var(vars[dst.0 as usize], flag);
    // No `def_var` for `inner`: its slot holds the value, its variable the slot.
}

/// Emits an index read `base[index]` with a *native* result, dispatched to the
/// VM's `index`. The two operands are marshalled as trampoline cells (base cell
/// 0, index cell 1) exactly like a method call's args, so the VM rebuilds any
/// index type; a raise (out of range, …) propagates like a call.
pub(super) fn emit_index_native(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    vars: &[Variable],
    dst: Reg,
    base: Reg,
    index: Reg,
) {
    let done = direct::emit_read_item(b, ctx, vars, dst, base, index);
    let (args_addr, kinds_addr) = marshal_trampoline_args(b, ctx, vars, &[base, index]);
    let n_v = b.ins().iconst(types::I32, 2);
    let result_ty = ctx.ty(dst);
    let (result_slot, result_addr, rk_v) = emit_result_cell(b, ctx, result_ty);
    let call = b.ins().call(
        ctx.helper(Helper::Index),
        &[args_addr, kinds_addr, n_v, result_addr, rk_v, ctx.err_out],
    );
    let ok = b.inst_results(call)[0];
    let value = read_native_result(b, ctx, result_slot, result_ty);

    let cont = b.create_block();
    let bail = b.create_block();
    b.ins().brif(ok, cont, &[], bail, &[]);
    b.switch_to_block(bail);
    emit_error_return(b, ctx);
    b.switch_to_block(cont);
    b.def_var(vars[dst.0 as usize], value);
    direct::emit_done(b, done);
}

/// Emits an index read whose result is an *owned heap* `Value` (a list/string
/// element, a slice): like [`emit_index_native`] but the owned clone lands in
/// `dst`'s spill slot, mirroring [`emit_method_heap`]. A raise leaves the slot's
/// bit clear.
pub(super) fn emit_index_heap(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    vars: &[Variable],
    dst: Reg,
    base: Reg,
    index: Reg,
) {
    let heap = ctx
        .heap
        .expect("a heap-result index implies an owned-heap spill area");
    let bit = heap.slots[dst.0 as usize].expect("a heap index dst is an owned slot");
    let (args_addr, kinds_addr) = marshal_trampoline_args(b, ctx, vars, &[base, index]);
    let slot_ptr = b.use_var(vars[dst.0 as usize]);
    let n_v = b.ins().iconst(types::I32, 2);
    let bit_v = b.ins().iconst(types::I32, bit as i64);
    let call = b.ins().call(
        ctx.helper(Helper::IndexHeap),
        &[
            args_addr,
            kinds_addr,
            n_v,
            slot_ptr,
            heap.mask,
            bit_v,
            ctx.err_out,
        ],
    );
    let ok = b.inst_results(call)[0];
    let cont = b.create_block();
    let bail = b.create_block();
    b.ins().brif(ok, cont, &[], bail, &[]);
    b.switch_to_block(bail);
    emit_error_return(b, ctx);
    b.switch_to_block(cont);
    // No `def_var`: the slot holds the value and the variable points at the slot.
}

/// Emits an index assignment `base[index] = value`, dispatched to the VM's
/// `set_index`. The three operands are marshalled as trampoline cells; the base
/// mutates through its shared `Arc`, so there is no result. A raise (an
/// out-of-range or immutable base) propagates like a call.
pub(super) fn emit_set_index(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    vars: &[Variable],
    base: Reg,
    index: Reg,
    value: Reg,
) {
    let done = direct::emit_write_item(b, ctx, vars, base, index, value);
    let (args_addr, kinds_addr) = marshal_trampoline_args(b, ctx, vars, &[base, index, value]);
    let n_v = b.ins().iconst(types::I32, 3);
    let call = b.ins().call(
        ctx.helper(Helper::SetIndex),
        &[ctx.interp, args_addr, kinds_addr, n_v, ctx.err_out],
    );
    let ok = b.inst_results(call)[0];
    let cont = b.create_block();
    let bail = b.create_block();
    b.ins().brif(ok, cont, &[], bail, &[]);
    b.switch_to_block(bail);
    emit_error_return(b, ctx);
    b.switch_to_block(cont);
    direct::emit_done(b, done);
}

/// Emits a check of the heap value `value` against the type at `ty` (a
/// pointer the JIT keeps alive), via the VM's strict check. A mismatch
/// raises.
pub(super) fn emit_check_type(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    vars: &[Variable],
    value: Reg,
    ty: *const RtType,
) {
    let ty_v = b.ins().iconst(ctx.ptr_ty, ty as i64);
    let value_ptr = b.use_var(vars[value.0 as usize]);
    let call = b.ins().call(
        ctx.helper(Helper::CheckType),
        &[ctx.interp, ty_v, value_ptr, ctx.err_out],
    );
    let ok = b.inst_results(call)[0];
    let cont = b.create_block();
    let bail = b.create_block();
    b.ins().brif(ok, cont, &[], bail, &[]);
    b.switch_to_block(bail);
    emit_error_return(b, ctx);
    b.switch_to_block(cont);
}

/// Emits the assignment of the heap value `src` to the variable in `dst`'s
/// owned slot, which keeps its type: see [`Helper::AssignSlot`]. A value of
/// another type raises.
pub(super) fn emit_assign_slot(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    vars: &[Variable],
    dst: Reg,
    src: Reg,
    may_be_unset: bool,
) {
    let heap = ctx
        .heap
        .expect("a heap assignment implies an owned-heap spill area");
    let slot = heap.slots[dst.0 as usize].expect("an assigned heap register is an owned slot");
    let slot_ptr = b.use_var(vars[dst.0 as usize]);
    let src_ptr = b.use_var(vars[src.0 as usize]);
    let bit_v = b.ins().iconst(types::I32, slot as i64);
    let unset_v = b.ins().iconst(types::I32, may_be_unset as i64);
    let call = b.ins().call(
        ctx.helper(Helper::AssignSlot),
        &[
            ctx.interp,
            slot_ptr,
            heap.mask,
            bit_v,
            src_ptr,
            unset_v,
            ctx.err_out,
        ],
    );
    let ok = b.inst_results(call)[0];
    let cont = b.create_block();
    let bail = b.create_block();
    b.ins().brif(ok, cont, &[], bail, &[]);
    b.switch_to_block(bail);
    emit_error_return(b, ctx);
    b.switch_to_block(cont);
}

/// Emits a check of the heap value in `value`'s owned slot against the type
/// at `ty` (a pointer the JIT keeps alive), storing back what the check
/// converts it to. A mismatch raises.
pub(super) fn emit_check_slot(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    vars: &[Variable],
    value: Reg,
    slot: u32,
    ty: *const RtType,
) {
    let heap = ctx
        .heap
        .expect("an owned slot implies an owned-heap spill area");
    let ty_v = b.ins().iconst(ctx.ptr_ty, ty as i64);
    let slot_ptr = b.use_var(vars[value.0 as usize]);
    let bit_v = b.ins().iconst(types::I32, slot as i64);
    let call = b.ins().call(
        ctx.helper(Helper::CheckSlot),
        &[ctx.interp, ty_v, slot_ptr, heap.mask, bit_v, ctx.err_out],
    );
    let ok = b.inst_results(call)[0];
    let cont = b.create_block();
    let bail = b.create_block();
    b.ins().brif(ok, cont, &[], bail, &[]);
    b.switch_to_block(bail);
    emit_error_return(b, ctx);
    b.switch_to_block(cont);
}

/// Emits a field assignment `base.field = value` (see [`Helper::SetField`]).
/// `base` crosses as a borrowed `*const Value` and `value` as one marshalled
/// cell; the result is in `dst`'s owned slot. When `dst == base` that is
/// base's own slot, and the VM changes the struct there in place, as the
/// interpreter does for an assignment to a local's field; otherwise it stores
/// a changed copy. `field_slot` is the instruction's cache of where the
/// field is, in the function this code is kept alive with. A raise leaves
/// the slot as it was.
#[allow(clippy::too_many_arguments)]
pub(super) fn emit_set_field(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    vars: &[Variable],
    dst: Reg,
    base: Reg,
    field: Symbol,
    value: Reg,
    field_slot: &xur_bytecode::FieldSlot,
) {
    let heap = ctx
        .heap
        .expect("a field assignment implies an owned-heap spill area");
    let bit = heap.slots[dst.0 as usize].expect("a field-assignment dst is an owned slot");
    // Only a variable's own field is assigned where the struct is.
    let done = if dst == base {
        direct::emit_write_field(b, ctx, vars, base, value, field_slot)
    } else {
        None
    };
    let (val_args, val_kinds) = marshal_trampoline_args(b, ctx, vars, &[value]);
    let base_ptr = b.use_var(vars[base.0 as usize]);
    let slot_ptr = b.use_var(vars[dst.0 as usize]);
    let sym_v = b.ins().iconst(types::I32, field.as_u32() as i64);
    let bit_v = b.ins().iconst(types::I32, bit as i64);
    let field_slot_v = b
        .ins()
        .iconst(ctx.ptr_ty, std::ptr::from_ref(field_slot) as i64);
    let call = b.ins().call(
        ctx.helper(Helper::SetField),
        &[
            ctx.interp,
            sym_v,
            base_ptr,
            val_args,
            val_kinds,
            slot_ptr,
            heap.mask,
            bit_v,
            field_slot_v,
            ctx.err_out,
        ],
    );
    let ok = b.inst_results(call)[0];
    let cont = b.create_block();
    let bail = b.create_block();
    b.ins().brif(ok, cont, &[], bail, &[]);
    b.switch_to_block(bail);
    emit_error_return(b, ctx);
    b.switch_to_block(cont);
    direct::emit_done(b, done);
}
