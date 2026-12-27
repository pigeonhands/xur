//! Carrying on with a loop in compiled code while it is running.
//!
//! Compiled code is entered where a function starts, so a loop that is
//! already running can't change over to its function's code. It is made a
//! function of its own instead (see [`extract_loops`]): one that starts at
//! the block the loop has got to, with the loop's variables as its captures.
//! That is compiled as a closure's body is (see [`closure_jit`]), for the
//! types the variables hold right then, which is more than the function's
//! own code knows of a variable with no written type.
//!
//! ```text
//! frame of `main`        frame of `main::loop#0`
//!   r1 = i      ──────▶    r0 = i        run compiled code,
//!   r3 = sum    ──────▶    r1 = sum      which returns an exit
//!   r1, r3      ◀──────    r0, r1
//!   carry on at exits[returned]
//! ```
//!
//! The outermost loop around the block is tried first, so that one entry
//! covers a whole nest; if it can't be compiled, the next one in is.
//!
//! [`closure_jit`]: super::closure_jit

use std::collections::HashMap;
use std::sync::{Arc, PoisonError};

use xur_bytecode::{BlockId, ExtractedLoop, Function, LoopInput, extract_loops};
use xur_runtime::{RunResult, Value};

use super::closure_jit::KnownDecision;
use super::{Frame, Interp};
use crate::Shared;

/// The loops around a block as functions, outermost first.
pub(crate) type LoopsAround = Arc<[ExtractedLoop]>;

/// The loops made functions so far, by the address of the code they are in
/// and the block they start at.
pub(crate) type RunningLoops = HashMap<(usize, BlockId), LoopsAround>;

/// Whether there is compiled code for a loop with the values it has now.
enum LoopCode {
    Ready(xur_jit::CompiledFn),
    /// It can't be compiled for them.
    Refused,
    /// The VM's compile thread is making it.
    Pending,
}

impl Interp<'_> {
    /// Runs the loop that is about to go on at `block` of `frame` as compiled
    /// code, compiling it first if need be, until it is left. Gives the block
    /// to carry on at and how many rounds it went, or `None` if the loop has
    /// to go on interpreted.
    ///
    /// The code of `frame` must live as long as the VM: its address is what
    /// its loops are found by.
    pub(super) fn run_loop_compiled(
        &mut self,
        frame: &mut Frame<'_>,
        block: BlockId,
    ) -> RunResult<Option<(BlockId, u64)>> {
        // Compiled code holds no type arguments.
        if !frame.function.type_params.is_empty() || !frame.type_args.is_empty() {
            return Ok(None);
        }
        for extracted in self.loops_around(frame.function, block).iter() {
            let Some(values) = input_values(frame, &extracted.inputs) else {
                continue;
            };
            match self.loop_code(&extracted.function, &values) {
                LoopCode::Ready(code) => {
                    return self.run_loop(frame, extracted, &code, values).map(Some);
                }
                LoopCode::Refused => {}
                LoopCode::Pending => return Ok(None),
            }
        }
        Ok(None)
    }

    /// The loops of `function` around `block`, through this interpreter's
    /// own copy of the VM's table.
    fn loops_around(&mut self, function: &Function, block: BlockId) -> LoopsAround {
        let key = (std::ptr::from_ref(function) as usize, block);
        let shared = self.shared;
        let loops = self
            .running_loops
            .entry(key)
            .or_insert_with(|| shared.loops_around(function, key));
        Arc::clone(loops)
    }

    fn loop_code(&mut self, body: &Arc<Function>, values: &[Value]) -> LoopCode {
        if let KnownDecision::Unknown = self.closure_jit_known(body, values, &[]) {
            // Compiles it, or has it compiled.
            self.closure_jit_decide(body, values, &[]);
        }
        match self.closure_jit_known(body, values, &[]) {
            KnownDecision::Decided(Some(code)) => LoopCode::Ready(code),
            KnownDecision::Decided(None) => LoopCode::Refused,
            KnownDecision::Unknown => LoopCode::Pending,
        }
    }

    /// Runs `code`, the compiled code of `extracted`, on `values`, and gives
    /// `frame` the values its variables have when the loop is left, by an
    /// error too: a closure keeps what it assigned before one.
    fn run_loop(
        &mut self,
        frame: &mut Frame<'_>,
        extracted: &ExtractedLoop,
        code: &xur_jit::CompiledFn,
        values: Vec<Value>,
    ) -> RunResult<(BlockId, u64)> {
        let mut regs = self.stack.push(values.len());
        for (reg, value) in regs.as_mut_slice().iter_mut().zip(values) {
            *reg = value;
        }
        // The code counts itself in as a call, but this is the call `frame`
        // is of, which is counted already.
        self.depth -= 1;
        let (left_by, mut regs) =
            self.run_compiled_in_window(code, &extracted.function, regs, Vec::new());
        self.depth += 1;
        for (input, value) in extracted.inputs.iter().zip(regs.as_mut_slice()) {
            match input {
                LoopInput::Register(reg) => frame.set(*reg, std::mem::replace(value, Value::Unit)),
                // Nothing reads the iterator any more.
                LoopInput::RangeNext(_) | LoopInput::RangeEnd(_) | LoopInput::RangeLast(_) => {}
            }
        }
        self.stack.pop(regs);
        let Value::Int(returned) = left_by? else {
            unreachable!("a loop returns a number for its exit");
        };
        Ok(extracted.left_by(returned.to_i128() as i64))
    }
}

/// What `inputs` stand for in `frame`, or `None` if an iterator over a range
/// is not one of integers it can say the place of.
fn input_values(frame: &Frame<'_>, inputs: &[LoopInput]) -> Option<Vec<Value>> {
    let range = |reg| match frame.get(reg) {
        Value::Iterator(iter) => iter.remaining_ints(),
        _ => None,
    };
    inputs
        .iter()
        .map(|&input| {
            Some(match input {
                LoopInput::Register(reg) => frame.get(reg).clone(),
                LoopInput::RangeNext(iter) => Value::int(range(iter)?.0),
                LoopInput::RangeEnd(iter) => Value::int(range(iter)?.1),
                LoopInput::RangeLast(iter) => Value::int(range(iter)?.1.checked_sub(1)?),
            })
        })
        .collect()
}

impl Shared {
    /// The loops of `function` around the block of `key`, from the VM's table.
    fn loops_around(&self, function: &Function, key: (usize, BlockId)) -> LoopsAround {
        let mut table = self
            .running_loops
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let loops = table.entry(key).or_insert_with(|| {
            let loops: LoopsAround = extract_loops(function, key.1).into();
            for extracted in loops.iter() {
                self.closure_is_hot(&extracted.function);
            }
            loops
        });
        Arc::clone(loops)
    }
}
