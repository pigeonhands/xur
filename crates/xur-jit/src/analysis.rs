//! Deciding whether a function is in the JIT's kernel and what native type
//! every register holds.
//!
//! [`analyze`] runs the structural checks (kernel instructions/terminators and
//! the `Def`/`Call` handle shape), infers each register's [`NativeTy`] by
//! fixpoint, and enforces the type-level rules. Its [`Analysis`] result is
//! reused by the code generator (`codegen`), so nothing there re-derives types.

use std::collections::HashMap;

use cranelift::prelude::*;
use xur_bytecode::{
    BinOpKind, Constant, DefRef, FloatKind, Function, InstKind, IntKind, PrimTy, Reg, RtType,
    Terminator, UnOp,
};

/// The native representation of a register: a 64-bit integer (also booleans,
/// as `0`/`1`) or a 64-bit float. xur has no implicit int/float coercion, so a
/// register's type is fixed and every operation's operands share it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum NativeTy {
    I64,
    F64,
}

impl NativeTy {
    pub(crate) fn clif(self) -> Type {
        match self {
            NativeTy::I64 => types::I64,
            NativeTy::F64 => types::F64,
        }
    }
}

/// The native type of an `RtType` the kernel can hold, or `None` for anything
/// else (narrower ints, `f32`, strings, heap types — all unsupported).
fn native_ty(ty: &RtType) -> Option<NativeTy> {
    match ty {
        RtType::Prim(PrimTy::Int(IntKind::I64)) => Some(NativeTy::I64),
        RtType::Prim(PrimTy::Float(FloatKind::F64)) => Some(NativeTy::F64),
        // Booleans live as 0/1 i64s (comparison results already do).
        RtType::Prim(PrimTy::Bool) => Some(NativeTy::I64),
        _ => None,
    }
}

fn is_comparison(op: BinOpKind) -> bool {
    matches!(
        op,
        BinOpKind::Eq
            | BinOpKind::Ne
            | BinOpKind::Lt
            | BinOpKind::Le
            | BinOpKind::Gt
            | BinOpKind::Ge
    )
}

/// Whether `op` is valid on `f64` operands in the kernel. Float `%` needs a
/// libcall (no native Cranelift `frem`) and bitwise/shift ops aren't defined on
/// floats, so those fall back to the interpreter.
fn float_binop_ok(op: BinOpKind) -> bool {
    matches!(
        op,
        BinOpKind::Add | BinOpKind::Sub | BinOpKind::Mul | BinOpKind::Div
    ) || is_comparison(op)
}

/// The result of analysing a function for compilation, produced once by
/// [`analyze`] and reused by the builders: the native type of every register,
/// the parameter and return native types (for the inner signature), and the
/// call-handle map (handle register -> callee `DefId` index).
pub(crate) struct Analysis {
    pub(crate) types: Vec<NativeTy>,
    pub(crate) params: Vec<NativeTy>,
    pub(crate) ret: NativeTy,
    pub(crate) handles: HashMap<u32, u32>,
}

/// Whether the JIT can compile `function` (see [`analyze`]). This is a
/// per-function check; whether a given `Call` becomes a direct native call or a
/// trampoline is decided per call site at build time (by group membership).
pub(crate) fn is_supported(function: &Function) -> bool {
    analyze(function).is_some()
}

/// The native types of a function's parameters (from their declared types) and
/// its return value (from the first `Return`). Assumes `types` is from
/// [`register_types`] for the same function.
fn signature_types_from(function: &Function, types: &[NativeTy]) -> (Vec<NativeTy>, NativeTy) {
    let params = function
        .param_types
        .iter()
        .map(|t| t.as_ref().and_then(native_ty).unwrap_or(NativeTy::I64))
        .collect();
    (params, return_native_ty(function, types))
}

