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
//! Looking at a value changes nothing: a list of integer literals whose width
//! isn't decided yet, or an empty list, is a `[_]` here. Deciding it would let
//! the moment something is compiled change what the program computes.
//!
//! None of these is promised by the program (a declared type isn't checked
//! when a variable is assigned), so every call checks its inputs have the
//! types some version was compiled for first.
//!
//! A closure called with other types than it was compiled for (`|x| x * x`
//! with integers, then with floats) is compiled again for those, up to
//! [`MAX_CLOSURE_VERSIONS`] versions of one closure's code. A set of types
//! the closure can't be compiled for takes one of those places too, so it is
//! tried once. Past the limit, a call no version takes is interpreted.
//!
//! A version is made by the call that needs it, or by the VM's compile thread
//! if it has one (see `jit_worker`). Until that thread has it, calls no
//! other version takes are interpreted.
//!
//! A loop compiled while it runs is made a closure body and compiled here
//! too, without counting (see [`running_loop`](super::running_loop)).

use std::collections::HashMap;
use std::sync::{Arc, PoisonError};

use xur_bytecode::Function;
use xur_resolve::{FloatKind, PrimTy, RtType};
use xur_runtime::{FloatValue, Value};

use super::Interp;
use crate::{JitFns, Shared};

/// The most versions of one closure's code, each for its own set of input
/// types (see the module docs).
pub(crate) const MAX_CLOSURE_VERSIONS: usize = 4;

/// What became of a closure's code for one set of input types.
pub(crate) struct ClosureVersion {
    /// The compiled code, or `None` if it can't be compiled for these types.
    code: Option<xur_jit::CompiledFn>,
    inputs: InputTypes,
}

/// The versions of a closure's code, in the order they were made.
type ClosureVersions = Vec<Arc<ClosureVersion>>;

/// The version among `versions` that takes `captures` and `args`.
fn version_for<'v>(
    versions: &'v [Arc<ClosureVersion>],
    interp: &Interp<'_>,
    captures: &[Value],
    args: &[Value],
) -> Option<&'v ClosureVersion> {
    versions
        .iter()
        .map(|version| &**version)
        .find(|version| version.inputs.accept(interp, captures, args))
}

/// The types a closure's code is compiled for (see the module docs). For each
/// capture: a scalar's own type, a heap value's type, or `None` for a heap
/// value of any type. For each parameter: the same for an untyped one, or
/// `None` to keep its declared type.
pub(crate) struct InputTypes {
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
    /// Hot: the versions made so far, and whether a thread is making one
    /// more (others interpret meanwhile, instead of making the same one).
    Hot {
        versions: ClosureVersions,
        compiling: bool,
    },
}

/// An [`Interp`]'s copy of the versions of a hot closure's code: it asks the
/// shared table again only for a call none of them takes, while there is
/// room for one more.
pub(crate) type ClosureDecision = ClosureVersions;

/// The key for a closure's code: its body's address.
fn code_key(body: &Function) -> usize {
    std::ptr::from_ref(body) as usize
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
        (None, Some(ty)) => interp.has_type_already(value, ty),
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
        .or_else(|| {
            declared
                .filter(|ty| interp.has_type_already(value, ty))
                .cloned()
        })
        .or_else(|| Some(crate::types::type_already(interp, value)).filter(|ty| *ty != RtType::Any))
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

/// What an [`Interp`] can say of a closure call from what it has seen.
pub(crate) enum KnownDecision {
    /// Run this code, or interpret the call.
    Decided(Option<xur_jit::CompiledFn>),
    /// [`Interp::closure_jit_decide`] has to be asked.
    Unknown,
}

/// The version's code, to run.
fn entry_of(version: &ClosureVersion) -> Option<xur_jit::CompiledFn> {
    let code = version.code.as_ref()?;
    Some(xur_jit::CompiledFn::from_entry(code.entry()))
}

impl Interp<'_> {
    /// How to run a closure with `body`, `captures` and `args`, as far as this
    /// interpreter has decided it already. Compiles nothing and takes no lock
    /// shared with other threads.
    pub(crate) fn closure_jit_known(
        &self,
        body: &Function,
        captures: &[Value],
        args: &[Value],
    ) -> KnownDecision {
        if !self.shared.jit_switches.is_adaptive() {
            return KnownDecision::Decided(None);
        }
        let Some(versions) = self.closure_jit.get(&code_key(body)) else {
            return KnownDecision::Unknown;
        };
        match version_for(versions, self, captures, args) {
            Some(version) => KnownDecision::Decided(entry_of(version)),
            None if versions.len() >= MAX_CLOSURE_VERSIONS => KnownDecision::Decided(None),
            None => KnownDecision::Unknown,
        }
    }

    /// The compiled code to run a closure whose code is `body` with
    /// `captures` and `args` through, or `None` to interpret this call. Asks
    /// the shared table, for a call
    /// [`closure_jit_known`](Self::closure_jit_known) says nothing of.
    pub(crate) fn closure_jit_decide(
        &mut self,
        body: &Arc<Function>,
        captures: &[Value],
        args: &[Value],
    ) -> Option<xur_jit::CompiledFn> {
        let versions = self.shared.closure_versions(
            body,
            |versions| version_for(versions, self, captures, args).is_some(),
            || InputTypes::observe(self, body, captures, args),
        )?;
        let compiled = version_for(&versions, self, captures, args).and_then(entry_of);
        self.closure_jit.insert(code_key(body), versions);
        compiled
    }
}

