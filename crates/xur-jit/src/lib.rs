//! A JIT compiler for Xur bytecode, using Cranelift.
//!
//! The bytecode was designed for this: a [`Function`] is already a control-flow
//! graph of basic blocks over virtual registers, which is how Cranelift's IR is
//! shaped. It compiles an "integer kernel" — all-i64 functions of arithmetic,
//! comparisons, control flow, and **direct calls** — and reports
//! [`JitError::Unsupported`] for everything else, so the VM interprets whatever
//! the JIT can't handle.
//!
//! Compilation is **group-wide**: [`Jit::compile_group`] starts from an entry
//! function and pulls in the transitive set of compilable functions it calls
//! directly (via a [`FnSource`]), so calls between them become direct native
//! calls with no VM re-entry. A call to a function that isn't compilable falls
//! back to the runtime trampoline. See [`analysis`] for the kernel/type check
//! and [`codegen`] for the two-entry (wrapper + inner) codegen and the
//! runtime-helper ABI (`HELPER_*`).

mod analysis;
mod codegen;
mod loops;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use cranelift::prelude::*;
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{Module, default_libcall_names};
use thiserror::Error;
use xur_bytecode::Function;

/// Reads a register's integer as its raw `i64` bit pattern (the value for `i64`
/// and narrower, the low 64 bits for `u64`/`usize`); the compiled code narrows
/// it to the parameter's width. `fn(frame, reg) -> i64`.
pub const HELPER_REG_I64: &str = "xur_jit_reg_i64";
/// Reads a register of the call frame as an `f64`. `fn(frame, reg) -> f64`.
pub const HELPER_REG_F64: &str = "xur_jit_reg_f64";
/// Writes `Ok(Value::Int(..))` into the result slot, built from `bits` (the
/// result sign/zero-extended to i64) at `byte_width` ∈ {1,2,4,8} and `signed`.
/// `fn(out, bits, byte_width, signed)`.
pub const HELPER_RETURN_INT: &str = "xur_jit_return_int";
/// Writes `Ok(Value::float(v))` (an f64) into the result slot. `fn(out, v)`.
pub const HELPER_RETURN_FLOAT: &str = "xur_jit_return_float";
/// Writes `Ok(Value::Float(FloatValue::F32(v)))` into the result slot.
/// `fn(out, v)`.
pub const HELPER_RETURN_F32: &str = "xur_jit_return_f32";
/// Writes `Err(RuntimeError::new(msg))` into the result slot, where `msg` is a
/// `&str` passed as a `(ptr, len)` pair. `fn(out, ptr, len)`. The message is a
/// `&'static str` in this crate's rodata, so its address stays valid; passing
/// it as data keeps one raise helper instead of a symbol per error.
pub const HELPER_RAISE: &str = "xur_jit_raise";
/// Like [`HELPER_RAISE`] but appends `": {n}"` to the message, for errors that
/// quote a runtime value (e.g. a bad shift amount). `fn(out, ptr, len, n)`.
pub const HELPER_RAISE_INT: &str = "xur_jit_raise_int";
/// Calls the Xur function with the given `DefId` index and `n` args, reusing
/// the VM's own dispatch, for callees not in the compiled group. Each `args`
/// cell is an 8-byte value — an integer sign/zero-extended to i64, or an f64 as
/// its IEEE bits — and `kinds[i]` is arg `i`'s native kind tag (see
/// `NativeTy::tag`), so the right `Value` is rebuilt; `result_kind` is the kind
/// the caller expects back. Returns 1 and writes the result's bits to `*result`
/// on success; returns 0 and writes the error to `*out` on failure.
/// `fn(interp, def, args, n, kinds, result, result_kind, out) -> ok`.
pub const HELPER_CALL: &str = "xur_jit_call";
/// Rounds an `f64` half away from zero (Rust `f64::round`, which the `Float`
/// builtin uses). A helper because Cranelift's `nearest` rounds half to even.
/// `fn(f64) -> f64`.
pub const HELPER_FROUND: &str = "xur_jit_fround";
/// The floating-point remainder `a % b` (Rust `f64::rem`, matching the
/// interpreter: `% 0.0` is `NaN`, no raise). A helper because Cranelift has no
/// native `frem`. `fn(f64, f64) -> f64`.
pub const HELPER_FREM: &str = "xur_jit_frem";
/// Enters a compiled activation: bumps the recursion-depth counter, or (on
/// overflow) writes the "nested too deep" error to `err_out` and returns 0.
/// `fn(interp, err_out) -> ok`.
pub const HELPER_ENTER: &str = "xur_jit_enter";
/// Leaves a compiled activation: drops the recursion-depth counter. `fn(interp)`.
pub const HELPER_EXIT: &str = "xur_jit_exit";