/// Analyses `function` for compilation, or returns `None` if it isn't in the
/// kernel. Checks the structural shape (kernel instructions/terminators, the
/// `Def`/`Call` handle shape), infers every register's native type, and
/// enforces the type-level rules: operands of a binary op share a type, `f64`
/// only appears in the ops it supports, and — in this first float cut — a
/// function that uses `f64` must be call-free.
pub(crate) fn analyze(function: &Function) -> Option<Analysis> {
    if function.captures != 0 || !function.type_params.is_empty() {
        return None;
    }
    if (function.params as usize) != function.param_types.len() {
        return None;
    }
    // Every parameter must have a native type (i64 or f64).
    for ty in &function.param_types {
        native_ty(ty.as_ref()?)?;
    }
    if function.blocks.is_empty() {
        return None;
    }
    for block in &function.blocks {
        if !matches!(
            block.term,
            Terminator::Goto(_) | Terminator::Branch { .. } | Terminator::Return(_)
        ) {
            return None;
        }
        if !block.insts.iter().all(|inst| inst_supported(&inst.kind)) {
            return None;
        }
    }
    let handles = call_handles(function)?;
    let types = register_types(function)?;

    // Type-level checks over every operation.
    let mut has_call = false;
    let mut has_float = types.contains(&NativeTy::F64);
    for block in &function.blocks {
        for inst in &block.insts {
            match &inst.kind {
                InstKind::Call { .. } => has_call = true,
                InstKind::Binary { op, lhs, rhs, .. } => {
                    // Binary operands must share a native type (no mixing).
                    let (lt, rt) = (types[lhs.0 as usize], types[rhs.0 as usize]);
                    if lt != rt {
                        return None;
                    }
                    if lt == NativeTy::F64 {
                        has_float = true;
                        if !float_binop_ok(*op) {
                            return None;
                        }
                    }
                }
                InstKind::Unary { op, src, .. } => {
                    // `~`/`!` are int-only; `-` works on either.
                    if matches!(op, UnOp::BitNot | UnOp::Not)
                        && types[src.0 as usize] != NativeTy::I64
                    {
                        return None;
                    }
                }
                InstKind::CheckType { value, ty, .. } => {
                    // A no-op only if the target matches the register's native
                    // type; otherwise it's a real coercion we don't model.
                    if native_ty(ty) != Some(types[value.0 as usize]) {
                        return None;
                    }
                }
                _ => {}
            }
        }
    }
    // First float cut: a function that touches f64 must not call (keeps the
    // call ABI integer-only). Pure-i64 functions may call freely.
    if has_float && has_call {
        return None;
    }
    let (params, ret) = signature_types_from(function, &types);
    Some(Analysis {
        types,
        params,
        ret,
        handles,
    })
}

/// Infers the native type of every register by fixpoint from the seeds (params
/// and constants) through copies and arithmetic. Returns `None` if a register
/// is used with two conflicting types (invalid code the JIT won't touch). Dead
/// registers that never receive a type default to `i64` (their type is unused).
fn register_types(function: &Function) -> Option<Vec<NativeTy>> {
    let n = function.registers as usize;
    let mut types: Vec<Option<NativeTy>> = vec![None; n];
    // Seed the parameters from their declared types.
    for (i, ty) in function.param_types.iter().enumerate() {
        types[i] = Some(native_ty(ty.as_ref()?)?);
    }
    let set = |types: &mut [Option<NativeTy>], reg: usize, ty: NativeTy, changed: &mut bool| {
        match types[reg] {
            Some(existing) if existing != ty => false, // conflict
            Some(_) => true,
            None => {
                types[reg] = Some(ty);
                *changed = true;
                true
            }
        }
    };
    loop {
        let mut changed = false;
        for block in &function.blocks {
            for inst in &block.insts {
                let (reg, ty) = match &inst.kind {
                    InstKind::Const { dst, value } => {
                        let ty = match value {
                            Constant::Float(_) => NativeTy::F64,
                            Constant::Int(_) | Constant::Bool(_) | Constant::Unit => NativeTy::I64,
                            _ => return None,
                        };
                        (dst.0 as usize, Some(ty))
                    }
                    InstKind::Copy { dst, src } => (dst.0 as usize, types[src.0 as usize]),
                    InstKind::Unary { dst, op, src } => {
                        let ty = match op {
                            UnOp::BitNot | UnOp::Not => Some(NativeTy::I64),
                            UnOp::Neg => types[src.0 as usize],
                        };
                        (dst.0 as usize, ty)
                    }
                    InstKind::Binary { dst, op, lhs, rhs } => {
                        let ty = if is_comparison(*op) {
                            Some(NativeTy::I64) // a boolean 0/1
                        } else {
                            types[lhs.0 as usize].or(types[rhs.0 as usize])
                        };
                        (dst.0 as usize, ty)
                    }
                    // This cut: calls return i64 (a function that uses f64 is
                    // rejected if it calls, so a call result is always i64).
                    InstKind::Call { dst, .. } => (dst.0 as usize, Some(NativeTy::I64)),
                    // `Def` loads a function handle (never read as a value) and
                    // `CheckType` has no destination.
                    InstKind::Def { .. } | InstKind::CheckType { .. } => continue,
                    _ => continue,
                };
                if let Some(ty) = ty
                    && !set(&mut types, reg, ty, &mut changed)
                {
                    return None;
                }
            }
        }
        if !changed {
            break;
        }
    }
    // Dead registers (never typed) are never read as values; default them.
    Some(
        types
            .into_iter()
            .map(|t| t.unwrap_or(NativeTy::I64))
            .collect(),
    )
}

/// The `DefId` indices this (supported) function calls directly, via a
/// `Def { Fn }` loaded into a handle register. Empty if `function` makes no
/// calls; used to grow the compile group. Assumes [`is_supported`] held.
pub(crate) fn direct_callees(function: &Function) -> Vec<u32> {
    match call_handles(function) {
        Some(handles) => {
            let mut callees: Vec<u32> = handles.values().copied().collect();
            callees.sort_unstable();
            callees.dedup();
            callees
        }
        None => Vec::new(),
    }
}

