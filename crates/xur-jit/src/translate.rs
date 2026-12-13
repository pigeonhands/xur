//! Translating xur bytecode to Cranelift IR.
//!
//! The supported subset is an "integer kernel": functions whose registers all
//! hold `i64` (or booleans represented as `0`/`1` i64s), built from constants,
//! copies, integer arithmetic (add/sub/mul/div/rem), bitwise ops, shifts,
//! comparisons, control flow (`goto`/`branch`/`return`) across any number of
//! blocks, and direct calls to statically-known functions.
//!
//! Each compiled function is emitted as **two** Cranelift functions:
//!
//! - an *inner* function `fn(interp, err_out, a0..aN) -> (ok, value)` holding
//!   the actual body, with arguments passed in registers and the i64 result
//!   returned directly. A call to another compiled function in the same group
//!   is a direct Cranelift `call` to that function's inner entry — no VM
//!   re-entry; a call to anything else goes through the runtime trampoline
//!   (`xur_jit_call`). `ok == 0` means it raised: the error has been written to
//!   `err_out` (the top-level result slot, threaded down unchanged) and every
//!   caller propagates by returning `(0, 0)`. Recursion depth is bounded by the
//!   `xur_jit_enter`/`xur_jit_exit` helpers so infinite recursion raises rather
//!   than overflowing the real stack.
//! - a *wrapper* function `fn(interp, frame, out)` (the [`crate::JitEntry`] ABI)
//!   that the VM calls: it loads the parameters from the call `Frame`, invokes
//!   the inner function, and boxes the result (or leaves the error in `out`).
//!
//! Registers live as native Cranelift variables (the frontend builds the SSA
//! form). Trapping ops (div/rem) and validating ops (shifts) emit a guard that
//! raises exactly as the interpreter does.

use std::collections::HashMap;

use cranelift::codegen::ir::{FuncRef, UserFuncName};
use cranelift::prelude::*;
use cranelift_jit::JITModule;
use cranelift_module::{FuncId, Linkage, Module};
use xur_bytecode::{
    BinOpKind, Constant, DefRef, FloatKind, Function, InstKind, IntKind, PrimTy, Reg, RtType,
    Terminator, UnOp,
};

use crate::{
    HELPER_CALL, HELPER_ENTER, HELPER_EXIT, HELPER_RAISE, HELPER_RAISE_INT, HELPER_REG_F64,
    HELPER_REG_I64, HELPER_RETURN_FLOAT, HELPER_RETURN_INT, JitError,
};

/// The native representation of a register: a 64-bit integer (also booleans,
/// as `0`/`1`) or a 64-bit float. xur has no implicit int/float coercion, so a
/// register's type is fixed and every operation's operands share it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum NativeTy {
    I64,
    F64,
}

