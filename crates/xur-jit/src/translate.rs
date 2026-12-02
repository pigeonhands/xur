//! Translating xur bytecode to Cranelift IR.
//!
//! The first cut is a conservative "integer kernel": a single basic block of
//! i64 arithmetic that returns an i64, with no calls, control flow, or trapping
//! ops (division). Anything outside it makes [`is_supported`] return false and
//! the VM interprets the function instead. Registers proved to hold i64 live as
//! native Cranelift variables; params are loaded from the VM's register file
//! through a runtime helper, and the result is boxed back through another.

use cranelift::codegen::ir::UserFuncName;
use cranelift::prelude::*;
use cranelift_jit::JITModule;
use cranelift_module::{Linkage, Module};
use xur_bytecode::{BinOpKind, Constant, Function, InstKind, RtType, Terminator, UnOp};

use crate::{HELPER_REG_I64, HELPER_RETURN_INT, JitError};

/// Whether every instruction, register and type of `function` is in the
/// integer kernel this translator handles.
pub(crate) fn is_supported(function: &Function) -> bool {
    // No closures or generics in the first cut.
    if function.captures != 0 || !function.type_params.is_empty() {
        return false;
    }
    // Every parameter must be a plain `i64` (so a register is unambiguously a
    // native i64 and no width conversion is needed).
    if (function.params as usize) != function.param_types.len()
        || !function.param_types.iter().all(|t| is_i64(t.as_ref()))
    {
        return false;
    }
    // A single block ending in `return`, with only kernel instructions.
    function.blocks.len() == 1
        && matches!(function.blocks[0].term, Terminator::Return(_))
        && function.blocks[0]
            .insts
            .iter()
            .all(|inst| inst_supported(&inst.kind))
}

fn is_i64(ty: Option<&RtType>) -> bool {
    matches!(ty, Some(RtType::Int { name, .. }) if *name == "i64")
}

fn inst_supported(kind: &InstKind) -> bool {
    match kind {
        InstKind::Const {
            value: Constant::Int(_),
            ..
        }
        | InstKind::Copy { .. } => true,
        // A `check` of the already-known i64 type is a no-op for us.
        InstKind::CheckType {
            ty: RtType::Int { name, .. },
            coerce: false,
            ..
        } => *name == "i64",
        InstKind::Unary {
            op: UnOp::Neg | UnOp::BitNot,
            ..
        } => true,
        // Only the non-trapping, width-preserving integer ops. Div/Rem (trap on
        // zero) and shifts (count masking) are left for a later pass.
        InstKind::Binary { op, .. } => matches!(
            op,
            BinOpKind::Add
                | BinOpKind::Sub
                | BinOpKind::Mul
                | BinOpKind::BitAnd
                | BinOpKind::BitOr
                | BinOpKind::BitXor
        ),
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

    ctx.func.signature = sig;
    ctx.func.name = UserFuncName::user(0, func_id.as_u32());

    {
        let mut b = FunctionBuilder::new(&mut ctx.func, builder_ctx);
        let entry = b.create_block();
        b.switch_to_block(entry);
        b.append_block_params_for_function_params(entry);
        let frame_ptr = b.block_params(entry)[1];
        let out_ptr = b.block_params(entry)[2];

        let reg_ref = module.declare_func_in_func(reg_id, b.func);
        let ret_ref = module.declare_func_in_func(ret_id, b.func);

        // One native i64 variable per register, in register order.
        let vars: Vec<Variable> = (0..function.registers as usize)
            .map(|_| b.declare_var(types::I64))
            .collect();

        // Load each parameter from the VM register file (captures are 0 here, so
        // params occupy registers 0..params).
        for (i, &var) in vars.iter().take(function.params as usize).enumerate() {
            let idx = b.ins().iconst(types::I32, i as i64);
            let call = b.ins().call(reg_ref, &[frame_ptr, idx]);
            let val = b.inst_results(call)[0];
            b.def_var(var, val);
        }

        let block = &function.blocks[0];
        for inst in &block.insts {
            translate_inst(&mut b, &inst.kind, &vars);
        }
        let Terminator::Return(reg) = block.term else {
            unreachable!("is_supported checked for a single Return block");
        };
        let result = b.use_var(vars[reg.0 as usize]);
        b.ins().call(ret_ref, &[out_ptr, result]);
        b.ins().return_(&[]);

        b.seal_all_blocks();
        let frontend_config = module.target_config();
        b.finalize(frontend_config);
    }

    Ok(func_id)
}

fn translate_inst(b: &mut FunctionBuilder, kind: &InstKind, vars: &[Variable]) {
    match kind {
        InstKind::Const {
            dst,
            value: Constant::Int(n),
        } => {
            let v = b.ins().iconst(types::I64, *n);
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
                _ => unreachable!("is_supported restricts the ops"),
            };
            b.def_var(vars[dst.0 as usize], v);
        }
        _ => unreachable!("is_supported restricts the instructions"),
    }
}
