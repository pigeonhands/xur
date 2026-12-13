//! Translating xur bytecode to Cranelift IR.
//!
//! The supported subset is an "integer kernel": functions whose registers all
//! hold `i64` (or booleans represented as `0`/`1` i64s), built from constants,
//! copies, integer arithmetic (add/sub/mul/div/rem), bitwise ops, shifts,
//! comparisons, and control flow (`goto`/`branch`/`return`) across any number
//! of blocks. That already covers tight integer loops. The trapping ops (div
//! and rem, which raise on a zero divisor) and shifts (which raise on an
//! out-of-range count) emit a guard that calls a runtime raise helper and
//! returns early, exactly reproducing the interpreter's errors. Calls, floats,
//! and anything touching heap values make [`is_supported`] return false and the
//! VM interprets the function instead.
//!
//! Registers live as native Cranelift variables (the frontend builds the SSA
//! form); params are loaded from the VM's register file through a runtime
//! helper, and the result is boxed back through another.

use std::collections::HashMap;

use cranelift::codegen::ir::{FuncRef, UserFuncName};
use cranelift::prelude::*;
use cranelift_jit::JITModule;
use cranelift_module::{Linkage, Module};
use xur_bytecode::{
    BinOpKind, Constant, DefRef, Function, InstKind, IntKind, PrimTy, Reg, RtType, Terminator, UnOp,
};

use crate::{
    HELPER_CALL, HELPER_RAISE, HELPER_RAISE_INT, HELPER_REG_I64, HELPER_RETURN_INT, JitError,
};

/// The error message the interpreter (`xur-vm` `ops.rs`) raises for `x / 0`.
const DIV_BY_ZERO_MSG: &str = "attempt to divide by zero";
/// The prefix of the interpreter's out-of-range shift error; the raise helper
/// appends `": {count}"`, reproducing `"invalid shift amount: {b}"`.
const BAD_SHIFT_MSG: &str = "invalid shift amount";

/// The runtime helpers and slots `translate_inst` needs to emit a guarded op
/// (one that may raise) or a call. All fields are `Copy` so the context threads
/// cheaply (the `handles` reference is a shared borrow, which is `Copy`).
#[derive(Clone, Copy)]
struct InstCtx<'a> {
    /// `fn(out, ptr, len)` — raise `RuntimeError::new(msg)`.
    raise: FuncRef,
    /// `fn(out, ptr, len, n)` — raise `RuntimeError::new("{msg}: {n}")`.
    raise_int: FuncRef,
    /// `fn(interp, def, args, n, result, out) -> ok` — call a Xur function.
    call: FuncRef,
    /// The compiled function's `out` slot (a `RunResult<Value>`), filled by a
    /// raise helper (or the call helper) on the error path before `return`.
    out_ptr: Value,
    /// The opaque `*mut Interp` the entry received, forwarded to the call helper.
    interp_ptr: Value,
    /// The host pointer width, used to emit message pointers/lengths as consts.
    ptr_ty: Type,
    /// Maps a function-handle register to the `DefId` index it was loaded with,
    /// so a `Call` through it resolves to a static callee (see [`call_handles`]).
    handles: &'a HashMap<u32, u32>,
}

/// Whether every instruction, register and type of `function` is in the
/// integer kernel this translator handles.
pub(crate) fn is_supported(function: &Function) -> bool {
    if function.captures != 0 || !function.type_params.is_empty() {
        return false;
    }
    // Every parameter must be a plain `i64`, so a register is unambiguously a
    // native i64 and no width conversion is needed.
    if (function.params as usize) != function.param_types.len()
        || !function.param_types.iter().all(|t| is_i64(t.as_ref()))
    {
        return false;
    }
    !function.blocks.is_empty()
        && function.blocks.iter().all(|block| {
            matches!(
                block.term,
                Terminator::Goto(_) | Terminator::Branch { .. } | Terminator::Return(_)
            ) && block.insts.iter().all(|inst| inst_supported(&inst.kind))
        })
        // `Def`/`Call` are only supported in the restricted shape `call_handles`
        // validates (direct calls to statically-known functions, no captures).
        && call_handles(function).is_some()
}

/// If `function` uses `Def`/`Call` only in a shape the JIT can compile, returns
/// the map from each function-handle register to its callee's `DefId` index;
/// otherwise `None`. Supported shape: every `Def` loads a plain function
/// (`DefRef::Fn`), each such register is written only by that `Def` and read
/// only as a `Call` callee (never as an i64 value or argument), and every
/// `Call` is non-generic with a statically-known callee. Assumes every
/// instruction already passed [`inst_supported`], so only kernel variants + the
/// now-allowed `Def`/`Call` appear.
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

fn is_i64(ty: Option<&RtType>) -> bool {
    matches!(ty, Some(RtType::Prim(PrimTy::Int(IntKind::I64))))
}

