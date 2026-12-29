//! Emitting a function as a standalone, position-independent code blob.
//!
//! [`Jit::emit_standalone`] compiles a *pure scalar kernel* to raw host machine
//! code callable on its own, with a natural C ABI — `extern "C" fn(args) ->
//! ret` over native scalars. The JIT's ordinary output is a VM citizen: it
//! tracks call depth, reports error locations, and reaches heap values and
//! other functions through a runtime trampoline by absolute address, so it
//! can't be lifted out. This path instead translates only the self-contained
//! core — arithmetic, bitwise and comparison ops, and branches over
//! `iN`/`uN`/`fN`/`bool`/`()` — and emits nothing that refers outside the blob.
//!
//! The result has no relocations (checked, not assumed), so it is
//! position-independent: copy the [bytes](StandaloneCode::bytes) anywhere and
//! call them. Anything outside the kernel — a heap value, a call, a cast, a
//! division (it would trap-check through the VM), a loop over a collection — is
//! rejected with [`StandaloneError`], as is a function the JIT can't compile at
//! all.

use cranelift::codegen::Context;
use cranelift::codegen::control::ControlPlane;
use cranelift::codegen::ir::Signature;
use cranelift::prelude::*;
use cranelift_native::builder as native_isa_builder;
use thiserror::Error;
use xur_bytecode::{BinOpKind, Constant, Function, InstKind, Terminator, UnOp};

use crate::analysis::{self, Analysis, NativeTy};
use crate::{FnSource, Jit, Reject};

/// Machine code for one function with its own C ABI, as
/// [`Jit::emit_standalone`] produces it.
#[derive(Clone, Debug)]
pub struct StandaloneCode {
    /// The raw host machine code, position-independent: it has no relocations,
    /// so it runs wherever it is copied.
    pub bytes: Vec<u8>,
    /// The C ABI the code exposes, as text, e.g. `extern "C" fn(i64, i64) ->
    /// i64`. The parameters are the function's own, in order.
    pub signature: String,
}

