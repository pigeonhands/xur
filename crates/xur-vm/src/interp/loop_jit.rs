//! Compiling a function its loops make hot.
//!
//! A function is compiled once it has been called often enough (see
//! [`JitMode`](crate::JitMode)), which never happens to one that is called a
//! few times and spends its time in a loop. So an interpreter also counts
//! how often it goes round loops, and has a function compiled once its loops
//! have gone round [`LOOP_ROUNDS_PER_CALL`] times for each call that would
//! have made it hot.
//!
//! The count is kept cheap, not exact: the interpreter counts every round
//! of every loop on one counter, and each time that reaches
//! [`ROUNDS_PER_COUNT`] it counts them all towards the function that is
//! looping right then. A function that loops for long is the one looping at
//! most of those moments, so it gets most of the rounds; one whose loops
//! are short and rare gets few or none.
//!
//! Once a function is hot, the loop that is running carries on in compiled
//! code (see [`running_loop`](super::running_loop)), and the function itself
//! is compiled by its next call, if there is one.
//!
//! A closure's loops carry on in compiled code too, but don't make the
//! closure hot: its own code is compiled for the values it is called with,
//! by the calls (see [`closure_jit`](super::closure_jit)).

use std::sync::atomic::Ordering;
use std::sync::{Arc, PoisonError};

use xur_bytecode::{BlockId, Function};
use xur_resolve::DefId;
use xur_runtime::{JitLevel, RunResult};

use super::{Frame, Interp};
use crate::Shared;

/// How many rounds of a function's loops count as one call of it towards
/// being compiled.
pub(crate) const LOOP_ROUNDS_PER_CALL: u64 = 64;

/// How many rounds of any loops an interpreter goes before it counts them
/// towards the function looping then.
pub(super) const ROUNDS_PER_COUNT: u64 = 1024;

/// The same, after a loop ran compiled for long. What is interpreted then is
/// often a loop around it, which comes to it again soon.
const ROUNDS_AFTER_COMPILED_LOOP: u64 = 16;

/// How many rounds a loop has to go compiled to be worth starting: fewer are
/// interpreted in about the time that takes.
const ROUNDS_WORTH_STARTING: u64 = 64;

/// How hot the loops of some code are.
#[derive(Clone, Copy)]
pub(super) enum LoopHeat {
    /// This many rounds so far.
    Warming(u64),
    /// Hot: its loops run compiled where they can, tried each time this many
    /// rounds have been interpreted. That is few once a loop has run compiled
    /// for long, and twice as many after each try that wasn't worth it, up to
    /// [`ROUNDS_PER_COUNT`].
    Hot { rounds_between_tries: u64 },
    /// Its loops stay interpreted, however long they run.
    Interpreted,
}

impl Interp<'_> {
    /// Called when this interpreter has gone round loops as many times as it
    /// waits for, the last of them in `frame`, whose loop is about to go on
    /// at `block`: counts the rounds towards its function and, if that is
    /// hot, carries on with the loop in compiled code until it is left. Gives
    /// the block to go on at then, or `None` to go on at `block`.
    #[cold]
    #[inline(never)]
    pub(super) fn loop_rounds_counted(
        &mut self,
        frame: &mut Frame<'_>,
        block: BlockId,
    ) -> RunResult<Option<BlockId>> {
        if !self.shared.jit_switches.is_adaptive() {
            // Nothing gets hot: more rounds than this interpreter could go.
            self.await_loop_rounds(u64::MAX);
            return Ok(None);
        }
        let rounds = self.loop_rounds_awaited;
        self.await_loop_rounds(ROUNDS_PER_COUNT);
        let code = std::ptr::from_ref(frame.function) as usize;
        let heat = self.loop_heat.get(&code).copied();
        let rounds_between_tries = match heat.unwrap_or(LoopHeat::Warming(0)) {
            LoopHeat::Interpreted => return Ok(None),
            LoopHeat::Hot {
                rounds_between_tries,
            } => rounds_between_tries,
            LoopHeat::Warming(before) => {
                let rounds = before.saturating_add(rounds);
                let hot_at = u64::from(self.shared.jit_switches.call_threshold())
                    .saturating_mul(LOOP_ROUNDS_PER_CALL);
                let heat = if rounds < hot_at {
                    LoopHeat::Warming(rounds)
                } else {
                    self.loops_got_hot(frame.function)
                };
                self.loop_heat.insert(code, heat);
                if !matches!(heat, LoopHeat::Hot { .. }) {
                    return Ok(None);
                }
                ROUNDS_PER_COUNT
            }
        };
        let left = self.run_loop_compiled(frame, block)?;
        let rounds_between_tries = match left {
            Some((_, rounds)) if rounds >= ROUNDS_WORTH_STARTING => ROUNDS_AFTER_COMPILED_LOOP,
            Some(_) | None => (rounds_between_tries * 2).min(ROUNDS_PER_COUNT),
        };
        let heat = LoopHeat::Hot {
            rounds_between_tries,
        };
        self.loop_heat.insert(code, heat);
        self.await_loop_rounds(rounds_between_tries);
        Ok(left.map(|(exit, _)| exit))
    }

    fn await_loop_rounds(&mut self, rounds: u64) {
        self.loop_rounds_left = rounds;
        self.loop_rounds_awaited = rounds;
    }

    /// Decides what becomes of `function`, whose loops have just got hot: its
    /// next call has it compiled, unless it says otherwise, and so may the
    /// loop that is running.
    fn loops_got_hot(&mut self, function: &Function) -> LoopHeat {
        match self.shared.owner_of_code(function) {
            None => return LoopHeat::Interpreted,
            Some(CodeOwner::Closure) => {}
            Some(CodeOwner::Function(def)) => match self.shared.jit_level(def) {
                Some(JitLevel::Never) => return LoopHeat::Interpreted,
                // Compiled already, or it can't be.
                Some(JitLevel::Always | JitLevel::Eager) => {}
                None if self.shared.jit_decided(def).is_some() => {}
                None => self.ask_on_next_call(def),
            },
        }
        LoopHeat::Hot {
            rounds_between_tries: ROUNDS_PER_COUNT,
        }
    }

    /// Makes the next call of `def` ask for its compiled code. If the VM's
    /// compile thread is still making it then, a call a few later asks again,
    /// as for any hot function; counting from the function's few calls so
    /// far would take much longer.
    fn ask_on_next_call(&mut self, def: DefId) {
        let count = self.shared.jit_call_counter(def);
        count.store(
            self.shared.jit_switches.call_threshold().saturating_sub(1),
            Ordering::Relaxed,
        );
        self.jit_counts.insert(def, count);
    }
}