impl NativeTy {
    fn clif(self) -> Type {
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
    types: Vec<NativeTy>,
    params: Vec<NativeTy>,
    ret: NativeTy,
    handles: HashMap<u32, u32>,
}

/// The error message the interpreter (`xur-vm` `ops.rs`) raises for `x / 0`.
const DIV_BY_ZERO_MSG: &str = "attempt to divide by zero";
/// The prefix of the interpreter's out-of-range shift error; the raise helper
/// appends `": {count}"`, reproducing `"invalid shift amount: {b}"`.
const BAD_SHIFT_MSG: &str = "invalid shift amount";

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

/// Declares the inner and wrapper functions for group member `def`, returning
/// `(inner_id, wrapper_id)`. `unique` keeps the symbol names distinct. Call this
/// for every group member before defining any, so a member's `build_inner` can
/// reference the others' inner ids.
pub(crate) fn declare_member(
    module: &mut JITModule,
    def: u32,
    unique: u32,
    analysis: &Analysis,
) -> Result<(FuncId, FuncId), JitError> {
    let inner_sig = inner_signature(module, &analysis.params, analysis.ret);
    let inner_id = module
        .declare_function(
            &format!("xur_inner_{def}_{unique}"),
            Linkage::Local,
            &inner_sig,
        )
        .map_err(|e| JitError::Setup(e.to_string()))?;

    let ptr = module.target_config().pointer_type();
    let mut wrap_sig = module.make_signature();
    wrap_sig.params.push(AbiParam::new(ptr)); // interp
    wrap_sig.params.push(AbiParam::new(ptr)); // frame
    wrap_sig.params.push(AbiParam::new(ptr)); // out
    let wrapper_id = module
        .declare_function(
            &format!("xur_wrap_{def}_{unique}"),
            Linkage::Export,
            &wrap_sig,
        )
        .map_err(|e| JitError::Setup(e.to_string()))?;

    Ok((inner_id, wrapper_id))
}

/// The signature of an inner function: `fn(interp: ptr, err_out: ptr, a0..aN) ->
/// (ok: i8, value)`, where each `aK` and `value` are i64 or f64 per the native
/// types.
fn inner_signature(module: &JITModule, params: &[NativeTy], ret: NativeTy) -> Signature {
    let ptr = module.target_config().pointer_type();
    let mut sig = module.make_signature();
    sig.params.push(AbiParam::new(ptr)); // interp
    sig.params.push(AbiParam::new(ptr)); // err_out
    for &p in params {
        sig.params.push(AbiParam::new(p.clif()));
    }
    sig.returns.push(AbiParam::new(types::I8)); // ok
    sig.returns.push(AbiParam::new(ret.clif())); // value
    sig
}

/// Declares an imported helper by name/signature, returning its id.
fn declare_import(module: &mut JITModule, name: &str, sig: &Signature) -> Result<FuncId, JitError> {
    module
        .declare_function(name, Linkage::Import, sig)
        .map_err(|e| JitError::Setup(e.to_string()))
}

/// The helper refs and threaded pointers an inner function's instructions need.
/// All fields are `Copy` (the map borrows are shared references).
#[derive(Clone, Copy)]
struct InnerCtx<'a> {
    /// The `*mut Interp`, forwarded to the call/exit helpers and nested calls.
    interp: Value,
    /// The top-level `RunResult<Value>` slot; threaded unchanged into every
    /// nested call and written by a raise.
    err_out: Value,
    /// `fn(interp)` — decrement the depth counter before returning.
    exit: FuncRef,
    /// `fn(out, ptr, len)` — raise `RuntimeError::new(msg)`.
    raise: FuncRef,
    /// `fn(out, ptr, len, n)` — raise `RuntimeError::new("{msg}: {n}")`.
    raise_int: FuncRef,
    /// `fn(interp, def, args, n, result, out) -> ok` — the call trampoline, for
    /// callees that aren't in the compiled group.
    call: FuncRef,
    /// In-group callees' inner entries, by `DefId` index (direct native calls).
    inner_refs: &'a HashMap<u32, FuncRef>,
    /// Handle register -> callee `DefId` index (from [`call_handles`]).
    handles: &'a HashMap<u32, u32>,
    /// Each register's native type (i64 or f64), for picking int vs float ops.
    types: &'a [NativeTy],
    /// The function's return native type, so the error tail returns a `value`
    /// of the signature's type (its bits are ignored, but the type must match).
    ret_ty: NativeTy,
    /// The host pointer width, for emitting message pointers/lengths as consts.
    ptr_ty: Type,
}

impl InnerCtx<'_> {
    fn ty(&self, reg: Reg) -> NativeTy {
        self.types[reg.0 as usize]
    }
}

/// A zero constant of the given native type.
fn typed_zero(b: &mut FunctionBuilder, ty: NativeTy) -> Value {
    match ty {
        NativeTy::I64 => b.ins().iconst(types::I64, 0),
        NativeTy::F64 => b.ins().f64const(0.0),
    }
}

