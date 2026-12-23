//! Deciding whether a function is in the JIT's kernel and what native type
//! every register holds.
//!
//! [`analyze`] runs the structural checks (kernel instructions/terminators),
//! infers each register's [`NativeTy`] by fixpoint, and enforces the type-level
//! rules. Direct calls arrive as `CallStatic` (the callee is a `DefId`), so no
//! handle-register inference is needed. Its [`Analysis`] result is reused by the
//! code generator (`codegen`), so nothing there re-derives types.

mod call_types;
mod declared_results;
mod infer;
mod kernel;
mod native_ty;
pub(crate) mod session;

use call_types::*;
pub(crate) use declared_results::DeclaredInt;
use infer::*;
pub(crate) use kernel::*;
pub(crate) use native_ty::*;

use std::collections::{HashMap, HashSet};

use cranelift::prelude::*;
use xur_bytecode::{
    BinOpKind, Constant, FloatKind, Function, InstKind, IntKind, PrimTy, Reg, RtType, Terminator,
    UnOp,
};

use crate::FnSource;
use crate::abi::CellKind;
use crate::loops::{RangeLoops, recognize_range_loops};
use crate::reject::{Reject, variant_name};

/// A recognised `as` cast: the register `src` whose value is converted to the
/// integer kind `target`, landing in the `Copy`'s (fresh) dst register. See
/// [`find_casts`]; the dst is pinned to `target`'s native type and the `Copy`
/// is lowered as a checked conversion.
#[derive(Clone, Copy)]
pub(crate) struct Cast {
    pub(crate) src: Reg,
    pub(crate) target: IntKind,
}

/// The most owned heap values one compiled function holds: each has a slot
/// of the VM's value size in the function's native stack frame for the whole
/// call, so the limit bounds how much stack a compiled call takes.
pub(crate) const MAX_HEAP_SLOTS: u32 = 256;

/// The result of analysing a function for compilation, produced once by
/// [`analyze`] and reused by the builders: the native type of every register,
/// and the parameter and return native types (for the inner signature).
pub(crate) struct Analysis {
    pub(crate) types: Vec<NativeTy>,
    pub(crate) params: Vec<NativeTy>,
    pub(crate) ret: NativeTy,
    /// The integer-range `for` loops folded into native counters (see
    /// [`crate::loops`]); empty for a function with none.
    pub(crate) range_loops: RangeLoops,
    /// Spill-slot index for each register that holds an *owned* heap `Value`
    /// (produced by a heap-result method call or a string literal); `None` for a
    /// register that is native or a *borrowed* heap value (a param). Owned slots
    /// live in a native spill area and are dropped on every exit (see codegen).
    pub(crate) heap_slots: Vec<Option<u32>>,
    /// How many owned-heap spill slots the function needs (at most
    /// [`MAX_HEAP_SLOTS`]).
    pub(crate) n_heap_slots: u32,
    /// Recognised int→int `as` casts, keyed by the (fresh) dst register they
    /// land in. The dst is typed as the cast's target and its defining `Copy` is
    /// lowered as a checked conversion (see [`find_casts`] and codegen).
    pub(crate) casts: HashMap<u32, Cast>,
    /// Where the compiled code checks parameter types (see
    /// [`crate::param_checks`]).
    pub(crate) param_checks: crate::param_checks::ParamChecks,
    /// The captured variables this closure body assigns, in register order.
    /// When there are any, its compiled code takes the frame it was called
    /// with and stores them back into it on every exit (an error included);
    /// the caller writes the frame's captures back to the closure, as after an
    /// interpreted call.
    pub(crate) assigned_captures: Vec<u32>,
    /// The `i64` registers holding untyped integers (see `untyped_ints`),
    /// boxed as untyped when they leave native code.
    pub(crate) untyped_ints: HashSet<usize>,
    /// Whether the function, written without `-> T`, returns an untyped
    /// integer.
    pub(crate) returns_untyped: bool,
    /// The results a helper converts to a declared integer type, by block
    /// and instruction (see [`declared_results`]).
    pub(crate) declared_results: HashMap<(usize, usize), DeclaredInt>,
}