fn inst_supported(kind: &InstKind) -> bool {
    match kind {
        // Int, float, bool, and (dead) unit literals. Str/Bytes are rejected.
        InstKind::Const {
            value: Constant::Int(_) | Constant::Float(_) | Constant::Unit | Constant::Bool(_),
            ..
        }
        | InstKind::Copy { .. } => true,
        // A `check` against a native type (i64/f64) is a no-op when it matches
        // the register's inferred type (verified in `analyze`); a real coercion
        // (e.g. `n as f64`) has a non-native or mismatched target and is
        // rejected, so the function falls back.
        InstKind::CheckType { ty, .. } => native_ty(ty).is_some(),
        InstKind::Unary {
            op: UnOp::Neg | UnOp::BitNot,
            ..
        } => true,
        // All integer binary ops. Div/Rem raise on a zero divisor and Shl/Shr
        // on an out-of-range count, both via a guard (see `emit_div_rem` /
        // `emit_shift`). `And`/`Or` are not emitted as `Binary` (they lower to
        // branches).
        InstKind::Binary { op, .. } => matches!(
            op,
            BinOpKind::Add
                | BinOpKind::Sub
                | BinOpKind::Mul
                | BinOpKind::Div
                | BinOpKind::Rem
                | BinOpKind::BitAnd
                | BinOpKind::BitOr
                | BinOpKind::BitXor
                | BinOpKind::Shl
                | BinOpKind::Shr
                | BinOpKind::Eq
                | BinOpKind::Ne
                | BinOpKind::Lt
                | BinOpKind::Le
                | BinOpKind::Gt
                | BinOpKind::Ge
        ),
        // Loading a plain function handle and calling it directly. The full
        // validity of the handle/callee shape is checked by `call_handles`.
        InstKind::Def {
            def: DefRef::Fn(_), ..
        } => true,
        InstKind::Call { type_args, .. } => type_args.is_empty(),
        _ => false,
    }
}

/// If `function` uses `Def`/`Call` only in a shape the JIT can compile, returns
/// the map from each function-handle register to its callee's `DefId` index;
/// otherwise `None`. Supported shape: every `Def` loads a plain function
/// (`DefRef::Fn`), each such register is written only by that `Def` and read
/// only as a `Call` callee (never as an i64 value or argument), and every
/// `Call` is non-generic with a statically-known callee. Assumes every
/// instruction already passed [`inst_supported`].
fn call_handles(function: &Function) -> Option<HashMap<u32, u32>> {
    // Collect handle registers from `Def { Fn }`; any other `Def` is a non-i64
    // value we can't model, and a register loaded with two different functions
    // is ambiguous.
    let mut handles: HashMap<u32, u32> = HashMap::new();
    for block in &function.blocks {
        for inst in &block.insts {
            if let InstKind::Def { dst, def } = &inst.kind {
                match def {
                    DefRef::Fn(d) => {
                        let idx = d.as_u32();
                        if handles.insert(dst.0, idx).is_some_and(|prev| prev != idx) {
                            return None;
                        }
                    }
                    _ => return None,
                }
            }
        }
    }
    let is_handle = |r: &Reg| handles.contains_key(&r.0);
    // A handle register must never be written by anything but its `Def`, nor
    // read as an i64 value — only as a `Call` callee.
    for block in &function.blocks {
        for inst in &block.insts {
            match &inst.kind {
                InstKind::Def { .. } => {}
                InstKind::Call {
                    dst,
                    callee,
                    args,
                    type_args,
                } => {
                    if !type_args.is_empty() || !is_handle(callee) {
                        return None;
                    }
                    if is_handle(dst) || args.iter().any(is_handle) {
                        return None;
                    }
                }
                InstKind::Const { dst, .. } => {
                    if is_handle(dst) {
                        return None;
                    }
                }
                InstKind::Copy { dst, src } => {
                    if is_handle(dst) || is_handle(src) {
                        return None;
                    }
                }
                InstKind::CheckType { value, .. } => {
                    if is_handle(value) {
                        return None;
                    }
                }
                InstKind::Unary { dst, src, .. } => {
                    if is_handle(dst) || is_handle(src) {
                        return None;
                    }
                }
                InstKind::Binary { dst, lhs, rhs, .. } => {
                    if is_handle(dst) || is_handle(lhs) || is_handle(rhs) {
                        return None;
                    }
                }
                // `inst_supported` already rejected any other variant.
                _ => return None,
            }
        }
        match &block.term {
            Terminator::Goto(_) => {}
            Terminator::Branch { cond, .. } => {
                if is_handle(cond) {
                    return None;
                }
            }
            Terminator::Return(r) => {
                if is_handle(r) {
                    return None;
                }
            }
            // `is_supported` already rejected any other terminator.
            _ => return None,
        }
    }
    Some(handles)
}

/// The native type the function returns, taken from its first `Return` (all
/// returns share the function's return type). `i64` if it never returns.
fn return_native_ty(function: &Function, types: &[NativeTy]) -> NativeTy {
    for block in &function.blocks {
        if let Terminator::Return(reg) = block.term {
            return types[reg.0 as usize];
        }
    }
    NativeTy::I64
}
