//! Gives a number a register of its own where a check converts it.
//!
//! A `check r: T` changes the number in `r` to one of type `T`: an integer
//! literal takes a width, an `f64` rounds to an `f32`. A compiled register
//! has one native type for the whole function, so it can't hold the number
//! both before and after:
//!
//! ```text
//!   r2 = r0 * r1          ← an f64
//!   check r2: f32         ← an f32
//!   return r2
//! ```
//!
//! Analysis and codegen know one conversion, the pair an `as` lowers to: a
//! copy into a register, checked at once. This rewrites every other check of
//! a number to that pair where it can. What the instruction just before the
//! check computes goes to a new register, copied from there:
//!
//! ```text
//!   r3 = r0 * r1
//!   r2 = r3
//!   check r2: f32
//! ```
//!
//! A check of a register written in several places (`let x: u8 = if c { 1 }
//! else { 2 }`, a counter that is returned) copies the register to a new one,
//! which what follows reads instead. A result a VM helper produces is left as
//! it is: the helper hands it over at the declared type (see
//! `analysis::declared_results`). So are the checks of the parameters, which
//! run where the arguments enter (see `param_checks`).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use xur_bytecode::{Block, Function, Inst, InstKind, PrimTy, Reg, RtType, Terminator};

/// Whether a check against `ty` can convert a number.
pub(crate) fn is_number(ty: &RtType) -> bool {
    matches!(ty, RtType::Prim(PrimTy::Int(_) | PrimTy::Float(_)))
}

/// `function` with each number a check converts in a register of its own, as
/// far as the module docs say; the same `Arc` when there is nothing to do.
pub(crate) fn separate_conversions(function: Arc<Function>) -> Arc<Function> {
    let entry_checks = crate::param_checks::entry_checks(&function).len();
    let reads = block_reads(&function);
    let writes = definition_counts(&function);
    let helper_results = helper_results(&function);
    let mut rewritten: Option<Function> = None;
    for block_index in 0..function.blocks.len() {
        let mut at = if block_index == 0 { entry_checks } else { 0 };
        loop {
            let current = rewritten.as_ref().unwrap_or(&function);
            let block = &current.blocks[block_index];
            let Some(inst) = block.insts.get(at) else {
                break;
            };
            let InstKind::CheckType { value, ty, .. } = &inst.kind else {
                at += 1;
                continue;
            };
            let (value, span) = (*value, inst.span);
            // A captured variable is stored back to its closure converted.
            if !is_number(ty) || value.0 < function.captures {
                at += 1;
                continue;
            }
            let before = at.checked_sub(1).map(|before| &block.insts[before].kind);
            let fresh = Reg(current.registers);
            let before = before.filter(|before| {
                before.defined().contains(&value) && !matches!(before, InstKind::CheckType { .. })
            });
            // Where the register's earlier values are not the converted one,
            // the new register has to be the one after the check.
            let written_once = writes.get(&value) == Some(&1);
            match before {
                Some(InstKind::Const { .. } | InstKind::Unary { .. } | InstKind::Binary { .. })
                    if written_once =>
                {
                    let new = rewritten.get_or_insert_with(|| (*function).clone());
                    new.registers += 1;
                    let insts = &mut new.blocks[block_index].insts;
                    if let InstKind::Const { dst, .. }
                    | InstKind::Unary { dst, .. }
                    | InstKind::Binary { dst, .. } = &mut insts[at - 1].kind
                    {
                        *dst = fresh;
                    }
                    let kind = InstKind::Copy {
                        dst: value,
                        src: fresh,
                    };
                    insts.insert(at, Inst { kind, span });
                    at += 2;
                }
                // The pair already, or a result a helper hands over converted.
                Some(_) if written_once => at += 1,
                None if written_once && helper_results.contains(&value) => at += 1,
                _ if read_only_after(&reads, block, block_index, at, value) => {
                    let new = rewritten.get_or_insert_with(|| (*function).clone());
                    new.registers += 1;
                    let block = &mut new.blocks[block_index];
                    for inst in &mut block.insts[at..] {
                        replace_operand(&mut inst.kind, value, fresh);
                    }
                    if let Terminator::Return(returned) = &mut block.term
                        && *returned == value
                    {
                        *returned = fresh;
                    }
                    let kind = InstKind::Copy {
                        dst: fresh,
                        src: value,
                    };
                    block.insts.insert(at, Inst { kind, span });
                    at += 2;
                }
                _ => at += 1,
            }
        }
    }
    rewritten.map_or(function, Arc::new)
}

