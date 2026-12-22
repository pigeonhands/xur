//! Compiling a function its loops make hot.
//!
//! A function is compiled once it has been called often enough (see
//! [`JitMode`](crate::JitMode)), which never happens to one that is called a
//! few times and spends its time in a loop. So the interpreter also counts
//! how often a call goes round its loops, and has the function compiled once
//! one call has gone round [`LOOP_ROUNDS_PER_CALL`] times for each call that
//! would have made it hot.
//!
//! The call that got it compiled finishes interpreted: only a call made
//! afterwards runs the compiled code. A function called once is no faster
//! for it.
//!
//! A closure's loops are not counted: its code is compiled for the values it
//! is called with (see [`closure_jit`](super::closure_jit)), which the loop
//! has no hold of.

use std::sync::{Arc, PoisonError};

use xur_bytecode::Function;
use xur_resolve::DefId;

use super::Interp;
use crate::Shared;

/// How many rounds of a function's loops, in one call, count as one call of
/// it towards being compiled.
pub(crate) const LOOP_ROUNDS_PER_CALL: u64 = 64;

/// The rounds of its loops after which a call first asks whether its
/// function is hot. Short loops never ask.
pub(super) const FIRST_LOOP_CHECK: u64 = 1024;

/// The answer for a call that need not ask again.
const NEVER_AGAIN: u64 = u64::MAX;

impl Interp<'_> {
    /// Called by a call of `function` that has gone round its loops `rounds`
    /// times: has the function compiled if that makes it hot. Returns the
    /// number of rounds at which to call this again.
    #[cold]
    #[inline(never)]
    pub(super) fn loop_went_round(&mut self, function: &Function, rounds: u64) -> u64 {
        if !self.shared.jit_switches.is_adaptive() {
            return NEVER_AGAIN;
        }
        let hot_at = u64::from(self.shared.jit_switches.call_threshold())
            .saturating_mul(LOOP_ROUNDS_PER_CALL);
        if rounds < hot_at {
            return hot_at;
        }
        // Only a function has a decision to make here: a closure's body and
        // a constant's code are no function's.
        if let Some(def) = self.shared.def_of_code(function)
            && self.shared.jit_decided(def).is_none()
            && self.shared.jit_level(def).is_none()
        {
            self.shared.jit_compiled(def);
            // The next call finds the decision instead of counting on.
            self.jit_counts.remove(&def);
        }
        NEVER_AGAIN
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