/// Builds the inner function of `function` into `ctx.func` and defines it in
/// `module` under `inner_id`. `group_inner_ids` maps each in-group callee's
/// `DefId` index to its inner `FuncId` (for direct calls).
pub(crate) fn build_inner(
    function: &Function,
    inner_id: FuncId,
    group_inner_ids: &HashMap<u32, FuncId>,
    analysis: &Analysis,
    ctx: &mut cranelift::codegen::Context,
    builder_ctx: &mut FunctionBuilderContext,
    module: &mut JITModule,
) -> Result<(), JitError> {
    let ptr = module.target_config().pointer_type();
    let handles = &analysis.handles;
    let reg_types = &analysis.types;
    let ret_ty = analysis.ret;

    // Helper signatures (imported symbols).
    let mut enter_sig = module.make_signature();
    enter_sig.params.push(AbiParam::new(ptr)); // interp
    enter_sig.params.push(AbiParam::new(ptr)); // err_out
    enter_sig.returns.push(AbiParam::new(types::I8));
    let enter_id = declare_import(module, HELPER_ENTER, &enter_sig)?;

    let mut exit_sig = module.make_signature();
    exit_sig.params.push(AbiParam::new(ptr)); // interp
    let exit_id = declare_import(module, HELPER_EXIT, &exit_sig)?;

    let mut raise_sig = module.make_signature();
    raise_sig.params.push(AbiParam::new(ptr)); // out
    raise_sig.params.push(AbiParam::new(ptr)); // msg ptr
    raise_sig.params.push(AbiParam::new(ptr)); // msg len
    let raise_id = declare_import(module, HELPER_RAISE, &raise_sig)?;

    let mut raise_int_sig = module.make_signature();
    raise_int_sig.params.push(AbiParam::new(ptr));
    raise_int_sig.params.push(AbiParam::new(ptr));
    raise_int_sig.params.push(AbiParam::new(ptr));
    raise_int_sig.params.push(AbiParam::new(types::I64));
    let raise_int_id = declare_import(module, HELPER_RAISE_INT, &raise_int_sig)?;

    let mut call_sig = module.make_signature();
    call_sig.params.push(AbiParam::new(ptr)); // interp
    call_sig.params.push(AbiParam::new(types::I32)); // def
    call_sig.params.push(AbiParam::new(ptr)); // args ptr
    call_sig.params.push(AbiParam::new(types::I32)); // n
    call_sig.params.push(AbiParam::new(ptr)); // result ptr
    call_sig.params.push(AbiParam::new(ptr)); // err_out
    call_sig.returns.push(AbiParam::new(types::I8));
    let call_id = declare_import(module, HELPER_CALL, &call_sig)?;

    ctx.func.signature = inner_signature(module, &analysis.params, ret_ty);
    ctx.func.name = UserFuncName::user(0, inner_id.as_u32());

    {
        let mut b = FunctionBuilder::new(&mut ctx.func, builder_ctx);
        let enter_ref = module.declare_func_in_func(enter_id, b.func);
        let exit_ref = module.declare_func_in_func(exit_id, b.func);
        let raise_ref = module.declare_func_in_func(raise_id, b.func);
        let raise_int_ref = module.declare_func_in_func(raise_int_id, b.func);
        let call_ref = module.declare_func_in_func(call_id, b.func);

        // Direct-call targets: an inner `FuncRef` for each in-group callee.
        let mut inner_refs: HashMap<u32, FuncRef> = HashMap::new();
        for &callee in handles.values() {
            if let Some(&cid) = group_inner_ids.get(&callee) {
                inner_refs
                    .entry(callee)
                    .or_insert_with(|| module.declare_func_in_func(cid, b.func));
            }
        }

        let entry = b.create_block();
        let bytecode_blocks: Vec<Block> = (0..function.blocks.len())
            .map(|_| b.create_block())
            .collect();
        // One Cranelift variable per register, typed per the inference.
        let vars: Vec<Variable> = reg_types.iter().map(|t| b.declare_var(t.clif())).collect();

        b.switch_to_block(entry);
        b.append_block_params_for_function_params(entry);
        let interp = b.block_params(entry)[0];
        let err_out = b.block_params(entry)[1];
        // Define every register up front (to a typed zero), then the params from
        // the argument block params (which follow interp + err_out).
        let izero = b.ins().iconst(types::I64, 0);
        let fzero = b.ins().f64const(0.0);
        for (&var, t) in vars.iter().zip(reg_types) {
            b.def_var(
                var,
                match t {
                    NativeTy::I64 => izero,
                    NativeTy::F64 => fzero,
                },
            );
        }
        // The argument block params follow interp + err_out; copy them out
        // before the mutating `def_var` loop.
        let nparams = function.params as usize;
        let params: Vec<Value> = b.block_params(entry)[2..2 + nparams].to_vec();
        for (&var, &arg) in vars.iter().zip(&params) {
            b.def_var(var, arg);
        }

        // Depth guard: `enter` increments the counter, or (on overflow) writes
        // the "nested too deep" error to err_out and returns 0, in which case we
        // bail without a matching `exit`.
        let enter_call = b.ins().call(enter_ref, &[interp, err_out]);
        let ok = b.inst_results(enter_call)[0];
        let start = b.create_block();
        let overflow = b.create_block();
        b.ins().brif(ok, start, &[], overflow, &[]);

        b.switch_to_block(overflow);
        let z_ok = b.ins().iconst(types::I8, 0);
        let z_val = typed_zero(&mut b, ret_ty);
        b.ins().return_(&[z_ok, z_val]);

        b.switch_to_block(start);
        b.ins().jump(bytecode_blocks[0], &[]);

        let ctx = InnerCtx {
            interp,
            err_out,
            exit: exit_ref,
            raise: raise_ref,
            raise_int: raise_int_ref,
            call: call_ref,
            inner_refs: &inner_refs,
            handles,
            types: reg_types,
            ret_ty,
            ptr_ty: ptr,
        };
        for (bytecode_block, &clir_block) in function.blocks.iter().zip(&bytecode_blocks) {
            b.switch_to_block(clir_block);
            for inst in &bytecode_block.insts {
                translate_inst(&mut b, &inst.kind, &vars, ctx);
            }
            match bytecode_block.term {
                Terminator::Goto(target) => {
                    b.ins().jump(bytecode_blocks[target.0 as usize], &[]);
                }
                Terminator::Branch {
                    cond,
                    then,
                    otherwise,
                } => {
                    let c = b.use_var(vars[cond.0 as usize]);
                    b.ins().brif(
                        c,
                        bytecode_blocks[then.0 as usize],
                        &[],
                        bytecode_blocks[otherwise.0 as usize],
                        &[],
                    );
                }
                Terminator::Return(reg) => {
                    let result = b.use_var(vars[reg.0 as usize]);
                    b.ins().call(exit_ref, &[interp]);
                    let ok = b.ins().iconst(types::I8, 1);
                    b.ins().return_(&[ok, result]);
                }
                _ => unreachable!("is_supported restricts terminators"),
            }
        }

        b.seal_all_blocks();
        let frontend_config = module.target_config();
        b.finalize(frontend_config);
    }

    module
        .define_function(inner_id, ctx)
        .map_err(|e| JitError::Setup(e.to_string()))?;
    module.clear_context(ctx);
    Ok(())
}

