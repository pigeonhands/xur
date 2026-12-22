//! What a direct call returns, from the callee's signature or its own analysis.

use std::sync::Arc;

use super::*;

/// The native type a `CallStatic` to `def` yields. A fetchable callee is typed
/// by its **declared** return type (so an `f64`-returning callee gives an `f64`
/// result). A callee declared without `-> T` returns whatever its body does:
/// its own analysis says what that is (and is what its compiled code returns,
/// so an in-group direct call agrees with it); a callee that can't compile is
/// typed `()` only if every return is a `()` literal. A `#[jit(never)]` callee
/// is typed by its signature too. A callee with no body (a missing one) goes
/// through the trampoline, whose
/// result is taken as `i64` unless the caller's own inference says otherwise —
/// so default to `i64` here (the common case) and let a mismatch surface at
/// runtime.
pub(super) fn call_result_ty(def: u32, source: &dyn FnSource) -> Result<NativeTy, Reject> {
    let Some(callee) = source.signature(def) else {
        return Ok(NativeTy::I64);
    };
    let untyped = || Reject::UntypedCallResult {
        callee: source.name(def),
    };
    match &callee.ret_type {
        // A generic callee's `-> T` (lowered as no type) returns a whole
        // `Value`, which the caller holds as heap.
        None | Some(RtType::Any) if !callee.type_params.is_empty() => Ok(NativeTy::Heap),
        None => {
            let returns_unit = || {
                returns_unit(&crate::devirtualize::prepare(
                    Arc::clone(&callee),
                    source,
                    &[],
                ))
            };
            match inferred_return(def, &callee, source) {
                InferredReturn::Native { ret, .. } => Ok(ret),
                _ if returns_unit() => Ok(NativeTy::Unit),
                // A callee that can't compile is never in the caller's group,
                // so the call goes through the VM, which hands back a whole
                // `Value`: hold it as heap. A use as a native value conflicts
                // and rejects there.
                InferredReturn::Uncompilable => Ok(NativeTy::Heap),
                // A recursive callee may compile into this very group and
                // return natively, so its type can't be guessed.
                InferredReturn::InProgress => Err(untyped()),
            }
        }
        Some(ret) => native_ty(ret).ok_or_else(untyped),
    }
}

/// Whether a direct call to `def` returns an untyped integer: it is written
/// without `-> T` and returns one (see `untyped_ints`).
pub(super) fn call_returns_untyped(def: u32, source: &dyn FnSource) -> bool {
    let Some(callee) = source.signature(def) else {
        return false;
    };
    if callee.ret_type.is_some() || !callee.type_params.is_empty() {
        return false;
    }
    matches!(
        inferred_return(def, &callee, source),
        InferredReturn::Native { untyped: true, .. }
    )
}

thread_local! {
    /// The callees whose return type is being inferred on this thread, so a
    /// recursive function without `-> T` stops instead of looping.
    static INFERRING_RETURN: std::cell::RefCell<Vec<u32>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// What analysing an untyped callee says about its result.
pub(super) enum InferredReturn {
    /// It compiles, returning this native type (an untyped integer, if
    /// `untyped`).
    Native { ret: NativeTy, untyped: bool },
    /// It can't compile, so it always runs in the VM.
    Uncompilable,
    /// It is already being inferred: a recursive call.
    InProgress,
}

/// The native type `callee` (the function `def`, as `source` gives it)
/// returns, from its own analysis.
pub(super) fn inferred_return(
    def: u32,
    callee: &Arc<Function>,
    source: &dyn FnSource,
) -> InferredReturn {
    let from = |analysis: &Result<Arc<Analysis>, Reject>| match analysis {
        Ok(analysis) => InferredReturn::Native {
            ret: analysis.ret,
            untyped: analysis.returns_untyped,
        },
        Err(_) => InferredReturn::Uncompilable,
    };
    if let Some(analyzed) = session::kept(def, callee) {
        return from(&analyzed.analysis);
    }
    let entered = INFERRING_RETURN.with(|stack| {
        let mut stack = stack.borrow_mut();
        if stack.contains(&def) {
            return false;
        }
        stack.push(def);
        true
    });
    if !entered {
        session::note_cut();
        return InferredReturn::InProgress;
    }
    let analyzed = session::analyze_function(def, callee, source);
    INFERRING_RETURN.with(|stack| stack.borrow_mut().pop());
    from(&analyzed.analysis)
}

/// Whether every `return` in `function` returns a `()` literal, as a body with
/// no tail value lowers (`r = (); return r`). Used to type a call to a
/// function declared without `-> T`, whose result is otherwise unknown:
/// `fn f() { 5 }` returns 5, but `fn f() { g(); }` returns `()`.
pub(super) fn returns_unit(function: &Function) -> bool {
    let mut returns = 0;
    for block in &function.blocks {
        let Terminator::Return(reg) = block.term else {
            continue;
        };
        returns += 1;
        let defined_as_unit = block.insts.iter().rev().find_map(|inst| match &inst.kind {
            InstKind::Const { dst, value } if *dst == reg => Some(matches!(value, Constant::Unit)),
            InstKind::Copy { dst, .. } if *dst == reg => Some(false),
            _ => None,
        });
        if defined_as_unit != Some(true) {
            return false;
        }
    }
    returns > 0
}

/// The native types of a function's inputs (a closure's captures, then the
/// parameters from their declared types) and its return value (from the first
/// `Return`). Assumes `types` is from [`register_types`] for the same function.
pub(super) fn signature_types_from(
    function: &Function,
    types: &[NativeTy],
    captures: &[NativeTy],
) -> (Vec<NativeTy>, NativeTy) {
    let params = captures
        .iter()
        .copied()
        .chain(
            function
                .param_types
                .iter()
                .map(|t| param_native_ty(t.as_ref()).unwrap_or(NativeTy::I64)),
        )
        .collect();
    (params, return_native_ty(function, types))
}

/// The native type the function returns, taken from its first `Return` (all
/// returns share the function's return type). `i64` if it never returns.
pub(super) fn return_native_ty(function: &Function, types: &[NativeTy]) -> NativeTy {
    for block in &function.blocks {
        if let Terminator::Return(reg) = block.term {
            return types[reg.0 as usize];
        }
    }
    NativeTy::I64
}
