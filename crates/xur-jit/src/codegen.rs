//! Translating xur bytecode to Cranelift IR.
//!
//! Each compiled function is emitted as **two** Cranelift functions:
//!
//! - an *inner* function `fn(interp, err_out, a0..aN) -> (ok, value)` holding
//!   the actual body, with arguments passed in registers and the i64 result
//!   returned directly. A call to another compiled function in the same group
//!   is a direct Cranelift `call` to that function's inner entry — no VM
//!   re-entry; a call to anything else goes through the runtime trampoline
//!   (`xur_jit_call`). `ok == 0` means it raised: the error has been written to
//!   `err_out` (the top-level result slot, threaded down unchanged) and every
//!   caller propagates by returning `(0, 0)`. Recursion depth is bounded by the
//!   `xur_jit_enter`/`xur_jit_exit` helpers so infinite recursion raises rather
//!   than overflowing the real stack.
//! - a *wrapper* function `fn(interp, frame, out)` (the [`crate::JitEntry`] ABI)
//!   that the VM calls: it loads the parameters from the call `Frame`, invokes
//!   the inner function, and boxes the result (or leaves the error in `out`).
//!
//! Registers live as native Cranelift variables (the frontend builds the SSA
//! form), typed i64 or f64 per [`crate::analysis`]. Trapping ops (div/rem) and
//! validating ops (shifts) emit a guard that raises exactly as the interpreter
//! does, as do ordered float comparisons on a NaN operand.

use std::collections::{HashMap, HashSet};

use cranelift::codegen::ir::{FuncRef, UserFuncName};
use cranelift::prelude::*;
use cranelift_jit::JITModule;
use cranelift_module::{FuncId, Linkage, Module};
use strum::{EnumCount, IntoEnumIterator};
use xur_bytecode::{
    BinOpKind, Constant, DefRef, Function, InstKind, LitElem, RecordFields, Reg, RtType,
    Terminator, UnOp,
};
use xur_span::Symbol;

use crate::abi::{AbiTy, Helper, ScalarConst, UNTYPED_INT_TAG};
use crate::analysis::{Analysis, Cast, NativeTy};
use crate::loops::RangeLoops;
use crate::param_checks::CallArgs;
use crate::{JitError, ValueLayout};

/// The error message the interpreter (`xur-vm` `ops.rs`) raises for `x / 0`.
const DIV_BY_ZERO_MSG: &str = "attempt to divide by zero";
/// The prefix of the interpreter's out-of-range shift error; the raise helper
/// appends `": {count}"`, reproducing `"invalid shift amount: {b}"`.
const BAD_SHIFT_MSG: &str = "invalid shift amount";

/// Declares the inner and wrapper functions for the group member named `name`
/// (its xur path), returning `(inner_id, wrapper_id)`. The symbols are
/// `xur::<name>#<unique>` and `…::wrap`, so IR dumps, perf maps and backtraces
/// show the xur function; `unique` keeps a recompiled function's symbols
/// distinct. Call this for every group member before defining any, so a
/// member's `build_inner` can reference the others' inner ids.
pub(crate) fn declare_member(
    module: &mut JITModule,
    name: &str,
    unique: u32,
    analysis: &Analysis,
) -> Result<(FuncId, FuncId), JitError> {
    let inner_symbol = format!("xur::{name}#{unique}");
    let inner_sig = inner_signature(module, analysis);
    let inner_id = module
        .declare_function(&inner_symbol, Linkage::Local, &inner_sig)
        .map_err(|e| JitError::Setup(e.to_string()))?;

    let ptr = module.target_config().pointer_type();
    let mut wrap_sig = module.make_signature();
    wrap_sig.params.push(AbiParam::new(ptr)); // interp
    wrap_sig.params.push(AbiParam::new(ptr)); // frame
    wrap_sig.params.push(AbiParam::new(ptr)); // out
    let wrapper_id = module
        .declare_function(&format!("{inner_symbol}::wrap"), Linkage::Export, &wrap_sig)
        .map_err(|e| JitError::Setup(e.to_string()))?;

    Ok((inner_id, wrapper_id))
}

/// The declared symbol of `id` as the IR function's name, so an IR dump reads
/// `function "xur::fib#0"(...)` rather than `function u0:3(...)`.
fn symbol_name(module: &JITModule, id: FuncId) -> UserFuncName {
    match &module.declarations().get_function_decl(id).name {
        Some(name) => UserFuncName::testcase(name),
        None => UserFuncName::user(0, id.as_u32()),
    }
}

/// The signature of an inner function: `fn(interp: ptr, err_out: ptr, a0..aN)
/// -> (ok: i8, value)`, where each `aK` and `value` are i64 or f64 per the
/// native types. A closure that assigns its captures takes one more
/// parameter, the frame it was called with, to store them back into (see
/// [`Analysis::assigned_captures`](crate::analysis::Analysis)).
fn inner_signature(module: &JITModule, analysis: &Analysis) -> Signature {
    let ptr = module.target_config().pointer_type();
    let mut sig = module.make_signature();
    sig.params.push(AbiParam::new(ptr)); // interp
    sig.params.push(AbiParam::new(ptr)); // err_out
    for &p in &analysis.params {
        sig.params.push(AbiParam::new(p.clif()));
    }
    if !analysis.assigned_captures.is_empty() {
        sig.params.push(AbiParam::new(ptr)); // frame
    }
    let ret = analysis.ret;
    sig.returns.push(AbiParam::new(types::I8)); // ok
    sig.returns.push(AbiParam::new(ret.clif())); // value
    sig
}

/// The Cranelift type for an ABI type, resolving `Ptr` to the host width.
fn abi_clif(ty: AbiTy, ptr: Type) -> Type {
    match ty {
        AbiTy::Ptr => ptr,
        AbiTy::I8 => types::I8,
        AbiTy::I32 => types::I32,
        AbiTy::I64 => types::I64,
        AbiTy::F32 => types::F32,
        AbiTy::F64 => types::F64,
    }
}

/// The Cranelift signature of a runtime helper, from its [`Helper`] ABI shape.
fn helper_signature(helper: Helper, module: &JITModule) -> Signature {
    let ptr = module.target_config().pointer_type();
    let mut sig = module.make_signature();
    for &p in helper.params() {
        sig.params.push(AbiParam::new(abi_clif(p, ptr)));
    }
    if let Some(r) = helper.ret() {
        sig.returns.push(AbiParam::new(abi_clif(r, ptr)));
    }
    sig
}

/// An imported [`FuncRef`] for every runtime [`Helper`], in one function. One
/// `declare` call replaces the per-helper signature/import boilerplate; a
/// helper that a given function never calls is simply never referenced.
#[derive(Clone, Copy)]
struct HelperRefs([FuncRef; Helper::COUNT]);