/// Why [`Jit::emit_standalone`] could not produce a standalone blob.
#[derive(Debug, Clone, Error)]
pub enum StandaloneError {
    /// The function isn't in the JIT's kernel at all, so there is nothing to
    /// emit (the interpreter would run it); the [`Reject`] says why.
    #[error("it can't be compiled at all: {0}")]
    NotCompilable(Reject),
    /// It compiles for the JIT, but stays tied to the VM, so it can't stand
    /// alone; the reason names what ties it.
    #[error("it can't be emitted as standalone code: {0}")]
    NotStandalone(&'static str),
    /// Building the host ISA failed (effectively never on a supported host).
    #[error("the host compiler could not be built: {0}")]
    Backend(&'static str),
}

impl Jit {
    /// Emits `function` as a standalone, position-independent code blob with a
    /// natural C ABI. `Err` with a
    /// [`StandaloneError`] if it is not a pure scalar kernel — a heap value, a
    /// call, a cast, a division, or a collection loop all keep it tied to the
    /// VM.
    pub fn emit_standalone(
        &mut self,
        function: &Function,
        source: &dyn FnSource,
    ) -> Result<StandaloneCode, StandaloneError> {
        let analysis =
            analysis::analyze(function, source).map_err(StandaloneError::NotCompilable)?;
        if analysis.params.iter().any(|t| t.is_heap()) {
            return Err(StandaloneError::NotStandalone("a heap parameter"));
        }
        if analysis.ret.is_heap() {
            return Err(StandaloneError::NotStandalone("a heap return value"));
        }
        if !analysis.assigned_captures.is_empty() {
            return Err(StandaloneError::NotStandalone("captured variables"));
        }

        let isa = host_isa()?;
        let mut ctx = Context::new();
        ctx.func.signature = natural_signature(&analysis, isa.default_call_conv());
        let mut builder_ctx = FunctionBuilderContext::new();
        build_standalone(
            function,
            &analysis,
            &mut ctx,
            &mut builder_ctx,
            isa.frontend_config(),
        )?;

        ctx.compile(&*isa, &mut ControlPlane::default())
            .map_err(|_| StandaloneError::NotStandalone("code generation failed"))?;
        let compiled = ctx
            .compiled_code()
            .expect("a compiled function has compiled code");
        // The portability guarantee: a relocation is an unresolved reference to
        // something outside the blob, so any at all means it isn't standalone.
        if !compiled.buffer.relocs().is_empty() {
            return Err(StandaloneError::NotStandalone(
                "an external symbol reference",
            ));
        }
        Ok(StandaloneCode {
            bytes: compiled.buffer.data().to_vec(),
            signature: signature_text(&analysis),
        })
    }
}

/// Builds `function` into `ctx.func` as a plain `(params) -> ret` function over
/// native scalars. One Cranelift variable per register (as the main JIT does),
/// so SSA and control flow fall out of def/use; a register's type comes from
/// the inference. Rejects any instruction or terminator outside the kernel.
fn build_standalone(
    function: &Function,
    analysis: &Analysis,
    ctx: &mut Context,
    builder_ctx: &mut FunctionBuilderContext,
    frontend_config: isa::TargetFrontendConfig,
) -> Result<(), StandaloneError> {
    let mut b = FunctionBuilder::new(&mut ctx.func, builder_ctx);
    let entry = b.create_block();
    let blocks: Vec<Block> = (0..function.blocks.len())
        .map(|_| b.create_block())
        .collect();
    let vars: Vec<Variable> = analysis
        .types
        .iter()
        .map(|t| b.declare_var(t.clif()))
        .collect();

    b.switch_to_block(entry);
    b.append_block_params_for_function_params(entry);
    // Define every register to a typed zero, so each is defined on the entry
    // path, then bind the parameters (registers `0..params`) from the block.
    for (&var, &ty) in vars.iter().zip(&analysis.types) {
        let zero = typed_zero(&mut b, ty);
        b.def_var(var, zero);
    }
    let params: Vec<Value> = b.block_params(entry).to_vec();
    for (&var, &arg) in vars.iter().zip(&params) {
        b.def_var(var, arg);
    }
    b.ins().jump(blocks[0], &[]);

    for (index, block) in function.blocks.iter().enumerate() {
        b.switch_to_block(blocks[index]);
        for inst in &block.insts {
            translate(&mut b, &vars, analysis, &inst.kind)?;
        }
        match &block.term {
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
            Terminator::BranchCmp {
                lhs,
                op,
                rhs,
                then,
                otherwise,
            } => {
                let c = scalar_binary(&mut b, &vars, analysis, *op, *lhs, *rhs)?;
                b.ins().brif(
                    c,
                    blocks[then.0 as usize],
                    &[],
                    blocks[otherwise.0 as usize],
                    &[],
                );
            }
            Terminator::Return(reg) => {
                let value = b.use_var(vars[reg.0 as usize]);
                b.ins().return_(&[value]);
            }
            Terminator::TryReturn(_)
            | Terminator::Next { .. }
            | Terminator::NoMatch
            | Terminator::Unreachable => {
                return Err(StandaloneError::NotStandalone(
                    "control flow outside the pure scalar kernel",
                ));
            }
        }
    }

    b.seal_all_blocks();
    b.finalize(frontend_config);
    Ok(())
}

/// Translates one in-kernel scalar instruction, or rejects it.
fn translate(
    b: &mut FunctionBuilder,
    vars: &[Variable],
    analysis: &Analysis,
    inst: &InstKind,
) -> Result<(), StandaloneError> {
    match inst {
        InstKind::Const { dst, value } => {
            let v = scalar_const(b, analysis.types[dst.0 as usize], value)?;
            b.def_var(vars[dst.0 as usize], v);
        }
        InstKind::Copy { dst, src } => {
            let v = b.use_var(vars[src.0 as usize]);
            b.def_var(vars[dst.0 as usize], v);
        }
        InstKind::Unary { dst, op, src } => {
            let s = b.use_var(vars[src.0 as usize]);
            let v = match op {
                UnOp::Neg if analysis.types[src.0 as usize].is_float() => b.ins().fneg(s),
                UnOp::Neg => b.ins().ineg(s),
                UnOp::BitNot => b.ins().bnot(s),
                UnOp::Not => {
                    let bit = b.ins().icmp_imm_u(IntCC::Equal, s, 0);
                    b.ins().uextend(types::I64, bit)
                }
            };
            b.def_var(vars[dst.0 as usize], v);
        }
        InstKind::Binary { dst, op, lhs, rhs } => {
            let v = scalar_binary(b, vars, analysis, *op, *lhs, *rhs)?;
            b.def_var(vars[dst.0 as usize], v);
        }
        // A type assertion the compiler inserts on parameters. On a native
        // scalar it is a pure no-op (the main JIT emits nothing for it too),
        // since inference has already proved the register's type. A coercing
        // one is a cast, which is outside the kernel; a heap one can't occur
        // here, as heap parameters are already rejected.
        InstKind::CheckType { value, coerce, .. } => {
            if analysis.types[value.0 as usize].is_heap() {
                return Err(StandaloneError::NotStandalone("a heap type check"));
            }
            if *coerce {
                return Err(StandaloneError::NotStandalone(
                    "a coercing type check (a cast)",
                ));
            }
        }
        // Everything else — calls, casts, heap/memory ops, iterators — would
        // reach outside the blob or trap-check through the VM.
        _ => {
            return Err(StandaloneError::NotStandalone(
                "an operation outside the pure scalar kernel",
            ));
        }
    }
    Ok(())
}

/// A native-scalar binary op, or a reject for one that would reach a helper (a
/// division, a shift, a NaN-raising float comparison). Comparisons give a 0/1
/// `i64`, as a bool register holds.
fn scalar_binary(
    b: &mut FunctionBuilder,
    vars: &[Variable],
    analysis: &Analysis,
    op: BinOpKind,
    lhs: xur_bytecode::Reg,
    rhs: xur_bytecode::Reg,
) -> Result<Value, StandaloneError> {
    let ty = analysis.types[lhs.0 as usize];
    if ty.is_heap() {
        return Err(StandaloneError::NotStandalone("a heap operand"));
    }
    let l = b.use_var(vars[lhs.0 as usize]);
    let r = b.use_var(vars[rhs.0 as usize]);
    let unsupported = StandaloneError::NotStandalone("an operator outside the pure scalar kernel");
    let value = if ty.is_float() {
        match op {
            BinOpKind::Add => b.ins().fadd(l, r),
            BinOpKind::Sub => b.ins().fsub(l, r),
            BinOpKind::Mul => b.ins().fmul(l, r),
            BinOpKind::Div => b.ins().fdiv(l, r),
            BinOpKind::Eq => {
                let bit = b.ins().fcmp(FloatCC::Equal, l, r);
                widen_bool(b, bit)
            }
            BinOpKind::Ne => {
                let bit = b.ins().fcmp(FloatCC::NotEqual, l, r);
                widen_bool(b, bit)
            }
            _ => return Err(unsupported),
        }
    } else {
        match op {
            BinOpKind::Add => b.ins().iadd(l, r),
            BinOpKind::Sub => b.ins().isub(l, r),
            BinOpKind::Mul => b.ins().imul(l, r),
            BinOpKind::BitAnd => b.ins().band(l, r),
            BinOpKind::BitOr => b.ins().bor(l, r),
            BinOpKind::BitXor => b.ins().bxor(l, r),
            BinOpKind::Eq
            | BinOpKind::Ne
            | BinOpKind::Lt
            | BinOpKind::Le
            | BinOpKind::Gt
            | BinOpKind::Ge => {
                let bit = b.ins().icmp(int_condition(op, ty.is_signed()), l, r);
                widen_bool(b, bit)
            }
            _ => return Err(unsupported),
        }
    };
    Ok(value)
}

/// Widens a Cranelift `i1` comparison result to the `i64` a bool register holds
/// (0 or 1), as the main JIT does.
fn widen_bool(b: &mut FunctionBuilder, bit: Value) -> Value {
    b.ins().uextend(types::I64, bit)
}

/// Materialises a scalar constant as a value of register type `ty`.
fn scalar_const(
    b: &mut FunctionBuilder,
    ty: NativeTy,
    value: &Constant,
) -> Result<Value, StandaloneError> {
    let value = match value {
        Constant::Unit => b.ins().iconst(types::I64, 0),
        Constant::Bool(flag) => b.ins().iconst(types::I64, i64::from(*flag)),
        Constant::Int(v) => b.ins().iconst(ty.clif(), *v),
        Constant::UInt(v) => b.ins().iconst(ty.clif(), *v as i64),
        Constant::Float(f) if ty == NativeTy::F32 => b.ins().f32const(*f as f32),
        Constant::Float(f) => b.ins().f64const(*f),
        Constant::Str(_) | Constant::Bytes(_) => {
            return Err(StandaloneError::NotStandalone("a heap constant"));
        }
    };
    Ok(value)
}

/// The Cranelift condition for an integer comparison, by signedness (the same
/// mapping the main JIT uses).
fn int_condition(op: BinOpKind, signed: bool) -> IntCC {
    match (op, signed) {
        (BinOpKind::Eq, _) => IntCC::Equal,
        (BinOpKind::Ne, _) => IntCC::NotEqual,
        (BinOpKind::Lt, true) => IntCC::SignedLessThan,
        (BinOpKind::Lt, false) => IntCC::UnsignedLessThan,
        (BinOpKind::Le, true) => IntCC::SignedLessThanOrEqual,
        (BinOpKind::Le, false) => IntCC::UnsignedLessThanOrEqual,
        (BinOpKind::Gt, true) => IntCC::SignedGreaterThan,
        (BinOpKind::Gt, false) => IntCC::UnsignedGreaterThan,
        (BinOpKind::Ge, true) => IntCC::SignedGreaterThanOrEqual,
        (BinOpKind::Ge, false) => IntCC::UnsignedGreaterThanOrEqual,
        (other, _) => unreachable!("{other:?} is not a comparison"),
    }
}

/// A typed zero of `ty`, to keep every register defined on the entry path.
fn typed_zero(b: &mut FunctionBuilder, ty: NativeTy) -> Value {
    match ty {
        NativeTy::F64 => b.ins().f64const(0.0),
        NativeTy::F32 => b.ins().f32const(0.0),
        _ => b.ins().iconst(ty.clif(), 0),
    }
}

/// The natural C signature `(params) -> ret` over the inferred scalar types.
fn natural_signature(analysis: &Analysis, call_conv: isa::CallConv) -> Signature {
    let mut sig = Signature::new(call_conv);
    for &param in &analysis.params {
        sig.params.push(AbiParam::new(param.clif()));
    }
    sig.returns.push(AbiParam::new(analysis.ret.clif()));
    sig
}

/// The C ABI the emitted code exposes, as text.
fn signature_text(analysis: &Analysis) -> String {
    let params: Vec<&str> = analysis.params.iter().map(|t| t.name()).collect();
    format!(
        "extern \"C\" fn({}) -> {}",
        params.join(", "),
        analysis.ret.name()
    )
}

/// The host ISA, position-independent, for one throwaway compile.
fn host_isa() -> Result<cranelift::codegen::isa::OwnedTargetIsa, StandaloneError> {
    let mut flags = settings::builder();
    let mut set = |name, value| {
        flags
            .set(name, value)
            .map_err(|_| StandaloneError::Backend("a setting was rejected"))
    };
    set("opt_level", "speed")?;
    // Position-independent: addressing is rip-relative, never absolute.
    set("is_pic", "true")?;
    native_isa_builder()
        .map_err(|_| StandaloneError::Backend("this host is unsupported"))?
        .finish(settings::Flags::new(flags))
        .map_err(|_| StandaloneError::Backend("the ISA could not be finished"))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use strum::IntoEnumIterator;
    use xur_bytecode::{
        BinOpKind, Block, Function, Inst, InstKind, IntKind, PrimTy, Reg, Terminator,
    };
    use xur_resolve::DefId;

    use super::*;
    use crate::{Helper, JitOptions, RtType, ValueLayout};

    struct NoFns;
    impl FnSource for NoFns {
        fn get(&self, _def: u32) -> Option<Arc<Function>> {
            None
        }
    }

    extern "C" fn helper_not_called() {
        std::process::abort();
    }

    fn jit() -> Jit {
        let symbols: Vec<(&str, *const u8)> = Helper::iter()
            .map(|helper| (helper.name(), helper_not_called as *const u8))
            .collect();
        let layout = ValueLayout {
            value_size: 16,
            value_align: 8,
            result_size: 24,
            result_align: 8,
        };
        Jit::with_options(&symbols, layout, JitOptions::default())
            .expect("the host is supported by Cranelift")
    }

    /// `fn(a: i64, b: i64) -> i64 { a + b }`, optionally with a leading call to
    /// `def 7` (which nothing provides), to make it non-standalone.
    fn add(with_call: bool) -> Function {
        let span = xur_span::Span::default();
        let i64_type = RtType::Prim(PrimTy::Int(IntKind::I64));
        let mut insts = Vec::new();
        // The parameter type assertions the compiler front-end inserts; on a
        // native scalar they are no-ops, as in the real lowered body.
        insts.push(InstKind::CheckType {
            value: Reg(0),
            ty: i64_type.clone(),
            coerce: false,
        });
        insts.push(InstKind::CheckType {
            value: Reg(1),
            ty: i64_type.clone(),
            coerce: false,
        });
        if with_call {
            insts.push(InstKind::CallStatic {
                dst: Reg(2),
                def: DefId::from_u32(7),
                args: vec![Reg(0)],
                type_args: Vec::new(),
            });
        }
        insts.push(InstKind::Binary {
            dst: Reg(2),
            op: BinOpKind::Add,
            lhs: Reg(0),
            rhs: Reg(1),
        });
        Function {
            name: "add".to_owned(),
            module: xur_resolve::ModuleIdx(0),
            captures: 0,
            params: 2,
            registers: 3,
            impl_type_param_count: 0,
            type_params: Vec::new(),
            type_param_required: Vec::new(),
            param_type_params: vec![None, None],
            param_names: vec![None, None],
            param_types: vec![Some(i64_type.clone()), Some(i64_type.clone())],
            capture_types: Vec::new(),
            assigns_captures: false,
            ret_type: Some(i64_type),
            decorators: Vec::new(),
            blocks: vec![Block {
                insts: insts.into_iter().map(|kind| Inst { kind, span }).collect(),
                term: Terminator::Return(Reg(2)),
                term_span: span,
            }],
            closures: Vec::new(),
            span,
        }
    }

    #[test]
    fn a_pure_scalar_function_emits_relocation_free_code_that_computes() {
        let code = jit()
            .emit_standalone(&add(false), &NoFns)
            .expect("a + b is a pure scalar kernel");
        assert!(!code.bytes.is_empty());
        assert_eq!(code.signature, "extern \"C\" fn(i64, i64) -> i64");

        // Acceptance already proved there are no relocations, so the bytes run
        // wherever placed: map them executable and call them.
        let add_fn = unsafe { as_fn(&code.bytes) };
        assert_eq!(add_fn(2, 40), 42);
        assert_eq!(add_fn(-5, 5), 0);
        assert_eq!(add_fn(i64::MAX, 1), i64::MIN); // wraps, like the interpreter
    }

    #[test]
    fn a_function_that_calls_out_is_not_standalone() {
        let error = jit()
            .emit_standalone(&add(true), &NoFns)
            .expect_err("a call keeps it tied to the VM");
        // A call is either rejected as outside the kernel here, or the analysis
        // already declines it (an unknown call result); either way, no blob.
        assert!(
            matches!(
                error,
                StandaloneError::NotStandalone(_) | StandaloneError::NotCompilable(_)
            ),
            "{error}"
        );
    }

    /// Copies position-independent code into an executable page and views it as
    /// `extern "C" fn(i64, i64) -> i64`. Unsafe: `bytes` must be exactly that.
    unsafe fn as_fn(bytes: &[u8]) -> extern "C" fn(i64, i64) -> i64 {
        use std::ffi::c_void;
        unsafe extern "C" {
            fn mmap(
                addr: *mut c_void,
                len: usize,
                prot: i32,
                flags: i32,
                fd: i32,
                offset: isize,
            ) -> *mut c_void;
        }
        // PROT_READ|WRITE|EXEC = 7, MAP_PRIVATE|MAP_ANONYMOUS = 0x22 (Linux).
        let page = unsafe { mmap(std::ptr::null_mut(), bytes.len().max(1), 7, 0x22, -1, 0) };
        assert!(!page.is_null() && page as isize != -1, "mmap failed");
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), page as *mut u8, bytes.len());
            std::mem::transmute::<*mut c_void, extern "C" fn(i64, i64) -> i64>(page)
        }
    }
}
