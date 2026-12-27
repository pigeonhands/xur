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
//! except in the `Range`/`IterStart`/`Next` of the loop (otherwise some other
//! instruction would read the heap value we erased), so recognition verifies
//! that with a whole-function scan.
//!
//! A loop can be started in more than one place, each a `Range` with its
//! `IterStart` later in the same block. A loop compiled while it runs
//! ([`extract_loops`](xur_bytecode::extract_loops)) goes on with a range that
//! was under way, and starts it anew when the loop around it comes round.

use std::collections::{HashMap, HashSet};

use xur_bytecode::{Function, InstKind, RecordFields, Reg, Terminator};

/// A recognised integer-range `for` loop, folded into native `i64` state.
pub(crate) struct RangeLoop {
    /// The registers of the lower and the upper bound (each an `i64`), for
    /// each place that starts the loop.
    pub(crate) bounds: Vec<(Reg, Reg)>,
    /// `a..=b` (vs `a..b`), wherever it is started.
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
/// `(block, inst)` positions of each `Range` + `IterStart` to fold away.
struct Recognized {
    range_loop: RangeLoop,
    iterable: Reg,
    folded: Vec<(usize, usize)>,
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

/// Tries to recognise the loop a `Next { iter, item }` drives: each `IterStart`
/// defining `iter` goes over the same `iterable`, which a
/// `Range` with both bounds defines earlier in the same block (so the range is
/// made each time the loop starts), and nothing else mentions either register. Returns the loop, its `iterable` register, and the
/// `(block, inst)` positions of the instructions to fold away.
fn try_recognize(function: &Function, iter: Reg, item: Reg) -> Option<Recognized> {
    let mut folded = Vec::new();
    let mut bounds = Vec::new();
    // The register each start goes over, and whether its end is included.
    let mut started: Option<(Reg, bool)> = None;
    for (bi, block) in function.blocks.iter().enumerate() {
        for (ii, inst) in block.insts.iter().enumerate() {
            let InstKind::IterStart { dst, iterable } = inst.kind else {
                continue;
            };
            if dst != iter {
                continue;
            }
            let range = block.insts[..ii]
                .iter()
                .rposition(|inst| inst_mentions(&inst.kind, iterable))?;
            // Both bounds required (an open `a..` would loop forever).
            let InstKind::Range {
                dst,
                start: Some(start),
                end: Some(end),
                inclusive,
            } = block.insts[range].kind
            else {
                return None;
            };
            if dst != iterable
                || *started.get_or_insert((iterable, inclusive)) != (iterable, inclusive)
            {
                return None;
            }
            bounds.push((start, end));
            folded.extend([(bi, range), (bi, ii)]);
        }
    }
    let (iterable, inclusive) = started?;

    // Soundness: nothing else may mention `iter` or `iterable`.
    for (bi, block) in function.blocks.iter().enumerate() {
        for (ii, inst) in block.insts.iter().enumerate() {
            if !folded.contains(&(bi, ii))
                && (inst_mentions(&inst.kind, iter) || inst_mentions(&inst.kind, iterable))
            {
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
            bounds,
            inclusive,
            item,
        },
        iterable,
        folded,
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

#[cfg(test)]
mod tests {
    use xur_bytecode::{Block, BlockId, Inst};
    use xur_span::Span;

    use super::*;

    /// A function that starts a loop over `r2 = r0..r1` with the iterator
    /// `r3` in its entry block, then again, up to `r4`, after each time the
    /// loop ends.
    fn started_twice(second_is_inclusive: bool) -> Function {
        let start = |end, inclusive| {
            let kinds = [
                InstKind::Range {
                    dst: Reg(2),
                    start: Some(Reg(0)),
                    end: Some(end),
                    inclusive,
                },
                InstKind::IterStart {
                    dst: Reg(3),
                    iterable: Reg(2),
                },
            ];
            let span = Span::default();
            kinds.map(|kind| Inst { kind, span }).to_vec()
        };
        let block = |insts, term| Block {
            insts,
            term,
            term_span: Span::default(),
        };
        let next = Terminator::Next {
            iter: Reg(3),
            item: Reg(5),
            body: BlockId(1),
            done: BlockId(2),
        };
        Function {
            name: "f".to_owned(),
            module: xur_resolve::ModuleIdx(0),
            captures: 0,
            params: 0,
            registers: 6,
            impl_type_param_count: 0,
            type_params: Vec::new(),
            type_param_required: Vec::new(),
            param_type_params: Vec::new(),
            param_names: Vec::new(),
            param_types: Vec::new(),
            capture_types: Vec::new(),
            assigns_captures: false,
            ret_type: None,
            decorators: Vec::new(),
            blocks: vec![
                block(start(Reg(1), false), Terminator::Goto(BlockId(1))),
                block(Vec::new(), next),
                block(
                    start(Reg(4), second_is_inclusive),
                    Terminator::Goto(BlockId(1)),
                ),
            ],
            closures: Vec::new(),
            span: Span::default(),
        }
    }

    #[test]
    fn a_loop_started_in_two_places_is_one_loop_with_the_bounds_of_each() {
        let loops = recognize_range_loops(&started_twice(false));
        let found = &loops.by_iter[&3];
        assert_eq!(found.bounds, [(Reg(0), Reg(1)), (Reg(0), Reg(4))]);
        assert_eq!(loops.consumed.len(), 4);
    }

    #[test]
    fn a_loop_whose_end_is_included_only_sometimes_is_not_folded() {
        let loops = recognize_range_loops(&started_twice(true));
        assert!(loops.by_iter.is_empty());
    }
}
