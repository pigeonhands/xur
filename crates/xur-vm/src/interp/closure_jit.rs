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
//! The closure is compiled for the types its captures have when it gets hot.
//! A scalar capture has the type its value holds: a captured `i64` is a
//! native `i64` in the compiled code. A heap capture has its variable's
//! declared type (`let game: GameRuntime`, or a parameter's), when the value
//! has it, so the compiled code can type a method call or field read on it.
//! A declared type isn't checked when a variable is assigned, so every call
//! checks its captures still have the types compiled for first, and
//! interprets the call if not.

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
    /// The type each capture is compiled for: a scalar's own type, a heap
    /// value's declared type, or `None` for a heap value of any type.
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
    /// Whether `captures` have the types this code was compiled for.
    fn accepts(&self, interp: &Interp<'_>, captures: &[Value]) -> bool {
        captures.len() == self.capture_types.len()
            && captures.iter().zip(&self.capture_types).all(|(value, ty)| {
                match (capture_type(value), ty) {
                    // A scalar: exactly the type compiled for.
                    (Some(held), _) => Some(held) == *ty,
                    // A heap value: of its declared type, if compiled for one.
                    (None, Some(declared)) => interp.has_type(value, declared),
                    (None, None) => true,
                }
            })
    }
}

/// The types to compile a closure `body` for, given the `captures` it holds
/// now (see [`CompiledClosure::capture_types`]). A heap capture's declared
/// type is used only if its value has it now.
fn compile_types(interp: &Interp<'_>, body: &Function, captures: &[Value]) -> Vec<Option<RtType>> {
    captures
        .iter()
        .enumerate()
        .map(|(i, value)| {
            capture_type(value).or_else(|| {
                body.capture_types
                    .get(i)
                    .cloned()
                    .flatten()
                    .filter(|declared| interp.has_type(value, declared))
            })
        })
        .collect()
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
                let capture_types = || compile_types(self, body, captures);
                let settled = self.shared.count_closure_call(body, capture_types)?;
                self.closure_jit.insert(key, settled.clone());
                settled
            }
        };
        compiled.filter(|compiled| compiled.accepts(self, captures))
    }
}

impl Shared {
    /// Counts a call to the closure body `body`, compiling it for
    /// `capture_types()` once it is hot. `Some(outcome)` once settled
    /// (compiled, or `None` if it can't be); `None` while still counting.
    fn count_closure_call(
        &self,
        body: &Arc<Function>,
        capture_types: impl FnOnce() -> Vec<Option<RtType>>,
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
        let compiled = self.compile_closure(body, capture_types());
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

    /// Compiles the closure body `body` for `capture_types`, with the
    /// functions it calls; `None` if it can't be.
    fn compile_closure(
        &self,
        body: &Arc<Function>,
        capture_types: Vec<Option<RtType>>,
    ) -> Option<Arc<CompiledClosure>> {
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
