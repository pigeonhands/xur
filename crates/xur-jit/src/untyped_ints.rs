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
//!
//! Beside a typed integer an untyped one takes its type, in that operation
//! only: the register stays an `i64`, and the code that reads it as a `u8`
//! operand checks the range (see [`operands_type`]).
//!
//! A register can also hold an untyped integer some of the time (`s = 0`,
//! then `s = s + x` with a `u8` `x`). It has the native type of its typed
//! values, which is the same thing only as long as nothing is computed from
//! untyped values alone: `s + 200` wraps if `s` is a `u8` and doesn't if it
//! is still untyped. [`maybe_untyped_registers`] finds those registers.

use std::collections::{HashMap, HashSet};

use xur_bytecode::{BinOpKind, Reg, RtType, UnOp};
use xur_bytecode::{Constant, Function, InstKind, Terminator};

use crate::analysis::{Cast, NativeTy, inputs};

/// The type the operands of a binary operator other than a shift are
/// computed or compared as, given the native types of the two and which
/// registers hold untyped integers: the type they share, that of the typed
/// one beside an untyped integer, and `f64` for floats of two widths. `None`
/// for any other two types.
pub(crate) fn operands_type(
    types: &[NativeTy],
    untyped: &HashSet<usize>,
    lhs: Reg,
    rhs: Reg,
) -> Option<NativeTy> {
    let (lhs, rhs) = (lhs.0 as usize, rhs.0 as usize);
    let (left, right) = (types[lhs], types[rhs]);
    if left == right {
        Some(left)
    } else if left.is_float() && right.is_float() {
        Some(NativeTy::F64)
    } else if !left.is_integer() || !right.is_integer() {
        None
    } else if untyped.contains(&lhs) {
        Some(right)
    } else if untyped.contains(&rhs) {
        Some(left)
    } else {
        None
    }
}

/// What each direct callee returns, asked once: whether it is an untyped
/// integer.
pub(crate) struct UntypedResults<F> {
    known: HashMap<u32, bool>,
    returns_untyped: F,
}

impl<F: FnMut(u32) -> bool> UntypedResults<F> {
    pub(crate) fn new(returns_untyped: F) -> Self {
        Self {
            known: HashMap::new(),
            returns_untyped,
        }
    }

    fn of(&mut self, callee: u32) -> bool {
        let returns_untyped = &mut self.returns_untyped;
        *self
            .known
            .entry(callee)
            .or_insert_with(|| returns_untyped(callee))
    }
}

/// Whether `inst` yields an untyped integer when the operands `is_untyped`
/// accepts hold one.
fn yields_untyped<F: FnMut(u32) -> bool>(
    inst: &InstKind,
    is_untyped: impl Fn(Reg) -> bool,
    results: &mut UntypedResults<F>,
) -> bool {
    match inst {
        InstKind::Const {
            value: Constant::Int(_),
            ..
        } => true,
        InstKind::Copy { src, .. } | InstKind::Assign { src, .. } => is_untyped(*src),
        InstKind::Binary { op, lhs, rhs, .. } => match op {
            BinOpKind::Shl | BinOpKind::Shr => is_untyped(*lhs),
            BinOpKind::Add
            | BinOpKind::Sub
            | BinOpKind::Mul
            | BinOpKind::Div
            | BinOpKind::Rem
            | BinOpKind::BitAnd
            | BinOpKind::BitOr
            | BinOpKind::BitXor => is_untyped(*lhs) && is_untyped(*rhs),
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
        } => is_untyped(*src),
        InstKind::CallStatic { def, .. } => results.of(def.as_u32()),
        // Every other producer (a field, an index, a method or
        // dynamic call, …) hands over a typed value or one
        // the JIT can't see the kind of.
        _ => false,
    }
}

/// The registers of `function` that only ever hold untyped integers.
/// `untyped_inputs` are the input registers the VM observed holding untyped
/// integers.
pub(crate) fn untyped_int_registers<F: FnMut(u32) -> bool>(
    function: &Function,
    untyped_inputs: &HashSet<usize>,
    results: &mut UntypedResults<F>,
) -> HashSet<usize> {
    let instructions = || function.blocks.iter().flat_map(|block| &block.insts);
    let mut untyped: HashSet<usize> = instructions()
        .flat_map(|inst| crate::static_types::defined_registers(&inst.kind))
        .filter(|&r| r >= inputs(function))
        .chain(untyped_inputs.iter().copied())
        .collect();
    for inst in instructions() {
        if let InstKind::CheckType { value, .. } = &inst.kind {
            untyped.remove(&(value.0 as usize));
        }
    }
    for block in &function.blocks {
        if let Terminator::Next { item, .. } = &block.term {
            untyped.remove(&(item.0 as usize));
        }
    }
    loop {
        let mut removed = false;
        for inst in instructions() {
            let defined = crate::static_types::defined_registers(&inst.kind);
            if !defined.iter().any(|r| untyped.contains(r)) {
                continue;
            }
            let is_untyped = |reg: Reg| untyped.contains(&(reg.0 as usize));
            if !yields_untyped(&inst.kind, is_untyped, results) {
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

/// The registers of `function` that may hold an untyped integer at some
/// point: the literals and what is computed from them alone, and a VM
/// helper's result whose type nothing declares (`declared` are the
/// registers' declared types, `casts` the conversions, which give a type).
pub(crate) fn maybe_untyped_registers<F: FnMut(u32) -> bool>(
    function: &Function,
    untyped_inputs: &HashSet<usize>,
    casts: &HashMap<u32, Cast>,
    declared: &[Option<RtType>],
    results: &mut UntypedResults<F>,
) -> HashSet<usize> {
    let mut maybe = untyped_inputs.clone();
    loop {
        let before = maybe.len();
        for block in &function.blocks {
            for (index, inst) in block.insts.iter().enumerate() {
                let defined = crate::static_types::defined_registers(&inst.kind);
                let Some(&dst) = defined.first() else {
                    continue;
                };
                if maybe.contains(&dst) || casts.contains_key(&(dst as u32)) {
                    continue;
                }
                // Checked before anything else sees it: typed.
                if let Some(next) = block.insts.get(index + 1)
                    && let InstKind::CheckType { value, .. } = &next.kind
                    && value.0 as usize == dst
                {
                    continue;
                }
                let is_untyped = |reg: Reg| maybe.contains(&(reg.0 as usize));
                let undeclared_result = declared[dst].is_none()
                    && matches!(
                        inst.kind,
                        InstKind::Field { .. }
                            | InstKind::Index { .. }
                            | InstKind::Project { .. }
                            | InstKind::Def { .. }
                            | InstKind::Call { .. }
                            | InstKind::MethodCall { .. }
                            | InstKind::IsTryUnwrap { .. }
                    );
                if undeclared_result || yields_untyped(&inst.kind, is_untyped, results) {
                    maybe.extend(defined);
                }
            }
            if let Terminator::Next { iter: _, item, .. } = &block.term
                && declared[item.0 as usize].is_none()
            {
                maybe.insert(item.0 as usize);
            }
        }
        if maybe.len() == before {
            return maybe;
        }
    }
}
