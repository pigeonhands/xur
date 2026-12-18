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
//! The closure is compiled for the types its inputs have when it gets hot:
//!
//! - A scalar capture or untyped parameter (`|x| x % 2 == 0`) has the type its
//!   value holds: a captured `i64` is a native `i64` in the compiled code.
//! - A heap capture has its variable's declared type (`let game: Game`, or a
//!   parameter's) when the value has it, else the type the value has; an
//!   untyped heap parameter has its value's type. So the compiled code can
//!   type a method call or field read on it.
//! - A parameter with a declared type keeps it: the compiled code checks it on
//!   entry, as an interpreted call does.
//!
//! None of these is promised by the program (a declared type isn't checked
//! when a variable is assigned), so every call checks its inputs still have
//! the types compiled for first, and interprets the call if not.

use std::collections::HashMap;
use std::sync::{Arc, PoisonError};

use xur_bytecode::Function;
use xur_resolve::{FloatKind, PrimTy, RtType};
use xur_runtime::{FloatValue, Value};

use super::Interp;
use crate::{JitFns, Shared};

/// Calls after which a closure's code is compiled, as for functions.
const HOTNESS_THRESHOLD: u32 = 100;

/// A closure's code compiled for one set of input types.
pub(crate) struct CompiledClosure {
    pub(crate) code: xur_jit::CompiledFn,
    inputs: InputTypes,
}

/// The types a closure's code is compiled for (see the module docs). For each
/// capture: a scalar's own type, a heap value's type, or `None` for a heap
/// value of any type. For each parameter: the same for an untyped one, or
/// `None` to keep its declared type.
struct InputTypes {
    captures: Vec<Option<RtType>>,
    params: Vec<Option<RtType>>,
    /// The inputs (captures, then parameters) holding untyped integer
    /// literals (`IntValue::Untyped`), whose type comes from their uses.
    /// Their entry in `captures`/`params` is `i64`, as they read.
    untyped_ints: Vec<u32>,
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

/// The scalar type `value` holds, or `None` for a heap value.
fn scalar_type(value: &Value) -> Option<RtType> {
    match value {
        Value::Int(int) => Some(RtType::Prim(PrimTy::Int(int.kind()))),
        Value::Float(FloatValue::F64(_)) => Some(RtType::Prim(PrimTy::Float(FloatKind::F64))),
        Value::Float(FloatValue::F32(_)) => Some(RtType::Prim(PrimTy::Float(FloatKind::F32))),
        Value::Bool(_) => Some(RtType::Prim(PrimTy::Bool)),
        Value::Unit => Some(RtType::Unit),
        _ => None,
    }
}

/// Whether `value` has the input type `ty` compiled for.
fn has_input_type(
    interp: &Interp<'_>,
    value: &Value,
    ty: &Option<RtType>,
    untyped_int: bool,
) -> bool {
    match (scalar_type(value), ty) {
        // A scalar: exactly the type compiled for, an integer untyped exactly
        // when compiled for an untyped one.
        (Some(held), _) => Some(held) == *ty && is_untyped_int(value) == untyped_int,
        // A heap value: of its type, if compiled for one.
        (None, Some(ty)) => interp.has_type(value, ty),
        (None, None) => true,
    }
}

/// Whether `value` is an untyped integer literal.
fn is_untyped_int(value: &Value) -> bool {
    matches!(value, Value::Int(int) if int.is_untyped())
}

/// The type to compile an input holding `value` for: its scalar type, else
/// `declared` if it has that, else its own type; `None` for a heap value with
/// no type to go on (a function).
fn input_type(interp: &Interp<'_>, value: &Value, declared: Option<&RtType>) -> Option<RtType> {
    scalar_type(value)
        .or_else(|| declared.filter(|ty| interp.has_type(value, ty)).cloned())
        .or_else(|| Some(interp.type_of(value)).filter(|ty| *ty != RtType::Any))
}

impl InputTypes {
    /// The types to compile `body` for, from the `captures` and `args` of the
    /// call that made it hot.
    fn observe(interp: &Interp<'_>, body: &Function, captures: &[Value], args: &[Value]) -> Self {
        let capture_types = captures
            .iter()
            .enumerate()
            .map(|(i, value)| {
                let declared = body.capture_types.get(i).and_then(Option::as_ref);
                input_type(interp, value, declared)
            })
            .collect();
        let declared_param =
            |i: usize| matches!(body.param_types.get(i), Some(Some(ty)) if *ty != RtType::Any);
        let param_types = args
            .iter()
            .enumerate()
            .map(|(i, value)| (!declared_param(i)).then(|| input_type(interp, value, None))?)
            .collect();
        // A declared parameter's `check` types its value on entry, so only an
        // undeclared input can stay untyped.
        let untyped_ints = captures
            .iter()
            .chain(args)
            .enumerate()
            .filter(|&(input, value)| {
                is_untyped_int(value)
                    && (input < captures.len() || !declared_param(input - captures.len()))
            })
            .map(|(input, _)| input as u32)
            .collect();
        Self {
            captures: capture_types,
            params: param_types,
            untyped_ints,
        }
    }

