//! Direct, trampoline, method and dynamic calls, and how their arguments and results cross.

use super::*;

/// Runs the `checks` of a direct call's arguments, in order, and returns the
/// arguments as they are passed: an untyped integer at its parameter's type.
/// A failed check is the callee's parameter's.
pub(super) fn emit_checked_args(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    vars: &[Variable],
    args: &[Reg],
    checks: &[ArgCheck],
) -> Vec<Value> {
    let mut passed: Vec<Value> = args
        .iter()
        .map(|arg| b.use_var(vars[arg.0 as usize]))
        .collect();
    for check in checks {
        match *check {
            ArgCheck::Heap {
                register,
                pinned,
                span,
            } => {
                let at_param = InnerCtx { span, ..ctx };
                emit_check_type(b, at_param, vars, Reg(register), ctx.param_types[pinned]);
            }
            ArgCheck::UntypedInt { index, kind, span } => {
                let at_param = InnerCtx { span, ..ctx };
                passed[index] = emit_untyped_as(b, at_param, vars, args[index], kind);
            }
        }
    }
    passed
}

/// Emits a call. `direct` are the arguments for a call straight to the
/// callee's body, or `None` for one through the VM. An in-group callee is a direct native call to its inner entry
/// (arguments in registers); anything else goes through the trampoline. Either
/// way, a raised error (`ok == 0`) is propagated by returning `(0, 0)` after
/// `exit`; a successful i64 result is stored into `dst`.
pub(super) fn emit_call(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    vars: &[Variable],
    dst: Reg,
    callee_def: u32,
    args: &[Reg],
    direct: Option<Vec<Value>>,
) {
    let direct =
        direct.and_then(|passed| Some((ctx.inner_refs.get(&callee_def).copied()?, passed)));
    if ctx.ty(dst).is_heap() {
        emit_call_heap(b, ctx, vars, dst, callee_def, args, direct);
        return;
    }
    let (ok, value) = if let Some((inner_ref, passed)) = direct {
        // Direct native call: pass interp + err_out + the argument registers.
        let mut call_args = vec![ctx.interp, ctx.err_out];
        call_args.extend(passed);
        let call = b.ins().call(inner_ref, &call_args);
        (b.inst_results(call)[0], b.inst_results(call)[1])
    } else {
        // Trampoline for an out-of-group callee: marshal the args into cells +
        // kind tags, hand the callee's DefId to the runtime, read the result.
        let (args_addr, kinds_addr) = marshal_trampoline_args(b, ctx, vars, args);
        let def_v = b.ins().iconst(types::I32, callee_def as i64);
        let n_v = b.ins().iconst(types::I32, args.len() as i64);
        let result_ty = ctx.ty(dst);
        let (result_slot, result_addr, rk_v) = emit_result_cell(b, ctx, result_ty);
        let call = b.ins().call(
            ctx.helper(Helper::Call),
            &[
                ctx.interp,
                def_v,
                args_addr,
                n_v,
                kinds_addr,
                result_addr,
                rk_v,
                ctx.err_out,
            ],
        );
        let ok = b.inst_results(call)[0];
        let value = read_native_result(b, ctx, result_slot, result_ty);
        (ok, value)
    };

    let cont = b.create_block();
    let bail = b.create_block();
    b.ins().brif(ok, cont, &[], bail, &[]);

    // The callee already wrote the error into err_out; unwind (exit) and
    // propagate.
    b.switch_to_block(bail);
    emit_error_return(b, ctx);

    b.switch_to_block(cont);
    b.def_var(vars[dst.0 as usize], value);
}

