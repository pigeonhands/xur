//! Which integer registers hold *untyped* integers.
//!
//! An integer literal is untyped until it meets a typed integer or a type
//! check (`IntValue::Untyped` in the VM): `x * 2` with a `u8` `x` is u8
//! arithmetic, and two untyped integers compute as i64 and stay untyped. In
//! compiled code an untyped integer lives in an `i64` register like any other;
//! the difference only shows when it leaves native code as a `Value` (a
//! return, a call argument, a field of a value it builds), which must be
//! untyped again to match the interpreter.
//!
//! A register is untyped when every definition of it produces an untyped
//! value: a literal, an input the VM observed holding one, a copy of an
//! untyped register, arithmetic or bitwise ops on two untyped operands, a
//! shift or negation of one, or a direct call to a function with no `-> T`
//! that returns one. A register a `check` retypes (`let x: i64 = 5`, a
//! `-> T` return) is typed. Worked out as a greatest fixpoint, so a loop
//! counter (`i = i + 1`) stays untyped.

use std::collections::{HashMap, HashSet};

use xur_bytecode::{BinOpKind, UnOp};
use xur_bytecode::{Constant, Function, InstKind, Terminator};

use crate::analysis::{NativeTy, inputs};

/// The `i64` registers of `function` holding untyped integers. `types` are
/// its registers' native types; `untyped_inputs` the input registers the VM
/// observed holding untyped integers; `returns_untyped` says whether a
/// directly-called function's result is one.
pub(crate) fn untyped_int_registers(
    function: &Function,
    types: &[NativeTy],
    untyped_inputs: &HashSet<usize>,
    mut returns_untyped: impl FnMut(u32) -> bool,
) -> HashSet<usize> {
    let checked: HashSet<usize> = function
        .blocks
        .iter()
        .flat_map(|block| &block.insts)
        .filter_map(|inst| match &inst.kind {
            InstKind::CheckType { value, .. } => Some(value.0 as usize),
            _ => None,
        })
        .collect();
    let loop_items: HashSet<usize> = function
        .blocks
        .iter()
        .filter_map(|block| match &block.term {
            Terminator::Next { item, .. } => Some(item.0 as usize),
            _ => None,
        })
        .collect();
    let mut untyped: HashSet<usize> = (0..types.len())
        .filter(|&r| types[r] == NativeTy::I64 && !checked.contains(&r) && !loop_items.contains(&r))
        .filter(|&r| r >= inputs(function) || untyped_inputs.contains(&r))
        .collect();
    let mut callee_results: HashMap<u32, bool> = HashMap::new();
    loop {
        let mut removed = false;
        for inst in function.blocks.iter().flat_map(|block| &block.insts) {
            let defined = crate::static_types::defined_registers(&inst.kind);
            if !defined.iter().any(|r| untyped.contains(r)) {
                continue;
            }
            let produces = match &inst.kind {
                InstKind::Const {
                    value: Constant::Int(_),
                    ..
                } => true,
                InstKind::Copy { src, .. } => untyped.contains(&(src.0 as usize)),
                InstKind::Binary { op, lhs, rhs, .. } => match op {
                    BinOpKind::Shl | BinOpKind::Shr => untyped.contains(&(lhs.0 as usize)),
                    BinOpKind::Add
                    | BinOpKind::Sub
                    | BinOpKind::Mul
                    | BinOpKind::Div
                    | BinOpKind::Rem
                    | BinOpKind::BitAnd
                    | BinOpKind::BitOr
                    | BinOpKind::BitXor => {
                        untyped.contains(&(lhs.0 as usize)) && untyped.contains(&(rhs.0 as usize))
                    }
                    // Their result is a bool.
                    BinOpKind::Eq
                    | BinOpKind::Ne
                    | BinOpKind::Lt
                    | BinOpKind::Le
                    | BinOpKind::Gt
                    | BinOpKind::Ge
                    | BinOpKind::And
                    | BinOpKind::Or => false,
                },
                InstKind::Unary {
                    op: UnOp::Neg | UnOp::BitNot,
                    src,
                    ..
                } => untyped.contains(&(src.0 as usize)),
                InstKind::CallStatic { def, .. } => *callee_results
                    .entry(def.as_u32())
                    .or_insert_with(|| returns_untyped(def.as_u32())),
                // Every other producer (a field, an index, a method or
                // dynamic call, a cast, …) hands over a typed value or one
                // the JIT can't see the kind of.
                _ => false,
            };
            if !produces {
                for r in defined {
                    removed |= untyped.remove(&r);
                }
            }
        }
        if !removed {
            return untyped;
        }
    }
}