    /// Whether `captures` and `args` have these types.
    fn accept(&self, interp: &Interp<'_>, captures: &[Value], args: &[Value]) -> bool {
        let untyped = |input: usize| self.untyped_ints.contains(&(input as u32));
        captures.len() == self.captures.len()
            && args.len() == self.params.len()
            && captures
                .iter()
                .zip(&self.captures)
                .enumerate()
                .all(|(i, (value, ty))| has_input_type(interp, value, ty, untyped(i)))
            && args
                .iter()
                .zip(&self.params)
                .enumerate()
                .all(|(i, (value, ty))| {
                    ty.is_none() || has_input_type(interp, value, ty, untyped(captures.len() + i))
                })
    }
}

impl Interp<'_> {
    /// The compiled code to run a closure with `body`, `captures` and `args`
    /// through, or `None` to interpret this call.
    pub(crate) fn closure_jit_decide(
        &mut self,
        body: &Arc<Function>,
        captures: &[Value],
        args: &[Value],
    ) -> Option<Arc<CompiledClosure>> {
        if self.shared.jit_disabled || !self.shared.adaptive_jit {
            return None;
        }
        let key = code_key(body);
        let compiled = match self.closure_jit.get(&key) {
            Some(decision) => decision.clone(),
            None => {
                let input_types = || InputTypes::observe(self, body, captures, args);
                let settled = self.shared.count_closure_call(body, input_types)?;
                self.closure_jit.insert(key, settled.clone());
                settled
            }
        };
        compiled.filter(|compiled| compiled.inputs.accept(self, captures, args))
    }
}

impl Shared {
    /// Counts a call to the closure body `body`, compiling it for
    /// `input_types()` once it is hot. `Some(outcome)` once settled
    /// (compiled, or `None` if it can't be); `None` while still counting.
    fn count_closure_call(
        &self,
        body: &Arc<Function>,
        input_types: impl FnOnce() -> InputTypes,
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
        let compiled = self.compile_closure(body, input_types());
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

    /// Compiles the closure body `body` for `inputs`, with the functions it
    /// calls; `None` if it can't be.
    fn compile_closure(
        &self,
        body: &Arc<Function>,
        inputs: InputTypes,
    ) -> Option<Arc<CompiledClosure>> {
        let outcome = {
            let source = JitFns(self);
            let mut jit = self.jit.lock().unwrap_or_else(PoisonError::into_inner);
            jit.as_mut().map(|jit| {
                jit.compile_closure(
                    body,
                    &inputs.captures,
                    &inputs.params,
                    &inputs.untyped_ints,
                    &source,
                )
            })
        };
        match outcome {
            Some(Ok(compiled)) => {
                self.record_compiled(compiled.callees);
                Some(Arc::new(CompiledClosure {
                    code: compiled.closure,
                    inputs,
                }))
            }
            Some(Err(_)) | None => None,
        }
    }
}

/// The shared table of compiled closures, by [`code_key`].
pub(crate) type ClosureJitTable = HashMap<usize, ClosureJitEntry>;