impl HelperRefs {
    /// Declares (and imports into `func`) every helper. Harmless to declare one
    /// the function won't call — an unreferenced import emits nothing.
    fn declare(
        module: &mut JITModule,
        func: &mut cranelift::codegen::ir::Function,
    ) -> Result<Self, JitError> {
        let mut refs = Vec::with_capacity(Helper::COUNT);
        for helper in Helper::iter() {
            let sig = helper_signature(helper, module);
            let id = module
                .declare_function(helper.name(), Linkage::Import, &sig)
                .map_err(|e| JitError::Setup(e.to_string()))?;
            refs.push(module.declare_func_in_func(id, func));
        }
        Ok(HelperRefs(refs.try_into().expect("one ref per Helper")))
    }

    /// The imported ref for `helper`, indexed by its declaration order (which
    /// `Helper::iter` yields, and which `helper as usize` matches).
    fn get(self, helper: Helper) -> FuncRef {
        self.0[helper as usize]
    }
}

/// The helper refs and threaded pointers an inner function's instructions need.
/// All fields are `Copy` (the map borrows are shared references).
/// The owned-heap spill area of a compiled function: a native stack region of
/// `Value`-sized slots plus a `u64` liveness mask. Every unsafe `Value`
/// write/drop happens in a VM helper; the JIT only passes these pointers and a
/// slot's bit index. `None` on [`InnerCtx`] means the function holds no owned
/// heap values.
#[derive(Clone, Copy)]
struct HeapSpill<'a> {
    /// Base of the spill area; owned slot `i` is at `base + i * value_size`.
    base: Value,
    /// Pointer to the `u64` liveness mask (bit `i` set ⇒ slot `i` holds a live
    /// `Value` to drop).
    mask: Value,
    /// Each register's owned-heap slot index (`None` = native or a borrowed
    /// heap param); from [`Analysis::heap_slots`](crate::analysis::Analysis).
    slots: &'a [Option<u32>],
}

#[derive(Clone, Copy)]
struct InnerCtx<'a> {
    /// The `*mut Interp`, forwarded to the call/exit helpers and nested calls.
    interp: Value,
    /// The top-level `RunResult<Value>` slot; threaded unchanged into every
    /// nested call and written by a raise.
    err_out: Value,
    /// The imported runtime helpers (exit/raise/call/frem/…); see [`Helper`].
    helpers: HelperRefs,
    /// In-group callees' inner entries, by `DefId` index (direct native calls).
    inner_refs: &'a HashMap<u32, FuncRef>,
    /// The recognised integer-range `for` loops (folded into native counters).
    range_loops: &'a RangeLoops,
    /// Each range loop's native `(current, end, exhausted)` i64 variables, by
    /// its `iter` register index.
    loop_state: &'a HashMap<u32, (Variable, Variable, Variable)>,
    /// Each register's native type (i64 or f64), for picking int vs float ops.
    types: &'a [NativeTy],
    /// The function's return native type, so the error tail returns a `value`
    /// of the signature's type (its bits are ignored, but the type must match).
    ret_ty: NativeTy,
    /// The host pointer width, for emitting message pointers/lengths as consts.
    ptr_ty: Type,
    /// The owned-heap spill area, if the function holds any owned heap values.
    heap: Option<HeapSpill<'a>>,
    /// Recognised int→int `as` casts, keyed by the dst register they land in
    /// (from [`Analysis::casts`](crate::analysis::Analysis)). The `Copy` that
    /// defines such a dst is lowered as a checked conversion.
    casts: &'a HashMap<u32, Cast>,
    /// The heap types this function's `check`s compare against, by the
    /// address of each in the bytecode: a copy the [`Jit`](crate::Jit) keeps
    /// for as long as the compiled code, which the helper is given.
    checked_types: &'a HashMap<*const RtType, *const RtType>,
    /// The types this function's parameter checks name, by
    /// [`ParamChecks::pinned`](crate::param_checks::ParamChecks) index.
    param_types: &'a [*const RtType],
    /// How each direct call passes its arguments, by `(block, instruction)`.
    call_args: &'a HashMap<(usize, usize), CallArgs>,
    /// The VM's value and call-result layout.
    layout: ValueLayout,
    /// The function being compiled, which the [`Jit`](crate::Jit) keeps alive
    /// as long as its code: a `Closure` builds its value from this function's
    /// `closures[idx]`. A pointer rather than a `DefId`, as a closure body
    /// (which can itself build closures) has none.
    owner: *const Function,
    /// For a closure that assigns its captures: where every exit stores them.
    capture_writeback: Option<CaptureWriteback<'a>>,
    /// The `i64` registers holding untyped integers, boxed as untyped when
    /// marshalled (see [`Analysis::untyped_ints`](crate::analysis::Analysis)).
    untyped_ints: &'a HashSet<usize>,
}

/// Where a closure's assigned captures go on each exit (see
/// [`emit_capture_writeback`]).
#[derive(Clone, Copy)]
struct CaptureWriteback<'a> {
    /// The frame the closure was called with.
    frame: Value,
    /// The assigned capture registers.
    registers: &'a [u32],
    /// Every register's variable, to read the captures' final values.
    vars: &'a [Variable],
}

impl InnerCtx<'_> {
    fn ty(&self, reg: Reg) -> NativeTy {
        self.types[reg.0 as usize]
    }

    /// The imported ref for a runtime helper.
    fn helper(&self, helper: Helper) -> FuncRef {
        self.helpers.get(helper)
    }
}

/// Sign/zero-extends a native integer value to i64 (per `ty`'s signedness), for
/// the call/return ABI where integer bits cross as a full i64. A 64-bit value
/// passes through unchanged.
fn extend_to_i64(b: &mut FunctionBuilder, v: Value, ty: NativeTy) -> Value {
    if ty.bits() >= 64 {
        v
    } else if ty.is_signed() {
        b.ins().sextend(types::I64, v)
    } else {
        b.ins().uextend(types::I64, v)
    }
}

/// A zero constant of the given native type.
fn typed_zero(b: &mut FunctionBuilder, ty: NativeTy) -> Value {
    match ty {
        NativeTy::F64 => b.ins().f64const(0.0),
        NativeTy::F32 => b.ins().f32const(0.0),
        _ => b.ins().iconst(ty.clif(), 0), // any integer width
    }
}