/// Emits a call to `callee_def` whose result is an owned heap value, stored
/// into `dst`'s spill slot. A compiled callee (`direct`) writes its whole
/// `RunResult<Value>` into the result slot it is given, so it gets a fresh one
/// here, which `TakeCallResult` then empties: the value into `dst`'s slot, or
/// the error into this function's own result slot. Any other callee goes
/// through the `CallHeap` trampoline.
pub(super) fn emit_call_heap(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    vars: &[Variable],
    dst: Reg,
    callee_def: u32,
    args: &[Reg],
    direct: Option<(FuncRef, Vec<Value>)>,
) {
    let heap = ctx
        .heap
        .expect("a heap call result implies an owned-heap spill area");
    let bit = heap.slots[dst.0 as usize].expect("a heap call result is an owned slot");
    let slot_ptr = b.use_var(vars[dst.0 as usize]);
    let bit_v = b.ins().iconst(types::I32, bit as i64);
    let ok = if let Some((inner_ref, passed)) = direct {
        let result_slot = b.create_sized_stack_slot(StackSlotData::new(
            StackSlotKind::ExplicitSlot,
            ctx.layout.result_size,
            ctx.layout.result_align.trailing_zeros() as u8,
        ));
        let result_addr = b.ins().stack_addr(ctx.ptr_ty, result_slot, 0);
        let mut call_args = vec![ctx.interp, result_addr];
        call_args.extend(passed);
        // The callee's `ok` flag is also in the result it wrote.
        b.ins().call(inner_ref, &call_args);
        let take = b.ins().call(
            ctx.helper(Helper::TakeCallResult),
            &[result_addr, slot_ptr, heap.mask, bit_v, ctx.err_out],
        );
        b.inst_results(take)[0]
    } else {
        let (args_addr, kinds_addr) = marshal_trampoline_args(b, ctx, vars, args);
        let def_v = b.ins().iconst(types::I32, callee_def as i64);
        let n_v = b.ins().iconst(types::I32, args.len() as i64);
        let call = b.ins().call(
            ctx.helper(Helper::CallHeap),
            &[
                ctx.interp,
                def_v,
                args_addr,
                n_v,
                kinds_addr,
                slot_ptr,
                heap.mask,
                bit_v,
                ctx.err_out,
            ],
        );
        b.inst_results(call)[0]
    };
    let cont = b.create_block();
    let bail = b.create_block();
    b.ins().brif(ok, cont, &[], bail, &[]);
    b.switch_to_block(bail);
    emit_error_return(b, ctx);
    b.switch_to_block(cont);
}

/// Spills `args` into a stack slot of 8-byte cells plus a parallel `u32`
/// kind-tag slot, for a trampoline (function- or method-) call. An `f32` stores
/// its `f64` widening, an integer sign/zero-extends to i64, and a heap value
/// stores its borrowed `*const Value` pointer (already a pointer-width int).
/// Returns `(args_addr, kinds_addr)`.
pub(super) fn marshal_trampoline_args(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    vars: &[Variable],
    args: &[Reg],
) -> (Value, Value) {
    let n = args.len();
    let args_slot = b.create_sized_stack_slot(StackSlotData::new(
        StackSlotKind::ExplicitSlot,
        (n.max(1) * 8) as u32,
        3,
    ));
    let kinds_slot = b.create_sized_stack_slot(StackSlotData::new(
        StackSlotKind::ExplicitSlot,
        (n.max(1) * 4) as u32,
        2,
    ));
    for (i, arg) in args.iter().enumerate() {
        let (cell, tag) = emit_cell(b, ctx, vars, *arg);
        b.ins()
            .stack_store(ctx.ptr_ty, cell, args_slot, (i * 8) as i32);
        b.ins()
            .stack_store(ctx.ptr_ty, tag, kinds_slot, (i * 4) as i32);
    }
    (
        b.ins().stack_addr(ctx.ptr_ty, args_slot, 0),
        b.ins().stack_addr(ctx.ptr_ty, kinds_slot, 0),
    )
}

/// The cell the value of `reg` crosses to the VM as (an `f64` for a float,
/// else an `i64`), and its [`CellKind`].
pub(super) fn emit_cell(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    vars: &[Variable],
    reg: Reg,
) -> (Value, Value) {
    let ty = ctx.ty(reg);
    let v = b.use_var(vars[reg.0 as usize]);
    let cell = if ty == NativeTy::F32 {
        b.ins().fpromote(types::F64, v)
    } else if ty.is_float() || ty.is_heap() {
        v
    } else {
        extend_to_i64(b, v, ty)
    };
    (cell, emit_cell_kind(b, ctx, reg))
}

