//! Making a function of a loop, so a loop that is running can be compiled
//! and carried on with.
//!
//! The new function starts at the block the loop has got to. Its captures are
//! the variables the loop uses, which whoever runs it reads from the running
//! frame. It holds the loop's blocks and nothing else: each jump out of the
//! loop returns a number that says where to carry on. That number also says
//! how many rounds the loop went (left out below), so whoever runs it can
//! tell whether starting it was worth the while.
//!
//! ```text
//! bb0:  r1 = 0                          bb0:  r2 = 5
//!       r2 = 5                                goto bb1
//!       goto bb1                        bb1:  branch r0 < r2 ? bb2 : bb3
//! bb1:  branch r1 < r2 ? bb2 : bb3  =>  bb2:  r0 = r0 + r0
//! bb2:  r1 = r1 + r1                          goto bb1
//!       goto bb1                        bb3:  r3 = 0
//! bb3:  return r1                             return r3
//!
//!                                       inputs: [r1], exits: [bb3]
//! ```
//!
//! Any set of blocks could be cut out this way, as every edge out of it is an
//! exit: which blocks count as the loop decides how fast the result is, not
//! whether it is right.

use std::sync::Arc;

use xur_ast::BinOpKind;
use xur_span::Span;

use crate::hoist::{is_number, write_counts};
use crate::ir::{Block, BlockId, Constant, Function, Inst, InstKind, Reg, RtType, Terminator};
use crate::liveness::{RegSet, live_in};
use crate::{IntKind, PrimTy};

/// A loop as a function of its own (see [`extract_loops`]).
#[derive(Debug, Clone)]
pub struct ExtractedLoop {
    /// The loop, from the block it was extracted at. It has a capture for
    /// each of `inputs` and no parameters. Running it leaves the loop's
    /// variables in its captures and returns an `i64`, which
    /// [`left_by`](Self::left_by) reads.
    pub function: Arc<Function>,
    /// What each capture has to hold.
    pub inputs: Vec<LoopInput>,
    /// The blocks of the original function the loop is left for.
    pub exits: Vec<BlockId>,
}

impl ExtractedLoop {
    /// What the number `returned` by the function says: the block to carry on
    /// at, one of `exits`, and how many times the start of the loop, or of
    /// one inside it, was come to.
    pub fn left_by(&self, returned: i64) -> (BlockId, u64) {
        let (returned, exits) = (returned as u64, self.exits.len() as u64);
        (self.exits[(returned % exits) as usize], returned / exits)
    }
}

/// What a capture of an [`ExtractedLoop`] holds at the start, in terms of the
/// registers of the function it came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoopInput {
    /// The register's value. Once the loop is left, the register has to be
    /// given what the capture holds then.
    Register(Reg),
    /// The next integer the iterator in the register gives. The iterator is
    /// over a range of integers, and nothing reads it after the loop.
    RangeNext(Reg),
    /// The integer the iterator in the register stops before.
    RangeEnd(Reg),
    /// The last integer the iterator in the register gives, one less than
    /// where it stops.
    RangeLast(Reg),
}

/// Each loop of `function` that goes round through `block`, outermost first,
/// as a function that starts at `block`.
///
/// Numbers loaded in the entry block (see
/// [`hoist_constants`](crate::hoist_constants)) are loaded again by the new
/// function rather than passed to it, so a compiler still sees constants. A
/// `for` over a range is given where it has got to and starts a new range
/// there, so it is still a plain range loop.
pub fn extract_loops(function: &Function, block: BlockId) -> Vec<ExtractedLoop> {
    let loops = loops_of(function);
    let starts: Vec<usize> = loops.iter().map(|(start, _)| *start).collect();
    let mut loops: Vec<(usize, Vec<bool>)> = loops
        .into_iter()
        .map(|(_, blocks)| blocks)
        .enumerate()
        .filter(|(_, blocks)| blocks[block.0 as usize])
        .collect();
    loops.sort_by_key(|(_, blocks)| {
        std::cmp::Reverse(blocks.iter().filter(|&&in_it| in_it).count())
    });
    if loops.is_empty() {
        return Vec::new();
    }
    let live_in = live_in(function);
    let writes = write_counts(function);
    loops
        .into_iter()
        .filter_map(|(number, blocks)| {
            Extraction {
                function,
                block,
                number,
                blocks: &blocks,
                starts: &starts,
                live_in: &live_in,
                writes: &writes,
            }
            .run()
        })
        .collect()
}

