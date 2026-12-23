//! Which results of no known type go straight to a declared integer type.
//!
//! The interpreter converts an integer to the type a `let x: i32`, a loop
//! variable's `let` or a `-> i32` declares. Compiled code holds such a value
//! at that type from the start, so the helper that produces it must convert
//! it, where any other value of another width is an error (see
//! [`ResultKind`](crate::abi::ResultKind)).
//!
//! Converting where the value is produced, rather than at the check, is the
//! same thing only when nothing can tell: nothing else reads the unconverted
//! value, and nothing between the two has an effect or can fail. So the value
//! is followed from its producer through plain copies and jumps to its check,
//! and any other instruction on the way ends the search.

use std::collections::{HashMap, HashSet};

use xur_bytecode::{Function, InstKind, IntKind, PrimTy, Reg, RtType, Terminator};
use xur_span::Span;

use super::NativeTy;

/// The integer type a result is declared as, and where the check that
/// declares it is, which an out-of-range value's error names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DeclaredInt {
    pub(crate) kind: IntKind,
    pub(crate) check: Span,
}

/// The declared results of `function`, by the block and instruction that
/// produces each; a loop's item is under its `Next`, at the index after the
/// block's last instruction. `types` are the registers' native types and
/// `assigned_captures` the captures stored back to the closure on an error,
/// which would show the conversion.
pub(crate) fn declared_results(
    function: &Function,
    types: &[NativeTy],
    assigned_captures: &HashSet<usize>,
) -> HashMap<(usize, usize), DeclaredInt> {
    let mut reads: HashMap<Reg, usize> = HashMap::new();
    for block in &function.blocks {
        let operands = block.insts.iter().flat_map(|inst| inst.kind.operands());
        for reg in operands.chain(block.term.operands()) {
            *reads.entry(reg).or_default() += 1;
        }
    }
    let search = Search {
        function,
        types,
        assigned_captures,
        reads,
    };
    let mut found = HashMap::new();
    for (index, block) in function.blocks.iter().enumerate() {
        for (at, inst) in block.insts.iter().enumerate() {
            if let Some(dst) = dynamic_result(&inst.kind)
                && let Some(declared) = search.follow(dst, index, at + 1)
            {
                found.insert((index, at), declared);
            }
        }
        if let Terminator::Next { item, body, .. } = &block.term
            && let Some(declared) = search.follow(*item, body.0 as usize, 0)
        {
            found.insert((index, block.insts.len()), declared);
        }
    }
    found
}

/// The register of a result a VM helper writes.
pub(super) fn dynamic_result(kind: &InstKind) -> Option<Reg> {
    match kind {
        InstKind::Binary { dst, .. }
        | InstKind::Field { dst, .. }
        | InstKind::Index { dst, .. }
        | InstKind::Project { dst, .. }
        | InstKind::Def { dst, .. }
        | InstKind::Call { dst, .. }
        | InstKind::CallStatic { dst, .. }
        | InstKind::MethodCall { dst, .. } => Some(*dst),
        _ => None,
    }
}

struct Search<'a> {
    function: &'a Function,
    types: &'a [NativeTy],
    assigned_captures: &'a HashSet<usize>,
    /// How many times the function reads each register.
    reads: HashMap<Reg, usize>,
}

impl Search<'_> {
    /// The integer type the value put in `value` just before instruction
    /// `at` of block `block` is declared as, if it goes straight there.
    fn follow(&self, mut value: Reg, mut block: usize, mut at: usize) -> Option<DeclaredInt> {
        let mut entered = HashSet::new();
        loop {
            let register = value.0 as usize;
            if !self.types[register].is_integer() || self.assigned_captures.contains(&register) {
                return None;
            }
            let current = &self.function.blocks[block];
            let Some(inst) = current.insts.get(at) else {
                let Terminator::Goto(next) = current.term else {
                    return None;
                };
                (block, at) = (next.0 as usize, 0);
                if !entered.insert(block) {
                    return None;
                }
                continue;
            };
            match &inst.kind {
                // The copy is the value's only reader, so what follows is all
                // that becomes of it.
                InstKind::Copy { dst, src } if *src == value => {
                    if self.reads.get(&value) != Some(&1) {
                        return None;
                    }
                    value = *dst;
                }
                InstKind::CheckType {
                    value: checked,
                    ty: RtType::Prim(PrimTy::Int(kind)),
                    coerce: false,
                } if *checked == value => {
                    return Some(DeclaredInt {
                        kind: *kind,
                        check: inst.span,
                    });
                }
                _ => return None,
            }
            at += 1;
        }
    }
}