/// Supplies the bytecode of functions the JIT may pull into a compile group, by
/// their `DefId` index. `None` means a call to that function must go through the
/// trampoline (it is native, `#[jit(never)]`, missing, or otherwise off-limits).
pub trait FnSource {
    fn get(&self, def: u32) -> Option<Arc<Function>>;
}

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

    /// Compiles the group of functions reachable from `entry` through direct
    /// calls, as far as they stay in the supported kernel, and returns a
    /// [`CompiledFn`] (the uniform wrapper entry) for each. Calls between group
    /// members are direct native calls; a call out of the group falls back to
    /// the trampoline. Reports [`JitError::Unsupported`] if `entry` itself isn't
    /// compilable (so the VM caches that and interprets it).
    ///
    /// The returned entries all live in this `Jit`'s module and are valid only
    /// while it is alive; the VM should cache every one (so a later call to any
    /// group member reuses it rather than recompiling).
    pub fn compile_group(
        &mut self,
        entry: u32,
        source: &dyn FnSource,
    ) -> Result<Vec<(u32, CompiledFn)>, JitError> {
        let group = collect_group(entry, source)?;
        // Hold the bodies for the whole compile (the source borrow ends here).
        let members: Vec<(u32, Arc<Function>)> = group
            .iter()
            .map(|&def| {
                (
                    def,
                    source
                        .get(def)
                        .expect("collect_group kept only fetchable fns"),
                )
            })
            .collect();

        // Analyse each member once (its structural/type check already passed in
        // `collect_group`, so this is `Some`).
        let analyses: Vec<analysis::Analysis> = members
            .iter()
            .map(|(_, f)| {
                analysis::analyze(f, source).expect("collect_group kept only supported fns")
            })
            .collect();

        // Declare every member's inner + wrapper up front, so a member's inner
        // can reference the others' inner ids for direct calls.
        let mut inner_ids: HashMap<u32, cranelift_module::FuncId> = HashMap::new();
        let mut wrapper_ids: HashMap<u32, cranelift_module::FuncId> = HashMap::new();
        for ((def, _), analysis) in members.iter().zip(&analyses) {
            let unique = self.next_func;
            self.next_func += 1;
            let (inner_id, wrapper_id) =
                codegen::declare_member(&mut self.module, *def, unique, analysis)?;
            inner_ids.insert(*def, inner_id);
            wrapper_ids.insert(*def, wrapper_id);
        }

        // Define each member's inner, then its wrapper.
        for ((def, function), analysis) in members.iter().zip(&analyses) {
            codegen::build_inner(
                function,
                inner_ids[def],
                &inner_ids,
                analysis,
                &mut self.ctx,
                &mut self.builder_ctx,
                &mut self.module,
            )?;
            codegen::build_wrapper(
                inner_ids[def],
                wrapper_ids[def],
                analysis,
                &mut self.ctx,
                &mut self.builder_ctx,
                &mut self.module,
            )?;
        }

        self.module
            .finalize_definitions()
            .map_err(|e| JitError::Setup(e.to_string()))?;

        let compiled = members
            .iter()
            .map(|(def, _)| {
                let code = self.module.get_finalized_function(wrapper_ids[def]);
                // SAFETY: `code` points at a finalized wrapper compiled with the
                // `JitEntry` ABI; it stays valid while `self.module` lives.
                let entry = unsafe { std::mem::transmute::<*const u8, JitEntry>(code) };
                (*def, CompiledFn::from_entry(entry))
            })
            .collect();
        Ok(compiled)
    }
}

/// Collects the compile group: `entry` plus the transitive set of functions it
/// reaches through direct calls that are themselves compilable. A callee that
/// can't be fetched or isn't in the kernel is left out (its call sites use the
/// trampoline). Errors only if `entry` itself isn't compilable.
fn collect_group(entry: u32, source: &dyn FnSource) -> Result<Vec<u32>, JitError> {
    let mut group = Vec::new();
    let mut seen = HashSet::new();
    let mut work = vec![entry];
    while let Some(def) = work.pop() {
        if !seen.insert(def) {
            continue;
        }
        let Some(function) = source.get(def) else {
            if def == entry {
                return Err(JitError::Unsupported(format!("function #{entry}")));
            }
            continue;
        };
        if !analysis::is_supported(&function, source) {
            if def == entry {
                return Err(JitError::Unsupported(function.name.clone()));
            }
            continue;
        }
        for callee in analysis::direct_callees(&function) {
            if !seen.contains(&callee) {
                work.push(callee);
            }
        }
        group.push(def);
    }
    Ok(group)
}

