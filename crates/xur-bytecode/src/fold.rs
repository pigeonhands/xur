//! Rewrites that shrink lowered bytecode without changing what it does.
//!
//! Lowering computes each expression into a fresh temporary and copies it into
//! the variable it is assigned to, and gives every statement a unit result
//! whether anything reads it or not:
//!
//! ```text
//! r18 = r16 % r17        r7 = r16 % r17
//! r7 = r18          =>
//! r19 = ()
//! ```
//!
//! [`fold_copies`] writes such a result straight into its destination and
//! deletes constants nothing reads, so the interpreter runs fewer
//! instructions and clones and drops fewer values.

use std::sync::Arc;

use crate::ir::{Function, Inst, InstKind, Reg};
use crate::liveness::{RegSet, live_in, live_out};

/// Folds each temporary copied into a register by the next instruction into
/// that register, and deletes constants whose register is never read, in
/// `function` and its closures.
///
/// `rT = <inst>; rV = rT` becomes `rV = <inst>` when nothing reads `rT`
/// afterwards and `<inst>` reads all its operands before writing its result
/// (so `r7 = r7 + r11` is fine). `rT = a + b; assign rV = rT` likewise becomes
/// the one instruction `assign rV = a + b`.
pub fn fold_copies(function: &mut Function) {
    for closure in &mut function.closures {
        fold_copies(Arc::make_mut(closure));
    }
    let live_in = live_in(function);
    for index in 0..function.blocks.len() {
        let mut live = live_out(function, &live_in, index);
        let block = &mut function.blocks[index];
        live.apply(&block.term.defined(), &block.term.operands());
        // `live_after[i]`: the registers read after instruction `i`.
        let mut live_after: Vec<RegSet> = Vec::with_capacity(block.insts.len());
        for inst in block.insts.iter().rev() {
            live_after.push(live.clone());
            live.apply(&inst.kind.defined(), &inst.kind.operands());
        }
        live_after.reverse();

        let mut insts: Vec<Option<Inst>> = std::mem::take(&mut block.insts)
            .into_iter()
            .map(Some)
            .collect();
        let mut folded: Vec<Inst> = Vec::with_capacity(insts.len());
        for i in 0..insts.len() {
            let Some(mut inst) = insts[i].take() else {
                continue; // a copy folded into the instruction before it
            };
            if let InstKind::Const { dst, .. } = inst.kind
                && !live_after[i].contains(dst)
            {
                continue;
            }
            if let Some(Some(copy)) = insts.get(i + 1)
                && let InstKind::Copy { dst: var, src } = copy.kind
                && result_register(&inst.kind) == Some(src)
                && src != var
                && !live_after[i + 1].contains(src)
                && !is_cast_of(insts.get(i + 2), var)
            {
                set_result_register(&mut inst.kind, var);
                insts[i + 1] = None;
            }
            // An operator's result stored in a variable that keeps its type.
            if let Some(Some(next)) = insts.get(i + 1)
                && let InstKind::Assign {
                    dst: var,
                    src,
                    may_be_unset: false,
                } = next.kind
                && let InstKind::Binary { dst, op, lhs, rhs } = inst.kind
                && dst == src
                && !live_after[i + 1].contains(src)
            {
                inst.kind = InstKind::AssignBinary {
                    dst: var,
                    op,
                    lhs,
                    rhs,
                };
                insts[i + 1] = None;
            }
            folded.push(inst);
        }
        block.insts = folded;
    }
}

/// Whether `next` coerces `var`: an `as` cast, lowered as a copy into `var`
/// then a coercion of it. The copy marks where the cast happens (the JIT
/// converts the value there), so it stays.
fn is_cast_of(next: Option<&Option<Inst>>, var: Reg) -> bool {
    matches!(
        next,
        Some(Some(Inst { kind: InstKind::CheckType { value, coerce: true, .. }, .. })) if *value == var
    )
}

/// The register an instruction writes its result to, for the kinds that read
/// all their operands before writing it, so the result may go to a register
/// they also read. Others (in-place updates, pattern tests that write
/// several registers) are left alone.
fn result_register(kind: &InstKind) -> Option<Reg> {
    match kind {
        InstKind::Const { dst, .. }
        | InstKind::Def { dst, .. }
        | InstKind::Unary { dst, .. }
        | InstKind::Binary { dst, .. }
        | InstKind::Call { dst, .. }
        | InstKind::CallStatic { dst, .. }
        | InstKind::MethodCall { dst, .. }
        | InstKind::Field { dst, .. }
        | InstKind::Index { dst, .. }
        | InstKind::Tuple { dst, .. }
        | InstKind::List { dst, .. }
        | InstKind::Map { dst, .. }
        | InstKind::Adt { dst, .. }
        | InstKind::Range { dst, .. }
        | InstKind::Closure { dst, .. }
        | InstKind::RecordLit { dst, .. }
        | InstKind::Record { dst, .. }
        | InstKind::TyParamCall { dst, .. }
        | InstKind::TypeLiteral { dst, .. } => Some(*dst),
        InstKind::Copy { .. }
        | InstKind::Assign { .. }
        | InstKind::AssignBinary { .. }
        | InstKind::SetField { .. }
        | InstKind::SetIndex { .. }
        | InstKind::IsCtor { .. }
        | InstKind::IsRecord { .. }
        | InstKind::RecordArity { .. }
        | InstKind::IsTuple { .. }
        | InstKind::IsList { .. }
        | InstKind::Project { .. }
        | InstKind::CheckType { .. }
        | InstKind::IterStart { .. }
        | InstKind::Deref { .. }
        | InstKind::IsTryUnwrap { .. }
        | InstKind::Error { .. } => None,
    }
}

/// Points the result of an instruction [`result_register`] accepts at `reg`.
fn set_result_register(kind: &mut InstKind, reg: Reg) {
    match kind {
        InstKind::Const { dst, .. }
        | InstKind::Def { dst, .. }
        | InstKind::Unary { dst, .. }
        | InstKind::Binary { dst, .. }
        | InstKind::Call { dst, .. }
        | InstKind::CallStatic { dst, .. }
        | InstKind::MethodCall { dst, .. }
        | InstKind::Field { dst, .. }
        | InstKind::Index { dst, .. }
        | InstKind::Tuple { dst, .. }
        | InstKind::List { dst, .. }
        | InstKind::Map { dst, .. }
        | InstKind::Adt { dst, .. }
        | InstKind::Range { dst, .. }
        | InstKind::Closure { dst, .. }
        | InstKind::RecordLit { dst, .. }
        | InstKind::Record { dst, .. }
        | InstKind::TyParamCall { dst, .. }
        | InstKind::TypeLiteral { dst, .. } => *dst = reg,
        InstKind::Copy { .. }
        | InstKind::Assign { .. }
        | InstKind::AssignBinary { .. }
        | InstKind::SetField { .. }
        | InstKind::SetIndex { .. }
        | InstKind::IsCtor { .. }
        | InstKind::IsRecord { .. }
        | InstKind::RecordArity { .. }
        | InstKind::IsTuple { .. }
        | InstKind::IsList { .. }
        | InstKind::Project { .. }
        | InstKind::CheckType { .. }
        | InstKind::IterStart { .. }
        | InstKind::Deref { .. }
        | InstKind::IsTryUnwrap { .. }
        | InstKind::Error { .. } => unreachable!("`result_register` refused this kind"),
    }
}