/// Builds the inner function of `function` into `ctx.func` and defines it in
/// `module` under `inner_id`. `group_inner_ids` maps each in-group callee's
/// `DefId` index to its inner `FuncId` (for direct calls).
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_inner(
    function: &Function,
    inner_id: FuncId,
    group_inner_ids: &HashMap<u32, FuncId>,
    analysis: &Analysis,
    layout: ValueLayout,
    checked_types: &HashMap<*const RtType, *const RtType>,
    param_types: &[*const RtType],
    ctx: &mut cranelift::codegen::Context,
    builder_ctx: &mut FunctionBuilderContext,
    module: &mut JITModule,
) -> Result<(), JitError> {
    let ptr = module.target_config().pointer_type();
    let reg_types = &analysis.types;
    let ret_ty = analysis.ret;

    ctx.func.signature = inner_signature(module, analysis);
    ctx.func.name = symbol_name(module, inner_id);

    {
        let mut b = FunctionBuilder::new(&mut ctx.func, builder_ctx);
        let helpers = HelperRefs::declare(module, b.func)?;

        // Direct-call targets: an inner `FuncRef` for each in-group callee this
        // function calls (a `CallStatic` whose callee is a compiled member).
        let mut inner_refs: HashMap<u32, FuncRef> = HashMap::new();
        for inst in function.blocks.iter().flat_map(|block| &block.insts) {
            if let InstKind::CallStatic { def, .. } = &inst.kind {
                let callee = def.as_u32();
                if let Some(&cid) = group_inner_ids.get(&callee) {
                    inner_refs
                        .entry(callee)
                        .or_insert_with(|| module.declare_func_in_func(cid, b.func));
                }
            }
        }

        let entry = b.create_block();
        let bytecode_blocks: Vec<Block> = (0..function.blocks.len())
            .map(|_| b.create_block())
            .collect();
        // One Cranelift variable per register, typed per the inference.
        let vars: Vec<Variable> = reg_types.iter().map(|t| b.declare_var(t.clif())).collect();
        // Native state for each recognised integer-range loop: a `current`
        // counter, its `end` bound, and an `exhausted` flag (for `a..=b` to stop
        // at i64::MAX without wrapping), all i64. Keyed by the `iter` register.
        let loop_state: HashMap<u32, (Variable, Variable, Variable)> = analysis
            .range_loops
            .by_iter
            .keys()
            .map(|&iter| {
                (
                    iter,
                    (
                        b.declare_var(types::I64),
                        b.declare_var(types::I64),
                        b.declare_var(types::I64),
                    ),
                )
            })
            .collect();

        b.switch_to_block(entry);
        b.append_block_params_for_function_params(entry);
        let interp = b.block_params(entry)[0];
        let err_out = b.block_params(entry)[1];
        // Define every register up front (to a typed zero of its own width),
        // then the params from the argument block params (which follow interp +
        // err_out).
        let izero = b.ins().iconst(types::I64, 0);
        for (&var, &t) in vars.iter().zip(reg_types) {
            let z = typed_zero(&mut b, t);
            b.def_var(var, z);
        }
        // Initialise the loop counters too (all i64; the `Range` site overwrites
        // them before the loop runs — this just keeps every variable defined on
        // the entry path).
        for &(current, end_var, exhausted) in loop_state.values() {
            b.def_var(current, izero);
            b.def_var(end_var, izero);
            b.def_var(exhausted, izero);
        }
        // The argument block params follow interp + err_out; copy them out
        // before the mutating `def_var` loop.
        let nparams = analysis.params.len();
        let params: Vec<Value> = b.block_params(entry)[2..2 + nparams].to_vec();
        let capture_frame =
            (!analysis.assigned_captures.is_empty()).then(|| b.block_params(entry)[2 + nparams]);
        for (&var, &arg) in vars.iter().zip(&params) {
            b.def_var(var, arg);
        }

        // Owned-heap spill area: a native region of `Value`-sized slots plus a
        // `u64` liveness mask, empty on entry. Every owned heap value the
        // function produces lives here and is dropped on every exit; the JIT
        // only ever hands the base/mask/slot-index to VM helpers, so it never
        // constructs, clones, or drops a `Value` itself.
        let heap = if analysis.n_heap_slots > 0 {
            let spill_slot = b.create_sized_stack_slot(StackSlotData::new(
                StackSlotKind::ExplicitSlot,
                analysis.n_heap_slots * layout.value_size,
                layout.value_align.trailing_zeros() as u8,
            ));
            let mask_slot =
                b.create_sized_stack_slot(StackSlotData::new(StackSlotKind::ExplicitSlot, 8, 3));
            let base = b.ins().stack_addr(ptr, spill_slot, 0);
            let mask = b.ins().stack_addr(ptr, mask_slot, 0);
            // Clear the mask before the depth guard — the overflow path below
            // returns without dropping, relying on the mask being empty.
            let zero64 = b.ins().iconst(types::I64, 0);
            b.ins().stack_store(ptr, zero64, mask_slot, 0);
            // Point each owned-heap register's variable at its (constant) slot
            // address; the producing helper fills the slot's contents later, and
            // a use of the register as a receiver/arg passes this pointer.
            for (reg, slot) in analysis.heap_slots.iter().enumerate() {
                if let Some(slot) = slot {
                    let slot_ptr =
                        b.ins()
                            .stack_addr(ptr, spill_slot, (slot * layout.value_size) as i32);
                    b.def_var(vars[reg], slot_ptr);
                }
            }
            Some(HeapSpill {
                base,
                mask,
                slots: &analysis.heap_slots,
            })
        } else {
            None
        };

        // Depth guard: `enter` increments the counter, or (on overflow) writes
        // the "nested too deep" error to err_out and returns 0, in which case we
        // bail without a matching `exit`.
        let enter_call = b.ins().call(helpers.get(Helper::Enter), &[interp, err_out]);
        let ok = b.inst_results(enter_call)[0];
        let start = b.create_block();
        let overflow = b.create_block();
        b.ins().brif(ok, start, &[], overflow, &[]);

        b.switch_to_block(overflow);
        let z_ok = b.ins().iconst(types::I8, 0);
        let z_val = typed_zero(&mut b, ret_ty);
        b.ins().return_(&[z_ok, z_val]);

        b.switch_to_block(start);
        // A heap param that is mutated in place (a `SetField` with dst == base)
        // is promoted to an owned slot; materialise it by cloning the incoming
        // param value into its slot here (after the depth guard, so the overflow
        // path's empty-mask invariant holds). Struct params are by-value, so the
        // compiled function mutating its own copy matches the interpreter.
        if let Some(hs) = &heap {
            for (reg, slot) in analysis.heap_slots.iter().enumerate() {
                if reg < nparams
                    && let Some(slot) = slot
                {
                    let slot_ptr = b
                        .ins()
                        .iadd_imm_u(hs.base, (slot * layout.value_size) as i64);
                    let bit = b.ins().iconst(types::I32, *slot as i64);
                    b.ins().call(
                        helpers.get(Helper::CloneSlot),
                        &[slot_ptr, hs.mask, bit, params[reg]],
                    );
                }
            }
        }
        b.ins().jump(bytecode_blocks[0], &[]);

        let ctx = InnerCtx {
            interp,
            err_out,
            helpers,
            inner_refs: &inner_refs,
            range_loops: &analysis.range_loops,
            loop_state: &loop_state,
            types: reg_types,
            ret_ty,
            ptr_ty: ptr,
            heap,
            casts: &analysis.casts,
            checked_types,
            param_types,
            call_args: &analysis.param_checks.calls,
            layout,
            owner: function,
            capture_writeback: capture_frame.map(|frame| CaptureWriteback {
                frame,
                registers: &analysis.assigned_captures,
                vars: &vars,
            }),
            untyped_ints: &analysis.untyped_ints,
        };
        for (bi, (bytecode_block, &clir_block)) in
            function.blocks.iter().zip(&bytecode_blocks).enumerate()
        {
            b.switch_to_block(clir_block);
            for (ii, inst) in bytecode_block.insts.iter().enumerate() {
                // The parameter checks ran where the arguments entered (see
                // `param_checks`).
                if bi == 0 && ii < analysis.param_checks.entry_count {
                    continue;
                }
                if let InstKind::CallStatic { dst, def, args, .. } = &inst.kind
                    && let Some(call) = ctx.call_args.get(&(bi, ii))
                {
                    let via_wrapper = match call {
                        CallArgs::Direct(checks) => {
                            for &(reg, ty) in checks {
                                emit_check_type(&mut b, ctx, &vars, Reg(reg), ctx.param_types[ty]);
                            }
                            false
                        }
                        CallArgs::ViaWrapper => true,
                    };
                    emit_call(&mut b, ctx, &vars, *dst, def.as_u32(), args, via_wrapper);
                    continue;
                }
                translate_inst(&mut b, &inst.kind, &vars, ctx);
            }
            match bytecode_block.term {
                Terminator::Goto(target) => {
                    b.ins().jump(bytecode_blocks[target.0 as usize], &[]);
                }
                Terminator::Branch {
                    cond,
                    then,
                    otherwise,
                } => {
                    let c = b.use_var(vars[cond.0 as usize]);
                    b.ins().brif(
                        c,
                        bytecode_blocks[then.0 as usize],
                        &[],
                        bytecode_blocks[otherwise.0 as usize],
                        &[],
                    );
                }
                Terminator::BranchCmp {
                    lhs,
                    op,
                    rhs,
                    then,
                    otherwise,
                } => {
                    // Reuse the comparison lowering (incl. the f64 NaN-raise),
                    // then branch on the 0/1 i64 it produces. A heap comparison
                    // (`if s1 == s2`) dispatches to the VM — comparing the
                    // register pointers as ints would be wrong.
                    let c = if ctx.ty(lhs).is_heap() {
                        emit_binary_heap_native(&mut b, ctx, &vars, op, lhs, rhs, NativeTy::Bool)
                    } else {
                        let l = b.use_var(vars[lhs.0 as usize]);
                        let r = b.use_var(vars[rhs.0 as usize]);
                        if ctx.ty(lhs).is_float() {
                            emit_float_binary(&mut b, ctx, op, l, r)
                        } else {
                            emit_int_binary(&mut b, ctx, op, l, r, ctx.ty(lhs))
                        }
                    };
                    b.ins().brif(
                        c,
                        bytecode_blocks[then.0 as usize],
                        &[],
                        bytecode_blocks[otherwise.0 as usize],
                        &[],
                    );
                }
                Terminator::Return(reg) => {
                    if ret_ty.is_heap() {
                        // A heap return: the two-entry ABI can't move an owned
                        // `Value` out through the i64 result register, so clone
                        // it straight into the result slot (`err_out`, which is
                        // the wrapper's `out`); the wrapper then skips boxing.
                        // `vars[reg]` is the returned register's live `Value`
                        // pointer — an owned spill slot or a borrowed param — so
                        // a clone is correct for both, and `drop_values` still
                        // drops the owned slots (we only took a clone).
                        let value_ptr = b.use_var(vars[reg.0 as usize]);
                        b.ins()
                            .call(ctx.helper(Helper::ReturnValue), &[err_out, value_ptr]);
                        emit_capture_writeback(&mut b, ctx);
                        emit_drop_values(&mut b, ctx);
                        b.ins().call(ctx.helper(Helper::Exit), &[interp]);
                        let ok = b.ins().iconst(types::I8, 1);
                        let dummy = typed_zero(&mut b, ret_ty);
                        b.ins().return_(&[ok, dummy]);
                    } else {
                        // A native result: return it through the value register
                        // after dropping every live owned-heap slot.
                        let result = b.use_var(vars[reg.0 as usize]);
                        emit_capture_writeback(&mut b, ctx);
                        emit_drop_values(&mut b, ctx);
                        b.ins().call(ctx.helper(Helper::Exit), &[interp]);
                        let ok = b.ins().iconst(types::I8, 1);
                        b.ins().return_(&[ok, result]);
                    }
                }
                // `value?` propagated an error: lowers exactly like `Return`
                // after recording the `?` location, so a JIT-propagated error
                // carries the same trace as the interpreter. The propagated
                // value has the function's (heap) return type.
                Terminator::TryReturn(reg) => {
                    let span = bytecode_block.term_span;
                    let start = b.ins().iconst(types::I64, span.start as i64);
                    let end = b.ins().iconst(types::I64, span.end as i64);
                    b.ins()
                        .call(ctx.helper(Helper::RecordTry), &[interp, start, end]);
                    if ret_ty.is_heap() {
                        let value_ptr = b.use_var(vars[reg.0 as usize]);
                        b.ins()
                            .call(ctx.helper(Helper::ReturnValue), &[err_out, value_ptr]);
                        emit_capture_writeback(&mut b, ctx);
                        emit_drop_values(&mut b, ctx);
                        b.ins().call(ctx.helper(Helper::Exit), &[interp]);
                        let ok = b.ins().iconst(types::I8, 1);
                        let dummy = typed_zero(&mut b, ret_ty);
                        b.ins().return_(&[ok, dummy]);
                    } else {
                        let result = b.use_var(vars[reg.0 as usize]);
                        emit_capture_writeback(&mut b, ctx);
                        emit_drop_values(&mut b, ctx);
                        b.ins().call(ctx.helper(Helper::Exit), &[interp]);
                        let ok = b.ins().iconst(types::I8, 1);
                        b.ins().return_(&[ok, result]);
                    }
                }
                // A recognised integer-range `for` loop: advance the native
                // counter and branch to the body (with the next item) or done.
                Terminator::Next {
                    iter,
                    item,
                    body,
                    done,
                } if ctx.range_loops.next_blocks.contains(&bi) => {
                    emit_range_next(
                        &mut b,
                        ctx,
                        &vars,
                        iter,
                        item,
                        bytecode_blocks[body.0 as usize],
                        bytecode_blocks[done.0 as usize],
                    );
                }
                Terminator::Next {
                    iter,
                    item,
                    body,
                    done,
                } => {
                    // A collection loop: advance the heap iterator held in
                    // `iter`'s slot, binding the next item (native or heap).
                    emit_collection_next(
                        &mut b,
                        ctx,
                        &vars,
                        iter,
                        item,
                        bytecode_blocks[body.0 as usize],
                        bytecode_blocks[done.0 as usize],
                    );
                }
                // A failed pattern match and a dead-code tail both raise a
                // catchable runtime error with the interpreter's exact message
                // (see `exec.rs`); `emit_error_return` drops owned slots, leaves
                // the depth guard, and returns the error flag.
                Terminator::NoMatch => {
                    emit_raise(&mut b, ctx, "no pattern matched the value");
                    emit_error_return(&mut b, ctx);
                }
                Terminator::Unreachable => {
                    emit_raise(&mut b, ctx, "reached code that should be unreachable");
                    emit_error_return(&mut b, ctx);
                }
            }
        }

        b.seal_all_blocks();
        let frontend_config = module.target_config();
        b.finalize(frontend_config);
    }

    module
        .define_function(inner_id, ctx)
        .map_err(|e| JitError::Setup(e.to_string()))?;
    module.clear_context(ctx);
    Ok(())
}

