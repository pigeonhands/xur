//! Recognising integer-range `for` loops so they can run natively.
//!
//! A `for i in a..b { .. }` lowers to an `InstKind::Range` feeding an
//! `IterStart` whose iterator a `Terminator::Next` advances (see the lowerer).
//! The iterator is a heap `Value::Iterator`, which the kernel can't represent —
//! but an *integer* range iterator is just a counter, so we fold it into two
//! native `i64` registers (`current`/`end`) and lower `Next` to a counted-loop
//! test-and-advance (see `codegen`). This recognition runs entirely here; the
//! bytecode and the interpreter are untouched, so a function that *isn't* a
//! clean integer-range loop simply falls back and interprets the same code.
//!
//! Folding is only sound when the `iter`/`iterable` registers appear *nowhere*
//! except the `Range`/`IterStart`/`Next` triple (otherwise some other
//! instruction would read the heap value we erased), so recognition verifies
//! that with a whole-function scan.

use std::collections::{HashMap, HashSet};

use xur_bytecode::{Function, InstKind, RecordFields, Reg, Terminator};

/// A recognised integer-range `for` loop, folded into native `i64` state.
pub(crate) struct RangeLoop {
    /// The range's lower bound register (an `i64`).
    pub(crate) start: Reg,
    /// The range's upper bound register (an `i64`).
    pub(crate) end: Reg,
    /// `a..=b` (vs `a..b`).
    pub(crate) inclusive: bool,
    /// The loop variable the `Next` binds each iteration (an `i64`).
    pub(crate) item: Reg,
}

/// The integer-range loops of a function, plus the instructions/terminators the
/// recognition folds away (so the rest of analysis can skip them).
#[derive(Default)]
pub(crate) struct RangeLoops {
    /// By `iter` register index: the loop its `Next` drives.
    pub(crate) by_iter: HashMap<u32, RangeLoop>,
    /// By `iterable` register index (the `Range` dst): its `iter` register, so
    /// codegen sets the loop's native state at the `Range` site.
    pub(crate) iterable_to_iter: HashMap<u32, u32>,
    /// `(block, inst)` positions of the folded `Range`/`IterStart` instructions.
    pub(crate) consumed: HashSet<(usize, usize)>,
    /// Block indices whose `Next` terminator is a recognised loop.
    pub(crate) next_blocks: HashSet<usize>,
}

/// A successfully recognised loop: its info, its `iterable` register, and the
/// `(block, inst)` positions of the `IterStart` + `Range` to fold away.
struct Recognized {
    range_loop: RangeLoop,
    iterable: Reg,
    folded: [(usize, usize); 2],
}

/// Recognises every clean integer-range `for` loop in `function`. Best-effort:
/// a `Next`/`Range`/`IterStart` that isn't part of a recognised loop is simply
/// left out (the caller then rejects the function, so it falls back).
pub(crate) fn recognize_range_loops(function: &Function) -> RangeLoops {
    let mut out = RangeLoops::default();
    for (bi, block) in function.blocks.iter().enumerate() {
        let Terminator::Next { iter, item, .. } = block.term else {
            continue;
        };
        if let Some(r) = try_recognize(function, iter, item) {
            out.by_iter.insert(iter.0, r.range_loop);
            out.iterable_to_iter.insert(r.iterable.0, iter.0);
            out.next_blocks.insert(bi);
            out.consumed.extend(r.folded);
        }
    }
    out
}

/// Tries to recognise the loop a `Next { iter, item }` drives: a unique
/// `IterStart` defining `iter` from an `iterable`, a unique `Range` with both
/// bounds defining that `iterable`, and no other mention of either register.
/// Returns the loop, its `iterable` register, and the `(block, inst)` positions
/// of the `IterStart` + `Range` to fold away.
fn try_recognize(function: &Function, iter: Reg, item: Reg) -> Option<Recognized> {
    // The unique `IterStart { dst: iter, .. }`.
    let mut iter_start = None;
    for (bi, block) in function.blocks.iter().enumerate() {
        for (ii, inst) in block.insts.iter().enumerate() {
            if let InstKind::IterStart { dst, iterable } = inst.kind
                && dst == iter
            {
                if iter_start.is_some() {
                    return None; // not unique
                }
                iter_start = Some((bi, ii, iterable));
            }
        }
    }
    let (is_bi, is_ii, iterable) = iter_start?;

    // The unique `Range { dst: iterable, start: Some, end: Some, .. }`.
    let mut range = None;
    for (bi, block) in function.blocks.iter().enumerate() {
        for (ii, inst) in block.insts.iter().enumerate() {
            if let InstKind::Range {
                dst,
                start,
                end,
                inclusive,
            } = inst.kind
                && dst == iterable
            {
                if range.is_some() {
                    return None; // not unique
                }
                // Both bounds required (an open `a..` would loop forever).
                let (Some(start), Some(end)) = (start, end) else {
                    return None;
                };
                range = Some((bi, ii, start, end, inclusive));
            }
        }
    }
    let (r_bi, r_ii, start, end, inclusive) = range?;
    // The counter is set where the range is made. A range made elsewhere (one
    // kept in a variable) can be gone over again without being made again.
    if r_bi != is_bi || r_ii > is_ii {
        return None;
    }

    // Soundness: `iter` may be mentioned only by its `IterStart` (and its
    // `Next`, below); `iterable` only by that `IterStart` and its `Range`.
    for (bi, block) in function.blocks.iter().enumerate() {
        for (ii, inst) in block.insts.iter().enumerate() {
            let pos = (bi, ii);
            if pos != (is_bi, is_ii) && inst_mentions(&inst.kind, iter) {
                return None;
            }
            if pos != (is_bi, is_ii) && pos != (r_bi, r_ii) && inst_mentions(&inst.kind, iterable) {
                return None;
            }
        }
    }
    // `iter` may be mentioned by exactly one terminator — this loop's `Next`;
    // `iterable` by none.
    let mut next_count = 0;
    for block in &function.blocks {
        if term_mentions(&block.term, iterable) {
            return None;
        }
        if term_mentions(&block.term, iter) {
            match block.term {
                Terminator::Next {
                    iter: it,
                    item: itm,
                    ..
                } if it == iter && itm == item => next_count += 1,
                _ => return None,
            }
        }
    }
    if next_count != 1 {
        return None;
    }

    Some(Recognized {
        range_loop: RangeLoop {
            start,
            end,
            inclusive,
            item,
        },
        iterable,
        folded: [(is_bi, is_ii), (r_bi, r_ii)],
    })
}

