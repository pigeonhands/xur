//! Loads the number constants a loop uses once, before the loop.
//!
//! Lowering loads a literal where it is used, so a loop loads its literals
//! again each time round:
//!
//! ```text
//! bb0:  r1 = 0                          bb0:  r1 = 0
//!       goto bb1                              r4 = 5000000
//! bb1:  r4 = 5000000                          r8 = 1
//!       branch r1 < r4 ? bb2 : bb3  =>        goto bb1
//! bb2:  r8 = 1                          bb1:  branch r1 < r4 ? bb2 : bb3
//!       r1 = r1 + r8                    bb2:  r1 = r1 + r8
//!       goto bb1                              goto bb1
//! ```
//!
//! [`hoist_constants`] moves them to the entry block. The register then holds
//! its value for the whole call, which nothing can tell apart: no other
//! instruction writes it, and nothing reads it before it is loaded.

use std::sync::Arc;

use crate::ir::{Constant, Function, Inst, InstKind, Reg};
use crate::liveness::live_in;

/// Moves the number constants loaded inside the loops of `function`, and of
/// its closures, to the end of the entry block, where each is loaded once.
///
/// A constant moves if its register is written nowhere else and is never read
/// before it is loaded: a variable set in one branch only holds `()` when that
/// branch wasn't taken. Strings and byte strings stay, as holding one is
/// counted, and each evaluation of a byte string is a buffer of its own.
///
/// Run it after [`fold_copies`](crate::fold_copies), which leaves fewer
/// constants and loads some straight into variables.
pub fn hoist_constants(function: &mut Function) {
    for closure in &mut function.closures {
        hoist_constants(Arc::make_mut(closure));
    }
    let in_loop = blocks_in_loops(function);
    // An entry block that is itself in a loop has nothing before it.
    if in_loop.first() != Some(&false) || !in_loop.contains(&true) {
        return;
    }
    let writes = write_counts(function);
    let live_at_entry = &live_in(function)[0];
    let can_move = |inst: &Inst| match &inst.kind {
        InstKind::Const { dst, value } => {
            is_number(value) && writes[dst.0 as usize] == 1 && !live_at_entry.contains(*dst)
        }
        _ => false,
    };
    let mut hoisted = Vec::new();
    for (block, _) in function
        .blocks
        .iter_mut()
        .zip(&in_loop)
        .filter(|(_, in_loop)| **in_loop)
    {
        hoisted.extend(block.insts.extract_if(.., |inst| can_move(inst)));
    }
    function.blocks[0].insts.extend(hoisted);
}

/// Whether each block is between the target of a jump backwards and the block
/// that jumps: lowering lays a loop's blocks out in one run.
fn blocks_in_loops(function: &Function) -> Vec<bool> {
    let mut in_loop = vec![false; function.blocks.len()];
    for (from, block) in function.blocks.iter().enumerate() {
        for target in block.term.successors() {
            if target <= from {
                in_loop[target..=from].fill(true);
            }
        }
    }
    in_loop
}

/// How many places write each register. The caller writes the captures and
/// parameters.
pub(crate) fn write_counts(function: &Function) -> Vec<u32> {
    let mut writes = vec![0; function.registers as usize];
    let passed = (0..function.captures + function.params).map(Reg);
    let written = function.blocks.iter().flat_map(|block| {
        let by_insts = block.insts.iter().flat_map(|inst| inst.kind.defined());
        by_insts.chain(block.term.defined())
    });
    for reg in passed.chain(written) {
        writes[reg.0 as usize] += 1;
    }
    writes
}

pub(crate) fn is_number(constant: &Constant) -> bool {
    match constant {
        Constant::Int(_) | Constant::UInt(_) | Constant::Float(_) => true,
        Constant::Unit | Constant::Bool(_) | Constant::Str(_) | Constant::Bytes(_) => false,
    }
}