/// Whose code some lowered code is.
enum CodeOwner {
    Function(DefId),
    Closure,
}

impl Shared {
    /// What `function` is the code of, if it is in the VM's cache of code,
    /// itself or as a closure of code that is. That is never dropped before
    /// the VM is, so the address of any code found here stays its own.
    fn owner_of_code(&self, function: &Function) -> Option<CodeOwner> {
        fn has_closure(code: &Function, function: &Function) -> bool {
            code.closures.iter().any(|closure| {
                std::ptr::eq(Arc::as_ptr(closure), function) || has_closure(closure, function)
            })
        }
        let code = self.code.read().unwrap_or_else(PoisonError::into_inner);
        if let Some((def, _)) = code
            .iter()
            .find(|(_, code)| std::ptr::eq(Arc::as_ptr(code), function))
        {
            return Some(CodeOwner::Function(*def));
        }
        code.values()
            .any(|code| has_closure(code, function))
            .then_some(CodeOwner::Closure)
    }
}

#[cfg(all(test, feature = "jit-background"))]
mod tests {
    use std::path::Path;
    use std::time::{Duration, Instant};

    use xur_resolve::Program;
    use xur_runtime::{IntValue, Value};
    use xur_span::MemoryFileLoader;

    use super::super::Interp;
    use crate::{JitMode, JitThread, Vm};

    /// A function called once a frame must not wait for a hundred calls to
    /// run its code because one of them came while it was being compiled.
    #[test]
    fn a_call_during_the_compile_does_not_start_the_count_again() {
        let src = "fn work(n: i64) -> i64 {
            let i = 0;
            while i < n { i = i + 1; }
            i
        }";
        let registry = std::sync::Arc::new(xur_std::registry());
        let (program, diags) = Program::load(
            Path::new("main.xur"),
            Box::new(MemoryFileLoader::new([("main.xur", src)])),
            Box::new(std::sync::Arc::clone(&registry)),
            Some(xur_std::PRELUDE),
        )
        .unwrap();
        assert!(diags.is_empty(), "{diags:?}");
        let vm = Vm::new(program, registry, Box::new(std::io::sink()));
        vm.set_jit_mode(JitMode::Adaptive {
            call_threshold: JitMode::DEFAULT_CALL_THRESHOLD,
        });
        vm.set_jit_thread(JitThread::Background);
        let work = {
            let program = vm.shared.program();
            let resolutions = program.resolutions();
            (0..)
                .map(xur_resolve::DefId::from_u32)
                .find(|def| resolutions.def_path(*def) == "work")
                .unwrap()
        };

        let mut interp = Interp::new(&vm.shared);
        let mut call = |rounds| {
            let rounds = Value::Int(IntValue::I64(rounds));
            interp.call_fn(work, &[rounds], Vec::new()).unwrap();
            interp.jit_cache.get(work).is_some()
        };
        // The compile thread waits for the compiler while this holds it.
        vm.shared
            .jit
            .with(|_compiler| {
                assert!(!call(10_000));
                assert!(!call(1));
                Ok::<(), String>(())
            })
            .unwrap()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        while vm.shared.jit_decided(work).is_none() {
            assert!(Instant::now() < deadline, "`work` was never compiled");
            std::thread::sleep(Duration::from_millis(1));
        }
        let calls = (1..=100).find(|_| call(1));
        assert!(calls.is_some_and(|calls| calls <= 8), "{calls:?}");
    }
}