/// Whether `kind` names `reg` in any of its register fields (read or written).
fn inst_mentions(kind: &InstKind, reg: Reg) -> bool {
    let is = |r: &Reg| *r == reg;
    let opt = |r: &Option<Reg>| *r == Some(reg);
    match kind {
        InstKind::Const { dst, .. }
        | InstKind::Def { dst, .. }
        | InstKind::TypeLiteral { dst, .. } => is(dst),
        InstKind::Copy { dst, src } | InstKind::Assign { dst, src, .. } => is(dst) || is(src),
        InstKind::Unary { dst, src, .. } => is(dst) || is(src),
        InstKind::Binary { dst, lhs, rhs, .. } | InstKind::AssignBinary { dst, lhs, rhs, .. } => {
            is(dst) || is(lhs) || is(rhs)
        }
        InstKind::Call {
            dst, callee, args, ..
        } => is(dst) || is(callee) || args.contains(&reg),
        InstKind::CallStatic { dst, args, .. } => is(dst) || args.contains(&reg),
        InstKind::MethodCall {
            dst,
            receiver,
            args,
            ..
        } => is(dst) || is(receiver) || args.contains(&reg),
        InstKind::Field { dst, base, .. } => is(dst) || is(base),
        InstKind::SetField {
            dst, base, value, ..
        } => is(dst) || is(base) || is(value),
        InstKind::Index { dst, base, index } => is(dst) || is(base) || is(index),
        InstKind::SetIndex { base, index, value } => is(base) || is(index) || is(value),
        InstKind::Tuple { dst, items } | InstKind::List { dst, items, .. } => {
            is(dst) || items.contains(&reg)
        }
        InstKind::Map { dst, entries } => is(dst) || entries.contains(&reg),
        InstKind::Adt { dst, fields, .. } => is(dst) || fields.contains(&reg),
        InstKind::Range {
            dst, start, end, ..
        } => is(dst) || opt(start) || opt(end),
        InstKind::Closure { dst, captures, .. } => is(dst) || captures.contains(&reg),
        InstKind::IsCtor { dst, value, .. }
        | InstKind::IsRecord { dst, value, .. }
        | InstKind::RecordArity { dst, value, .. }
        | InstKind::IsTuple { dst, value, .. }
        | InstKind::IsList { dst, value, .. }
        | InstKind::Project { dst, value, .. } => is(dst) || is(value),
        InstKind::RecordLit { dst, fields } => is(dst) || fields.iter().any(|(_, r)| is(r)),
        InstKind::Record { dst, fields, .. } => is(dst) || record_fields_mention(fields, reg),
        InstKind::CheckType { value, .. } => is(value),
        InstKind::IterStart { dst, iterable } => is(dst) || is(iterable),
        InstKind::TyParamCall { dst, args, .. } => is(dst) || args.contains(&reg),
        InstKind::Deref { dst, ptr } => is(dst) || is(ptr),
        InstKind::IsTryUnwrap { dst, inner, value } => is(dst) || is(inner) || is(value),
        InstKind::Error { .. } => false,
    }
}

fn record_fields_mention(fields: &RecordFields, reg: Reg) -> bool {
    match fields {
        RecordFields::Positional(regs) => regs.contains(&reg),
        RecordFields::Named(fields) => fields.iter().any(|(_, r)| *r == reg),
    }
}

/// Whether `term` names `reg` in any of its register fields.
fn term_mentions(term: &Terminator, reg: Reg) -> bool {
    match term {
        Terminator::Goto(_) | Terminator::NoMatch | Terminator::Unreachable => false,
        Terminator::Branch { cond, .. } => *cond == reg,
        Terminator::BranchCmp { lhs, rhs, .. } => *lhs == reg || *rhs == reg,
        Terminator::Return(r) | Terminator::TryReturn(r) => *r == reg,
        Terminator::Next { iter, item, .. } => *iter == reg || *item == reg,
    }
}
