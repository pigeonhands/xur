//! Splits an operator whose result goes straight to a variable that keeps its
//! type into the two instructions it stands for.
//!
//! The interpreter runs `total = total + n` as one instruction. A compiled
//! register has one native type throughout, so storing a number there needs no
//! check, and the rest of the compiler knows operators and assignments apart:
//!
//! ```text
//!   assign r1 = r1 + r2
//! ```
//!
//! becomes
//!
//! ```text
//!   r3 = r1 + r2
//!   assign r1 = r3
//! ```

use std::sync::Arc;

use xur_bytecode::{Function, Inst, InstKind, Reg};

/// `function` with every such instruction split; the same `Arc` when it has
/// none.
pub(crate) fn split_assigned_results(function: Arc<Function>) -> Arc<Function> {
    let is_assigned = |inst: &Inst| matches!(inst.kind, InstKind::AssignBinary { .. });
    let mut blocks = function.blocks.iter();
    if !blocks.any(|block| block.insts.iter().any(is_assigned)) {
        return function;
    }
    let mut split = (*function).clone();
    for block in &mut split.blocks {
        let mut insts = Vec::with_capacity(block.insts.len());
        for inst in std::mem::take(&mut block.insts) {
            let InstKind::AssignBinary { dst, op, lhs, rhs } = inst.kind else {
                insts.push(inst);
                continue;
            };
            let result = Reg(split.registers);
            split.registers += 1;
            let span = inst.span;
            let kinds = [
                InstKind::Binary {
                    dst: result,
                    op,
                    lhs,
                    rhs,
                },
                InstKind::Assign {
                    dst,
                    src: result,
                    may_be_unset: false,
                },
            ];
            insts.extend(kinds.map(|kind| Inst { kind, span }));
        }
        block.insts = insts;
    }
    Arc::new(split)
}
