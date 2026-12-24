//! Which registers each instruction reads and writes, and which are live: the
//! dataflow the bytecode rewrites in [`fold`](crate::fold) are checked against.
//!
//! Liveness is computed backward over the blocks to a fixpoint. A block that
//! leaves the function keeps a closure body's captures live: the interpreter
//! writes them back into the closure when the body returns.

use crate::ir::{Function, InstKind, RecordFields, Reg, Terminator};

impl InstKind {
    /// Every register this instruction reads, in a fixed order per kind.
    /// `MethodCall` reads its receiver, then its arguments; `SetField` its
    /// base, then the value; `SetIndex` its base, index and value; `Range` its
    /// start, then end, each if present.
    pub fn operands(&self) -> Vec<Reg> {
        match self {
            InstKind::Const { .. }
            | InstKind::Def { .. }
            | InstKind::TypeLiteral { .. }
            | InstKind::Error { .. } => Vec::new(),
            InstKind::Copy { src, .. } | InstKind::Unary { src, .. } => vec![*src],
            // The value already in the variable decides the type.
            InstKind::Assign { dst, src, .. } => vec![*dst, *src],
            InstKind::AssignBinary { dst, lhs, rhs, .. } => vec![*dst, *lhs, *rhs],
            InstKind::Binary { lhs, rhs, .. } => vec![*lhs, *rhs],
            InstKind::Call { callee, args, .. } => std::iter::once(*callee)
                .chain(args.iter().copied())
                .collect(),
            InstKind::CallStatic { args, .. } | InstKind::TyParamCall { args, .. } => args.clone(),
            InstKind::MethodCall { receiver, args, .. } => std::iter::once(*receiver)
                .chain(args.iter().copied())
                .collect(),
            InstKind::Field { base, .. } => vec![*base],
            InstKind::SetField { base, value, .. } => vec![*base, *value],
            InstKind::Index { base, index, .. } => vec![*base, *index],
            InstKind::SetIndex { base, index, value } => vec![*base, *index, *value],
            InstKind::Tuple { items, .. } | InstKind::List { items, .. } => items.clone(),
            InstKind::Map { entries, .. } => entries.clone(),
            InstKind::Adt { fields, .. } => fields.clone(),
            InstKind::Range { start, end, .. } => start.iter().chain(end.iter()).copied().collect(),
            InstKind::Closure { captures, .. } => captures.clone(),
            InstKind::RecordLit { fields, .. } => fields.iter().map(|(_, reg)| *reg).collect(),
            InstKind::Record { fields, .. } => match fields {
                RecordFields::Positional(regs) => regs.clone(),
                RecordFields::Named(fields) => fields.iter().map(|(_, reg)| *reg).collect(),
            },
            InstKind::IsCtor { value, .. }
            | InstKind::IsRecord { value, .. }
            | InstKind::RecordArity { value, .. }
            | InstKind::IsTuple { value, .. }
            | InstKind::IsList { value, .. }
            | InstKind::Project { value, .. }
            | InstKind::CheckType { value, .. }
            | InstKind::IsTryUnwrap { value, .. } => vec![*value],
            InstKind::IterStart { iterable, .. } => vec![*iterable],
            InstKind::Deref { ptr, .. } => vec![*ptr],
        }
    }

    /// Every register this instruction writes. A `check` writes the register
    /// it checks (a coercion or retyping replaces its value); `x[i] = v`
    /// changes an element of `x`, not the register.
    pub fn defined(&self) -> Vec<Reg> {
        match self {
            InstKind::Const { dst, .. }
            | InstKind::Copy { dst, .. }
            | InstKind::Assign { dst, .. }
            | InstKind::AssignBinary { dst, .. }
            | InstKind::Def { dst, .. }
            | InstKind::Unary { dst, .. }
            | InstKind::Binary { dst, .. }
            | InstKind::Call { dst, .. }
            | InstKind::CallStatic { dst, .. }
            | InstKind::MethodCall { dst, .. }
            | InstKind::Field { dst, .. }
            | InstKind::SetField { dst, .. }
            | InstKind::Index { dst, .. }
            | InstKind::Tuple { dst, .. }
            | InstKind::List { dst, .. }
            | InstKind::Map { dst, .. }
            | InstKind::Adt { dst, .. }
            | InstKind::Range { dst, .. }
            | InstKind::Closure { dst, .. }
            | InstKind::IsCtor { dst, .. }
            | InstKind::RecordLit { dst, .. }
            | InstKind::Record { dst, .. }
            | InstKind::IsRecord { dst, .. }
            | InstKind::RecordArity { dst, .. }
            | InstKind::IsTuple { dst, .. }
            | InstKind::IsList { dst, .. }
            | InstKind::Project { dst, .. }
            | InstKind::IterStart { dst, .. }
            | InstKind::TyParamCall { dst, .. }
            | InstKind::TypeLiteral { dst, .. }
            | InstKind::Deref { dst, .. } => vec![*dst],
            InstKind::IsTryUnwrap { dst, inner, .. } => vec![*dst, *inner],
            InstKind::CheckType { value, .. } => vec![*value],
            InstKind::SetIndex { .. } | InstKind::Error { .. } => Vec::new(),
        }
    }
}