/// The block each loop of `function` starts at, in order, and the loop's
/// blocks: those from which a jump back to the start is reached without
/// passing through it.
///
/// A jump to an earlier block goes round a loop only if every way to it is
/// through that block. The code after an `if` or a `break` is often laid out
/// before a block that leads to it.
fn loops_of(function: &Function) -> Vec<(usize, Vec<bool>)> {
    let count = function.blocks.len();
    let mut predecessors = vec![Vec::new(); count];
    for (from, block) in function.blocks.iter().enumerate() {
        for target in block.term.successors() {
            predecessors[target].push(from);
        }
    }
    let reached = reached_without(function, None);
    let mut loops = Vec::new();
    for start in 0..count {
        if !predecessors[start].iter().any(|&from| from >= start) {
            continue;
        }
        let around = reached_without(function, Some(start));
        let mut work: Vec<usize> = predecessors[start]
            .iter()
            .copied()
            .filter(|&from| from >= start && reached[from] && !around[from])
            .collect();
        if work.is_empty() {
            continue;
        }
        let mut blocks = vec![false; count];
        blocks[start] = true;
        while let Some(block) = work.pop() {
            if reached[block] && !std::mem::replace(&mut blocks[block], true) {
                work.extend(&predecessors[block]);
            }
        }
        loops.push((start, blocks));
    }
    loops
}

/// Which blocks the entry block leads to by ways that don't go through
/// `avoided`.
fn reached_without(function: &Function, avoided: Option<usize>) -> Vec<bool> {
    let mut reached = vec![false; function.blocks.len()];
    let mut work = vec![0];
    while let Some(block) = work.pop() {
        if Some(block) != avoided && !std::mem::replace(&mut reached[block], true) {
            work.extend(function.blocks[block].term.successors());
        }
    }
    reached
}

/// A `for` over a range that is under way where the loop is entered.
struct RunningRange {
    iter: Reg,
    iterable: Reg,
    inclusive: bool,
    span: Span,
}

/// One loop being made a function.
struct Extraction<'a> {
    function: &'a Function,
    /// Where the new function starts.
    block: BlockId,
    /// Which loop of the function it is, for its name.
    number: usize,
    /// Which blocks are the loop.
    blocks: &'a [bool],
    /// The blocks at which any loop of the function starts.
    starts: &'a [usize],
    live_in: &'a [RegSet],
    writes: &'a [u32],
}