/// Builds the uniform wrapper (`fn(interp, frame, out)`, the [`crate::JitEntry`]
/// ABI) that loads parameters from the call frame, invokes `inner_id`, and boxes
/// the result (or leaves the error in `out`). Defines it under `wrapper_id`.
pub(crate) fn build_wrapper(
    inner_id: FuncId,
    wrapper_id: FuncId,
    analysis: &Analysis,
    ctx: &mut cranelift::codegen::Context,
    builder_ctx: &mut FunctionBuilderContext,
    module: &mut JITModule,
) -> Result<(), JitError> {
    let ptr = module.target_config().pointer_type();
    let param_tys = &analysis.params;
    let ret_ty = analysis.ret;

    let mut sig = module.make_signature();
    sig.params.push(AbiParam::new(ptr)); // interp
    sig.params.push(AbiParam::new(ptr)); // frame
    sig.params.push(AbiParam::new(ptr)); // out

    // Register readers: one for each native type (frame holds dynamic Values).
    let mut reg_i64_sig = module.make_signature();
    reg_i64_sig.params.push(AbiParam::new(ptr)); // frame
    reg_i64_sig.params.push(AbiParam::new(types::I32)); // register index
    reg_i64_sig.returns.push(AbiParam::new(types::I64));
    let reg_i64_id = declare_import(module, HELPER_REG_I64, &reg_i64_sig)?;

    let mut reg_f64_sig = module.make_signature();
    reg_f64_sig.params.push(AbiParam::new(ptr));
    reg_f64_sig.params.push(AbiParam::new(types::I32));
    reg_f64_sig.returns.push(AbiParam::new(types::F64));
    let reg_f64_id = declare_import(module, HELPER_REG_F64, &reg_f64_sig)?;

    // Result boxers: `Value::int` or `Value::float` per the return type.
    let mut ret_int_sig = module.make_signature();
    ret_int_sig.params.push(AbiParam::new(ptr)); // out
    ret_int_sig.params.push(AbiParam::new(types::I64)); // value
    let ret_int_id = declare_import(module, HELPER_RETURN_INT, &ret_int_sig)?;

    let mut ret_float_sig = module.make_signature();
    ret_float_sig.params.push(AbiParam::new(ptr));
    ret_float_sig.params.push(AbiParam::new(types::F64));
    let ret_float_id = declare_import(module, HELPER_RETURN_FLOAT, &ret_float_sig)?;

    ctx.func.signature = sig;
    ctx.func.name = UserFuncName::user(0, wrapper_id.as_u32());

    {
        let mut b = FunctionBuilder::new(&mut ctx.func, builder_ctx);
        let reg_i64_ref = module.declare_func_in_func(reg_i64_id, b.func);
        let reg_f64_ref = module.declare_func_in_func(reg_f64_id, b.func);
        let ret_int_ref = module.declare_func_in_func(ret_int_id, b.func);
        let ret_float_ref = module.declare_func_in_func(ret_float_id, b.func);
        let inner_ref = module.declare_func_in_func(inner_id, b.func);

        let entry = b.create_block();
        b.switch_to_block(entry);
        b.append_block_params_for_function_params(entry);
        let interp = b.block_params(entry)[0];
        let frame = b.block_params(entry)[1];
        let out = b.block_params(entry)[2];

        // The inner function's err_out is this wrapper's out slot. Read each
        // parameter from the frame with the reader for its native type.
        let mut args = vec![interp, out];
        for (i, pty) in param_tys.iter().enumerate() {
            let idx = b.ins().iconst(types::I32, i as i64);
            let reader = match pty {
                NativeTy::I64 => reg_i64_ref,
                NativeTy::F64 => reg_f64_ref,
            };
            let call = b.ins().call(reader, &[frame, idx]);
            args.push(b.inst_results(call)[0]);
        }
        let call = b.ins().call(inner_ref, &args);
        let ok = b.inst_results(call)[0];
        let value = b.inst_results(call)[1];
        let ret_ref = match ret_ty {
            NativeTy::I64 => ret_int_ref,
            NativeTy::F64 => ret_float_ref,
        };

        let ok_block = b.create_block();
        let err_block = b.create_block();
        b.ins().brif(ok, ok_block, &[], err_block, &[]);

        b.switch_to_block(ok_block);
        b.ins().call(ret_ref, &[out, value]);
        b.ins().return_(&[]);

        // The inner function already wrote the error into `out`.
        b.switch_to_block(err_block);
        b.ins().return_(&[]);

        b.seal_all_blocks();
        let frontend_config = module.target_config();
        b.finalize(frontend_config);
    }

    module
        .define_function(wrapper_id, ctx)
        .map_err(|e| JitError::Setup(e.to_string()))?;
    module.clear_context(ctx);
    Ok(())
}