/// Builds the uniform wrapper (`fn(interp, frame, out)`, the [`crate::JitEntry`]
/// ABI) that loads parameters from the call frame, invokes `inner_id`, and boxes
/// the result (or leaves the error in `out`). Defines it under `wrapper_id`.
pub(crate) fn build_wrapper(
    inner_id: FuncId,
    wrapper_id: FuncId,
    analysis: &Analysis,
    param_types: &[*const RtType],
    ctx: &mut cranelift::codegen::Context,
    builder_ctx: &mut FunctionBuilderContext,
    module: &mut JITModule,
) -> Result<(), JitError> {
    let ptr = module.target_config().pointer_type();
    let param_tys = &analysis.params;
    let ret_ty = analysis.ret;

    let mut sig = module.make_signature();
    sig.params.push(AbiParam::new(ptr)); // interp
    sig.params.push(AbiParam::new(ptr)); // frame
    sig.params.push(AbiParam::new(ptr)); // out

    ctx.func.signature = sig;
    ctx.func.name = symbol_name(module, wrapper_id);

    {
        let mut b = FunctionBuilder::new(&mut ctx.func, builder_ctx);
        let helpers = HelperRefs::declare(module, b.func)?;
        let reg_i64_ref = helpers.get(Helper::RegI64);
        let reg_f64_ref = helpers.get(Helper::RegF64);
        let ret_int_ref = helpers.get(Helper::ReturnInt);
        let ret_float_ref = helpers.get(Helper::ReturnFloat);
        let ret_f32_ref = helpers.get(Helper::ReturnF32);
        let inner_ref = module.declare_func_in_func(inner_id, b.func);

        let entry = b.create_block();
        b.switch_to_block(entry);
        b.append_block_params_for_function_params(entry);
        let interp = b.block_params(entry)[0];
        let frame = b.block_params(entry)[1];
        let out = b.block_params(entry)[2];

        // Run each parameter's check on the frame, as the interpreter does on
        // entry (retyping an int, coercing a record); a failure returns its
        // error, already written to `out`.
        for &(reg, ty) in &analysis.param_checks.entry {
            let reg_v = b.ins().iconst(types::I32, reg as i64);
            let ty_v = b.ins().iconst(ptr, param_types[ty] as i64);
            let call = b.ins().call(
                helpers.get(Helper::CheckParam),
                &[interp, frame, reg_v, ty_v, out],
            );
            let ok = b.inst_results(call)[0];
            let checked = b.create_block();
            let failed = b.create_block();
            b.ins().brif(ok, checked, &[], failed, &[]);
            b.switch_to_block(failed);
            b.ins().return_(&[]);
            b.switch_to_block(checked);
        }

        // The inner function's err_out is this wrapper's out slot. Read each
        // parameter from the frame and narrow it to the parameter's width (the
        // readers return a full i64 / f64).
        let mut args = vec![interp, out];
        for (i, pty) in param_tys.iter().enumerate() {
            let idx = b.ins().iconst(types::I32, i as i64);
            let arg = if pty.is_heap() {
                // A borrowed `*const Value` into the live frame (B1 never owns a
                // heap value natively).
                let call = b
                    .ins()
                    .call(helpers.get(Helper::RegValuePtr), &[frame, idx]);
                b.inst_results(call)[0]
            } else if pty.is_float() {
                let call = b.ins().call(reg_f64_ref, &[frame, idx]);
                let f = b.inst_results(call)[0];
                if *pty == NativeTy::F32 {
                    b.ins().fdemote(types::F32, f)
                } else {
                    f
                }
            } else {
                let call = b.ins().call(reg_i64_ref, &[frame, idx]);
                let raw = b.inst_results(call)[0];
                if pty.bits() < 64 {
                    b.ins().ireduce(pty.clif(), raw)
                } else {
                    raw
                }
            };
            args.push(arg);
        }
        // A closure that assigns its captures stores them back into this frame.
        if !analysis.assigned_captures.is_empty() {
            args.push(frame);
        }
        let call = b.ins().call(inner_ref, &args);
        let ok = b.inst_results(call)[0];
        let value = b.inst_results(call)[1];

        let ok_block = b.create_block();
        let err_block = b.create_block();
        b.ins().brif(ok, ok_block, &[], err_block, &[]);

        // Box the inner result: an f64 directly, or an integer extended to i64
        // (per its signedness) with its byte width + signedness for `IntValue`.
        b.switch_to_block(ok_block);
        if ret_ty.is_heap() {
            // A heap return: the inner already wrote the cloned `Value` into the
            // result slot (which is this wrapper's `out`), so there is nothing
            // to box here.
        } else if ret_ty == NativeTy::Bool {
            b.ins().call(helpers.get(Helper::ReturnBool), &[out, value]);
        } else if ret_ty == NativeTy::Unit {
            b.ins().call(helpers.get(Helper::ReturnUnit), &[out]);
        } else if ret_ty == NativeTy::F32 {
            b.ins().call(ret_f32_ref, &[out, value]);
        } else if ret_ty.is_float() {
            b.ins().call(ret_float_ref, &[out, value]);
        } else if analysis.returns_untyped {
            b.ins()
                .call(helpers.get(Helper::ReturnUntypedInt), &[out, value]);
        } else {
            let bits = extend_to_i64(&mut b, value, ret_ty);
            let bw = b.ins().iconst(types::I32, ret_ty.byte_width() as i64);
            let signed = b.ins().iconst(types::I8, ret_ty.is_signed() as i64);
            b.ins().call(ret_int_ref, &[out, bits, bw, signed]);
        }
        b.ins().return_(&[]);

        // The inner function already wrote the error into `out`.
        b.switch_to_block(err_block);
        b.ins().return_(&[]);

        b.seal_all_blocks();
        let frontend_config = module.target_config();
        b.finalize(frontend_config);
    }

    module
        .define_function(wrapper_id, ctx)
        .map_err(|e| JitError::Setup(e.to_string()))?;
    module.clear_context(ctx);
    Ok(())
}

