//! Building heap values: collections, closures, structs, records and ranges.

use super::*;

/// Emits a collection literal — a list, tuple or map, selected by `coll` (0, 1,
/// 2) — by marshalling its `items` as trampoline cells and having the VM build
/// the owned heap value into `dst`'s spill slot (a map's items are interleaved
/// keys and values). A raise (a map with a bad key) leaves the slot's bit clear.
pub(super) fn emit_build_collection(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    vars: &[Variable],
    dst: Reg,
    coll: i64,
    items: &[Reg],
) {
    let heap = ctx
        .heap
        .expect("a collection literal implies an owned-heap spill area");
    let bit = heap.slots[dst.0 as usize].expect("a collection literal dst is an owned slot");
    let (args_addr, kinds_addr) = marshal_trampoline_args(b, ctx, vars, items);
    let slot_ptr = b.use_var(vars[dst.0 as usize]);
    let coll_v = b.ins().iconst(types::I32, coll);
    let n_v = b.ins().iconst(types::I32, items.len() as i64);
    let bit_v = b.ins().iconst(types::I32, bit as i64);
    let call = b.ins().call(
        ctx.helper(Helper::BuildCollection),
        &[
            ctx.interp,
            coll_v,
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

/// Builds a list literal whose element type `elem` is written (`[a, b] as
/// [i64]`) into `dst`'s owned slot: the VM checks each item against `elem`
/// as the interpreter does, and a mismatch bails with its error.
pub(super) fn emit_build_typed_list(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    vars: &[Variable],
    dst: Reg,
    elem: &RtType,
    items: &[Reg],
) {
    let heap = ctx
        .heap
        .expect("a list literal implies an owned-heap spill area");
    let bit = heap.slots[dst.0 as usize].expect("a list literal dst is an owned slot");
    let pinned = *ctx
        .checked_types
        .get(&(elem as *const RtType))
        .expect("a written list element type is pinned with the checked types");
    let (args_addr, kinds_addr) = marshal_trampoline_args(b, ctx, vars, items);
    let slot_ptr = b.use_var(vars[dst.0 as usize]);
    let elem_v = b.ins().iconst(ctx.ptr_ty, pinned as i64);
    let n_v = b.ins().iconst(types::I32, items.len() as i64);
    let bit_v = b.ins().iconst(types::I32, bit as i64);
    let call = b.ins().call(
        ctx.helper(Helper::BuildTypedList),
        &[
            ctx.interp,
            elem_v,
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

/// Builds a closure value into `dst`'s owned slot. The captured registers are
/// marshalled as trampoline cells; the VM takes `closures[function]` of the
/// function being compiled ([`InnerCtx::owner`]) and builds the owned
/// `Value::closure`. Infallible, so there is no bail path.
pub(super) fn emit_closure(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    vars: &[Variable],
    dst: Reg,
    function: u32,
    captures: &[Reg],
) {
    let heap = ctx
        .heap
        .expect("a closure implies an owned-heap spill area");
    let bit = heap.slots[dst.0 as usize].expect("a closure dst is an owned slot");
    let (args_addr, kinds_addr) = marshal_trampoline_args(b, ctx, vars, captures);
    let slot_ptr = b.use_var(vars[dst.0 as usize]);
    let owner_v = b.ins().iconst(ctx.ptr_ty, ctx.owner as i64);
    let idx_v = b.ins().iconst(types::I32, function as i64);
    let n_v = b.ins().iconst(types::I32, captures.len() as i64);
    let bit_v = b.ins().iconst(types::I32, bit as i64);
    b.ins().call(
        ctx.helper(Helper::Closure),
        &[
            owner_v, idx_v, args_addr, kinds_addr, n_v, slot_ptr, heap.mask, bit_v,
        ],
    );
    // No `def_var`: the slot holds the value and the variable points at the slot.
}

/// Builds an owned ADT value `ctor(fields…)` into `dst`'s owned slot. The field
/// registers are marshalled as trampoline cells and the VM builds the owned
/// `Value::adt`. Infallible, so there is no bail path (like [`emit_closure`]).
pub(super) fn emit_build_adt(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    vars: &[Variable],
    dst: Reg,
    ctor: u32,
    fields: &[Reg],
) {
    let heap = ctx
        .heap
        .expect("an ADT literal implies an owned-heap spill area");
    let bit = heap.slots[dst.0 as usize].expect("an ADT literal dst is an owned slot");
    let (args_addr, kinds_addr) = marshal_trampoline_args(b, ctx, vars, fields);
    let slot_ptr = b.use_var(vars[dst.0 as usize]);
    let ctor_v = b.ins().iconst(types::I32, ctor as i64);
    let n_v = b.ins().iconst(types::I32, fields.len() as i64);
    let bit_v = b.ins().iconst(types::I32, bit as i64);
    b.ins().call(
        ctx.helper(Helper::BuildAdt),
        &[
            ctor_v, args_addr, kinds_addr, n_v, slot_ptr, heap.mask, bit_v,
        ],
    );
    // No `def_var`: the slot holds the value and the variable points at the slot.
}

/// Builds an owned anonymous record `@{…}` into `dst`'s owned slot. The field
/// names are marshalled as a parallel `u32` array and the values as cells;
/// infallible (`Record::new` never fails).
pub(super) fn emit_build_record_lit(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    vars: &[Variable],
    dst: Reg,
    fields: &[(Symbol, Reg)],
) {
    let heap = ctx
        .heap
        .expect("a record literal implies an owned-heap spill area");
    let bit = heap.slots[dst.0 as usize].expect("a record literal dst is an owned slot");
    let names: Vec<u32> = fields.iter().map(|(name, _)| name.as_u32()).collect();
    let values: Vec<Reg> = fields.iter().map(|(_, reg)| *reg).collect();
    let names_addr = marshal_symbols(b, ctx, &names);
    let (args_addr, kinds_addr) = marshal_trampoline_args(b, ctx, vars, &values);
    let slot_ptr = b.use_var(vars[dst.0 as usize]);
    let n_v = b.ins().iconst(types::I32, fields.len() as i64);
    let bit_v = b.ins().iconst(types::I32, bit as i64);
    b.ins().call(
        ctx.helper(Helper::BuildRecordLit),
        &[
            names_addr, args_addr, kinds_addr, n_v, slot_ptr, heap.mask, bit_v,
        ],
    );
    // No `def_var`: the slot holds the value and the variable points at the slot.
}

/// Builds an owned record of a native type `ty` into `dst`'s owned slot. Named
/// fields pass a parallel `Symbol` array; positional fields pass a null `names`
/// pointer. The VM checks the fields against the Rust type's shape and raises on
/// a mismatch.
pub(super) fn emit_build_record(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    vars: &[Variable],
    dst: Reg,
    ty_id: u32,
    variant: Option<Symbol>,
    fields: &RecordFields,
) {
    let heap = ctx.heap.expect("a record implies an owned-heap spill area");
    let bit = heap.slots[dst.0 as usize].expect("a record dst is an owned slot");
    let (names_addr, values): (Value, Vec<Reg>) = match fields {
        RecordFields::Named(fields) => {
            let names: Vec<u32> = fields.iter().map(|(name, _)| name.as_u32()).collect();
            let values = fields.iter().map(|(_, reg)| *reg).collect();
            (marshal_symbols(b, ctx, &names), values)
        }
        // Positional: a null `names` pointer tells the VM to build positionally.
        RecordFields::Positional(regs) => (b.ins().iconst(ctx.ptr_ty, 0), regs.clone()),
    };
    let (args_addr, kinds_addr) = marshal_trampoline_args(b, ctx, vars, &values);
    let slot_ptr = b.use_var(vars[dst.0 as usize]);
    let ty_v = b.ins().iconst(types::I32, ty_id as i64);
    let (variant_v, has_variant) = match variant {
        Some(sym) => (sym.as_u32() as i64, 1),
        None => (0, 0),
    };
    let variant_v = b.ins().iconst(types::I32, variant_v);
    let has_v = b.ins().iconst(types::I8, has_variant);
    let n_v = b.ins().iconst(types::I32, values.len() as i64);
    let bit_v = b.ins().iconst(types::I32, bit as i64);
    let call = b.ins().call(
        ctx.helper(Helper::BuildRecord),
        &[
            ctx.interp,
            ty_v,
            variant_v,
            has_v,
            names_addr,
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

/// Builds a range value (a slice bound like `s[1..3]`) into `dst`'s owned slot.
/// Each present bound is widened to i64 and passed with a non-zero `has` flag;
/// an absent bound passes 0 with a zero flag. The VM's `Range` holds
/// `Option<i64>`, which every native integer fits but a `u64` above
/// `i64::MAX`: that one raises, as when interpreted.
pub(super) fn emit_build_range(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    vars: &[Variable],
    dst: Reg,
    start: Option<Reg>,
    end: Option<Reg>,
    inclusive: bool,
) {
    let heap = ctx
        .heap
        .expect("a range value implies an owned-heap spill area");
    let bit = heap.slots[dst.0 as usize].expect("a range value dst is an owned slot");
    let mut bound = |reg: Option<Reg>| -> (Value, Value) {
        match reg {
            Some(r) => {
                let raw = b.use_var(vars[r.0 as usize]);
                let v = extend_to_i64(b, raw, ctx.ty(r));
                if ctx.ty(r) == NativeTy::U64 {
                    let too_large = b.ins().icmp_imm_s(IntCC::SignedLessThan, v, 0);
                    let raise = b.create_block();
                    let fits = b.create_block();
                    b.ins().brif(too_large, raise, &[], fits, &[]);
                    b.switch_to_block(raise);
                    emit_raise(b, ctx, Raised::RangeBound, Some(v), ctx.ty(r).tag());
                    emit_error_return(b, ctx);
                    b.switch_to_block(fits);
                }
                (v, b.ins().iconst(types::I32, 1))
            }
            None => (b.ins().iconst(types::I64, 0), b.ins().iconst(types::I32, 0)),
        }
    };
    let (start_v, has_start) = bound(start);
    let (end_v, has_end) = bound(end);
    let inc_v = b.ins().iconst(types::I32, inclusive as i64);
    let slot_ptr = b.use_var(vars[dst.0 as usize]);
    let bit_v = b.ins().iconst(types::I32, bit as i64);
    b.ins().call(
        ctx.helper(Helper::BuildRange),
        &[
            start_v, has_start, end_v, has_end, inc_v, slot_ptr, heap.mask, bit_v,
        ],
    );
    // No `def_var`: the slot holds the value and the variable points at the slot.
}
