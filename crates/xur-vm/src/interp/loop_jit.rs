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
//! The call that got a function compiled finishes interpreted: only a call
//! made afterwards runs the compiled code. A function called once is no
//! faster for it.
//!
//! A closure's loops make nothing hot: its code is compiled for the values
//! it is called with (see [`closure_jit`](super::closure_jit)), which the
//! loop has no hold of.

use std::sync::atomic::Ordering;
use std::sync::{Arc, PoisonError};

use xur_bytecode::Function;
use xur_resolve::DefId;

use super::Interp;
use crate::Shared;

/// How many rounds of a function's loops count as one call of it towards
/// being compiled.
pub(crate) const LOOP_ROUNDS_PER_CALL: u64 = 64;

/// How many rounds of any loops an interpreter goes before it counts them
/// towards the function looping then.
pub(super) const ROUNDS_PER_COUNT: u64 = 1024;

/// The rounds counted towards a function that needs no more counting: it is
/// decided, or it is no function (a closure's body, a constant's code).
const SETTLED: u64 = u64::MAX;

impl Interp<'_> {
    /// Called when this interpreter has gone round loops
    /// [`ROUNDS_PER_COUNT`] more times, the last of them in `function`:
    /// counts them towards it, and has it compiled if that makes it hot.
    #[cold]
    #[inline(never)]
    pub(super) fn loop_rounds_counted(&mut self, function: &Function) {
        if !self.shared.jit_switches.is_adaptive() {
            // Nothing gets hot: more rounds than this interpreter could go.
            self.loop_rounds_left = u64::MAX;
            return;
        }
        self.loop_rounds_left = ROUNDS_PER_COUNT;
        let hot_at = u64::from(self.shared.jit_switches.call_threshold())
            .saturating_mul(LOOP_ROUNDS_PER_CALL);
        let rounds = self
            .loop_rounds
            .entry(std::ptr::from_ref(function) as usize)
            .or_insert(0);
        if *rounds == SETTLED {
            return;
        }
        *rounds = rounds.saturating_add(ROUNDS_PER_COUNT);
        if *rounds < hot_at {
            return;
        }
        *rounds = SETTLED;
        if let Some(def) = self.shared.def_of_code(function)
            && self.shared.jit_decided(def).is_none()
            && self.shared.jit_level(def).is_none()
        {
            if self.shared.jit_compiled_when_hot(def).is_some() {
                // The next call finds the decision instead of counting on.
                self.jit_counts.remove(&def);
            } else {
                self.ask_on_next_call(def);
            }
        }
    }

    /// Makes the next call of `def` ask for its compiled code, which the VM's
    /// compile thread is making. If it isn't there yet, that call asks again
    /// a few calls on, as for any hot function; counting from the function's
    /// few calls so far would take much longer.
    fn ask_on_next_call(&mut self, def: DefId) {
        let count = self.shared.jit_call_counter(def);
        count.store(
            self.shared.jit_switches.call_threshold().saturating_sub(1),
            Ordering::Relaxed,
        );
        self.jit_counts.insert(def, count);
    }
}

impl Shared {
    /// The function whose lowered code is `function`, if it is one's.
    fn def_of_code(&self, function: &Function) -> Option<DefId> {
        self.code
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .find(|(_, code)| std::ptr::eq(Arc::as_ptr(code), function))
            .map(|(def, _)| *def)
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