/// The [`CellKind`] of the value `reg` holds now.
fn emit_cell_kind(b: &mut FunctionBuilder, ctx: InnerCtx<'_>, reg: Reg) -> Value {
    let ty = ctx.ty(reg);
    let kind = if ctx.untyped_ints.contains(&(reg.0 as usize)) {
        CellKind::UntypedInt
    } else if computed_kind(ty).is_none() {
        ty.cell_kind()
    } else {
        match ctx.word_kinds.kind(reg) {
            WordKind::Known(kind) => CellKind::of_int(kind),
            WordKind::Unknown => ty.cell_kind(),
            WordKind::Changing => {
                // Held as an `IntKind`: one of the two its native type has.
                let held = b.use_var(ctx.changing_kinds[&(reg.0 as usize)]);
                let (word, size) = match ty {
                    NativeTy::U64 => (IntKind::U64, IntKind::Usize),
                    _ => (IntKind::I64, IntKind::Isize),
                };
                let is_size = b
                    .ins()
                    .icmp_imm_s(IntCC::Equal, held, i64::from(size as u32));
                let tag = |kind| i64::from(CellKind::of_int(kind) as u32);
                let size = b.ins().iconst(types::I32, tag(size));
                let word = b.ins().iconst(types::I32, tag(word));
                return b.ins().select(is_size, size, word);
            }
        }
    };
    b.ins().iconst(types::I32, i64::from(kind as u32))
}

/// Marshals `n` field-name `Symbol` ids into a stack slot of `n` `u32`s
/// (parallel to a record's value cells), returning its address. The VM reads it
/// as `*const u32`.
pub(super) fn marshal_symbols(b: &mut FunctionBuilder, ctx: InnerCtx<'_>, names: &[u32]) -> Value {
    let slot = b.create_sized_stack_slot(StackSlotData::new(
        StackSlotKind::ExplicitSlot,
        (names.len().max(1) * 4) as u32,
        2,
    ));
    for (i, &sym) in names.iter().enumerate() {
        let v = b.ins().iconst(types::I32, sym as i64);
        b.ins().stack_store(ctx.ptr_ty, v, slot, (i * 4) as i32);
    }
    b.ins().stack_addr(ctx.ptr_ty, slot, 0)
}

/// Makes the cell a helper writes a native result of `result_ty` to, and
/// returns it with its address and the [`ResultKind`] to ask for. For a
/// result declared as an integer type, the cell is followed by the place of
/// the declaration.
pub(super) fn emit_result_cell(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    result_ty: NativeTy,
) -> (cranelift::codegen::ir::StackSlot, Value, Value) {
    let size = if ctx.declared.is_some() { 24 } else { 8 };
    let slot = b.create_sized_stack_slot(StackSlotData::new(StackSlotKind::ExplicitSlot, size, 3));
    if let Some(declared) = ctx.declared {
        for (offset, place) in [(8, declared.check.start), (16, declared.check.end)] {
            let place = b.ins().iconst(types::I64, place as i64);
            b.ins().stack_store(ctx.ptr_ty, place, slot, offset);
        }
    }
    let address = b.ins().stack_addr(ctx.ptr_ty, slot, 0);
    let kind = ResultKind {
        cell: result_ty.cell_kind(),
        declared: ctx.declared.map(|declared| declared.kind),
    };
    let kind = b.ins().iconst(types::I32, kind.to_abi() as i64);
    (slot, address, kind)
}

/// Reads a trampoline call's native result from its slot, narrowing to the
/// destination's width (`f32` via `fdemote`, a sub-64-bit int via `ireduce`).
pub(super) fn read_native_result(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    result_slot: cranelift::codegen::ir::StackSlot,
    result_ty: NativeTy,
) -> Value {
    if result_ty.is_float() {
        let f = b.ins().stack_load(ctx.ptr_ty, types::F64, result_slot, 0);
        if result_ty == NativeTy::F32 {
            b.ins().fdemote(types::F32, f)
        } else {
            f
        }
    } else {
        let raw = b.ins().stack_load(ctx.ptr_ty, types::I64, result_slot, 0);
        if result_ty.bits() < 64 {
            b.ins().ireduce(result_ty.clif(), raw)
        } else {
            raw
        }
    }
}

