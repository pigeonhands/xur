//! Drops the bodies of blocks the entry block can't reach.
//!
//! Lowering leaves dead blocks behind, most often the value of a `match` arm
//! that ends in `return`:
//!
//! ```text
//! let k = match o { Some(k) => k, None => return 0 };
//!   bb6:            ← no block jumps here
//!     r8 = ()
//!     r2 = r8       ← r2 is the match result
//! ```
//!
//! Code that never runs must not constrain register types, but inference reads
//! every block: the dead `r2 = ()` typed the match result as a native integer,
//! so a heap payload read into it failed at runtime. Analysis and codegen
//! therefore work on a copy of the function in which every unreachable block is
//! empty and ends in [`Terminator::Unreachable`] (lowered as a raise that can't
//! happen). Block ids are unchanged, so nothing else needs renumbering.

use std::sync::Arc;

use xur_bytecode::{Function, Terminator};

/// `function` with each block the entry can't reach emptied and ended by
/// [`Terminator::Unreachable`]; the same `Arc` when every block is reachable.
pub(crate) fn prune_unreachable(function: Arc<Function>) -> Arc<Function> {
    let reachable = reachable_blocks(&function);
    if reachable.iter().all(|&live| live) {
        return function;
    }
    let mut pruned = (*function).clone();
    for (block, live) in pruned.blocks.iter_mut().zip(reachable) {
        if !live {
            block.insts.clear();
            block.term = Terminator::Unreachable;
        }
    }
    Arc::new(pruned)
}

/// Which blocks a path from the entry block (`bb0`) reaches.
fn reachable_blocks(function: &Function) -> Vec<bool> {
    let mut reachable = vec![false; function.blocks.len()];
    let mut work = vec![0usize];
    while let Some(block) = work.pop() {
        if block >= reachable.len() || reachable[block] {
            continue;
        }
        reachable[block] = true;
        work.extend(successors(&function.blocks[block].term));
    }
    reachable
}

/// The blocks `term` can jump to.
pub(crate) fn successors(term: &Terminator) -> Vec<usize> {
    match term {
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
