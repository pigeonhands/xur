//! Running hot closures as compiled code.
//!
//! A closure body has no `DefId`, so closures are tracked by their code: the
//! `Arc<Function>` a `Closure` value points at, by address. Calls are counted
//! in [`Shared::closure_jit`], not per [`Interp`]: native code (`list.map`, a
//! GUI callback) calls a closure through a fresh `Interp` each time, so a
//! per-`Interp` count would never get hot. Once a closure's code is hot it is
//! compiled once for everyone, and each `Interp` caches that outcome so its
//! later calls skip the lock. The table also holds the body, so its address
//! can't be reused by another closure.
//!
//! Captured variables have no declared types, so the closure is compiled for
//! the types its captures hold when it gets hot: a captured `i64` is a native
//! `i64` in the compiled code. Every call checks its captures still have those
//! types first, and interprets the call if not.

use std::collections::HashMap;
use std::sync::{Arc, PoisonError};

use xur_bytecode::Function;
use xur_resolve::{FloatKind, PrimTy, RtType};
use xur_runtime::{FloatValue, Value};

use super::Interp;
use crate::{JitFns, Shared};

/// Calls after which a closure's code is compiled, as for functions.
const HOTNESS_THRESHOLD: u32 = 100;

/// A closure's code compiled for one set of capture types.
pub(crate) struct CompiledClosure {
    pub(crate) code: xur_jit::CompiledFn,
    /// The type each capture held when it was compiled; `None` for a heap
    /// value.
    capture_types: Vec<Option<RtType>>,
}

/// The shared state of a closure's code.
pub(crate) struct ClosureJitEntry {
    /// Keeps the body alive, so its address (the key) isn't reused.
    _body: Arc<Function>,
    state: ClosureJitState,
}

enum ClosureJitState {
    /// Interpreted so far; this many calls.
    Counting(u32),
    /// Settled: compiled code to run, or `None` to interpret.
    Settled(Option<Arc<CompiledClosure>>),
}

/// An [`Interp`]'s cached outcome for a closure's code: compiled code to run,
/// or `None` to interpret.
pub(crate) type ClosureDecision = Option<Arc<CompiledClosure>>;

/// The key for a closure's code: its body's address.
fn code_key(body: &Arc<Function>) -> usize {
    Arc::as_ptr(body) as usize
}

/// The type compiled code holds a captured `value` as: its own scalar type, or
/// `None` for a heap value.
fn capture_type(value: &Value) -> Option<RtType> {
    match value {
        Value::Int(int) => Some(RtType::Prim(PrimTy::Int(int.kind()))),
        Value::Float(FloatValue::F64(_)) => Some(RtType::Prim(PrimTy::Float(FloatKind::F64))),
        Value::Float(FloatValue::F32(_)) => Some(RtType::Prim(PrimTy::Float(FloatKind::F32))),
        Value::Bool(_) => Some(RtType::Prim(PrimTy::Bool)),
        Value::Unit => Some(RtType::Unit),
        _ => None,
    }
}

impl CompiledClosure {
    /// Whether `captures` hold the types this code was compiled for.
    fn accepts(&self, captures: &[Value]) -> bool {
        captures.len() == self.capture_types.len()
            && captures
                .iter()
                .zip(&self.capture_types)
                .all(|(value, ty)| capture_type(value) == *ty)
    }
}

impl Interp<'_> {
    /// The compiled code to run a closure with `body` and `captures` through,
    /// or `None` to interpret this call.
    pub(crate) fn closure_jit_decide(
        &mut self,
        body: &Arc<Function>,
        captures: &[Value],
    ) -> Option<Arc<CompiledClosure>> {
        if self.shared.jit_disabled || !self.shared.adaptive_jit {
            return None;
        }
        let key = code_key(body);
        let compiled = match self.closure_jit.get(&key) {
            Some(decision) => decision.clone(),
            None => {
                let settled = self.shared.count_closure_call(body, captures)?;
                self.closure_jit.insert(key, settled.clone());
                settled
            }
        };
        compiled.filter(|compiled| compiled.accepts(captures))
    }
}

impl Shared {
    /// Counts a call to the closure body `body`, compiling it for the types
    /// `captures` hold once it is hot. `Some(outcome)` once settled (compiled,
    /// or `None` if it can't be); `None` while still counting.
    fn count_closure_call(
        &self,
        body: &Arc<Function>,
        captures: &[Value],
    ) -> Option<ClosureDecision> {
        let key = code_key(body);
        {
            let mut table = self
                .closure_jit
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let entry = table.entry(key).or_insert_with(|| ClosureJitEntry {
                _body: Arc::clone(body),
                state: ClosureJitState::Counting(0),
            });
            match &mut entry.state {
                ClosureJitState::Settled(compiled) => return Some(compiled.clone()),
                ClosureJitState::Counting(calls) => {
                    *calls += 1;
                    if *calls < HOTNESS_THRESHOLD {
                        return None;
                    }
                    // Settle now (as interpreted) so no other thread starts
                    // the same compile; replaced by the outcome below.
                    entry.state = ClosureJitState::Settled(None);
                }
            }
        }
        let compiled = self.compile_closure(body, captures);
        if let Some(entry) = self
            .closure_jit
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_mut(&key)
        {
            entry.state = ClosureJitState::Settled(compiled.clone());
        }
        Some(compiled)
    }

    /// Compiles the closure body `body` for the types `captures` hold, with
    /// the functions it calls; `None` if it can't be.
    fn compile_closure(
        &self,
        body: &Arc<Function>,
        captures: &[Value],
    ) -> Option<Arc<CompiledClosure>> {
        let capture_types: Vec<Option<RtType>> = captures.iter().map(capture_type).collect();
        let outcome = {
            let source = JitFns(self);
            let mut jit = self.jit.lock().unwrap_or_else(PoisonError::into_inner);
            jit.as_mut()
                .map(|jit| jit.compile_closure(body, &capture_types, &source))
        };
        match outcome {
            Some(Ok(compiled)) => {
                self.record_compiled(compiled.callees);
                Some(Arc::new(CompiledClosure {
                    code: compiled.closure,
                    capture_types,
                }))
            }
            Some(Err(_)) | None => None,
        }
    }
}

/// The shared table of compiled closures, by [`code_key`].
pub(crate) type ClosureJitTable = HashMap<usize, ClosureJitEntry>;