#[cfg(test)]
mod tests {
    use super::*;
    use xur_bytecode::{Block, Constant, Inst, InstKind, IntKind, PrimTy, Reg, RtType, Terminator};

    fn i64_type() -> RtType {
        RtType::Prim(PrimTy::Int(IntKind::I64))
    }

    /// Serves a fixed set of functions by `DefId` index to `compile_group`.
    struct TestFns(HashMap<u32, Arc<Function>>);
    impl FnSource for TestFns {
        fn get(&self, def: u32) -> Option<Arc<Function>> {
            self.0.get(&def).cloned()
        }
    }

    /// A `Function` with `params` i64 params, `registers` registers, and one
    /// block of `insts` returning `ret`.
    fn int_fn(params: u32, registers: u32, insts: Vec<InstKind>, ret: Reg) -> Arc<Function> {
        let span = xur_span::Span::default();
        Arc::new(Function {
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
        })
    }

    // Test helpers mimicking the VM's ABI over a plain `[i64]` register array.
    // The wrapper reads params from the "frame" and writes the result to "out".
    extern "C" fn test_reg_i64(frame: *mut u8, reg: u32) -> i64 {
        unsafe { *(frame as *const i64).add(reg as usize) }
    }
    extern "C" fn test_return_int(out: *mut u8, bits: i64, _byte_width: u32, _signed: u8) {
        unsafe { *(out as *mut i64) = bits }
    }
    // These arithmetic tests never hit the error path (proven against a real
    // `RunResult` in `xur-vm`) and pass a null interp, so the raise/enter/exit
    // stubs must not touch their pointers; `enter` returns 1 so the body runs.
    extern "C" fn test_raise(_out: *mut u8, _ptr: *const u8, _len: usize) {}
    extern "C" fn test_raise_int(_out: *mut u8, _ptr: *const u8, _len: usize, _n: i64) {}
    extern "C" fn test_enter(_interp: *mut u8, _err_out: *mut u8) -> u8 {
        1
    }
    extern "C" fn test_exit(_interp: *mut u8) {}

    fn jit() -> Jit {
        Jit::new(&[
            (HELPER_REG_I64, test_reg_i64 as *const u8),
            (HELPER_RETURN_INT, test_return_int as *const u8),
            (HELPER_RAISE, test_raise as *const u8),
            (HELPER_RAISE_INT, test_raise_int as *const u8),
            (HELPER_ENTER, test_enter as *const u8),
            (HELPER_EXIT, test_exit as *const u8),
        ])
        .expect("the host is supported by Cranelift")
    }

    /// Compiles `function` (as a one-member group, def index 0) and runs it over
    /// `regs`, returning what it returned.
    fn run(jit: &mut Jit, function: &Arc<Function>, mut regs: Vec<i64>) -> i64 {
        let source = TestFns(HashMap::from([(0u32, Arc::clone(function))]));
        let compiled = jit.compile_group(0, &source).expect("compiles");
        let entry = compiled
            .into_iter()
            .find(|(def, _)| *def == 0)
            .expect("the entry is compiled")
            .1
            .entry();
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
    fn binop_fn(op: xur_bytecode::BinOpKind) -> Arc<Function> {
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
    fn an_int_abs_intrinsic_is_unsupported() {
        // `i64::abs` raises on overflow, so it is not a kernel intrinsic: a
        // `MethodCall` to it makes the function uncompilable (it falls back).
        // `f64` intrinsics (to_float/sqrt/…) are covered by the xur-vm e2e
        // tests, which can exercise the real f64 ABI.
        let mut jit = jit();
        let f = int_fn(
            1,
            2,
            vec![InstKind::MethodCall {
                dst: Reg(1),
                receiver: Reg(0),
                method: xur_span::Symbol::intern("abs"),
                args: Vec::new(),
            }],
            Reg(1),
        );
        let source = TestFns(HashMap::from([(0u32, f)]));
        assert!(jit.compile_group(0, &source).is_err());
    }

    #[test]
    fn an_empty_function_is_unsupported() {
        let mut jit = Jit::new(&[]).expect("the host is supported by Cranelift");
        let function = Arc::new(Function {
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
        });
        let source = TestFns(HashMap::from([(0u32, function)]));
        assert_eq!(
            jit.compile_group(0, &source).err().map(|e| e.to_string()),
            Some("the JIT can't compile `f` yet".to_owned())
        );
    }
}