fn inst_supported(kind: &InstKind) -> bool {
    match kind {
        // Int literals, plus the Unit/Bool literals that appear as dead
        // statement results in control flow (kept as placeholder 0/1 i64s).
        InstKind::Const {
            value: Constant::Int(_) | Constant::Unit | Constant::Bool(_),
            ..
        }
        | InstKind::Copy { .. } => true,
        // A `check` of the already-known i64 type is a no-op for us.
        InstKind::CheckType {
            ty: RtType::Prim(PrimTy::Int(IntKind::I64)),
            coerce: false,
            ..
        } => true,
        InstKind::Unary {
            op: UnOp::Neg | UnOp::BitNot,
            ..
        } => true,
        // Integer arithmetic, bitwise ops, shifts, and comparisons. Div/Rem
        // raise on a zero divisor and Shl/Shr on an out-of-range count, both via
        // a guard (see `translate_inst`). `And`/`Or` are not emitted as `Binary`
        // (they lower to branches).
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

/// Builds the Cranelift IR for `function` into `ctx.func`, declaring the
/// function and the runtime helpers it calls in `module`. Returns the declared
/// function's id. Assumes [`is_supported`] already held.
pub(crate) fn build(
    function: &Function,
    ctx: &mut cranelift::codegen::Context,
    builder_ctx: &mut FunctionBuilderContext,
    module: &mut JITModule,
    unique: u32,
) -> Result<cranelift_module::FuncId, JitError> {
    let ptr = module.target_config().pointer_type();

    // The compiled function: fn(interp, frame, out) with the C calling conv.
    let mut sig = module.make_signature();
    sig.params.push(AbiParam::new(ptr)); // interp (unused in the integer kernel)
    sig.params.push(AbiParam::new(ptr)); // frame
    sig.params.push(AbiParam::new(ptr)); // out (RunResult<Value> slot)
    let name = format!("{}#{unique}", function.name);
    let func_id = module
        .declare_function(&name, Linkage::Export, &sig)
        .map_err(|e| JitError::Setup(e.to_string()))?;

    // Runtime helpers (imported symbols registered by the VM).
    let mut reg_sig = module.make_signature();
    reg_sig.params.push(AbiParam::new(ptr)); // frame
    reg_sig.params.push(AbiParam::new(types::I32)); // register index
    reg_sig.returns.push(AbiParam::new(types::I64));
    let reg_id = module
        .declare_function(HELPER_REG_I64, Linkage::Import, &reg_sig)
        .map_err(|e| JitError::Setup(e.to_string()))?;

    let mut ret_sig = module.make_signature();
    ret_sig.params.push(AbiParam::new(ptr)); // out
    ret_sig.params.push(AbiParam::new(types::I64)); // value
    let ret_id = module
        .declare_function(HELPER_RETURN_INT, Linkage::Import, &ret_sig)
        .map_err(|e| JitError::Setup(e.to_string()))?;

    // Raise helpers: `fn(out, msg_ptr, msg_len)` and the `_int` variant with a
    // trailing `i64`. The message pointer/length are pointer-width.
    let mut raise_sig = module.make_signature();
    raise_sig.params.push(AbiParam::new(ptr)); // out
    raise_sig.params.push(AbiParam::new(ptr)); // msg ptr
    raise_sig.params.push(AbiParam::new(ptr)); // msg len (usize)
    let raise_id = module
        .declare_function(HELPER_RAISE, Linkage::Import, &raise_sig)
        .map_err(|e| JitError::Setup(e.to_string()))?;

    let mut raise_int_sig = module.make_signature();
    raise_int_sig.params.push(AbiParam::new(ptr)); // out
    raise_int_sig.params.push(AbiParam::new(ptr)); // msg ptr
    raise_int_sig.params.push(AbiParam::new(ptr)); // msg len (usize)
    raise_int_sig.params.push(AbiParam::new(types::I64)); // trailing value
    let raise_int_id = module
        .declare_function(HELPER_RAISE_INT, Linkage::Import, &raise_int_sig)
        .map_err(|e| JitError::Setup(e.to_string()))?;

    // Call helper: `fn(interp, def, args_ptr, n, result_ptr, out) -> ok`.
    let mut call_sig = module.make_signature();
    call_sig.params.push(AbiParam::new(ptr)); // interp
    call_sig.params.push(AbiParam::new(types::I32)); // def index
    call_sig.params.push(AbiParam::new(ptr)); // args ptr
    call_sig.params.push(AbiParam::new(types::I32)); // arg count
    call_sig.params.push(AbiParam::new(ptr)); // result (i64) ptr
    call_sig.params.push(AbiParam::new(ptr)); // out slot
    call_sig.returns.push(AbiParam::new(types::I8)); // ok flag
    let call_id = module
        .declare_function(HELPER_CALL, Linkage::Import, &call_sig)
        .map_err(|e| JitError::Setup(e.to_string()))?;

    // The call shape was validated by `is_supported`; recompute the handle map
    // for lowering. (Empty for a call-free function.)
    let handles = call_handles(function).unwrap_or_default();

    ctx.func.signature = sig;
    ctx.func.name = UserFuncName::user(0, func_id.as_u32());

    {
        let mut b = FunctionBuilder::new(&mut ctx.func, builder_ctx);
        let reg_ref = module.declare_func_in_func(reg_id, b.func);
        let ret_ref = module.declare_func_in_func(ret_id, b.func);
        let raise_ref = module.declare_func_in_func(raise_id, b.func);
        let raise_int_ref = module.declare_func_in_func(raise_int_id, b.func);
        let call_ref = module.declare_func_in_func(call_id, b.func);

        // An entry block for the function params, plus one block per bytecode
        // block.
        let entry = b.create_block();
        let blocks: Vec<Block> = (0..function.blocks.len())
            .map(|_| b.create_block())
            .collect();

        // One native i64 variable per register.
        let vars: Vec<Variable> = (0..function.registers as usize)
            .map(|_| b.declare_var(types::I64))
            .collect();

        b.switch_to_block(entry);
        b.append_block_params_for_function_params(entry);
        let interp_ptr = b.block_params(entry)[0];
        let frame_ptr = b.block_params(entry)[1];
        let out_ptr = b.block_params(entry)[2];
        // Define every register up front (to 0) so a later `use_var` can never
        // hit an undefined variable, then load the params over registers
        // 0..params (captures are 0 here).
        let zero = b.ins().iconst(types::I64, 0);
        for &var in &vars {
            b.def_var(var, zero);
        }
        for (i, &var) in vars.iter().take(function.params as usize).enumerate() {
            let idx = b.ins().iconst(types::I32, i as i64);
            let call = b.ins().call(reg_ref, &[frame_ptr, idx]);
            let val = b.inst_results(call)[0];
            b.def_var(var, val);
        }
        b.ins().jump(blocks[0], &[]);

        let inst_ctx = InstCtx {
            raise: raise_ref,
            raise_int: raise_int_ref,
            call: call_ref,
            out_ptr,
            interp_ptr,
            ptr_ty: ptr,
            handles: &handles,
        };
        for (bytecode_block, &clir_block) in function.blocks.iter().zip(&blocks) {
            b.switch_to_block(clir_block);
            for inst in &bytecode_block.insts {
                translate_inst(&mut b, &inst.kind, &vars, inst_ctx);
            }
            match bytecode_block.term {
                Terminator::Goto(target) => {
                    b.ins().jump(blocks[target.0 as usize], &[]);
                }
                Terminator::Branch {
                    cond,
                    then,
                    otherwise,
                } => {
                    let c = b.use_var(vars[cond.0 as usize]);
                    b.ins().brif(
                        c,
                        blocks[then.0 as usize],
                        &[],
                        blocks[otherwise.0 as usize],
                        &[],
                    );
                }
                Terminator::Return(reg) => {
                    let result = b.use_var(vars[reg.0 as usize]);
                    b.ins().call(ret_ref, &[out_ptr, result]);
                    b.ins().return_(&[]);
                }
                _ => unreachable!("is_supported restricts terminators"),
            }
        }

        b.seal_all_blocks();
        let frontend_config = module.target_config();
        b.finalize(frontend_config);
    }

    Ok(func_id)
}

fn translate_inst(b: &mut FunctionBuilder, kind: &InstKind, vars: &[Variable], ctx: InstCtx<'_>) {
    match kind {
        // Loading a function handle is a no-op: the handle register is never
        // read as an i64 (only used as a `Call` callee, resolved statically).
        InstKind::Def { .. } => {}
        InstKind::Call {
            dst, callee, args, ..
        } => emit_call(b, ctx, vars, *dst, *callee, args),
        InstKind::Const { dst, value } => {
            let n = match value {
                Constant::Int(n) => *n,
                Constant::Bool(x) => *x as i64,
                // Unit is a dead placeholder here; 0 is never read as a value.
                _ => 0,
            };
            let v = b.ins().iconst(types::I64, n);
            b.def_var(vars[dst.0 as usize], v);
        }
        InstKind::Copy { dst, src } => {
            let v = b.use_var(vars[src.0 as usize]);
            b.def_var(vars[dst.0 as usize], v);
        }
        // A `check` on an i64 register is a no-op natively.
        InstKind::CheckType { .. } => {}
        InstKind::Unary { dst, op, src } => {
            let s = b.use_var(vars[src.0 as usize]);
            let v = match op {
                UnOp::Neg => b.ins().ineg(s),
                UnOp::BitNot => b.ins().bnot(s),
                UnOp::Not => unreachable!("Not is not in the integer kernel"),
            };
            b.def_var(vars[dst.0 as usize], v);
        }
        InstKind::Binary { dst, op, lhs, rhs } => {
            let l = b.use_var(vars[lhs.0 as usize]);
            let r = b.use_var(vars[rhs.0 as usize]);
            let v = match op {
                BinOpKind::Add => b.ins().iadd(l, r),
                BinOpKind::Sub => b.ins().isub(l, r),
                BinOpKind::Mul => b.ins().imul(l, r),
                BinOpKind::BitAnd => b.ins().band(l, r),
                BinOpKind::BitOr => b.ins().bor(l, r),
                BinOpKind::BitXor => b.ins().bxor(l, r),
                // Trapping/validating ops: a guard raises exactly as the
                // interpreter does, then the arithmetic runs on the safe path.
                BinOpKind::Div | BinOpKind::Rem => emit_div_rem(b, ctx, *op, l, r),
                BinOpKind::Shl | BinOpKind::Shr => emit_shift(b, ctx, *op, l, r),
                // Comparisons produce a boolean, kept as a 0/1 i64.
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
            };
            b.def_var(vars[dst.0 as usize], v);
        }
        _ => unreachable!("is_supported restricts the instructions"),
    }
}

/// Emits integer division or remainder with the interpreter's semantics: a zero
/// divisor raises "attempt to divide by zero"; `i64::MIN / -1` (and `% -1`)
/// wrap instead of trapping. Leaves the builder positioned on the result block
/// and returns the quotient/remainder value.
fn emit_div_rem(
    b: &mut FunctionBuilder,
    ctx: InstCtx<'_>,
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
    b.ins().return_(&[]);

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
    ctx: InstCtx<'_>,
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
    b.ins().return_(&[]);

    b.switch_to_block(cont);
    match op {
        BinOpKind::Shl => b.ins().ishl(lhs, count),
        // Signed (arithmetic) right shift: i64 is signed, so `>>` sign-extends.
        _ => b.ins().sshr(lhs, count),
    }
}

/// Emits a call to the raise helper with `msg` (a `&'static str` whose bytes
/// live in this crate's rodata, so its address stays valid for the process).
fn emit_raise(b: &mut FunctionBuilder, ctx: InstCtx<'_>, msg: &'static str) {
    let ptr = b.ins().iconst(ctx.ptr_ty, msg.as_ptr() as usize as i64);
    let len = b.ins().iconst(ctx.ptr_ty, msg.len() as i64);
    b.ins().call(ctx.raise, &[ctx.out_ptr, ptr, len]);
}

/// Like [`emit_raise`], but the helper appends `": {n}"` to the message.
fn emit_raise_int(b: &mut FunctionBuilder, ctx: InstCtx<'_>, msg: &'static str, n: Value) {
    let ptr = b.ins().iconst(ctx.ptr_ty, msg.as_ptr() as usize as i64);
    let len = b.ins().iconst(ctx.ptr_ty, msg.len() as i64);
    b.ins().call(ctx.raise_int, &[ctx.out_ptr, ptr, len, n]);
}

/// Emits a direct call to a statically-known Xur function. The argument
/// registers are spilled to a stack slot and passed to the call helper (which
/// reuses the VM's dispatch); on success the i64 result is loaded into `dst`,
/// and on an error/raise the helper has filled `out`, so the function returns
/// immediately.
fn emit_call(
    b: &mut FunctionBuilder,
    ctx: InstCtx<'_>,
    vars: &[Variable],
    dst: Reg,
    callee: Reg,
    args: &[Reg],
) {
    let def = ctx.handles[&callee.0];
    // A slot for the argument i64s (at least 8 bytes so a zero-arg call still
    // has a valid, if unread, pointer), plus a one-i64 slot for the result.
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
    let def_v = b.ins().iconst(types::I32, def as i64);
    let n_v = b.ins().iconst(types::I32, args.len() as i64);

    let call = b.ins().call(
        ctx.call,
        &[
            ctx.interp_ptr,
            def_v,
            args_addr,
            n_v,
            result_addr,
            ctx.out_ptr,
        ],
    );
    let ok = b.inst_results(call)[0];
    let cont = b.create_block();
    let bail = b.create_block();
    b.ins().brif(ok, cont, &[], bail, &[]);

    // The helper already wrote the error into `out`; just return.
    b.switch_to_block(bail);
    b.ins().return_(&[]);

    b.switch_to_block(cont);
    let result = b.ins().stack_load(ctx.ptr_ty, types::I64, result_slot, 0);
    b.def_var(vars[dst.0 as usize], result);
}
