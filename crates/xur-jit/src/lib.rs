//! A JIT compiler for Xur bytecode, using Cranelift.
//!
//! The bytecode was designed for this: a [`Function`] is already a control-flow
//! graph of basic blocks over virtual registers, which is how Cranelift's IR is
//! shaped. The first cut compiles an "integer kernel" — single-block i64
//! arithmetic (see [`translate`]) — and reports [`JitError::Unsupported`] for
//! everything else, so the VM interprets whatever the JIT can't handle yet.
//!
//! Registers hold dynamically typed values, so compiled code calls back into
//! the runtime through helpers whose addresses the VM registers by name (the
//! `HELPER_*` constants). It reads parameters from, and writes its result
//! through, those helpers; only the arithmetic itself runs as native code.

mod translate;

use cranelift::prelude::*;
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{Module, default_libcall_names};
use thiserror::Error;
use xur_bytecode::Function;

/// Reads a register of the call frame as an `i64`. `fn(frame, reg) -> i64`.
pub const HELPER_REG_I64: &str = "xur_jit_reg_i64";
/// Writes `Ok(Value::int(v))` into the result slot. `fn(out, v)`.
pub const HELPER_RETURN_INT: &str = "xur_jit_return_int";
/// Writes `Err(RuntimeError::new(msg))` into the result slot, where `msg` is a
/// `&str` passed as a `(ptr, len)` pair. `fn(out, ptr, len)`. The message is a
/// `&'static str` in this crate's rodata, so its address stays valid; passing
/// it as data keeps one raise helper instead of a symbol per error.
pub const HELPER_RAISE: &str = "xur_jit_raise";
/// Like [`HELPER_RAISE`] but appends `": {n}"` to the message, for errors that
/// quote a runtime value (e.g. a bad shift amount). `fn(out, ptr, len, n)`.
pub const HELPER_RAISE_INT: &str = "xur_jit_raise_int";
/// Calls the Xur function with the given `DefId` index and `n` i64 args (from a
/// contiguous slot), reusing the VM's own dispatch. Returns 1 and writes the
/// integer result to `*result` on success; returns 0 and writes the error to
/// `*out` on failure (the compiled code then returns immediately).
/// `fn(interp, def, args, n, result, out) -> ok`.
pub const HELPER_CALL: &str = "xur_jit_call";

#[derive(Debug, Error)]
pub enum JitError {
    #[error("the JIT can't compile `{0}` yet")]
    Unsupported(String),
    #[error("couldn't set up the JIT for this machine: {0}")]
    Setup(String),
}

/// The ABI of a JIT-compiled function. The pointers are opaque (`*mut u8`)
/// because this crate can't name the VM's types: the VM passes its `Interp`,
/// the call `Frame`, and an out-slot for the `RunResult<Value>` (which the
/// compiled code fills via runtime helpers before returning).
pub type JitEntry = unsafe extern "C" fn(interp: *mut u8, frame: *mut u8, out: *mut u8);

/// Machine code for one function, plus the entry point to call it. The code
/// lives in the owning [`Jit`]'s module, so a `CompiledFn` is valid only while
/// that `Jit` is alive.
pub struct CompiledFn {
    entry: JitEntry,
}

impl CompiledFn {
    /// Wraps a raw entry point. The caller guarantees it points at code with
    /// the [`JitEntry`] ABI that stays alive as long as this `CompiledFn`.
    pub fn from_entry(entry: JitEntry) -> Self {
        Self { entry }
    }

    /// The entry point to invoke this compiled function.
    pub fn entry(&self) -> JitEntry {
        self.entry
    }
}

/// Compiles bytecode functions to machine code for the host.
pub struct Jit {
    module: JITModule,
    ctx: cranelift::codegen::Context,
    builder_ctx: FunctionBuilderContext,
    /// Makes each compiled function's symbol name unique.
    next_func: u32,
}

impl Jit {
    /// Prepares to compile for the host. `symbols` are the runtime helpers the
    /// compiled code calls, by the `HELPER_*` names, with their addresses.
    pub fn new(symbols: &[(&str, *const u8)]) -> Result<Self, JitError> {
        let mut flags = settings::builder();
        flags
            .set("use_colocated_libcalls", "false")
            .map_err(|e| JitError::Setup(e.to_string()))?;
        flags
            .set("is_pic", "false")
            .map_err(|e| JitError::Setup(e.to_string()))?;
        let isa_builder = cranelift_native::builder().map_err(|m| JitError::Setup(m.to_owned()))?;
        let isa = isa_builder
            .finish(settings::Flags::new(flags))
            .map_err(|e| JitError::Setup(e.to_string()))?;
        let mut builder = JITBuilder::with_isa(isa, default_libcall_names());
        for (name, ptr) in symbols {
            builder.symbol(*name, *ptr);
        }
        let module = JITModule::new(builder);
        let ctx = module.make_context();
        Ok(Self {
            module,
            ctx,
            builder_ctx: FunctionBuilderContext::new(),
            next_func: 0,
        })
    }

