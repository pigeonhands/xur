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
            self.shared.jit_compiled(def);
            // The next call finds the decision instead of counting on.
            self.jit_counts.remove(&def);
        }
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