/// Emits a method call `receiver.<method>(args)` dispatched through the VM
/// trampoline (every method but an inline numeric intrinsic lands here). The
/// receiver is marshalled as cell 0; the method name crosses as its interned
/// `Symbol` id (an immediate `u32`), which the VM re-resolves O(1). The result
/// is native in B1 (heap results fall back in `analyze`). A raise propagates
/// like a call.
pub(super) fn emit_method(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    vars: &[Variable],
    dst: Reg,
    receiver: Reg,
    method: Symbol,
    args: &[Reg],
) {
    let mut cells = Vec::with_capacity(1 + args.len());
    cells.push(receiver);
    cells.extend_from_slice(args);
    let (args_addr, kinds_addr) = marshal_trampoline_args(b, ctx, vars, &cells);
    let sym_v = b.ins().iconst(types::I32, method.as_u32() as i64);
    let n_v = b.ins().iconst(types::I32, cells.len() as i64);
    let result_ty = ctx.ty(dst);
    let (result_slot, result_addr, rk_v) = emit_result_cell(b, ctx, result_ty);
    let call = b.ins().call(
        ctx.helper(Helper::MethodCall),
        &[
            ctx.interp,
            sym_v,
            args_addr,
            kinds_addr,
            n_v,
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
    b.def_var(vars[dst.0 as usize], value);
}

/// Emits a method call whose result is an *owned* heap `Value` (`s.to_upper()`,
/// `s.trim()`, …). Like [`emit_method`] but the VM stores the result into `dst`'s
/// spill slot (setting its liveness bit) instead of a native result cell; `dst`'s
/// variable already holds the slot's address (set in `build_inner`), so a later
/// use of `dst` as a receiver/arg passes that pointer. A raise propagates like a
/// call — and because the slot's bit is set only on success, a raising call
/// leaves nothing extra to drop.
#[allow(clippy::too_many_arguments)]
pub(super) fn emit_method_heap(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    vars: &[Variable],
    dst: Reg,
    receiver: Reg,
    method: Symbol,
    args: &[Reg],
) {
    let heap = ctx
        .heap
        .expect("a heap-result method call implies an owned-heap spill area");
    let bit = heap.slots[dst.0 as usize].expect("a heap method dst is an owned slot");
    let mut cells = Vec::with_capacity(1 + args.len());
    cells.push(receiver);
    cells.extend_from_slice(args);
    let (args_addr, kinds_addr) = marshal_trampoline_args(b, ctx, vars, &cells);
    let slot_ptr = b.use_var(vars[dst.0 as usize]);
    let sym_v = b.ins().iconst(types::I32, method.as_u32() as i64);
    let n_v = b.ins().iconst(types::I32, cells.len() as i64);
    let bit_v = b.ins().iconst(types::I32, bit as i64);
    let call = b.ins().call(
        ctx.helper(Helper::MethodCallHeap),
        &[
            ctx.interp,
            sym_v,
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
    // No `def_var`: the slot holds the value and the variable already points at
    // the slot.
}

/// A dynamic call `callee(args)` with a native result. The callee is marshalled
/// as the first trampoline cell, the arguments after; the VM's `call_value`
/// dispatches. Result and raise as in [`emit_method`].
pub(super) fn emit_dynamic_call(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    vars: &[Variable],
    dst: Reg,
    callee: Reg,
    args: &[Reg],
) {
    let mut cells = Vec::with_capacity(1 + args.len());
    cells.push(callee);
    cells.extend_from_slice(args);
    let (args_addr, kinds_addr) = marshal_trampoline_args(b, ctx, vars, &cells);
    let n_v = b.ins().iconst(types::I32, cells.len() as i64);
    let result_ty = ctx.ty(dst);
    let (result_slot, result_addr, rk_v) = emit_result_cell(b, ctx, result_ty);
    let call = b.ins().call(
        ctx.helper(Helper::CallDynamic),
        &[
            ctx.interp,
            args_addr,
            kinds_addr,
            n_v,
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
    b.def_var(vars[dst.0 as usize], value);
}

/// Like [`emit_dynamic_call`] but the result is an owned heap value, landing in `dst`'s
/// spill slot (as in [`emit_method_heap`]).
pub(super) fn emit_dynamic_call_heap(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    vars: &[Variable],
    dst: Reg,
    callee: Reg,
    args: &[Reg],
) {
    let heap = ctx
        .heap
        .expect("a heap-result dynamic call implies an owned-heap spill area");
    let bit = heap.slots[dst.0 as usize].expect("a heap dynamic-call dst is an owned slot");
    let mut cells = Vec::with_capacity(1 + args.len());
    cells.push(callee);
    cells.extend_from_slice(args);
    let (args_addr, kinds_addr) = marshal_trampoline_args(b, ctx, vars, &cells);
    let slot_ptr = b.use_var(vars[dst.0 as usize]);
    let n_v = b.ins().iconst(types::I32, cells.len() as i64);
    let bit_v = b.ins().iconst(types::I32, bit as i64);
    let call = b.ins().call(
        ctx.helper(Helper::CallDynamicHeap),
        &[
            ctx.interp,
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
    // No `def_var`: the slot holds the value and the variable already points at
    // the slot.
}
