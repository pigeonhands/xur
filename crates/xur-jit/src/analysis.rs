//! Deciding whether a function is in the JIT's kernel and what native type
//! every register holds.
//!
//! [`analyze`] runs the structural checks (kernel instructions/terminators),
//! infers each register's [`NativeTy`] by fixpoint, and enforces the type-level
//! rules. Direct calls arrive as `CallStatic` (the callee is a `DefId`), so no
//! handle-register inference is needed. Its [`Analysis`] result is reused by the
//! code generator (`codegen`), so nothing there re-derives types.

use cranelift::prelude::*;
use xur_bytecode::{
    BinOpKind, Constant, FloatKind, Function, InstKind, IntKind, PrimTy, RtType, Terminator, UnOp,
};

use crate::FnSource;
use crate::loops::{RangeLoops, recognize_range_loops};

/// The native representation of a register: an integer of a given width and
/// signedness (booleans live as a signed 64-bit `0`/`1`), or a 32-/64-bit
/// float. xur has no implicit int/float coercion, so a register's type is
/// fixed and the operands of an operation share it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum NativeTy {
    I8,
    I16,
    I32,
    I64,
    U8,
    U16,
    U32,
    U64,
    F32,
    F64,
    /// A boolean. Held as a 0/1 `i64` in registers (so branches and comparisons
    /// need no special handling), but boxed/unboxed as `Value::Bool` at the VM
    /// boundary — distinct from `I64` only there.
    Bool,
}

impl NativeTy {
    /// The Cranelift type a register of this native type lives in.
    pub(crate) fn clif(self) -> Type {
        match self {
            NativeTy::I8 | NativeTy::U8 => types::I8,
            NativeTy::I16 | NativeTy::U16 => types::I16,
            NativeTy::I32 | NativeTy::U32 => types::I32,
            NativeTy::I64 | NativeTy::U64 | NativeTy::Bool => types::I64,
            NativeTy::F32 => types::F32,
            NativeTy::F64 => types::F64,
        }
    }

    pub(crate) fn is_float(self) -> bool {
        matches!(self, NativeTy::F32 | NativeTy::F64)
    }

    /// Whether an integer type is signed (meaningless for floats; returns true).
    pub(crate) fn is_signed(self) -> bool {
        !matches!(
            self,
            NativeTy::U8 | NativeTy::U16 | NativeTy::U32 | NativeTy::U64
        )
    }

    /// The width in bits (8/16/32/64 for ints; 32/64 for floats).
    pub(crate) fn bits(self) -> u8 {
        match self {
            NativeTy::I8 | NativeTy::U8 => 8,
            NativeTy::I16 | NativeTy::U16 => 16,
            NativeTy::I32 | NativeTy::U32 | NativeTy::F32 => 32,
            NativeTy::I64 | NativeTy::U64 | NativeTy::F64 | NativeTy::Bool => 64,
        }
    }

    /// The width in bytes (for `IntValue::wrap`).
    pub(crate) fn byte_width(self) -> u8 {
        self.bits() / 8
    }

    /// A stable tag for the runtime call trampoline's per-arg/result ABI (see
    /// `xur_jit_call`). Must stay in sync with the decode in `interp.rs`.
    pub(crate) fn tag(self) -> u32 {
        match self {
            NativeTy::I8 => 0,
            NativeTy::I16 => 1,
            NativeTy::I32 => 2,
            NativeTy::I64 => 3,
            NativeTy::U8 => 4,
            NativeTy::U16 => 5,
            NativeTy::U32 => 6,
            NativeTy::U64 => 7,
            NativeTy::F32 => 8,
            NativeTy::F64 => 9,
            NativeTy::Bool => 10,
        }
    }
}