/// `value`, an integer of type `ty`, as an i64: sign-extended if `ty` is
/// signed, zero-extended if not, and unchanged if it already is 64 bits.
fn widen_to_i64(b: &mut FunctionBuilder, value: Value, ty: NativeTy) -> Value {
    match ty.bits() {
        64 => value,
        _ if ty.is_signed() => b.ins().sextend(types::I64, value),
        _ => b.ins().uextend(types::I64, value),
    }
}

/// Builds a scalar literal as an owned `Value` in `dst`'s spill slot, for a
/// literal whose register holds heap values (see [`Helper::NewScalar`]).
fn emit_heap_scalar_const(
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

fn translate_inst(b: &mut FunctionBuilder, kind: &InstKind, vars: &[Variable], ctx: InnerCtx<'_>) {
    match kind {
        InstKind::CallStatic { dst, def, args, .. } => {
            emit_call(b, ctx, vars, *dst, def.as_u32(), args, false)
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
            ..
        } => emit_set_field(b, ctx, vars, *dst, *base, *field, *value),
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
        // A `check` against a register's own native type is a no-op natively.
        // A heap value's type is checked by the VM; any other `check` is
        // against the register's own native type, a no-op natively.
        InstKind::CheckType { value, ty, .. }
            if ctx.ty(*value).is_heap() && !ctx.casts.contains_key(&value.0) =>
        {
            if let Some(&pinned) = ctx.checked_types.get(&(ty as *const RtType)) {
                emit_check_type(b, ctx, vars, *value, pinned);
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
                    emit_int_binary(b, ctx, *op, l, r, ctx.ty(*lhs))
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
fn emit_predicate(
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

/// Lowers a recognised integer-range loop's `Next` to a counted-loop
/// test-and-advance over the native counter, matching the interpreter's
/// `(start..end)` / `(start..=end)` iteration (step +1, i64 items). The
/// inclusive case keeps an `exhausted` flag so `a..=i64::MAX` stops without the
/// counter wrapping past `i64::MAX`.
fn emit_range_next(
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
fn emit_iter_start(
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
fn emit_collection_next(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    vars: &[Variable],
    iter: Reg,
    item: Reg,
    body: cranelift::prelude::Block,
    done: cranelift::prelude::Block,
) {
    let iter_ptr = b.use_var(vars[iter.0 as usize]);
    if let Some(bit) = ctx.heap.and_then(|h| h.slots[item.0 as usize]) {
        // A heap item: the helper stores it into the item's own slot.
        let heap = ctx
            .heap
            .expect("a heap item implies an owned-heap spill area");
        let slot_ptr = b.use_var(vars[item.0 as usize]);
        let bit_v = b.ins().iconst(types::I32, bit as i64);
        let call = b.ins().call(
            ctx.helper(Helper::IterNextHeap),
            &[iter_ptr, slot_ptr, heap.mask, bit_v],
        );
        let has = b.inst_results(call)[0];
        b.ins().brif(has, body, &[], done, &[]);
    } else {
        // A native item: the helper writes its bits to a result cell.
        let item_ty = ctx.ty(item);
        let result_slot =
            b.create_sized_stack_slot(StackSlotData::new(StackSlotKind::ExplicitSlot, 8, 3));
        let result_addr = b.ins().stack_addr(ctx.ptr_ty, result_slot, 0);
        let rk_v = b.ins().iconst(types::I32, item_ty.tag() as i64);
        let call = b
            .ins()
            .call(ctx.helper(Helper::IterNext), &[iter_ptr, result_addr, rk_v]);
        let has = b.inst_results(call)[0];
        // Bind the item before branching; on the `done` path it is unread.
        let value = read_native_result(b, ctx, result_slot, item_ty);
        b.def_var(vars[item.0 as usize], value);
        b.ins().brif(has, body, &[], done, &[]);
    }
}

/// Emits a zero-arg numeric intrinsic method on the native receiver `x`. The
/// conversions match Rust's `as` (the interpreter's semantics): `to_int` is
/// saturating with `NaN -> 0` (`fcvt_to_sint_sat`), `to_float` is exact for the
/// i64 range. `round` calls a helper because Cranelift's `nearest` rounds half
/// to even while the `Float::round` builtin rounds half away from zero.
fn emit_numeric_intrinsic(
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
fn i128_const(b: &mut FunctionBuilder, v: i128) -> Value {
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
fn emit_int_cast(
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

/// Emits an integer binary op at the operands' native width `ty`. Arithmetic
/// and bitwise ops wrap at that width (Cranelift's ops on `I8`/`I16`/… do), and
/// signedness (`ty.is_signed()`) picks `sdiv`/`udiv`, `sshr`/`ushr`, and signed
/// vs unsigned comparisons. A comparison yields a 0/1 i64.
fn emit_int_binary(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    op: BinOpKind,
    l: Value,
    r: Value,
    ty: NativeTy,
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
        BinOpKind::Shl | BinOpKind::Shr => emit_shift(b, ctx, op, l, r, ty),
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
fn signed_min(bits: u8) -> i64 {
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
fn emit_float_binary(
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
fn float_cmp_msg(op: BinOpKind) -> &'static str {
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
fn emit_float_ordered(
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

/// Emits a call. An in-group callee is a direct native call to its inner entry
/// (arguments in registers); anything else goes through the trampoline. Either
/// way, a raised error (`ok == 0`) is propagated by returning `(0, 0)` after
/// `exit`; a successful i64 result is stored into `dst`.
fn emit_call(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    vars: &[Variable],
    dst: Reg,
    callee_def: u32,
    args: &[Reg],
    via_wrapper: bool,
) {
    let direct = if via_wrapper {
        None
    } else {
        ctx.inner_refs.get(&callee_def).copied()
    };
    if ctx.ty(dst).is_heap() {
        emit_call_heap(b, ctx, vars, dst, callee_def, args, direct);
        return;
    }
    let (ok, value) = if let Some(inner_ref) = direct {
        // Direct native call: pass interp + err_out + the argument registers.
        let mut call_args = vec![ctx.interp, ctx.err_out];
        for arg in args {
            call_args.push(b.use_var(vars[arg.0 as usize]));
        }
        let call = b.ins().call(inner_ref, &call_args);
        (b.inst_results(call)[0], b.inst_results(call)[1])
    } else {
        // Trampoline for an out-of-group callee: marshal the args into cells +
        // kind tags, hand the callee's DefId to the runtime, read the result.
        let (args_addr, kinds_addr) = marshal_trampoline_args(b, ctx, vars, args);
        let result_slot =
            b.create_sized_stack_slot(StackSlotData::new(StackSlotKind::ExplicitSlot, 8, 3));
        let result_addr = b.ins().stack_addr(ctx.ptr_ty, result_slot, 0);
        let def_v = b.ins().iconst(types::I32, callee_def as i64);
        let n_v = b.ins().iconst(types::I32, args.len() as i64);
        let result_ty = ctx.ty(dst);
        let rk_v = b.ins().iconst(types::I32, result_ty.tag() as i64);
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
fn emit_call_heap(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    vars: &[Variable],
    dst: Reg,
    callee_def: u32,
    args: &[Reg],
    direct: Option<FuncRef>,
) {
    let heap = ctx
        .heap
        .expect("a heap call result implies an owned-heap spill area");
    let bit = heap.slots[dst.0 as usize].expect("a heap call result is an owned slot");
    let slot_ptr = b.use_var(vars[dst.0 as usize]);
    let bit_v = b.ins().iconst(types::I32, bit as i64);
    let ok = if let Some(inner_ref) = direct {
        let result_slot = b.create_sized_stack_slot(StackSlotData::new(
            StackSlotKind::ExplicitSlot,
            ctx.layout.result_size,
            ctx.layout.result_align.trailing_zeros() as u8,
        ));
        let result_addr = b.ins().stack_addr(ctx.ptr_ty, result_slot, 0);
        let mut call_args = vec![ctx.interp, result_addr];
        for arg in args {
            call_args.push(b.use_var(vars[arg.0 as usize]));
        }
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
fn marshal_trampoline_args(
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
        let arg_ty = ctx.ty(*arg);
        let v = b.use_var(vars[arg.0 as usize]);
        let cell = if arg_ty == NativeTy::F32 {
            b.ins().fpromote(types::F64, v)
        } else if arg_ty.is_float() || arg_ty.is_heap() {
            v
        } else {
            extend_to_i64(b, v, arg_ty)
        };
        b.ins()
            .stack_store(ctx.ptr_ty, cell, args_slot, (i * 8) as i32);
        let tag = if ctx.untyped_ints.contains(&(arg.0 as usize)) {
            UNTYPED_INT_TAG
        } else {
            arg_ty.tag()
        };
        let tag = b.ins().iconst(types::I32, tag as i64);
        b.ins()
            .stack_store(ctx.ptr_ty, tag, kinds_slot, (i * 4) as i32);
    }
    (
        b.ins().stack_addr(ctx.ptr_ty, args_slot, 0),
        b.ins().stack_addr(ctx.ptr_ty, kinds_slot, 0),
    )
}

/// Marshals `n` field-name `Symbol` ids into a stack slot of `n` `u32`s
/// (parallel to a record's value cells), returning its address. The VM reads it
/// as `*const u32`.
fn marshal_symbols(b: &mut FunctionBuilder, ctx: InnerCtx<'_>, names: &[u32]) -> Value {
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

/// Reads a trampoline call's native result from its slot, narrowing to the
/// destination's width (`f32` via `fdemote`, a sub-64-bit int via `ireduce`).
fn read_native_result(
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
fn emit_method(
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
    let result_slot =
        b.create_sized_stack_slot(StackSlotData::new(StackSlotKind::ExplicitSlot, 8, 3));
    let result_addr = b.ins().stack_addr(ctx.ptr_ty, result_slot, 0);
    let sym_v = b.ins().iconst(types::I32, method.as_u32() as i64);
    let n_v = b.ins().iconst(types::I32, cells.len() as i64);
    let result_ty = ctx.ty(dst);
    let rk_v = b.ins().iconst(types::I32, result_ty.tag() as i64);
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
fn emit_method_heap(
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
fn emit_dynamic_call(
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
    let result_slot =
        b.create_sized_stack_slot(StackSlotData::new(StackSlotKind::ExplicitSlot, 8, 3));
    let result_addr = b.ins().stack_addr(ctx.ptr_ty, result_slot, 0);
    let n_v = b.ins().iconst(types::I32, cells.len() as i64);
    let result_ty = ctx.ty(dst);
    let rk_v = b.ins().iconst(types::I32, result_ty.tag() as i64);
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
fn emit_dynamic_call_heap(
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

/// Emits a heap binary operator (`lhs <op> rhs` where both operands are heap)
/// with a *native* result — a comparison's bool, say — dispatched to the VM's
/// `Interp::binary`. The operands cross as borrowed `*const Value` (each heap
/// register's variable is a slot address or a frame pointer); the op crosses as
/// its `BinOpKind` discriminant. Returns the native result value; a raise (an
/// unsupported combo, e.g. `str - str`) propagates like a call.
fn emit_binary_heap_native(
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
    let result_slot =
        b.create_sized_stack_slot(StackSlotData::new(StackSlotKind::ExplicitSlot, 8, 3));
    let result_addr = b.ins().stack_addr(ctx.ptr_ty, result_slot, 0);
    let op_v = b.ins().iconst(types::I32, op as u32 as i64);
    let rk_v = b.ins().iconst(types::I32, result_ty.tag() as i64);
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
fn emit_binary_heap_owned(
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
fn emit_field_native(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    vars: &[Variable],
    dst: Reg,
    base: Reg,
    field: Symbol,
) {
    let base_ptr = b.use_var(vars[base.0 as usize]);
    let result_slot =
        b.create_sized_stack_slot(StackSlotData::new(StackSlotKind::ExplicitSlot, 8, 3));
    let result_addr = b.ins().stack_addr(ctx.ptr_ty, result_slot, 0);
    let sym_v = b.ins().iconst(types::I32, field.as_u32() as i64);
    let result_ty = ctx.ty(dst);
    let rk_v = b.ins().iconst(types::I32, result_ty.tag() as i64);
    let call = b.ins().call(
        ctx.helper(Helper::Field),
        &[ctx.interp, sym_v, base_ptr, result_addr, rk_v, ctx.err_out],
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

/// Emits a field read whose result is itself an *owned heap* `Value` (a string
/// or struct field): like [`emit_field_native`] but the VM stores the owned
/// clone into `dst`'s spill slot, mirroring [`emit_method_heap`]. A raise leaves
/// the slot's bit clear.
fn emit_field_heap(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    vars: &[Variable],
    dst: Reg,
    base: Reg,
    field: Symbol,
) {
    let heap = ctx
        .heap
        .expect("a heap-result field implies an owned-heap spill area");
    let bit = heap.slots[dst.0 as usize].expect("a heap field dst is an owned slot");
    let base_ptr = b.use_var(vars[base.0 as usize]);
    let slot_ptr = b.use_var(vars[dst.0 as usize]);
    let sym_v = b.ins().iconst(types::I32, field.as_u32() as i64);
    let bit_v = b.ins().iconst(types::I32, bit as i64);
    let call = b.ins().call(
        ctx.helper(Helper::FieldHeap),
        &[
            ctx.interp,
            sym_v,
            base_ptr,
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

/// Emits a `Def` (an item loaded as a value) with a *native* result: a numeric
/// or bool constant. Like [`emit_field_native`], with the `DefRef` passed as
/// its `(kind, id)` ABI encoding instead of a field name and base.
fn emit_def_native(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    vars: &[Variable],
    dst: Reg,
    def: DefRef,
) {
    let (kind, id) = def.to_abi();
    let result_slot =
        b.create_sized_stack_slot(StackSlotData::new(StackSlotKind::ExplicitSlot, 8, 3));
    let result_addr = b.ins().stack_addr(ctx.ptr_ty, result_slot, 0);
    let kind_v = b.ins().iconst(types::I32, kind as i64);
    let id_v = b.ins().iconst(types::I32, id as i64);
    let result_ty = ctx.ty(dst);
    let rk_v = b.ins().iconst(types::I32, result_ty.tag() as i64);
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
fn emit_def_heap(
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
fn emit_project_native(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    vars: &[Variable],
    dst: Reg,
    value: Reg,
    index: u32,
) {
    let value_ptr = b.use_var(vars[value.0 as usize]);
    let result_slot =
        b.create_sized_stack_slot(StackSlotData::new(StackSlotKind::ExplicitSlot, 8, 3));
    let result_addr = b.ins().stack_addr(ctx.ptr_ty, result_slot, 0);
    let idx_v = b.ins().iconst(types::I32, index as i64);
    let result_ty = ctx.ty(dst);
    let rk_v = b.ins().iconst(types::I32, result_ty.tag() as i64);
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
fn emit_project_heap(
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
fn emit_is_try_unwrap_native(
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
fn emit_is_try_unwrap_heap(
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
fn emit_index_native(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    vars: &[Variable],
    dst: Reg,
    base: Reg,
    index: Reg,
) {
    let (args_addr, kinds_addr) = marshal_trampoline_args(b, ctx, vars, &[base, index]);
    let result_slot =
        b.create_sized_stack_slot(StackSlotData::new(StackSlotKind::ExplicitSlot, 8, 3));
    let result_addr = b.ins().stack_addr(ctx.ptr_ty, result_slot, 0);
    let n_v = b.ins().iconst(types::I32, 2);
    let result_ty = ctx.ty(dst);
    let rk_v = b.ins().iconst(types::I32, result_ty.tag() as i64);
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
}

/// Emits an index read whose result is an *owned heap* `Value` (a list/string
/// element, a slice): like [`emit_index_native`] but the owned clone lands in
/// `dst`'s spill slot, mirroring [`emit_method_heap`]. A raise leaves the slot's
/// bit clear.
fn emit_index_heap(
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
fn emit_set_index(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    vars: &[Variable],
    base: Reg,
    index: Reg,
    value: Reg,
) {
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
}

/// Emits a check of the heap value `value` against the type at `ty` (a
/// pointer the JIT keeps alive), via the VM's strict check. A mismatch
/// raises.
fn emit_check_type(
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

/// Emits a field assignment `base.field = value`, via `Interp::set_field`
/// (which returns the updated struct without mutating `base`). `base` crosses as
/// a borrowed `*const Value` and `value` as one marshalled cell; the updated
/// struct is stored into `dst`'s owned slot. When `dst == base` that is base's
/// own slot, so the store drops the old struct — and because `set_field` has
/// already produced the independent updated value before the store runs, the
/// read-then-overwrite of the same slot is sound. A raise leaves the bit clear.
fn emit_set_field(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    vars: &[Variable],
    dst: Reg,
    base: Reg,
    field: Symbol,
    value: Reg,
) {
    let heap = ctx
        .heap
        .expect("a field assignment implies an owned-heap spill area");
    let bit = heap.slots[dst.0 as usize].expect("a field-assignment dst is an owned slot");
    let (val_args, val_kinds) = marshal_trampoline_args(b, ctx, vars, &[value]);
    let base_ptr = b.use_var(vars[base.0 as usize]);
    let slot_ptr = b.use_var(vars[dst.0 as usize]);
    let sym_v = b.ins().iconst(types::I32, field.as_u32() as i64);
    let bit_v = b.ins().iconst(types::I32, bit as i64);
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

/// Emits a collection literal — a list, tuple or map, selected by `coll` (0, 1,
/// 2) — by marshalling its `items` as trampoline cells and having the VM build
/// the owned heap value into `dst`'s spill slot (a map's items are interleaved
/// keys and values). A raise (a map with a bad key) leaves the slot's bit clear.
fn emit_build_collection(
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
fn emit_build_typed_list(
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
fn emit_closure(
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
fn emit_build_adt(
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
fn emit_build_record_lit(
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
fn emit_build_record(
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
/// an absent bound passes 0 with a zero flag. Infallible — the VM's `Range`
/// holds `Option<i64>`, which these native integers satisfy.
fn emit_build_range(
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

/// Emits integer division or remainder at width `ty` with the interpreter's
/// semantics: a zero divisor raises "attempt to divide by zero"; for signed
/// division `MIN / -1` (and `% -1`) wrap instead of trapping (`MIN / -1 == MIN`,
/// `MIN % -1 == 0`). Unsigned division uses `udiv`/`urem` and has no such
/// overflow case.
fn emit_div_rem(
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

/// Emits a left or right shift at width `ty` with the interpreter's semantics: a
/// count that doesn't fit in `u32` (negative or too large) raises "invalid
/// shift amount: {count}"; otherwise the count is masked modulo the operand's
/// bit width (which Cranelift's shift ops do, matching Rust's `wrapping_shl`).
/// `>>` is arithmetic (`sshr`) for signed types, logical (`ushr`) for unsigned.
fn emit_shift(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    op: BinOpKind,
    lhs: Value,
    count: Value,
    ty: NativeTy,
) -> Value {
    // Extend the count to i64 (per its signedness) so the `> u32::MAX` guard —
    // which, as an unsigned compare, also catches negatives — matches
    // `IntValue::to_u32` for every width.
    let count_i64 = if ty.bits() >= 64 {
        count
    } else if ty.is_signed() {
        b.ins().sextend(types::I64, count)
    } else {
        b.ins().uextend(types::I64, count)
    };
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

/// For a closure that assigns its captures, stores their current values into
/// the frame it was called with (cloning a heap one), so the caller can write
/// them back to the closure. Runs on every exit, before the owned slots that
/// hold them are dropped. Does nothing for any other function.
fn emit_capture_writeback(b: &mut FunctionBuilder, ctx: InnerCtx<'_>) {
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
fn emit_error_return(b: &mut FunctionBuilder, ctx: InnerCtx<'_>) {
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
fn emit_drop_values(b: &mut FunctionBuilder, ctx: InnerCtx<'_>) {
    if let Some(heap) = ctx.heap {
        b.ins()
            .call(ctx.helper(Helper::DropValues), &[heap.base, heap.mask]);
    }
}

/// Emits a call to the raise helper with `msg` (a `&'static str` whose bytes
/// live in this crate's rodata, so its address stays valid for the process).
fn emit_raise(b: &mut FunctionBuilder, ctx: InnerCtx<'_>, msg: &'static str) {
    let ptr = b.ins().iconst(ctx.ptr_ty, msg.as_ptr() as usize as i64);
    let len = b.ins().iconst(ctx.ptr_ty, msg.len() as i64);
    b.ins()
        .call(ctx.helper(Helper::Raise), &[ctx.err_out, ptr, len]);
}

/// Like [`emit_raise`], but the helper appends `": {n}"` to the message.
fn emit_raise_int(b: &mut FunctionBuilder, ctx: InnerCtx<'_>, msg: &'static str, n: Value) {
    let ptr = b.ins().iconst(ctx.ptr_ty, msg.as_ptr() as usize as i64);
    let len = b.ins().iconst(ctx.ptr_ty, msg.len() as i64);
    b.ins()
        .call(ctx.helper(Helper::RaiseInt), &[ctx.err_out, ptr, len, n]);
}