/// Analyses `function` for compilation, or returns `None` if it isn't in the
/// kernel. Checks the structural shape (kernel instructions/terminators),
/// infers every register's native type, and enforces the type-level rules:
/// operands of a binary op share a type, and `f64` only appears in the ops it
/// supports. `f64` values may cross calls (args and results), so a float-using
/// function may call and be called.
pub(crate) fn analyze(function: &Function, source: &dyn FnSource) -> Result<Analysis, Reject> {
    analyze_with_captures(function, source, &[], &[])
}

/// [`analyze`] for a closure body, whose `capture_types` are the types its
/// captured values are guaranteed to have (`None` for a heap value of any
/// type). A closure's inputs are its captures (registers `0..captures`)
/// followed by its parameters. `untyped_int_inputs` are the inputs the VM
/// observed holding untyped integers: they take their type from their uses,
/// as a literal does.
pub(crate) fn analyze_with_captures(
    function: &Function,
    source: &dyn FnSource,
    capture_types: &[Option<RtType>],
    untyped_int_inputs: &[u32],
) -> Result<Analysis, Reject> {
    #[cfg(test)]
    session::ANALYSES_RUN.with(|run| run.set(run.get() + 1));
    let untyped_inputs: HashSet<usize> = untyped_int_inputs.iter().map(|&r| r as usize).collect();
    let captures: Vec<NativeTy> = capture_types
        .iter()
        .map(|ty| ty.as_ref().and_then(native_ty).unwrap_or(NativeTy::Heap))
        .collect();
    let captures = captures.as_slice();
    if function.captures as usize != captures.len() {
        return Err(Reject::Closure);
    }
    // A capture assigned in the body is written back to the closure after the
    // call (see `Analysis::writes_captures`).
    let assigned_captures: HashSet<usize> = function
        .blocks
        .iter()
        .flat_map(|block| &block.insts)
        .flat_map(|inst| crate::static_types::defined_registers(&inst.kind))
        .filter(|&reg| reg < captures.len())
        .collect();
    if (function.params as usize) != function.param_types.len() {
        return Err(Reject::ParamCount);
    }
    // Every parameter must have a native type (an int, float, bool or heap
    // value; a type parameter is heap).
    for (index, ty) in function.param_types.iter().enumerate() {
        if param_native_ty(ty.as_ref()).is_none() {
            return Err(Reject::UntypedParam { index });
        }
    }
    if function.blocks.is_empty() {
        return Err(Reject::NoBody);
    }
    // A closure keeps the type arguments of the call that built it, which
    // compiled code doesn't hold.
    if !function.type_params.is_empty()
        && function
            .blocks
            .iter()
            .flat_map(|block| &block.insts)
            .any(|inst| matches!(inst.kind, InstKind::Closure { .. }))
    {
        return Err(Reject::GenericClosure);
    }
    // Fold integer-range `for` loops into native counters. The recognised
    // `Range`/`IterStart` instructions and `Next` terminators are then allowed
    // (and skipped by the per-instruction check); any that aren't part of a
    // clean recognised loop fail the checks below, so the function falls back.
    let range_loops = recognize_range_loops(function);
    for (bi, block) in function.blocks.iter().enumerate() {
        // A `Next` is allowed either as a folded range loop or as a general
        // collection loop (the `iter`'s type is checked below).
        let term_ok = matches!(
            block.term,
            Terminator::Goto(_)
                | Terminator::Branch { .. }
                | Terminator::BranchCmp { .. }
                | Terminator::Return(_)
                // `value?`: returns the propagated error after recording the
                // `?` location, exactly like the interpreter.
                | Terminator::TryReturn(_)
                | Terminator::Next { .. }
                // A failed match and dead-code tails: both raise a catchable
                // runtime error (see codegen), matching the interpreter.
                | Terminator::NoMatch
                | Terminator::Unreachable
        );
        if !term_ok {
            return Err(Reject::Terminator(variant_name(&block.term)));
        }
        for (ii, inst) in block.insts.iter().enumerate() {
            if range_loops.consumed.contains(&(bi, ii)) {
                continue; // a folded `Range`/`IterStart`
            }
            if !inst_supported(&inst.kind) {
                return Err(Reject::Instruction(variant_name(&inst.kind)));
            }
        }
    }
    let casts = find_casts(function);
    let inferred = register_types(
        function,
        source,
        &casts,
        captures,
        capture_types,
        &untyped_inputs,
    )?;
    // An untyped input used with a narrower integer would take its type at
    // that operation, range-checked, which the compiled code doesn't do.
    for &input in &untyped_inputs {
        if let Some(ty) = inferred[input].filter(|&ty| ty != NativeTy::I64) {
            return Err(Reject::UntypedIntInput {
                register: input as u32,
                ty: ty.name(),
            });
        }
    }
    // An integer literal is a number whatever its uses say: one typed `()` or
    // `bool` (a `return 1` beside a `()` return) would compile to the wrong
    // value.
    for inst in function.blocks.iter().flat_map(|block| &block.insts) {
        if let InstKind::Const {
            dst,
            value: Constant::Int(_),
        } = &inst.kind
            && let Some(ty @ (NativeTy::Unit | NativeTy::Bool)) = inferred[dst.0 as usize]
        {
            return Err(Reject::TypeConflict {
                register: dst.0,
                first: "an integer",
                second: ty.name(),
            });
        }
    }

    // A method call's result register that inference couldn't pin to a native
    // type is an *owned heap value*: it's used only as a receiver/arg (no native
    // use to type it), or it's dead. Mark such registers `Heap`, then propagate
    // `Heap` across `Copy`s (a `let u = <heap expr>` lowers to a copy whose
    // source is the untyped method result) to a fixpoint. Everything still
    // untyped is dead native state; default it to `i64`.
    let mut resolved = inferred;
    for block in &function.blocks {
        for inst in &block.insts {
            let producer_dst = match &inst.kind {
                InstKind::MethodCall { dst, .. }
                | InstKind::Call { dst, .. }
                | InstKind::Field { dst, .. }
                // An item loaded as a value: a function/constructor/module/
                // native-function value is heap; a numeric constant is pinned
                // native by its uses.
                | InstKind::Def { dst, .. }
                | InstKind::Index { dst, .. }
                // A projection's element may be heap (a tuple/variant/list field
                // that is a string/struct/…); if no native use pinned it, it is
                // an owned heap value.
                | InstKind::Project { dst, .. } => Some(dst),
                // The `?` test's unwrapped `inner` may be heap (the `#[try]`
                // variant's payload); if no native use pinned it, it is owned
                // heap. (Its `dst` flag is already pinned `Bool`.)
                InstKind::IsTryUnwrap { inner, .. } => Some(inner),
                // A non-loop range is a `Value::range`; a folded loop range's
                // dst is a native counter, not a heap value, so exclude it.
                InstKind::Range { dst, .. }
                    if !range_loops.iterable_to_iter.contains_key(&dst.0) =>
                {
                    Some(dst)
                }
                // A collection iterator (non-folded `IterStart`) is a
                // `Value::iterator` — always a heap value.
                InstKind::IterStart { dst, .. } if !range_loops.by_iter.contains_key(&dst.0) => {
                    Some(dst)
                }
                _ => None,
            };
            if let Some(dst) = producer_dst
                && resolved[dst.0 as usize].is_none()
            {
                resolved[dst.0 as usize] = Some(NativeTy::Heap);
            }
        }
        // A collection loop binds its `item` in the `Next` terminator. If no use
        // pinned a native type, default it to `Heap` — sound for any element
        // (a native element would have been pinned by its uses).
        if let Terminator::Next { iter, item, .. } = &block.term
            && !range_loops.by_iter.contains_key(&iter.0)
            && resolved[item.0 as usize].is_none()
        {
            resolved[item.0 as usize] = Some(NativeTy::Heap);
        }
    }
    // Spread those defaults to the registers that must share a type with
    // them and are still untyped: a `Copy`'s two sides, a binary operator's
    // operands (`w.len() > 10` compares the literal with a heap result), an
    // arithmetic result, and a fused compare's operands.
    loop {
        let mut changed = false;
        let mut share = |a: usize, b: usize| match (resolved[a], resolved[b]) {
            (Some(NativeTy::Heap), None) => {
                resolved[b] = Some(NativeTy::Heap);
                changed = true;
            }
            (None, Some(NativeTy::Heap)) => {
                resolved[a] = Some(NativeTy::Heap);
                changed = true;
            }
            _ => {}
        };
        for block in &function.blocks {
            for inst in &block.insts {
                match &inst.kind {
                    InstKind::Copy { dst, src } => share(dst.0 as usize, src.0 as usize),
                    InstKind::Binary { dst, op, lhs, rhs } => {
                        share(lhs.0 as usize, rhs.0 as usize);
                        if !is_comparison(*op) {
                            share(dst.0 as usize, lhs.0 as usize);
                            if !is_shift(*op) {
                                share(dst.0 as usize, rhs.0 as usize);
                            }
                        }
                    }
                    _ => {}
                }
            }
            if let Terminator::BranchCmp { lhs, rhs, .. } = &block.term {
                share(lhs.0 as usize, rhs.0 as usize);
            }
        }
        if !changed {
            break;
        }
    }
    let types: Vec<NativeTy> = resolved
        .iter()
        .map(|t| t.unwrap_or(NativeTy::I64))
        .collect();

    // Type-level checks over every operation.
    for block in &function.blocks {
        for inst in &block.insts {
            match &inst.kind {
                InstKind::Binary { op, lhs, rhs, .. } => {
                    // Binary operands must share a native type (no mixing). An
                    // integer literal has its operand's type, as when
                    // interpreted (it is untyped until it meets one).
                    let (lt, rt) = (types[lhs.0 as usize], types[rhs.0 as usize]);
                    // A shift's count is an integer of any width beside an
                    // integer; its type never changes the result's.
                    let shift_of_integers = is_shift(*op) && lt.is_integer() && rt.is_integer();
                    if lt != rt && !shift_of_integers {
                        return Err(Reject::MixedOperands {
                            lhs: lt.name(),
                            rhs: rt.name(),
                        });
                    }
                    // A heap operator (string/list `+`, a heap comparison, …)
                    // dispatches to the VM's `binary` (which also raises the
                    // exact error for an unsupported combo), so any op is fine;
                    // the float checks below don't apply.
                    if lt.is_heap() {
                        continue;
                    }
                    // `()` only compares equal to itself.
                    if lt == NativeTy::Unit && !matches!(op, BinOpKind::Eq | BinOpKind::Ne) {
                        return Err(Reject::UnitOp(variant_name(op)));
                    }
                    // A bool has `==`, `!=`, `&&` and `||` only: the others
                    // raise, which the interpreter does with its own error.
                    if lt == NativeTy::Bool
                        && !matches!(
                            op,
                            BinOpKind::Eq | BinOpKind::Ne | BinOpKind::And | BinOpKind::Or
                        )
                    {
                        return Err(Reject::BoolOp(variant_name(op)));
                    }
                    if lt.is_float() && !float_binop_ok(*op) {
                        return Err(Reject::FloatOp(variant_name(op)));
                    }
                    // Float `%` uses an f64 helper; f32 `%` would need f32
                    // rounding, so it falls back for now.
                    if lt == NativeTy::F32 && *op == BinOpKind::Rem {
                        return Err(Reject::FloatOp("f32 %".to_owned()));
                    }
                }
                InstKind::Unary { op, src, .. } => {
                    // `~`/`!` are int-only; `-` works on either.
                    let operand = types[src.0 as usize];
                    if matches!(op, UnOp::BitNot | UnOp::Not) && operand.is_float() {
                        return Err(Reject::FloatOp(variant_name(op)));
                    }
                    // An unsigned integer has no negation: the
                    // interpreter raises the error for it.
                    if matches!(op, UnOp::Neg) && operand.is_integer() && !operand.is_signed() {
                        return Err(Reject::UnsignedNeg(operand.name()));
                    }
                    // A bool has `!` only, and `()` no unary operator.
                    if operand == NativeTy::Bool && !matches!(op, UnOp::Not) {
                        return Err(Reject::BoolOp(variant_name(op)));
                    }
                    if operand == NativeTy::Unit {
                        return Err(Reject::UnitOp(variant_name(op)));
                    }
                }
                InstKind::Field { base, .. } => {
                    // A field read dispatches to the VM with `base` as a borrowed
                    // `*const Value`; a native scalar has no `*const Value` to
                    // pass (and no fields), so bail unless `base` is heap.
                    if !types[base.0 as usize].is_heap() {
                        return Err(Reject::ScalarBase("a field read"));
                    }
                }
                InstKind::Index { base, .. } => {
                    // Like `Field`: the base must be a heap collection. The index
                    // operand can be any type the trampoline marshals (an int, a
                    // range, a heap map key), so it needs no constraint here.
                    if !types[base.0 as usize].is_heap() {
                        return Err(Reject::ScalarBase("an index read"));
                    }
                }
                InstKind::SetIndex { base, .. } => {
                    // The base must be a heap collection; index and value are any
                    // marshalled type.
                    if !types[base.0 as usize].is_heap() {
                        return Err(Reject::ScalarBase("an index assignment"));
                    }
                }
                InstKind::SetField { base, .. } => {
                    // The base must be a heap struct; the value is any marshalled
                    // type.
                    if !types[base.0 as usize].is_heap() {
                        return Err(Reject::ScalarBase("a field assignment"));
                    }
                }
                InstKind::Call { callee, .. } => {
                    // The callee is a closure/fn value — a heap value.
                    if !types[callee.0 as usize].is_heap() {
                        return Err(Reject::ScalarBase("a call"));
                    }
                }
                InstKind::IsCtor { value, .. }
                | InstKind::IsTuple { value, .. }
                | InstKind::IsList { value, .. }
                | InstKind::IsRecord { value, .. }
                | InstKind::RecordArity { value, .. }
                | InstKind::IsTryUnwrap { value, .. }
                | InstKind::Project { value, .. } => {
                    // A pattern-match predicate tests, and a projection reads
                    // from, a borrowed `*const Value`; a native scalar has none
                    // to pass, so the value must be heap. (A native scalar is
                    // matched by `BranchCmp`, not a predicate, and has no
                    // positional fields.)
                    if !types[value.0 as usize].is_heap() {
                        return Err(Reject::ScalarBase("a pattern test"));
                    }
                }
                InstKind::IterStart { dst, iterable }
                    if !range_loops.by_iter.contains_key(&dst.0) =>
                {
                    // A collection iterator's source must be a heap value.
                    if !types[iterable.0 as usize].is_heap() {
                        return Err(Reject::ScalarBase("a loop"));
                    }
                }
                InstKind::Range {
                    dst, start, end, ..
                } if !range_loops.iterable_to_iter.contains_key(&dst.0) => {
                    // A non-loop range's bounds (if present) must be native
                    // integers — the VM's `Range` holds `Option<i64>`.
                    for bound in [start, end].into_iter().flatten() {
                        let t = types[bound.0 as usize];
                        if t.is_heap() || t.is_float() {
                            return Err(Reject::RangeBound);
                        }
                    }
                }
                InstKind::CheckType { value, ty, coerce } => {
                    if casts.contains_key(&value.0) {
                        // A recognised `as` cast: the checked conversion is
                        // emitted at the preceding `Copy`, so this is a no-op.
                        // The target width may differ from the source's.
                    } else if types[value.0 as usize].is_heap() && *coerce {
                        // An `as` on a heap value may make a new one (`xs as
                        // [u8]` copies), which the kernel has nowhere to put.
                        return Err(Reject::HeapCoercion);
                    } else if native_ty(ty) != Some(types[value.0 as usize]) {
                        // Otherwise a `check` is a no-op only if the target
                        // matches the register's native type; a real coercion we
                        // don't model falls back.
                        return Err(Reject::Coercion);
                    }
                }
                // Nothing here constrains an operand's native type: each
                // takes its operands as whatever they are held as.
                InstKind::Const { .. }
                | InstKind::Copy { .. }
                | InstKind::Def { .. }
                | InstKind::CallStatic { .. }
                | InstKind::MethodCall { .. }
                | InstKind::Tuple { .. }
                | InstKind::List { .. }
                | InstKind::Map { .. }
                | InstKind::Adt { .. }
                | InstKind::Closure { .. }
                | InstKind::RecordLit { .. }
                | InstKind::Record { .. }
                | InstKind::TyParamCall { .. }
                | InstKind::TypeLiteral { .. }
                | InstKind::Deref { .. }
                | InstKind::Error { .. } => {}
                // The range and the iterator of a folded `for` loop: its
                // bounds were checked when the loop was recognised.
                InstKind::IterStart { .. } | InstKind::Range { .. } => {}
            }
        }
        // A fused compare-branch is a comparison: its operands must share a
        // native type (f64 comparisons are always in the kernel).
        if let Terminator::BranchCmp { lhs, rhs, .. } = &block.term
            && types[lhs.0 as usize] != types[rhs.0 as usize]
        {
            return Err(Reject::MixedOperands {
                lhs: types[lhs.0 as usize].name(),
                rhs: types[rhs.0 as usize].name(),
            });
        }
        // A collection loop's `iter` must be a heap `Value::iterator`.
        if let Terminator::Next { iter, .. } = &block.term
            && !range_loops.by_iter.contains_key(&iter.0)
            && !types[iter.0 as usize].is_heap()
        {
            return Err(Reject::ScalarBase("a loop"));
        }
    }
    // A range loop yields i64 items whatever its bounds' width (`0..count`
    // with a `u16` count counts in i64), so its item must be i64 and each
    // bound an integer that widens to i64 exactly. A float range raises at
    // runtime and a u64 bound may not fit, so those stay interpreted.
    for lp in range_loops.by_iter.values() {
        if !types[lp.start.0 as usize].widens_to_i64()
            || !types[lp.end.0 as usize].widens_to_i64()
            || types[lp.item.0 as usize] != NativeTy::I64
        {
            return Err(Reject::RangeLoopType);
        }
    }
    let (params, ret) = signature_types_from(function, &types, captures);
    // A heap *return* (`-> str`) is compiled: the inner clones the returned
    // register's `Value` into the result slot (which is the wrapper's `out`,
    // passed in as the inner's `err_out`) and the wrapper skips its boxing step
    // (see codegen). The returned register is a heap register, so the
    // heap-register check below guarantees it is an owned slot or a borrowed
    // param — either way a valid `*const Value` to clone. A direct call to such
    // a function gives it a result slot of its own and moves the value out of
    // it (see codegen's `emit_call`).

    // Classify every heap register and give each *owned* one a spill slot.
    // Owned = produced by a heap-result method call, a string literal, or a
    // `Copy` of another heap value (a `let` binding — the copy clones, so each
    // owned register holds an independent `Value`). Owned slots live in the
    // native spill area and are dropped on exit. A heap *param* is borrowed (a
    // `*const Value` into the frame) and gets no slot. Any other heap register
    // is a producer we don't handle — fall back below.
    let mut heap_slots: Vec<Option<u32>> = vec![None; types.len()];
    let mut n_heap_slots: u32 = 0;
    for block in &function.blocks {
        for inst in &block.insts {
            let owned_dst = match &inst.kind {
                InstKind::MethodCall { dst, .. } if types[dst.0 as usize].is_heap() => Some(dst.0),
                // A dynamic call whose result is a heap value.
                InstKind::Call { dst, .. } if types[dst.0 as usize].is_heap() => Some(dst.0),
                // A direct call whose result is a heap value.
                InstKind::CallStatic { dst, .. } if types[dst.0 as usize].is_heap() => Some(dst.0),
                InstKind::Copy { dst, .. } if types[dst.0 as usize].is_heap() => Some(dst.0),
                // A heap-result binary operator (string/list `+` concatenation).
                InstKind::Binary { dst, .. } if types[dst.0 as usize].is_heap() => Some(dst.0),
                // A heap-result field read (a field that is a string/struct):
                // `Interp::field` returns an owned clone.
                InstKind::Field { dst, .. } if types[dst.0 as usize].is_heap() => Some(dst.0),
                // A heap-result `Def` (a function/constructor/module/native
                // function value, or a heap constant): the VM builds the owned
                // `Value`.
                InstKind::Def { dst, .. } if types[dst.0 as usize].is_heap() => Some(dst.0),
                // A heap-result index read (a list/string element, a slice):
                // the VM's `index` returns an owned clone.
                InstKind::Index { dst, .. } if types[dst.0 as usize].is_heap() => Some(dst.0),
                // A heap-result projection (a tuple/variant/list field that is
                // itself a string/struct/…): `project` returns an owned clone.
                InstKind::Project { dst, .. } if types[dst.0 as usize].is_heap() => Some(dst.0),
                // A heap `?`-inner (the `#[try]` payload is a string/struct/…):
                // `is_try_unwrap` stores an owned clone into the inner's slot.
                InstKind::IsTryUnwrap { inner, .. } if types[inner.0 as usize].is_heap() => {
                    Some(inner.0)
                }
                // A collection literal is a freshly-built owned heap value.
                InstKind::List { dst, .. }
                | InstKind::Tuple { dst, .. }
                | InstKind::Map { dst, .. } => Some(dst.0),
                // An ADT literal `ctor(fields…)` is a freshly-built owned value.
                InstKind::Adt { dst, .. } => Some(dst.0),
                // A record literal / native record is a freshly-built owned value.
                InstKind::RecordLit { dst, .. } | InstKind::Record { dst, .. } => Some(dst.0),
                // A closure is a freshly-built owned heap value.
                InstKind::Closure { dst, .. } => Some(dst.0),
                // A non-loop range is a freshly-built `Value::range`; a folded
                // loop range's dst is a native counter (not heap), so excluded.
                InstKind::Range { dst, .. } if types[dst.0 as usize].is_heap() => Some(dst.0),
                // A collection iterator is a freshly-built `Value::iterator`
                // held across the loop; a folded range iterator is not heap.
                InstKind::IterStart { dst, .. } if types[dst.0 as usize].is_heap() => Some(dst.0),
                // A field assignment stores the updated struct into dst's slot;
                // when dst == base this promotes a mutated struct (a param gets
                // a clone-initialised slot at entry).
                InstKind::SetField { dst, .. } => Some(dst.0),
                InstKind::Const {
                    dst,
                    value: Constant::Str(_) | Constant::Bytes(_),
                } => Some(dst.0),
                // A scalar literal whose register holds heap values (`id == 1`
                // with an untyped `id`) is built as an owned `Value`.
                InstKind::Const {
                    dst,
                    value:
                        Constant::Unit | Constant::Bool(_) | Constant::Int(_) | Constant::Float(_),
                } if types[dst.0 as usize].is_heap() => Some(dst.0),
                _ => None,
            };
            if let Some(d) = owned_dst
                && heap_slots[d as usize].is_none()
            {
                heap_slots[d as usize] = Some(n_heap_slots);
                n_heap_slots += 1;
            }
        }
        // A collection loop's `item`, when it is a heap value, is owned: the
        // `Next` helper stores each element into its slot (dropping the prior).
        if let Terminator::Next { iter, item, .. } = &block.term
            && !range_loops.by_iter.contains_key(&iter.0)
            && types[item.0 as usize].is_heap()
            && heap_slots[item.0 as usize].is_none()
        {
            heap_slots[item.0 as usize] = Some(n_heap_slots);
            n_heap_slots += 1;
        }
    }
    if n_heap_slots > MAX_HEAP_SLOTS {
        return Err(Reject::TooManyHeapValues);
    }
    // Every heap register must now be an unassigned input (borrowed) or an
    // owned slot; a `Copy`-produced one was already rejected above, so anything
    // else is an unhandled producer. An assigned capture is owned: its slot is
    // filled with a clone of the capture at entry, as for a mutated param.
    for (r, t) in types.iter().enumerate() {
        let borrowed = r < inputs(function) && !assigned_captures.contains(&r);
        if t.is_heap() && !borrowed && heap_slots[r].is_none() {
            return Err(Reject::UnownedHeapValue { register: r as u32 });
        }
    }

    // A `check` against a struct, enum or `record` may convert the value (a
    // record into the struct, a struct into a record), and the converted
    // value needs a slot of this function's to live in. A borrowed input has
    // none; its leading entry checks run on the frame instead (see
    // `param_checks`).
    let entry_checks = crate::param_checks::entry_checks(function).len();
    for (block_index, block) in function.blocks.iter().enumerate() {
        for (inst_index, inst) in block.insts.iter().enumerate() {
            if let InstKind::CheckType { value, ty, .. } = &inst.kind
                && !(block_index == 0 && inst_index < entry_checks)
                && types[value.0 as usize].is_heap()
                && !casts.contains_key(&value.0)
                && !checks_heap_type(ty)
                && heap_slots[value.0 as usize].is_none()
            {
                return Err(Reject::Coercion);
            }
        }
    }

    // Every recognised cast must convert *from* a native integer. A non-integer
    // source (an `f64 as i32` float→int cast, or a `bool`/heap source) isn't a
    // checked int retag — xur's `as` raises on it, so leave it to the
    // interpreter by bailing the whole function.
    for cast in casts.values() {
        let src = types[cast.src.0 as usize];
        if src.is_float() || src.is_heap() || matches!(src, NativeTy::Bool | NativeTy::Unit) {
            return Err(Reject::CastSource(src.name()));
        }
    }

    // An integer literal must fit the type it's inferred as: `300` passed to a
    // `u8` parameter raises when interpreted, so leave that to the interpreter.
    for inst in function.blocks.iter().flat_map(|block| &block.insts) {
        if let InstKind::Const {
            dst,
            value: Constant::Int(value),
        } = &inst.kind
        {
            let ty = types[dst.0 as usize];
            if ty.is_integer() && !ty.holds(*value) {
                return Err(Reject::LiteralOutOfRange {
                    value: *value,
                    ty: ty.name(),
                });
            }
        }
    }

    let untyped_ints =
        crate::untyped_ints::untyped_int_registers(function, &types, &untyped_inputs, |def| {
            call_returns_untyped(def, source)
        });
    // A function without `-> T` returns its value as it is, untyped or not;
    // the compiled code boxes every return one way.
    let returns_untyped = if function.ret_type.is_none() {
        let returned: Vec<bool> = function
            .blocks
            .iter()
            .filter_map(|block| match block.term {
                Terminator::Return(reg) | Terminator::TryReturn(reg) => {
                    Some(untyped_ints.contains(&(reg.0 as usize)))
                }
                _ => None,
            })
            .collect();
        if returned.iter().any(|&u| u) && !returned.iter().all(|&u| u) {
            return Err(Reject::MixedIntReturn);
        }
        returned.first().copied().unwrap_or(false)
    } else {
        false
    };

    let param_checks = crate::param_checks::plan(function, source, &types, capture_types);
    let declared_results = declared_results::declared_results(function, &types, &assigned_captures);
    Ok(Analysis {
        types,
        params,
        ret,
        range_loops,
        heap_slots,
        n_heap_slots,
        casts,
        param_checks,
        assigned_captures: {
            let mut assigned: Vec<u32> = assigned_captures.iter().map(|&r| r as u32).collect();
            assigned.sort_unstable();
            assigned
        },
        untyped_ints,
        returns_untyped,
        declared_results,
    })
}