impl Terminator {
    /// Every register this terminator reads.
    pub fn operands(&self) -> Vec<Reg> {
        match self {
            Terminator::Branch { cond, .. } => vec![*cond],
            Terminator::BranchCmp { lhs, rhs, .. } => vec![*lhs, *rhs],
            Terminator::Return(value) | Terminator::TryReturn(value) => vec![*value],
            Terminator::Next { iter, .. } => vec![*iter],
            Terminator::Goto(_) | Terminator::NoMatch | Terminator::Unreachable => Vec::new(),
        }
    }

    /// Every register this terminator writes: a loop's next item.
    pub fn defined(&self) -> Vec<Reg> {
        match self {
            Terminator::Next { item, .. } => vec![*item],
            Terminator::Goto(_)
            | Terminator::Branch { .. }
            | Terminator::BranchCmp { .. }
            | Terminator::Return(_)
            | Terminator::TryReturn(_)
            | Terminator::NoMatch
            | Terminator::Unreachable => Vec::new(),
        }
    }

    /// The blocks this terminator can continue at.
    pub fn successors(&self) -> Vec<usize> {
        match self {
            Terminator::Goto(target) => vec![target.0 as usize],
            Terminator::Branch {
                then, otherwise, ..
            }
            | Terminator::BranchCmp {
                then, otherwise, ..
            } => vec![then.0 as usize, otherwise.0 as usize],
            Terminator::Next { body, done, .. } => vec![body.0 as usize, done.0 as usize],
            Terminator::Return(_)
            | Terminator::TryReturn(_)
            | Terminator::NoMatch
            | Terminator::Unreachable => Vec::new(),
        }
    }
}

/// The registers live on entry to each block, to a fixpoint.
pub(crate) fn live_in(function: &Function) -> Vec<RegSet> {
    let registers = function.registers as usize;
    let mut live_in = vec![RegSet::new(registers); function.blocks.len()];
    loop {
        let mut changed = false;
        for index in (0..function.blocks.len()).rev() {
            let mut live = live_out(function, &live_in, index);
            let block = &function.blocks[index];
            live.apply(&block.term.defined(), &block.term.operands());
            for inst in block.insts.iter().rev() {
                live.apply(&inst.kind.defined(), &inst.kind.operands());
            }
            if live != live_in[index] {
                live_in[index] = live;
                changed = true;
            }
        }
        if !changed {
            return live_in;
        }
    }
}

/// The registers live on leaving block `index`: those live into a successor.
/// A block that leaves the function keeps a closure body's captures live: the
/// interpreter writes them back into the closure when the body returns, which
/// is how a closure keeps a captured variable's new value.
pub(crate) fn live_out(function: &Function, live_in: &[RegSet], index: usize) -> RegSet {
    let mut live = RegSet::new(function.registers as usize);
    let successors = function.blocks[index].term.successors();
    if successors.is_empty() {
        for capture in 0..function.captures {
            live.insert(Reg(capture));
        }
    }
    for successor in successors {
        live.union(&live_in[successor]);
    }
    live
}

/// A set of registers, one bit each.
#[derive(Clone, PartialEq)]
pub(crate) struct RegSet(Vec<u64>);

impl RegSet {
    pub(crate) fn new(registers: usize) -> Self {
        Self(vec![0; registers.div_ceil(64)])
    }

    pub(crate) fn contains(&self, reg: Reg) -> bool {
        let reg = reg.0 as usize;
        self.0
            .get(reg / 64)
            .is_some_and(|word| word & (1 << (reg % 64)) != 0)
    }

    pub(crate) fn insert(&mut self, reg: Reg) {
        let reg = reg.0 as usize;
        if let Some(word) = self.0.get_mut(reg / 64) {
            *word |= 1 << (reg % 64);
        }
    }

    pub(crate) fn remove(&mut self, reg: Reg) {
        let reg = reg.0 as usize;
        if let Some(word) = self.0.get_mut(reg / 64) {
            *word &= !(1 << (reg % 64));
        }
    }

    pub(crate) fn union(&mut self, other: &RegSet) {
        for (word, other) in self.0.iter_mut().zip(&other.0) {
            *word |= other;
        }
    }

    /// Steps backward over an instruction: what it defines stops being live
    /// before it, what it reads becomes live.
    pub(crate) fn apply(&mut self, defined: &[Reg], operands: &[Reg]) {
        for &reg in defined {
            self.remove(reg);
        }
        for &reg in operands {
            self.insert(reg);
        }
    }
}