impl Extraction<'_> {
    fn run(&self) -> Option<ExtractedLoop> {
        let function = self.function;
        let registers = function.registers as usize;
        let mut read = RegSet::new(registers);
        let mut written = RegSet::new(registers);
        let mut items = RegSet::new(registers);
        let mut exits: Vec<BlockId> = Vec::new();
        for block in self.loop_blocks() {
            for inst in &block.insts {
                inst.kind
                    .operands()
                    .into_iter()
                    .for_each(|r| read.insert(r));
                inst.kind
                    .defined()
                    .into_iter()
                    .for_each(|r| written.insert(r));
            }
            block
                .term
                .operands()
                .into_iter()
                .for_each(|r| read.insert(r));
            block
                .term
                .defined()
                .into_iter()
                .for_each(|r| items.insert(r));
            for target in block.term.successors() {
                let target = BlockId(target as u32);
                if !self.blocks[target.0 as usize] && !exits.contains(&target) {
                    exits.push(target);
                }
            }
        }
        let read_later = |reg: Reg| {
            reg.0 < function.captures
                || exits
                    .iter()
                    .any(|exit| self.live_in[exit.0 as usize].contains(reg))
        };
        let live = &self.live_in[self.block.0 as usize];

        let mut inputs = Vec::new();
        let mut constants = Vec::new();
        let mut ranges = Vec::new();
        for reg in (0..function.registers).map(Reg) {
            // Only what an instruction writes is stored back into a capture.
            if items.contains(reg) && read_later(reg) {
                return None;
            }
            let used = read.contains(reg) || written.contains(reg) || items.contains(reg);
            let needed = used && live.contains(reg) || written.contains(reg) && read_later(reg);
            if !needed {
                continue;
            }
            if let Some(constant) = self.entry_constant(reg) {
                constants.push(constant.clone());
            } else if let Some(range) = self.running_range(reg)
                && !read_later(reg)
                && !live.contains(range.iterable)
            {
                inputs.push(LoopInput::RangeNext(reg));
                inputs.push(if range.inclusive {
                    LoopInput::RangeLast(reg)
                } else {
                    LoopInput::RangeEnd(reg)
                });
                ranges.push(range);
            } else {
                inputs.push(LoopInput::Register(reg));
            }
        }
        Some(self.build(inputs, constants, ranges, exits))
    }

    fn loop_blocks(&self) -> impl Iterator<Item = &Block> {
        self.function
            .blocks
            .iter()
            .zip(self.blocks)
            .filter_map(|(block, in_loop)| in_loop.then_some(block))
    }

    /// The instruction that loads a number into `reg`, if that is all `reg`
    /// ever holds: one in the entry block, which has always run.
    fn entry_constant(&self, reg: Reg) -> Option<&Inst> {
        if self.writes[reg.0 as usize] != 1 || self.blocks[0] {
            return None;
        }
        self.function.blocks[0].insts.iter().find(|inst| {
            matches!(&inst.kind, InstKind::Const { dst, value } if *dst == reg && is_number(value))
        })
    }

    /// The range `reg` iterates over, if it is the iterator of a `for` over
    /// one with both ends, written in the `for` itself: a range kept in a
    /// variable is there to be gone over again.
    fn running_range(&self, reg: Reg) -> Option<RunningRange> {
        if self.writes[reg.0 as usize] != 1 {
            return None;
        }
        let blocks = &self.function.blocks;
        let (insts, at) = blocks.iter().find_map(|block| {
            let writes_it = |inst: &Inst| inst.kind.defined().contains(&reg);
            Some((&block.insts, block.insts.iter().position(writes_it)?))
        })?;
        let InstKind::IterStart { iterable, .. } = insts[at].kind else {
            return None;
        };
        if self.writes[iterable.0 as usize] != 1 {
            return None;
        }
        insts[..at].iter().find_map(|inst| match inst.kind {
            InstKind::Range {
                dst,
                start: Some(_),
                end: Some(_),
                inclusive,
            } if dst == iterable => Some(RunningRange {
                iter: reg,
                iterable,
                inclusive,
                span: insts[at].span,
            }),
            _ => None,
        })
    }

    fn build(
        &self,
        inputs: Vec<LoopInput>,
        constants: Vec<Inst>,
        ranges: Vec<RunningRange>,
        exits: Vec<BlockId>,
    ) -> ExtractedLoop {
        let function = self.function;
        let captures = inputs.len() as u32;
        // The captures come first; every other register moves up past them.
        let capture_of = |input: LoopInput| {
            let at = inputs.iter().position(|&given| given == input);
            at.map(|at| Reg(at as u32))
        };
        let renumber =
            |reg: Reg| capture_of(LoopInput::Register(reg)).unwrap_or(Reg(captures + reg.0));
        // Registers of the new function's own, after those.
        let own = |number: u32| Reg(captures + function.registers + number);
        let (rounds, one, exit_count, exit) = (own(0), own(1), own(2), own(3));
        let load = |dst: Reg, value: usize| Inst {
            kind: InstKind::Const {
                dst,
                value: Constant::Int(value as i64),
            },
            span: function.span,
        };
        let compute = |dst: Reg, op: BinOpKind, lhs: Reg, rhs: Reg| Inst {
            kind: InstKind::Binary { op, dst, lhs, rhs },
            span: function.span,
        };

        let mut entry = constants;
        for inst in &mut entry {
            inst.kind.renumber(&renumber);
        }
        for range in ranges {
            let end = if range.inclusive {
                LoopInput::RangeLast(range.iter)
            } else {
                LoopInput::RangeEnd(range.iter)
            };
            let kinds = [
                InstKind::Range {
                    dst: renumber(range.iterable),
                    start: capture_of(LoopInput::RangeNext(range.iter)),
                    end: capture_of(end),
                    inclusive: range.inclusive,
                },
                InstKind::IterStart {
                    dst: renumber(range.iter),
                    iterable: renumber(range.iterable),
                },
            ];
            let span = range.span;
            entry.extend(kinds.map(|kind| Inst { kind, span }));
        }
        entry.extend([load(rounds, 0), load(one, 1), load(exit_count, exits.len())]);

        // The entry block, then the loop's blocks in the order they had, so
        // a jump back is still one, then a block for each exit.
        let mut places = vec![None; function.blocks.len()];
        let in_loop = (0..function.blocks.len()).filter(|&block| self.blocks[block]);
        let exit_blocks = exits.iter().map(|exit| exit.0 as usize);
        for (place, block) in in_loop.chain(exit_blocks).enumerate() {
            places[block] = Some(BlockId(place as u32 + 1));
        }
        let place = |block: BlockId| {
            places[block.0 as usize].expect("a loop's blocks lead to its own and its exits")
        };
        let mut blocks = vec![Block {
            insts: entry,
            term: Terminator::Goto(place(self.block)),
            term_span: function.span,
        }];
        for index in (0..function.blocks.len()).filter(|&block| self.blocks[block]) {
            let mut block = function.blocks[index].clone();
            for inst in &mut block.insts {
                inst.kind.renumber(&renumber);
            }
            if self.starts.contains(&index) {
                block
                    .insts
                    .insert(0, compute(rounds, BinOpKind::Add, rounds, one));
            }
            block.term.renumber(&renumber);
            match &mut block.term {
                Terminator::Goto(target) => *target = place(*target),
                Terminator::Branch {
                    then: one,
                    otherwise: other,
                    ..
                }
                | Terminator::BranchCmp {
                    then: one,
                    otherwise: other,
                    ..
                }
                | Terminator::Next {
                    body: one,
                    done: other,
                    ..
                } => {
                    *one = place(*one);
                    *other = place(*other);
                }
                Terminator::Return(_)
                | Terminator::TryReturn(_)
                | Terminator::NoMatch
                | Terminator::Unreachable => {}
            }
            blocks.push(block);
        }
        for number in 0..exits.len() {
            blocks.push(Block {
                insts: vec![
                    load(exit, number),
                    compute(rounds, BinOpKind::Mul, rounds, exit_count),
                    compute(exit, BinOpKind::Add, rounds, exit),
                ],
                term: Terminator::Return(exit),
                term_span: function.span,
            });
        }

        let extracted = Function {
            name: format!("{}::loop#{}", function.name, self.number),
            module: function.module,
            captures,
            params: 0,
            registers: exit.0 + 1,
            impl_type_param_count: 0,
            type_params: Vec::new(),
            type_param_required: Vec::new(),
            param_type_params: Vec::new(),
            param_names: Vec::new(),
            param_types: Vec::new(),
            capture_types: inputs.iter().map(|&input| self.declared(input)).collect(),
            assigns_captures: true,
            ret_type: Some(RtType::Prim(PrimTy::Int(IntKind::I64))),
            decorators: Vec::new(),
            blocks,
            closures: function.closures.clone(),
            span: function.span,
        };
        ExtractedLoop {
            function: Arc::new(extracted),
            inputs,
            exits,
        }
    }

    /// The type a parameter or captured variable was declared with.
    fn declared(&self, input: LoopInput) -> Option<RtType> {
        let LoopInput::Register(reg) = input else {
            return None;
        };
        let types = self.function.capture_types.iter();
        let mut types = types.chain(&self.function.param_types);
        types.nth(reg.0 as usize).cloned().flatten()
    }
}
