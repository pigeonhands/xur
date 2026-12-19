//! Which variant a payload read is known to read.
//!
//! A `match` arm reads its payload after testing the variant:
//!
//! ```text
//!   bb0:  r2 = r0 is Option::Some
//!         branch r2 ? bb3 : bb2
//!   bb3:  r3 = r0.0          ← `Some`'s field 0
//! ```
//!
//! A block entered only from the true edge of such a test, with the tested
//! register unchanged in between, holds that variant there. Its field types
//! (with the value's type arguments, for `Some(T)`) type the read.

use std::collections::HashMap;

use xur_bytecode::{Function, InstKind, Terminator};

use crate::prune::successors;
use crate::static_types::defined_registers;

/// For each `Project` that reads a value known to be one variant, by
/// `(block, instruction)`, that variant's constructor.
pub(crate) fn guarded_variants(function: &Function) -> HashMap<(usize, usize), u32> {
    let mut predecessors = vec![0usize; function.blocks.len()];
    for block in &function.blocks {
        for successor in successors(&block.term) {
            predecessors[successor] += 1;
        }
    }
    let mut variants = HashMap::new();
    for block in &function.blocks {
        let Terminator::Branch { cond, then, .. } = block.term else {
            continue;
        };
        let target = then.0 as usize;
        if predecessors[target] != 1 {
            continue;
        }
        // The last definition of the condition in this block must be the
        // test, with the tested value unchanged after it.
        let Some(test) = block
            .insts
            .iter()
            .rposition(|inst| defined_registers(&inst.kind).contains(&(cond.0 as usize)))
        else {
            continue;
        };
        let InstKind::IsCtor { value, ctor, .. } = &block.insts[test].kind else {
            continue;
        };
        let value = value.0 as usize;
        if block.insts[test + 1..]
            .iter()
            .any(|inst| defined_registers(&inst.kind).contains(&value))
        {
            continue;
        }
        for (index, inst) in function.blocks[target].insts.iter().enumerate() {
            if let InstKind::Project { value: read, .. } = &inst.kind
                && read.0 as usize == value
            {
                variants.insert((target, index), ctor.as_u32());
            }
            if defined_registers(&inst.kind).contains(&value) {
                break;
            }
        }
    }
    variants
}