    /// Compiles `function`, or reports that it isn't in the supported kernel.
    pub fn compile(&mut self, function: &Function) -> Result<CompiledFn, JitError> {
        if !translate::is_supported(function) {
            return Err(JitError::Unsupported(function.name.clone()));
        }
        let unique = self.next_func;
        self.next_func += 1;
        let func_id = translate::build(
            function,
            &mut self.ctx,
            &mut self.builder_ctx,
            &mut self.module,
            unique,
        )?;
        self.module
            .define_function(func_id, &mut self.ctx)
            .map_err(|e| JitError::Setup(e.to_string()))?;
        self.module.clear_context(&mut self.ctx);
        self.module
            .finalize_definitions()
            .map_err(|e| JitError::Setup(e.to_string()))?;
        let code = self.module.get_finalized_function(func_id);
        // SAFETY: `code` points at a finalized function compiled with the
        // `JitEntry` ABI; it stays valid while `self.module` lives.
        let entry = unsafe { std::mem::transmute::<*const u8, JitEntry>(code) };
        Ok(CompiledFn::from_entry(entry))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use xur_bytecode::{Block, Constant, Inst, InstKind, IntKind, PrimTy, Reg, RtType, Terminator};

    fn i64_type() -> RtType {
        RtType::Prim(PrimTy::Int(IntKind::I64))
    }

    /// A `Function` with `params` i64 params, `registers` registers, and one
    /// block of `insts` returning `ret`.
    fn int_fn(params: u32, registers: u32, insts: Vec<InstKind>, ret: Reg) -> Function {
        let span = xur_span::Span::default();
        Function {
            name: "test".to_owned(),
            module: xur_resolve::ModuleIdx(0),
            captures: 0,
            params,
            registers,
            impl_type_param_count: 0,
            type_params: Vec::new(),
            type_param_required: Vec::new(),
            param_type_params: vec![None; params as usize],
            param_names: vec![None; params as usize],
            param_types: vec![Some(i64_type()); params as usize],
            ret_type: Some(i64_type()),
            decorators: Vec::new(),
            blocks: vec![Block {
                insts: insts.into_iter().map(|kind| Inst { kind, span }).collect(),
                term: Terminator::Return(ret),
                term_span: span,
            }],
            closures: Vec::new(),
            span,
        }
    }

    // Test helpers mimicking the VM's ABI over a plain `[i64]` register array.
    extern "C" fn test_reg_i64(frame: *mut u8, reg: u32) -> i64 {
        unsafe { *(frame as *const i64).add(reg as usize) }
    }
    extern "C" fn test_return_int(out: *mut u8, v: i64) {
        unsafe { *(out as *mut i64) = v }
    }
    // Raise helpers aren't exercised by these arithmetic tests (the error path
    // is proven against a real `RunResult` in `xur-vm`); they only need to exist
    // as symbols so a function containing div/rem/shift links.
    extern "C" fn test_raise(_out: *mut u8, _ptr: *const u8, _len: usize) {}
    extern "C" fn test_raise_int(_out: *mut u8, _ptr: *const u8, _len: usize, _n: i64) {}

    fn jit() -> Jit {
        Jit::new(&[
            (HELPER_REG_I64, test_reg_i64 as *const u8),
            (HELPER_RETURN_INT, test_return_int as *const u8),
            (HELPER_RAISE, test_raise as *const u8),
            (HELPER_RAISE_INT, test_raise_int as *const u8),
        ])
        .expect("the host is supported by Cranelift")
    }

    /// Compiles `function` and runs it over `regs`, returning what it returned.
    fn run(jit: &mut Jit, function: &Function, mut regs: Vec<i64>) -> i64 {
        let compiled = jit.compile(function).expect("compiles");
        let entry = compiled.entry();
        let mut out: i64 = 0;
        // SAFETY: the test helpers match the ABI; `regs`/`out` outlive the call.
        unsafe {
            entry(
                std::ptr::null_mut(),
                regs.as_mut_ptr().cast(),
                std::ptr::from_mut(&mut out).cast(),
            );
        }
        out
    }

    #[test]
    fn compiles_and_runs_integer_arithmetic() {
        use xur_bytecode::BinOpKind::*;
        let mut jit = jit();

        // fn(a, b) -> a + b * 2   (r2 = b*2; r3 = a+r2; return r3)
        let f = int_fn(
            2,
            5,
            vec![
                InstKind::Const {
                    dst: Reg(4),
                    value: Constant::Int(2),
                },
                InstKind::Binary {
                    dst: Reg(2),
                    op: Mul,
                    lhs: Reg(1),
                    rhs: Reg(4),
                },
                InstKind::Binary {
                    dst: Reg(3),
                    op: Add,
                    lhs: Reg(0),
                    rhs: Reg(2),
                },
            ],
            Reg(3),
        );
        assert_eq!(run(&mut jit, &f, vec![10, 16, 0, 0, 0]), 42);

        // Wrapping: i64::MAX + 1 == i64::MIN.
        let add = int_fn(
            2,
            3,
            vec![InstKind::Binary {
                dst: Reg(2),
                op: Add,
                lhs: Reg(0),
                rhs: Reg(1),
            }],
            Reg(2),
        );
        assert_eq!(run(&mut jit, &add, vec![i64::MAX, 1, 0]), i64::MIN);
    }

    /// `fn(a, b) -> a <op> b` over registers 0,1 → 2.
    fn binop_fn(op: xur_bytecode::BinOpKind) -> Function {
        int_fn(
            2,
            3,
            vec![InstKind::Binary {
                dst: Reg(2),
                op,
                lhs: Reg(0),
                rhs: Reg(1),
            }],
            Reg(2),
        )
    }

    #[test]
    fn compiles_division_and_remainder() {
        use xur_bytecode::BinOpKind::{Div, Rem};
        let mut jit = jit();
        let div = binop_fn(Div);
        let rem = binop_fn(Rem);
        assert_eq!(run(&mut jit, &div, vec![17, 5, 0]), 3);
        assert_eq!(run(&mut jit, &rem, vec![17, 5, 0]), 2);
        assert_eq!(run(&mut jit, &div, vec![-17, 5, 0]), -3); // truncates toward zero
        assert_eq!(run(&mut jit, &rem, vec![-17, 5, 0]), -2);
        // `i64::MIN / -1` wraps to `i64::MIN` (and `% -1` to 0) rather than
        // trapping, matching the interpreter.
        assert_eq!(run(&mut jit, &div, vec![i64::MIN, -1, 0]), i64::MIN);
        assert_eq!(run(&mut jit, &rem, vec![i64::MIN, -1, 0]), 0);
    }

    #[test]
    fn compiles_shifts_with_count_masking() {
        use xur_bytecode::BinOpKind::{Shl, Shr};
        let mut jit = jit();
        let shl = binop_fn(Shl);
        let shr = binop_fn(Shr);
        assert_eq!(run(&mut jit, &shl, vec![1, 4, 0]), 16);
        // The count is masked modulo 64: `1 << 64` is `1 << 0`.
        assert_eq!(run(&mut jit, &shl, vec![1, 64, 0]), 1);
        assert_eq!(run(&mut jit, &shl, vec![1, 65, 0]), 2);
        // `>>` is arithmetic for signed i64 (sign-extends).
        assert_eq!(run(&mut jit, &shr, vec![-8, 1, 0]), -4);
        assert_eq!(run(&mut jit, &shr, vec![256, 2, 0]), 64);
    }

    #[test]
    fn an_empty_function_is_unsupported() {
        let mut jit = Jit::new(&[]).expect("the host is supported by Cranelift");
        let function = Function {
            name: "f".to_owned(),
            module: xur_resolve::ModuleIdx(0),
            captures: 0,
            params: 0,
            registers: 0,
            impl_type_param_count: 0,
            type_params: Vec::new(),
            type_param_required: Vec::new(),
            param_type_params: Vec::new(),
            param_names: Vec::new(),
            param_types: Vec::new(),
            ret_type: None,
            decorators: Vec::new(),
            blocks: Vec::new(),
            closures: Vec::new(),
            span: xur_span::Span::default(),
        };
        assert_eq!(
            jit.compile(&function).err().map(|e| e.to_string()),
            Some("the JIT can't compile `f` yet".to_owned())
        );
    }
}
