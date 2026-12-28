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
//!   caller propagates by returning `(0, 0)`. Recursion depth is bounded: each
//!   call counts itself into the interpreter's call depth and out again (in
//!   place when it is given the interpreter's layout, through the
//!   `xur_jit_enter`/`xur_jit_exit` helpers otherwise), so infinite recursion
//!   raises rather than overflowing the real stack.
//! - a *wrapper* function `fn(interp, frame, out)` (the [`crate::JitEntry`] ABI)
//!   that the VM calls: it loads the parameters from the call `Frame`, invokes
//!   the inner function, and boxes the result (or leaves the error in `out`).
//!
//! Registers live as native Cranelift variables (the frontend builds the SSA
//! form), typed i64 or f64 per [`crate::analysis`]. Trapping ops (div/rem) and
//! validating ops (shifts) emit a guard that raises exactly as the interpreter
//! does, as do ordered float comparisons on a NaN operand.

mod arith;
mod build;
mod calls;
mod direct;
mod exits;
mod field_access;
mod heap_ops;
mod inst;
mod loops;
mod wrapper;

use arith::*;
use build::*;
use calls::*;
use exits::*;
use heap_ops::*;
use inst::*;
use loops::*;
pub(crate) use wrapper::*;

use std::collections::{HashMap, HashSet};

use cranelift::codegen::ir::{FuncRef, UserFuncName};
use cranelift::prelude::*;
use cranelift_jit::JITModule;
use cranelift_module::{FuncId, Linkage, Module};
use strum::{EnumCount, IntoEnumIterator};
use xur_bytecode::{
    BinOpKind, Constant, DefRef, Function, InstKind, IntKind, LitElem, RecordFields, Reg, RtType,
    Terminator, UnOp,
};
use xur_span::Symbol;

use crate::abi::{AbiTy, CellKind, Helper, Raised, ResultKind, ScalarConst};
use crate::analysis::{
    Analysis, Cast, CastTarget, DeclaredInt, DefinedKind, NativeTy, WordKind, WordKinds,
    computed_kind,
};
use crate::loops::RangeLoops;
use crate::param_checks::{ArgCheck, CallArgs};
use crate::{InterpLayout, JitError, ValueLayout};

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

/// The variables that hold which 64-bit integer type (`u64` or `usize`, `i64`
/// or `isize`) each register that changes between two holds, as its
/// [`IntKind`].
fn declare_changing_kinds(
    b: &mut FunctionBuilder,
    types: &[NativeTy],
    kinds: &WordKinds,
) -> HashMap<usize, Variable> {
    let mut changing = HashMap::new();
    for reg in kinds.changing() {
        let kind = kinds
            .input(reg)
            .or(computed_kind(types[reg]))
            .unwrap_or(IntKind::I64);
        let held = b.declare_var(types::I32);
        let tag = int_kind_tag(b, kind);
        b.def_var(held, tag);
        changing.insert(reg, held);
    }
    changing
}

/// Notes which 64-bit integer type the register `inst` writes holds now, if
/// it is one that changes between two.
fn emit_changed_kind(b: &mut FunctionBuilder, ctx: InnerCtx<'_>, inst: &InstKind) {
    let (InstKind::Copy { dst, .. } | InstKind::Unary { dst, .. } | InstKind::Binary { dst, .. }) =
        inst
    else {
        return;
    };
    let Some(&held) = ctx.changing_kinds.get(&(dst.0 as usize)) else {
        return;
    };
    let tag = match WordKinds::defined(ctx.casts, inst) {
        Some(DefinedKind::Is(kind)) => int_kind_tag(b, kind),
        Some(DefinedKind::Computed) => match computed_kind(ctx.ty(*dst)) {
            Some(kind) => int_kind_tag(b, kind),
            None => return,
        },
        Some(DefinedKind::Unchanged) => return,
        Some(DefinedKind::SameAs(src)) => match ctx.word_kinds.kind(src) {
            WordKind::Known(kind) => int_kind_tag(b, kind),
            WordKind::Changing => b.use_var(ctx.changing_kinds[&(src.0 as usize)]),
            WordKind::Unknown => return,
        },
        None => return,
    };
    b.def_var(held, tag);
}