fn translate_inst(b: &mut FunctionBuilder, kind: &InstKind, vars: &[Variable], ctx: InnerCtx<'_>) {
    match kind {
        // Loading a function handle is a no-op: the handle register is never
        // read as an i64 (only used as a `Call` callee, resolved statically).
        InstKind::Def { .. } => {}
        InstKind::Call {
            dst, callee, args, ..
        } => emit_call(b, ctx, vars, *dst, *callee, args),
        InstKind::Const { dst, value } => {
            let v = match value {
                Constant::Float(f) => b.ins().f64const(*f),
                Constant::Int(n) => b.ins().iconst(types::I64, *n),
                Constant::Bool(x) => b.ins().iconst(types::I64, *x as i64),
                // Unit is a dead placeholder here; 0 is never read as a value.
                _ => b.ins().iconst(types::I64, 0),
            };
            b.def_var(vars[dst.0 as usize], v);
        }
        InstKind::Copy { dst, src } => {
            let v = b.use_var(vars[src.0 as usize]);
            b.def_var(vars[dst.0 as usize], v);
        }
        // A `check` against a register's own native type is a no-op natively.
        InstKind::CheckType { .. } => {}
        InstKind::Unary { dst, op, src } => {
            let s = b.use_var(vars[src.0 as usize]);
            let v = match op {
                UnOp::Neg if ctx.ty(*src) == NativeTy::F64 => b.ins().fneg(s),
                UnOp::Neg => b.ins().ineg(s),
                UnOp::BitNot => b.ins().bnot(s),
                UnOp::Not => unreachable!("Not is not in the integer kernel"),
            };
            b.def_var(vars[dst.0 as usize], v);
        }
        InstKind::Binary { dst, op, lhs, rhs } => {
            let l = b.use_var(vars[lhs.0 as usize]);
            let r = b.use_var(vars[rhs.0 as usize]);
            let v = if ctx.ty(*lhs) == NativeTy::F64 {
                emit_float_binary(b, ctx, *op, l, r)
            } else {
                emit_int_binary(b, ctx, *op, l, r)
            };
            b.def_var(vars[dst.0 as usize], v);
        }
        _ => unreachable!("is_supported restricts the instructions"),
    }
}

