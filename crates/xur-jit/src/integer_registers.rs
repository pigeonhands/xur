//! Which registers only ever hold integers, of whatever type.
//!
//! `ps[i % 2]` is an item of `ps` if the index is an integer, and a list if it
//! is a range. Which integer type it is makes no difference, and often isn't
//! known: `i` may be a literal that has met no typed integer yet. So this says
//! only that it is one, which `static_types` can't say with a type.
//!
//! A register holds integers when every definition of it gives one: a literal,
//! a result declared as an integer, an item of a range, a copy of an integer,
//! or arithmetic on two. Worked out as a greatest fixpoint, so a loop counter
//! (`i = i + 1`) counts.

use std::collections::HashSet;

use xur_bytecode::{BinOpKind, Constant, Function, InstKind, Reg, Terminator, UnOp};

use crate::static_types::defined_registers;

/// The registers of `function` that hold only integers. `is_integer_input`
/// says so of a capture or parameter, `is_declared_integer` of the results of
/// an instruction this knows no rule for, and `is_integer_item` of the items
/// an iterator gives.
pub(crate) fn integer_registers(
    function: &Function,
    is_integer_input: impl Fn(usize) -> bool,
    is_declared_integer: impl Fn(&InstKind) -> bool,
    is_integer_item: impl Fn(Reg) -> bool,
) -> HashSet<usize> {
    let instructions = || function.blocks.iter().flat_map(|block| &block.insts);
    let inputs = (function.captures + function.params) as usize;
    let mut integers: HashSet<usize> = (0..inputs).filter(|&reg| is_integer_input(reg)).collect();
    integers.extend(
        instructions()
            .flat_map(|inst| defined_registers(&inst.kind))
            .filter(|&reg| reg >= inputs),
    );
    let loop_items = || {
        let loops = function.blocks.iter().map(|block| &block.term);
        loops.filter_map(|term| match term {
            Terminator::Next { iter, item, .. } => Some((*iter, item.0 as usize)),
            _ => None,
        })
    };
    integers.extend(loop_items().map(|(_, item)| item));
    for (_, item) in loop_items().filter(|&(iter, _)| !is_integer_item(iter)) {
        integers.remove(&item);
    }
    loop {
        let mut removed = false;
        for inst in instructions() {
            let defined = defined_registers(&inst.kind);
            if !defined.iter().any(|reg| integers.contains(reg)) {
                continue;
            }
            let holds = |reg: &Reg| integers.contains(&(reg.0 as usize));
            if !yields_integer(&inst.kind, holds, &is_declared_integer) {
                for reg in defined {
                    removed |= integers.remove(&reg);
                }
            }
        }
        if !removed {
            return integers;
        }
    }
}

/// Whether `inst` gives an integer, `holds` saying which registers hold one.
fn yields_integer(
    inst: &InstKind,
    holds: impl Fn(&Reg) -> bool,
    is_declared_integer: impl Fn(&InstKind) -> bool,
) -> bool {
    match inst {
        InstKind::Const { value, .. } => matches!(value, Constant::Int(_) | Constant::UInt(_)),
        InstKind::Copy { src, .. } | InstKind::Assign { src, .. } => holds(src),
        InstKind::Unary { op, src, .. } => match op {
            UnOp::Neg | UnOp::BitNot => holds(src),
            UnOp::Not => false,
        },
        InstKind::Binary { op, lhs, rhs, .. } | InstKind::AssignBinary { op, lhs, rhs, .. } => {
            match op {
                BinOpKind::Add
                | BinOpKind::Sub
                | BinOpKind::Mul
                | BinOpKind::Div
                | BinOpKind::Rem
                | BinOpKind::BitAnd
                | BinOpKind::BitOr
                | BinOpKind::BitXor
                | BinOpKind::Shl
                | BinOpKind::Shr => holds(lhs) && holds(rhs),
                // Their result is a bool.
                BinOpKind::Eq
                | BinOpKind::Ne
                | BinOpKind::Lt
                | BinOpKind::Le
                | BinOpKind::Gt
                | BinOpKind::Ge
                | BinOpKind::And
                | BinOpKind::Or => false,
            }
        }
        // A result whose type is declared, or isn't known.
        other => is_declared_integer(other),
    }
}