/// The blocks of `function` a backward jump lands on (a loop going round),
/// each with the span of the first such jump.
fn loop_heads(function: &Function) -> HashMap<usize, xur_span::Span> {
    let mut heads = HashMap::new();
    for (index, block) in function.blocks.iter().enumerate() {
        for target in crate::prune::successors(&block.term) {
            if target <= index {
                heads.entry(target).or_insert(block.term_span);
            }
        }
    }
    heads
}

/// The helper refs and threaded pointers an inner function's instructions need.
/// All fields are `Copy` (the map borrows are shared references).
/// The owned-heap spill area of a compiled function: a native stack region of
/// `Value`-sized slots plus a liveness mask of one `u64` for each 64 slots. Every unsafe `Value`
/// write/drop happens in a VM helper; the JIT only passes these pointers and a
/// slot's bit index. `None` on [`InnerCtx`] means the function holds no owned
/// heap values.
#[derive(Clone, Copy)]
struct HeapSpill<'a> {
    /// Base of the spill area; owned slot `i` is at `base + i * value_size`.
    base: Value,
    /// Pointer to the liveness mask (bit `i % 64` of word `i / 64` set ⇒
    /// slot `i` holds a live `Value` to drop).
    mask: Value,
    /// How many slots the area has.
    slot_count: u32,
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
    /// Recognised conversions, keyed by the dst register they land in (from
    /// [`Analysis::casts`](crate::analysis::Analysis)). The `Copy` that
    /// defines such a dst is lowered as the conversion.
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
    /// Where the interpreter keeps its call depth, when the compiled code
    /// counts calls itself (see [`emit_leave`]).
    interp_layout: Option<InterpLayout>,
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
    /// The value of each register that is one integer literal.
    int_literals: &'a HashMap<usize, i64>,
    /// Which of `u64` and `usize` each `u64` register holds.
    word_kinds: &'a WordKinds,
    /// Which of the two each register that changes between them holds now, as
    /// an integer type's tag.
    changing_kinds: &'a HashMap<usize, Variable>,
    /// Where the type an untyped integer is being given is kept, when it is
    /// one that changes: an integer that doesn't fit names it.
    named_kind: Option<Variable>,
    /// The integer type the result of the instruction or terminator being
    /// lowered is declared as (see
    /// [`Analysis::declared_results`](crate::analysis::Analysis)).
    declared: Option<DeclaredInt>,
    /// The source span of the instruction or terminator being lowered, which
    /// an error it raises takes as its place.
    span: xur_span::Span,
    /// The block every error leaves the function through (see
    /// [`emit_error_block`]).
    error_block: Block,
    /// The address of the program's stop request (see
    /// [`Helper::InterruptFlag`]), in a function with a loop.
    interrupt_flag: Option<Value>,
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
    direct_calls: &HashSet<(usize, usize)>,
    analysis: &Analysis,
    layout: ValueLayout,
    interp_layout: Option<InterpLayout>,
    checked_types: &HashMap<*const RtType, *const RtType>,
    param_types: &[*const RtType],
    ctx: &mut cranelift::codegen::Context,
    builder_ctx: &mut FunctionBuilderContext,
    module: &mut JITModule,
    ir_sink: Option<(String, &crate::IrSink)>,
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
        for (block_index, block) in function.blocks.iter().enumerate() {
            for (inst_index, inst) in block.insts.iter().enumerate() {
                if let InstKind::CallStatic { def, .. } = &inst.kind
                    && direct_calls.contains(&(block_index, inst_index))
                {
                    let callee = def.as_u32();
                    let callee_id = group_inner_ids[&callee];
                    inner_refs
                        .entry(callee)
                        .or_insert_with(|| module.declare_func_in_func(callee_id, b.func));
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
            let mask_words = analysis.n_heap_slots.div_ceil(64);
            let mask_slot = b.create_sized_stack_slot(StackSlotData::new(
                StackSlotKind::ExplicitSlot,
                8 * mask_words,
                3,
            ));
            let base = b.ins().stack_addr(ptr, spill_slot, 0);
            let mask = b.ins().stack_addr(ptr, mask_slot, 0);
            // Clear the mask before the depth guard — the overflow path below
            // returns without dropping, relying on the mask being empty.
            let zero64 = b.ins().iconst(types::I64, 0);
            for word in 0..mask_words {
                b.ins()
                    .stack_store(ptr, zero64, mask_slot, (8 * word) as i32);
            }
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
                slot_count: analysis.n_heap_slots,
                slots: &analysis.heap_slots,
            })
        } else {
            None
        };

        // Depth guard: count this call in, or leave with the error of a call
        // nested too deep or of a program asked to stop. With the
        // interpreter's layout the count is a load, a compare and a store
        // here; `enter` is called only to raise (it writes the error to
        // err_out and returns 0, in which case we bail with no matching
        // exit). Without the layout `enter` does the counting too.
        let start = b.create_block();
        let overflow = b.create_block();
        let entered_interrupt_flag = match interp_layout {
            Some(interp_layout) => {
                let refused = b.create_block();
                b.set_cold_block(refused);
                let field = cranelift::codegen::ir::MemFlagsData::new()
                    .with_notrap()
                    .with_aligned(true);
                let flag = b.ins().load(
                    ptr,
                    field,
                    interp,
                    interp_layout.interrupt_flag_offset as i32,
                );
                // Another thread sets the byte.
                let requested = b.ins().load(types::I8, field.with_volatile(true), flag, 0);
                let depth = b
                    .ins()
                    .load(ptr, field, interp, interp_layout.depth_offset as i32);
                let max_depth =
                    b.ins()
                        .load(ptr, field, interp, interp_layout.max_depth_offset as i32);
                let too_deep = b
                    .ins()
                    .icmp(IntCC::UnsignedGreaterThanOrEqual, depth, max_depth);
                let stopped = b.ins().icmp_imm_u(IntCC::NotEqual, requested, 0);
                let refuse = b.ins().bor(too_deep, stopped);
                let admitted = b.create_block();
                b.ins().brif(refuse, refused, &[], admitted, &[]);
                b.switch_to_block(admitted);
                let deeper = b.ins().iadd_imm_u(depth, 1);
                b.ins()
                    .store(field, deeper, interp, interp_layout.depth_offset as i32);
                b.ins().jump(start, &[]);
                // `enter` decides again: it raises, or admits a call whose
                // stop request was withdrawn meanwhile.
                b.switch_to_block(refused);
                let enter_call = b.ins().call(helpers.get(Helper::Enter), &[interp, err_out]);
                let ok = b.inst_results(enter_call)[0];
                b.ins().brif(ok, start, &[], overflow, &[]);
                Some(flag)
            }
            None => {
                let enter_call = b.ins().call(helpers.get(Helper::Enter), &[interp, err_out]);
                let ok = b.inst_results(enter_call)[0];
                b.ins().brif(ok, start, &[], overflow, &[]);
                None
            }
        };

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
        let changing_kinds = declare_changing_kinds(&mut b, &analysis.types, &analysis.word_kinds);
        // A loop reads the stop request each time round, at the block its
        // backward jump lands on, and raises as the interpreter does at that
        // jump. A function with no loop is stopped where it is entered.
        let loop_heads = loop_heads(function);
        let interrupt_flag = (!loop_heads.is_empty()).then(|| {
            entered_interrupt_flag.unwrap_or_else(|| {
                let call = b.ins().call(helpers.get(Helper::InterruptFlag), &[interp]);
                b.inst_results(call)[0]
            })
        });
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
            interp_layout,
            owner: function,
            capture_writeback: capture_frame.map(|frame| CaptureWriteback {
                frame,
                registers: &analysis.assigned_captures,
                vars: &vars,
            }),
            untyped_ints: &analysis.untyped_ints,
            int_literals: &analysis.int_literals,
            word_kinds: &analysis.word_kinds,
            changing_kinds: &changing_kinds,
            named_kind: None,
            declared: None,
            span: function.span,
            error_block: b.create_block(),
            interrupt_flag,
        };
        let function_ctx = ctx;
        for (bi, (bytecode_block, &clir_block)) in
            function.blocks.iter().zip(&bytecode_blocks).enumerate()
        {
            b.switch_to_block(clir_block);
            if let Some(&jump_span) = loop_heads.get(&bi) {
                let at_jump = InnerCtx {
                    span: jump_span,
                    ..function_ctx
                };
                emit_interrupt_poll(&mut b, at_jump);
            }
            // Where a field access made without the VM comes back together with
            // the instructions it stands for, and the last of those.
            let mut rejoin: Option<(usize, Block)> = None;
            for (ii, inst) in bytecode_block.insts.iter().enumerate() {
                let ctx = InnerCtx {
                    span: inst.span,
                    declared: analysis.declared_results.get(&(bi, ii)).copied(),
                    ..function_ctx
                };
                // The parameter checks ran where the arguments entered (see
                // `param_checks`).
                if bi == 0 && ii < analysis.param_checks.entry_count {
                    continue;
                }
                if let InstKind::CallStatic { dst, def, args, .. } = &inst.kind
                    && let Some(call) = ctx.call_args.get(&(bi, ii))
                {
                    // Only a call the whole group agreed on (see `group`)
                    // goes straight to the callee's body, after checking
                    // the arguments its skipped entry checks would have.
                    let direct = match call {
                        CallArgs::Direct(checks) if direct_calls.contains(&(bi, ii)) => {
                            Some(emit_checked_args(&mut b, ctx, &vars, args, checks))
                        }
                        CallArgs::Direct(_) | CallArgs::ViaWrapper => None,
                    };
                    emit_call(&mut b, ctx, &vars, *dst, def.as_u32(), args, direct);
                    continue;
                }
                if ptr == types::I64
                    && let Some(access) = analysis.field_accesses.get(&(bi, ii))
                {
                    let done = field_access::emit_field_access(&mut b, ctx, &vars, access);
                    rejoin = Some((ii + access.instructions - 1, done));
                }
                let pushed = analysis
                    .list_pushes
                    .get(&(bi, ii))
                    .map(|push| direct::emit_push_item(&mut b, ctx, &vars, push));
                translate_inst(&mut b, &inst.kind, &vars, ctx);
                direct::emit_done(&mut b, pushed);
                emit_changed_kind(&mut b, ctx, &inst.kind);
                if let Some((_, done)) = rejoin.take_if(|(last, _)| *last == ii) {
                    b.ins().jump(done, &[]);
                    b.switch_to_block(done);
                }
            }
            let ctx = InnerCtx {
                span: bytecode_block.term_span,
                declared: analysis
                    .declared_results
                    .get(&(bi, bytecode_block.insts.len()))
                    .copied(),
                ..function_ctx
            };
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
                        emit_native_binary(&mut b, ctx, &vars, op, lhs, rhs)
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
                        emit_leave(&mut b, ctx);
                        let ok = b.ins().iconst(types::I8, 1);
                        let dummy = typed_zero(&mut b, ret_ty);
                        b.ins().return_(&[ok, dummy]);
                    } else {
                        // A native result: return it through the value register
                        // after dropping every live owned-heap slot.
                        let result = b.use_var(vars[reg.0 as usize]);
                        emit_capture_writeback(&mut b, ctx);
                        emit_drop_values(&mut b, ctx);
                        emit_leave(&mut b, ctx);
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
                        emit_leave(&mut b, ctx);
                        let ok = b.ins().iconst(types::I8, 1);
                        let dummy = typed_zero(&mut b, ret_ty);
                        b.ins().return_(&[ok, dummy]);
                    } else {
                        let result = b.use_var(vars[reg.0 as usize]);
                        emit_capture_writeback(&mut b, ctx);
                        emit_drop_values(&mut b, ctx);
                        emit_leave(&mut b, ctx);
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
                    emit_raise(&mut b, ctx, Raised::NoMatch, None, 0);
                    emit_error_return(&mut b, ctx);
                }
                Terminator::Unreachable => {
                    emit_raise(&mut b, ctx, Raised::Unreachable, None, 0);
                    emit_error_return(&mut b, ctx);
                }
            }
        }

        emit_error_block(&mut b, function_ctx);

        b.seal_all_blocks();
        let frontend_config = module.target_config();
        b.finalize(frontend_config);
    }

    if let Some((name, sink)) = ir_sink {
        sink(&name, &ctx.func.display().to_string());
    }
    module
        .define_function(inner_id, ctx)
        .map_err(|e| JitError::Setup(e.to_string()))?;
    module.clear_context(ctx);
    Ok(())
}