/// Emits an integer binary op into an i64 result (comparisons give a 0/1 i64).
fn emit_int_binary(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    op: BinOpKind,
    l: Value,
    r: Value,
) -> Value {
    match op {
        BinOpKind::Add => b.ins().iadd(l, r),
        BinOpKind::Sub => b.ins().isub(l, r),
        BinOpKind::Mul => b.ins().imul(l, r),
        BinOpKind::BitAnd => b.ins().band(l, r),
        BinOpKind::BitOr => b.ins().bor(l, r),
        BinOpKind::BitXor => b.ins().bxor(l, r),
        // Trapping/validating ops: a guard raises exactly as the interpreter
        // does, then the arithmetic runs on the safe path.
        BinOpKind::Div | BinOpKind::Rem => emit_div_rem(b, ctx, op, l, r),
        BinOpKind::Shl | BinOpKind::Shr => emit_shift(b, ctx, op, l, r),
        BinOpKind::Eq
        | BinOpKind::Ne
        | BinOpKind::Lt
        | BinOpKind::Le
        | BinOpKind::Gt
        | BinOpKind::Ge => {
            let cc = match op {
                BinOpKind::Eq => IntCC::Equal,
                BinOpKind::Ne => IntCC::NotEqual,
                BinOpKind::Lt => IntCC::SignedLessThan,
                BinOpKind::Le => IntCC::SignedLessThanOrEqual,
                BinOpKind::Gt => IntCC::SignedGreaterThan,
                _ => IntCC::SignedGreaterThanOrEqual,
            };
            let bit = b.ins().icmp(cc, l, r);
            b.ins().uextend(types::I64, bit)
        }
        _ => unreachable!("is_supported restricts the ops"),
    }
}

/// Emits an f64 binary op. Arithmetic (add/sub/mul/div) is IEEE and never traps.
/// `==`/`!=` follow IEEE (NaN compares unequal). The ordered comparisons match
/// the interpreter, which *raises* on a NaN operand rather than returning false,
/// so they guard the unordered case. The boolean result is a 0/1 i64.
fn emit_float_binary(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    op: BinOpKind,
    l: Value,
    r: Value,
) -> Value {
    match op {
        BinOpKind::Add => b.ins().fadd(l, r),
        BinOpKind::Sub => b.ins().fsub(l, r),
        BinOpKind::Mul => b.ins().fmul(l, r),
        BinOpKind::Div => b.ins().fdiv(l, r),
        BinOpKind::Eq => {
            let bit = b.ins().fcmp(FloatCC::Equal, l, r);
            b.ins().uextend(types::I64, bit)
        }
        BinOpKind::Ne => {
            let bit = b.ins().fcmp(FloatCC::NotEqual, l, r);
            b.ins().uextend(types::I64, bit)
        }
        BinOpKind::Lt | BinOpKind::Le | BinOpKind::Gt | BinOpKind::Ge => {
            emit_float_ordered(b, ctx, op, l, r)
        }
        _ => unreachable!("float ops are restricted by analyze"),
    }
}

/// The error the interpreter raises when an ordered comparison hits a NaN.
fn float_cmp_msg(op: BinOpKind) -> &'static str {
    match op {
        BinOpKind::Lt => "cannot apply `<` to float and float",
        BinOpKind::Le => "cannot apply `<=` to float and float",
        BinOpKind::Gt => "cannot apply `>` to float and float",
        _ => "cannot apply `>=` to float and float",
    }
}