/// How often each register is read in each block that reads it.
fn block_reads(function: &Function) -> HashMap<Reg, HashMap<usize, usize>> {
    let mut reads: HashMap<Reg, HashMap<usize, usize>> = HashMap::new();
    for (index, block) in function.blocks.iter().enumerate() {
        let operands = block.insts.iter().flat_map(|inst| inst.kind.operands());
        for reg in operands.chain(block.term.operands()) {
            *reads.entry(reg).or_default().entry(index).or_default() += 1;
        }
    }
    reads
}

/// The registers an instruction or loop other than a number's own writes: what
/// is in one comes from a helper.
fn helper_results(function: &Function) -> HashSet<Reg> {
    let mut results = HashSet::new();
    for block in &function.blocks {
        for inst in &block.insts {
            let own = matches!(
                inst.kind,
                InstKind::Const { .. }
                    | InstKind::Copy { .. }
                    | InstKind::Assign { .. }
                    | InstKind::Unary { .. }
                    | InstKind::Binary { .. }
            );
            if !own {
                results.extend(
                    crate::static_types::defined_registers(&inst.kind)
                        .into_iter()
                        .map(|reg| Reg(reg as u32)),
                );
            }
        }
        results.extend(block.term.defined());
    }
    results
}

/// How many instructions and loops write each register. A check is not
/// counted, and a parameter's argument is.
fn definition_counts(function: &Function) -> HashMap<Reg, usize> {
    let mut writes: HashMap<Reg, usize> = HashMap::new();
    for input in 0..crate::analysis::inputs(function) {
        *writes.entry(Reg(input as u32)).or_default() += 1;
    }
    for block in &function.blocks {
        let written = block
            .insts
            .iter()
            .flat_map(|inst| crate::static_types::defined_registers(&inst.kind))
            .map(|reg| Reg(reg as u32));
        for reg in written.chain(block.term.defined()) {
            *writes.entry(reg).or_default() += 1;
        }
    }
    writes
}

/// Whether everything that can read what the check at `at` of `block` leaves
/// in `value` is a copy after it in the block or the block's `return`.
fn read_only_after(
    reads: &HashMap<Reg, HashMap<usize, usize>>,
    block: &Block,
    block_index: usize,
    at: usize,
    value: Reg,
) -> bool {
    let reads_in = |inst: &Inst| inst.kind.operands().iter().filter(|r| **r == value).count();
    // The check itself, and what reads the unconverted value between its
    // definition in this block and the check.
    let mut found = 1;
    let before = &block.insts[..at];
    if let Some(definition) = before.iter().rposition(|inst| {
        inst.kind.defined().contains(&value) && !matches!(inst.kind, InstKind::CheckType { .. })
    }) {
        found += before[definition + 1..].iter().map(reads_in).sum::<usize>();
    }
    for inst in &block.insts[at + 1..] {
        let reads_here = reads_in(inst);
        if reads_here > 0 && !matches!(inst.kind, InstKind::Copy { .. }) {
            return false;
        }
        found += reads_here;
        if inst.kind.defined().contains(&value) {
            return false;
        }
    }
    match block.term {
        // Nothing runs after the `return`, so no other read comes later.
        Terminator::Return(_) => true,
        _ => reads
            .get(&value)
            .is_some_and(|reads| reads.len() == 1 && reads.get(&block_index) == Some(&found)),
    }
}

/// Makes the check or copy `kind` read `new` where it reads `old`.
fn replace_operand(kind: &mut InstKind, old: Reg, new: Reg) {
    if let InstKind::Copy { src: reg, .. } | InstKind::CheckType { value: reg, .. } = kind
        && *reg == old
    {
        *reg = new;
    }
}