impl Shared {
    /// Has the closure body `body` compiled by its first call instead of
    /// counting its calls.
    pub(crate) fn closure_is_hot(&self, body: &Arc<Function>) {
        let mut table = self
            .closure_jit
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        table
            .entry(code_key(body))
            .or_insert_with(|| ClosureJitEntry {
                _body: Arc::clone(body),
                state: ClosureJitState::Hot {
                    versions: Vec::new(),
                    compiling: false,
                },
            });
    }

    /// Counts a call to the closure body `body` and, once it is hot, gives
    /// the versions of its code, making one for `input_types()` first if
    /// there is room and none of them `takes_call`. `None` while still
    /// counting.
    fn closure_versions(
        self: &Arc<Self>,
        body: &Arc<Function>,
        takes_call: impl Fn(&[Arc<ClosureVersion>]) -> bool,
        input_types: impl FnOnce() -> InputTypes,
    ) -> Option<ClosureVersions> {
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
                ClosureJitState::Counting(calls) => {
                    *calls += 1;
                    if *calls < self.jit_switches.call_threshold() {
                        return None;
                    }
                    entry.state = ClosureJitState::Hot {
                        versions: Vec::new(),
                        compiling: true,
                    };
                }
                ClosureJitState::Hot {
                    versions,
                    compiling,
                } => {
                    if *compiling || versions.len() >= MAX_CLOSURE_VERSIONS || takes_call(versions)
                    {
                        return Some(versions.clone());
                    }
                    *compiling = true;
                }
            }
        }
        let inputs = input_types();
        // With a compile thread, it makes the version and this call is
        // interpreted.
        #[cfg(feature = "jit-background")]
        let inputs = match self.compile_closure_in_background(body, inputs) {
            Ok(()) => return None,
            Err(inputs) => inputs,
        };
        self.add_closure_version(body, inputs)
    }

    /// Compiles the hot closure code `body` for `inputs` and adds the version
    /// to its versions, for every interpreter of the VM. Gives them all.
    pub(crate) fn add_closure_version(
        self: &Arc<Self>,
        body: &Arc<Function>,
        inputs: InputTypes,
    ) -> Option<ClosureVersions> {
        // Compiled with the table unlocked: other threads interpret their
        // calls meanwhile.
        let version = Arc::new(self.compile_closure(body, inputs));
        let mut table = self
            .closure_jit
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let entry = table.get_mut(&code_key(body))?;
        let ClosureJitState::Hot {
            versions,
            compiling,
        } = &mut entry.state
        else {
            return None;
        };
        versions.push(version);
        *compiling = false;
        Some(versions.clone())
    }

    /// Compiles the closure body `body` for `inputs`, with the functions it
    /// calls; the version has no code if it can't be.
    fn compile_closure(
        self: &Arc<Self>,
        body: &Arc<Function>,
        inputs: InputTypes,
    ) -> ClosureVersion {
        let outcome = {
            let source = JitFns(self);
            self.jit
                .with(|jit| {
                    jit.compile_closure(
                        body,
                        &inputs.captures,
                        &inputs.params,
                        &inputs.untyped_ints,
                        &source,
                    )
                })
                .ok()
        };
        let code = match outcome {
            Some(Ok(compiled)) => {
                self.record_compiled(compiled.callees);
                Some(compiled.closure)
            }
            Some(Err(_)) | None => None,
        };
        ClosureVersion { code, inputs }
    }
}

/// The shared table of compiled closures, by [`code_key`].
pub(crate) type ClosureJitTable = HashMap<usize, ClosureJitEntry>;