/// Emits an ordered float comparison with the interpreter's NaN behaviour: if
/// either operand is NaN (the operands are *unordered*), raise; otherwise the
/// 0/1 i64 result of the comparison.
fn emit_float_ordered(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    op: BinOpKind,
    l: Value,
    r: Value,
) -> Value {
    let unordered = b.ins().fcmp(FloatCC::Unordered, l, r);
    let raise_block = b.create_block();
    let cont = b.create_block();
    b.ins().brif(unordered, raise_block, &[], cont, &[]);

    b.switch_to_block(raise_block);
    emit_raise(b, ctx, float_cmp_msg(op));
    emit_error_return(b, ctx);

    b.switch_to_block(cont);
    let cc = match op {
        BinOpKind::Lt => FloatCC::LessThan,
        BinOpKind::Le => FloatCC::LessThanOrEqual,
        BinOpKind::Gt => FloatCC::GreaterThan,
        _ => FloatCC::GreaterThanOrEqual,
    };
    let bit = b.ins().fcmp(cc, l, r);
    b.ins().uextend(types::I64, bit)
}

/// Emits a call. An in-group callee is a direct native call to its inner entry
/// (arguments in registers); anything else goes through the trampoline. Either
/// way, a raised error (`ok == 0`) is propagated by returning `(0, 0)` after
/// `exit`; a successful i64 result is stored into `dst`.
fn emit_call(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    vars: &[Variable],
    dst: Reg,
    callee: Reg,
    args: &[Reg],
) {
    let callee_def = ctx.handles[&callee.0];
    let (ok, value) = if let Some(&inner_ref) = ctx.inner_refs.get(&callee_def) {
        // Direct native call: pass interp + err_out + the argument registers.
        let mut call_args = vec![ctx.interp, ctx.err_out];
        for arg in args {
            call_args.push(b.use_var(vars[arg.0 as usize]));
        }
        let call = b.ins().call(inner_ref, &call_args);
        (b.inst_results(call)[0], b.inst_results(call)[1])
    } else {
        // Trampoline: spill the arguments to a stack slot and hand the callee's
        // DefId to the runtime, which reuses the VM's dispatch.
        let args_bytes = (args.len().max(1) * 8) as u32;
        let args_slot = b.create_sized_stack_slot(StackSlotData::new(
            StackSlotKind::ExplicitSlot,
            args_bytes,
            3,
        ));
        for (i, arg) in args.iter().enumerate() {
            let v = b.use_var(vars[arg.0 as usize]);
            b.ins()
                .stack_store(ctx.ptr_ty, v, args_slot, (i * 8) as i32);
        }
        let result_slot =
            b.create_sized_stack_slot(StackSlotData::new(StackSlotKind::ExplicitSlot, 8, 3));
        let args_addr = b.ins().stack_addr(ctx.ptr_ty, args_slot, 0);
        let result_addr = b.ins().stack_addr(ctx.ptr_ty, result_slot, 0);
        let def_v = b.ins().iconst(types::I32, callee_def as i64);
        let n_v = b.ins().iconst(types::I32, args.len() as i64);
        let call = b.ins().call(
            ctx.call,
            &[ctx.interp, def_v, args_addr, n_v, result_addr, ctx.err_out],
        );
        let ok = b.inst_results(call)[0];
        let value = b.ins().stack_load(ctx.ptr_ty, types::I64, result_slot, 0);
        (ok, value)
    };

    let cont = b.create_block();
    let bail = b.create_block();
    b.ins().brif(ok, cont, &[], bail, &[]);

    // The callee already wrote the error into err_out; unwind (exit) and
    // propagate.
    b.switch_to_block(bail);
    emit_error_return(b, ctx);

    b.switch_to_block(cont);
    b.def_var(vars[dst.0 as usize], value);
}