/// The native type of an `RtType` the kernel can hold, or `None` for anything
/// else (narrower ints, `f32`, strings, heap types — all unsupported).
fn native_ty(ty: &RtType) -> Option<NativeTy> {
    let int = |k: IntKind| match k {
        IntKind::I8 => NativeTy::I8,
        IntKind::I16 => NativeTy::I16,
        IntKind::I32 => NativeTy::I32,
        // `isize`/`usize` are the host pointer width (64-bit; the JIT only runs
        // on the host). Their exact kind isn't preserved — width-8 results box
        // as I64/U64, which matches the interpreter's own arithmetic (its
        // `int_arith` fast path has no isize/usize arms, so they fall to
        // `wrap(.., 8)` = I64/U64).
        IntKind::I64 | IntKind::Isize => NativeTy::I64,
        IntKind::U8 => NativeTy::U8,
        IntKind::U16 => NativeTy::U16,
        IntKind::U32 => NativeTy::U32,
        IntKind::U64 | IntKind::Usize => NativeTy::U64,
    };
    match ty {
        RtType::Prim(PrimTy::Int(k)) => Some(int(*k)),
        RtType::Prim(PrimTy::Float(FloatKind::F64)) => Some(NativeTy::F64),
        RtType::Prim(PrimTy::Float(FloatKind::F32)) => Some(NativeTy::F32),
        // A boolean is a 0/1 i64 in registers but its own native type, so it
        // boxes/unboxes as `Value::Bool` at the VM boundary.
        RtType::Prim(PrimTy::Bool) => Some(NativeTy::Bool),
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

/// Whether `op` is valid on `f64` operands in the kernel. Float `%` lowers to a
/// helper (there is no native Cranelift `frem`); bitwise/shift ops aren't
/// defined on floats, so those fall back to the interpreter.
fn float_binop_ok(op: BinOpKind) -> bool {
    matches!(
        op,
        BinOpKind::Add | BinOpKind::Sub | BinOpKind::Mul | BinOpKind::Div | BinOpKind::Rem
    ) || is_comparison(op)
}

/// The native result type of a supported zero-argument numeric intrinsic method
/// on a native receiver, or `None` if the kernel doesn't handle that pair. A
/// method call on a primitive `i64`/`f64` always resolves to the std `Int`/
/// `Float` builtin (primitive method dispatch can't be shadowed), so matching on
/// the receiver's native type plus the name is sound. `Int::abs` is excluded —
/// it raises on `i64::MIN`, so it isn't in this cut.
fn numeric_intrinsic(recv: NativeTy, method: &str) -> Option<NativeTy> {
    match (recv, method) {
        (NativeTy::I64, "to_float") => Some(NativeTy::F64),
        (NativeTy::F64, "to_int") => Some(NativeTy::I64),
        (NativeTy::F64, "floor" | "ceil" | "round" | "abs" | "sqrt") => Some(NativeTy::F64),
        _ => None,
    }
}

/// Whether `method` names a numeric intrinsic for *some* receiver. Used by the
/// structural gate (before register types are known); the receiver-specific
/// validity is enforced in [`register_types`] once inference types the receiver.
fn is_intrinsic_name(method: &str) -> bool {
    matches!(
        method,
        "to_float" | "to_int" | "floor" | "ceil" | "round" | "abs" | "sqrt"
    )
}

/// The result of analysing a function for compilation, produced once by
/// [`analyze`] and reused by the builders: the native type of every register,
/// and the parameter and return native types (for the inner signature).
pub(crate) struct Analysis {
    pub(crate) types: Vec<NativeTy>,
    pub(crate) params: Vec<NativeTy>,
    pub(crate) ret: NativeTy,
    /// The integer-range `for` loops folded into native counters (see
    /// [`crate::loops`]); empty for a function with none.
    pub(crate) range_loops: RangeLoops,
}

/// Whether the JIT can compile `function` (see [`analyze`]). This is a
/// per-function check; whether a given `Call` becomes a direct native call or a
/// trampoline is decided per call site at build time (by group membership).
pub(crate) fn is_supported(function: &Function, source: &dyn FnSource) -> bool {
    analyze(function, source).is_some()
}

/// The native type a `CallStatic` to `def` yields. A fetchable callee is typed
/// by its **declared** return type (so an `f64`-returning callee gives an `f64`
/// result); an absent or non-native declared return means the caller can't type
/// the result, so it isn't compilable. A non-fetchable callee (native /
/// `#[jit(never)]` / missing) goes through the trampoline, whose result is taken
/// as `i64` unless the caller's own inference says otherwise — so default to
/// `i64` here (the common case) and let a mismatch surface at runtime.
fn call_result_ty(def: u32, source: &dyn FnSource) -> Option<NativeTy> {
    match source.get(def) {
        None => Some(NativeTy::I64),
        Some(callee) => callee.ret_type.as_ref().and_then(native_ty),
    }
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
/// kernel. Checks the structural shape (kernel instructions/terminators),
/// infers every register's native type, and enforces the type-level rules:
/// operands of a binary op share a type, and `f64` only appears in the ops it
/// supports. `f64` values may cross calls (args and results), so a float-using
/// function may call and be called.
pub(crate) fn analyze(function: &Function, source: &dyn FnSource) -> Option<Analysis> {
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
    // Fold integer-range `for` loops into native counters. The recognised
    // `Range`/`IterStart` instructions and `Next` terminators are then allowed
    // (and skipped by the per-instruction check); any that aren't part of a
    // clean recognised loop fail the checks below, so the function falls back.
    let range_loops = recognize_range_loops(function);
    for (bi, block) in function.blocks.iter().enumerate() {
        let term_ok = matches!(
            block.term,
            Terminator::Goto(_)
                | Terminator::Branch { .. }
                | Terminator::BranchCmp { .. }
                | Terminator::Return(_)
        ) || (matches!(block.term, Terminator::Next { .. })
            && range_loops.next_blocks.contains(&bi));
        if !term_ok {
            return None;
        }
        for (ii, inst) in block.insts.iter().enumerate() {
            if range_loops.consumed.contains(&(bi, ii)) {
                continue; // a folded `Range`/`IterStart`
            }
            if !inst_supported(&inst.kind) {
                return None;
            }
        }
    }
    let types = register_types(function, source)?;

    // Type-level checks over every operation.
    for block in &function.blocks {
        for inst in &block.insts {
            match &inst.kind {
                InstKind::Binary { op, lhs, rhs, .. } => {
                    // Binary operands must share a native type (no mixing).
                    let (lt, rt) = (types[lhs.0 as usize], types[rhs.0 as usize]);
                    if lt != rt {
                        return None;
                    }
                    if lt.is_float() && !float_binop_ok(*op) {
                        return None;
                    }
                    // Float `%` uses an f64 helper; f32 `%` would need f32
                    // rounding, so it falls back for now.
                    if lt == NativeTy::F32 && *op == BinOpKind::Rem {
                        return None;
                    }
                }
                InstKind::Unary { op, src, .. } => {
                    // `~`/`!` are int-only; `-` works on either.
                    if matches!(op, UnOp::BitNot | UnOp::Not) && types[src.0 as usize].is_float() {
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
        // A fused compare-branch is a comparison: its operands must share a
        // native type (f64 comparisons are always in the kernel).
        if let Terminator::BranchCmp { lhs, rhs, .. } = &block.term
            && types[lhs.0 as usize] != types[rhs.0 as usize]
        {
            return None;
        }
    }
    // Each recognised loop's bounds and item must be i64 (a range iterates
    // integers; a float range would raise at runtime, so leave it to the
    // interpreter).
    for lp in range_loops.by_iter.values() {
        if types[lp.start.0 as usize] != NativeTy::I64
            || types[lp.end.0 as usize] != NativeTy::I64
            || types[lp.item.0 as usize] != NativeTy::I64
        {
            return None;
        }
    }
    let (params, ret) = signature_types_from(function, &types);
    Some(Analysis {
        types,
        params,
        ret,
        range_loops,
    })
}

/// Infers the native type of every register by fixpoint from the seeds (params
/// and constants) through copies and arithmetic. Returns `None` if a register
/// is used with two conflicting types (invalid code the JIT won't touch). Dead
/// registers that never receive a type default to `i64` (their type is unused).
fn register_types(function: &Function, source: &dyn FnSource) -> Option<Vec<NativeTy>> {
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
                            Constant::Bool(_) => NativeTy::Bool,
                            Constant::Int(_) | Constant::Unit => NativeTy::I64,
                            _ => return None,
                        };
                        (dst.0 as usize, Some(ty))
                    }
                    InstKind::Copy { dst, src } => (dst.0 as usize, types[src.0 as usize]),
                    InstKind::Unary { dst, op, src } => {
                        let ty = match op {
                            // `!` is a logical negation (a bool); `~`/`-` keep
                            // the operand's width.
                            UnOp::Not => Some(NativeTy::Bool),
                            UnOp::BitNot | UnOp::Neg => types[src.0 as usize],
                        };
                        (dst.0 as usize, ty)
                    }
                    InstKind::Binary { dst, op, lhs, rhs } => {
                        let ty = if is_comparison(*op) {
                            Some(NativeTy::Bool) // a 0/1 boolean
                        } else {
                            types[lhs.0 as usize].or(types[rhs.0 as usize])
                        };
                        (dst.0 as usize, ty)
                    }
                    // A call's result takes the callee's return native type; a
                    // callee whose declared return isn't native makes this
                    // function uncompilable (the result can't live in a register).
                    InstKind::CallStatic { dst, def, .. } => {
                        (dst.0 as usize, Some(call_result_ty(def.as_u32(), source)?))
                    }
                    // A numeric intrinsic's result type follows the receiver's
                    // native type. Revisit on a later pass if the receiver isn't
                    // typed yet; an unsupported pair (e.g. `i64::abs`) makes the
                    // function uncompilable.
                    InstKind::MethodCall {
                        dst,
                        receiver,
                        method,
                        ..
                    } => match types[receiver.0 as usize] {
                        None => continue,
                        Some(recv) => (
                            dst.0 as usize,
                            Some(numeric_intrinsic(recv, method.as_str())?),
                        ),
                    },
                    // `CheckType` has no destination.
                    InstKind::CheckType { .. } => continue,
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

/// The `DefId` indices this function calls directly (each `CallStatic` names
/// its callee). Empty if `function` makes no calls; used to grow the compile
/// group. Assumes [`is_supported`] held.
pub(crate) fn direct_callees(function: &Function) -> Vec<u32> {
    let mut callees: Vec<u32> = function
        .blocks
        .iter()
        .flat_map(|block| &block.insts)
        .filter_map(|inst| match &inst.kind {
            InstKind::CallStatic { def, .. } => Some(def.as_u32()),
            _ => None,
        })
        .collect();
    callees.sort_unstable();
    callees.dedup();
    callees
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
        // A direct call to a statically-known function. The callee `DefId` is
        // explicit, so there is no handle analysis; a non-generic call is
        // compilable (whether it becomes a native call or a trampoline is a
        // group-membership decision in `codegen`). `Def`/`Call` (a function used
        // as a value, or an indirect call) fall back to the interpreter.
        InstKind::CallStatic { type_args, .. } => type_args.is_empty(),
        // A zero-arg numeric intrinsic (`x.to_float()`, `x.sqrt()`, …). A method
        // on a primitive always resolves to the std builtin, so the name gates
        // it here and the (receiver type, method) pair is validated once the
        // receiver's native type is inferred (`register_types`). Any other
        // method, or one with arguments, falls back.
        InstKind::MethodCall { method, args, .. } => {
            args.is_empty() && is_intrinsic_name(method.as_str())
        }
        _ => false,
    }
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
