//! Translating xur bytecode to Cranelift IR.
//!
//! The supported subset is an "integer kernel": functions whose registers all
//! hold `i64` (or booleans represented as `0`/`1` i64s), built from constants,
//! copies, integer add/sub/mul/bitwise ops, comparisons, and control flow
//! (`goto`/`branch`/`return`) across any number of blocks. That already covers
//! tight integer loops. Trapping ops (div/rem), shifts, calls, and anything
//! touching heap values make [`is_supported`] return false and the VM
//! interprets the function instead.
//!
//! Registers live as native Cranelift variables (the frontend builds the SSA
//! form); params are loaded from the VM's register file through a runtime
//! helper, and the result is boxed back through another.

use cranelift::codegen::ir::UserFuncName;
use cranelift::prelude::*;
use cranelift_jit::JITModule;
use cranelift_module::{Linkage, Module};
use xur_bytecode::{
    BinOpKind, Constant, Function, InstKind, IntKind, PrimTy, RtType, Terminator, UnOp,
};

use crate::{HELPER_REG_I64, HELPER_RETURN_INT, JitError};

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
        // Non-trapping integer ops and comparisons. Div/Rem (trap on zero) and
        // shifts (count masking) are left for a later pass; `And`/`Or` are not
        // emitted as `Binary` (they lower to branches).
        InstKind::Binary { op, .. } => matches!(
            op,
            BinOpKind::Add
                | BinOpKind::Sub
                | BinOpKind::Mul
                | BinOpKind::BitAnd
                | BinOpKind::BitOr
                | BinOpKind::BitXor
                | BinOpKind::Eq
                | BinOpKind::Ne
                | BinOpKind::Lt
                | BinOpKind::Le
                | BinOpKind::Gt
                | BinOpKind::Ge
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
        let reg_ref = module.declare_func_in_func(reg_id, b.func);
        let ret_ref = module.declare_func_in_func(ret_id, b.func);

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

        for (bytecode_block, &clir_block) in function.blocks.iter().zip(&blocks) {
            b.switch_to_block(clir_block);
            for inst in &bytecode_block.insts {
                translate_inst(&mut b, &inst.kind, &vars);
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

fn translate_inst(b: &mut FunctionBuilder, kind: &InstKind, vars: &[Variable]) {
    match kind {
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