/// Emits integer division or remainder with the interpreter's semantics: a zero
/// divisor raises "attempt to divide by zero"; `i64::MIN / -1` (and `% -1`)
/// wrap instead of trapping. Leaves the builder positioned on the result block
/// and returns the quotient/remainder value.
fn emit_div_rem(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    op: BinOpKind,
    lhs: Value,
    rhs: Value,
) -> Value {
    // Guard the zero divisor (Cranelift's sdiv/srem trap on it).
    let zero = b.ins().iconst(types::I64, 0);
    let is_zero = b.ins().icmp(IntCC::Equal, rhs, zero);
    let raise_block = b.create_block();
    let cont = b.create_block();
    b.ins().brif(is_zero, raise_block, &[], cont, &[]);

    b.switch_to_block(raise_block);
    emit_raise(b, ctx, DIV_BY_ZERO_MSG);
    emit_error_return(b, ctx);

    b.switch_to_block(cont);
    // sdiv/srem also trap on `i64::MIN / -1`, but the interpreter wraps it
    // (`MIN / -1 == MIN`, `MIN % -1 == 0`). Dividing by 1 in exactly that case
    // reproduces both results without trapping.
    let min = b.ins().iconst(types::I64, i64::MIN);
    let neg1 = b.ins().iconst(types::I64, -1);
    let lhs_is_min = b.ins().icmp(IntCC::Equal, lhs, min);
    let rhs_is_neg1 = b.ins().icmp(IntCC::Equal, rhs, neg1);
    let overflow = b.ins().band(lhs_is_min, rhs_is_neg1);
    let one = b.ins().iconst(types::I64, 1);
    let divisor = b.ins().select(overflow, one, rhs);
    match op {
        BinOpKind::Div => b.ins().sdiv(lhs, divisor),
        _ => b.ins().srem(lhs, divisor),
    }
}

/// Emits a left or (arithmetic) right shift with the interpreter's semantics: a
/// count that doesn't fit in `u32` raises "invalid shift amount: {count}";
/// otherwise the count is masked modulo 64 (which Cranelift's shift ops do).
fn emit_shift(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    op: BinOpKind,
    lhs: Value,
    count: Value,
) -> Value {
    // `IntValue::to_u32` rejects a negative or too-large count; as an unsigned
    // comparison, both cases are `count > u32::MAX`.
    let max_u32 = b.ins().iconst(types::I64, 0xFFFF_FFFF);
    let bad = b.ins().icmp(IntCC::UnsignedGreaterThan, count, max_u32);
    let raise_block = b.create_block();
    let cont = b.create_block();
    b.ins().brif(bad, raise_block, &[], cont, &[]);

    b.switch_to_block(raise_block);
    emit_raise_int(b, ctx, BAD_SHIFT_MSG, count);
    emit_error_return(b, ctx);

    b.switch_to_block(cont);
    match op {
        BinOpKind::Shl => b.ins().ishl(lhs, count),
        // Signed (arithmetic) right shift: i64 is signed, so `>>` sign-extends.
        _ => b.ins().sshr(lhs, count),
    }
}

/// Emits the error-propagation tail: decrement the depth counter and return
/// `(ok = 0, value = <typed zero>)`. The error itself is already in `err_out`;
/// the value is unused by callers but must match the signature's return type.
fn emit_error_return(b: &mut FunctionBuilder, ctx: InnerCtx<'_>) {
    b.ins().call(ctx.exit, &[ctx.interp]);
    let ok = b.ins().iconst(types::I8, 0);
    let value = typed_zero(b, ctx.ret_ty);
    b.ins().return_(&[ok, value]);
}

/// Emits a call to the raise helper with `msg` (a `&'static str` whose bytes
/// live in this crate's rodata, so its address stays valid for the process).
fn emit_raise(b: &mut FunctionBuilder, ctx: InnerCtx<'_>, msg: &'static str) {
    let ptr = b.ins().iconst(ctx.ptr_ty, msg.as_ptr() as usize as i64);
    let len = b.ins().iconst(ctx.ptr_ty, msg.len() as i64);
    b.ins().call(ctx.raise, &[ctx.err_out, ptr, len]);
}

/// Like [`emit_raise`], but the helper appends `": {n}"` to the message.
fn emit_raise_int(b: &mut FunctionBuilder, ctx: InnerCtx<'_>, msg: &'static str, n: Value) {
    let ptr = b.ins().iconst(ctx.ptr_ty, msg.as_ptr() as usize as i64);
    let len = b.ins().iconst(ctx.ptr_ty, msg.len() as i64);
    b.ins().call(ctx.raise_int, &[ctx.err_out, ptr, len, n]);
}
