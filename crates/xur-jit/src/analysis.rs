//! Deciding whether a function is in the JIT's kernel and what native type
//! every register holds.
//!
//! [`analyze`] runs the structural checks (kernel instructions/terminators),
//! infers each register's [`NativeTy`] by fixpoint, and enforces the type-level
//! rules. Direct calls arrive as `CallStatic` (the callee is a `DefId`), so no
//! handle-register inference is needed. Its [`Analysis`] result is reused by the
//! code generator (`codegen`), so nothing there re-derives types.

use std::collections::{HashMap, HashSet};

use cranelift::prelude::*;
use xur_bytecode::{
    BinOpKind, Constant, FloatKind, Function, InstKind, IntKind, PrimTy, Reg, RtType, Terminator,
    UnOp,
};

use crate::FnSource;
use crate::loops::{RangeLoops, recognize_range_loops};
use crate::reject::{Reject, variant_name};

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
    /// The unit value `()`. Held as a `0` `i64` in registers, like a `Bool`,
    /// and boxed/unboxed as `Value::Unit` at the VM boundary. Only `==`/`!=`
    /// apply to it natively.
    Unit,
    /// An opaque heap `Value` (string, list, struct, …) the kernel never
    /// inspects natively. In increment B1 it is always a `*const Value`
    /// **borrowed** from the live call frame; its only use is as the receiver or
    /// an argument of a method call, which the VM dispatches. Held as a pointer
    /// (`i64`, host pointer width).
    Heap,
}

impl NativeTy {
    /// The Cranelift type a register of this native type lives in.
    pub(crate) fn clif(self) -> Type {
        match self {
            NativeTy::I8 | NativeTy::U8 => types::I8,
            NativeTy::I16 | NativeTy::U16 => types::I16,
            NativeTy::I32 | NativeTy::U32 => types::I32,
            NativeTy::I64 | NativeTy::U64 | NativeTy::Bool | NativeTy::Unit | NativeTy::Heap => {
                types::I64
            }
            NativeTy::F32 => types::F32,
            NativeTy::F64 => types::F64,
        }
    }

    /// The xur name of this representation, for [`Reject`] messages.
    pub(crate) fn name(self) -> &'static str {
        match self {
            NativeTy::I8 => "i8",
            NativeTy::I16 => "i16",
            NativeTy::I32 => "i32",
            NativeTy::I64 => "i64",
            NativeTy::U8 => "u8",
            NativeTy::U16 => "u16",
            NativeTy::U32 => "u32",
            NativeTy::U64 => "u64",
            NativeTy::F32 => "f32",
            NativeTy::F64 => "f64",
            NativeTy::Bool => "bool",
            NativeTy::Unit => "()",
            NativeTy::Heap => "a heap value",
        }
    }

    /// The type of `-x` for an `x` of this type: the signed integer of the same
    /// width for an unsigned one, otherwise unchanged.
    pub(crate) fn negated(self) -> NativeTy {
        match self {
            NativeTy::U8 => NativeTy::I8,
            NativeTy::U16 => NativeTy::I16,
            NativeTy::U32 => NativeTy::I32,
            NativeTy::U64 => NativeTy::I64,
            NativeTy::I8
            | NativeTy::I16
            | NativeTy::I32
            | NativeTy::I64
            | NativeTy::F32
            | NativeTy::F64
            | NativeTy::Bool
            | NativeTy::Unit
            | NativeTy::Heap => self,
        }
    }

    /// Whether this is an integer type (not a float, bool, unit or heap value).
    pub(crate) fn is_integer(self) -> bool {
        matches!(
            self,
            NativeTy::I8
                | NativeTy::I16
                | NativeTy::I32
                | NativeTy::I64
                | NativeTy::U8
                | NativeTy::U16
                | NativeTy::U32
                | NativeTy::U64
        )
    }

    /// Whether the integer `value` is in this integer type's range.
    pub(crate) fn holds(self, value: i64) -> bool {
        let value = i128::from(value);
        let bits = u32::from(self.bits());
        if self.is_signed() {
            let max = (1i128 << (bits - 1)) - 1;
            (-max - 1..=max).contains(&value)
        } else {
            (0..=(1i128 << bits) - 1).contains(&value)
        }
    }

    /// Whether every value of this type is an `i64` too: a signed integer,
    /// or an unsigned one narrower than 64 bits.
    pub(crate) fn widens_to_i64(self) -> bool {
        self.is_integer() && (self.is_signed() || self.bits() < 64)
    }

    pub(crate) fn is_heap(self) -> bool {
        matches!(self, NativeTy::Heap)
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
            NativeTy::I64
            | NativeTy::U64
            | NativeTy::F64
            | NativeTy::Bool
            | NativeTy::Unit
            | NativeTy::Heap => 64,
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
            NativeTy::Heap => 11,
            NativeTy::Unit => 12,
        }
    }
}

/// A stable tag for an integer kind, carried to the VM's `raise_cast` helper so
/// The native type of an integer kind. `isize`/`usize` are the host pointer
/// width (64-bit; the JIT only runs on the host); their exact kind isn't
/// preserved in the register — width-8 results box as I64/U64, which matches the
/// interpreter's own arithmetic (its `int_arith` fast path has no isize/usize
/// arms, so they fall to `wrap(.., 8)` = I64/U64).
pub(crate) fn int_native_ty(k: IntKind) -> NativeTy {
    match k {
        IntKind::I8 => NativeTy::I8,
        IntKind::I16 => NativeTy::I16,
        IntKind::I32 => NativeTy::I32,
        IntKind::I64 | IntKind::Isize => NativeTy::I64,
        IntKind::U8 => NativeTy::U8,
        IntKind::U16 => NativeTy::U16,
        IntKind::U32 => NativeTy::U32,
        IntKind::U64 | IntKind::Usize => NativeTy::U64,
    }
}

/// Whether a `check` of a heap value against `ty` is made by calling the
/// VM: every heap type but those a check may coerce into, a struct or enum
/// (from an untyped record) and `record` (from a struct), which the kernel
/// doesn't check.
pub(crate) fn checks_heap_type(ty: &RtType) -> bool {
    native_ty(ty) == Some(NativeTy::Heap)
        && !matches!(ty, RtType::Adt { .. } | RtType::Prim(PrimTy::Record))
}

/// The native type of an `RtType` the kernel can hold, or `None` for anything
/// else (strings, heap types, raw pointers — all unsupported).
pub(crate) fn native_ty(ty: &RtType) -> Option<NativeTy> {
    match ty {
        RtType::Prim(PrimTy::Int(k)) => Some(int_native_ty(*k)),
        RtType::Prim(PrimTy::Float(FloatKind::F64)) => Some(NativeTy::F64),
        RtType::Prim(PrimTy::Float(FloatKind::F32)) => Some(NativeTy::F32),
        // A boolean is a 0/1 i64 in registers but its own native type, so it
        // boxes/unboxes as `Value::Bool` at the VM boundary.
        RtType::Prim(PrimTy::Bool) => Some(NativeTy::Bool),
        RtType::Unit => Some(NativeTy::Unit),
        // Heap values: the kernel holds them opaquely (as a borrowed pointer in
        // B1) and only passes them to method-call dispatch.
        RtType::Prim(PrimTy::Str | PrimTy::Bytes | PrimTy::Map | PrimTy::Record | PrimTy::Type)
        | RtType::Tuple(_)
        | RtType::List(_)
        | RtType::Adt { .. }
        | RtType::Native { .. }
        | RtType::Fn { .. } => Some(NativeTy::Heap),
        // `*T` raw pointers and `_`/type params (`Any`) aren't handled.
        RtType::Ptr | RtType::Any => None,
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
pub(crate) fn numeric_intrinsic(recv: NativeTy, method: &str) -> Option<NativeTy> {
    match (recv, method) {
        (NativeTy::I64, "to_float") => Some(NativeTy::F64),
        (NativeTy::F64, "to_int") => Some(NativeTy::I64),
        (NativeTy::F64, "floor" | "ceil" | "round" | "abs" | "sqrt") => Some(NativeTy::F64),
        _ => None,
    }
}

/// A recognised `as` cast: the register `src` whose value is converted to the
/// integer kind `target`, landing in the `Copy`'s (fresh) dst register. See
/// [`find_casts`]; the dst is pinned to `target`'s native type and the `Copy`
/// is lowered as a checked conversion.
#[derive(Clone, Copy)]
pub(crate) struct Cast {
    pub(crate) src: Reg,
    pub(crate) target: IntKind,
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
    /// Spill-slot index for each register that holds an *owned* heap `Value`
    /// (produced by a heap-result method call or a string literal); `None` for a
    /// register that is native or a *borrowed* heap value (a param). Owned slots
    /// live in a native spill area and are dropped on every exit (see codegen).
    pub(crate) heap_slots: Vec<Option<u32>>,
    /// How many owned-heap spill slots the function needs (`<= 64`; the liveness
    /// mask is a `u64`).
    pub(crate) n_heap_slots: u32,
    /// Recognised int→int `as` casts, keyed by the (fresh) dst register they
    /// land in. The dst is typed as the cast's target and its defining `Copy` is
    /// lowered as a checked conversion (see [`find_casts`] and codegen).
    pub(crate) casts: HashMap<u32, Cast>,
    /// Where the compiled code checks parameter types (see
    /// [`crate::param_checks`]).
    pub(crate) param_checks: crate::param_checks::ParamChecks,
    /// The captured variables this closure body assigns, in register order.
    /// When there are any, its compiled code takes the frame it was called
    /// with and stores them back into it on every exit (an error included);
    /// the caller writes the frame's captures back to the closure, as after an
    /// interpreted call.
    pub(crate) assigned_captures: Vec<u32>,
    /// The `i64` registers holding untyped integers (see `untyped_ints`),
    /// boxed as untyped when they leave native code.
    pub(crate) untyped_ints: HashSet<usize>,
    /// Whether the function, written without `-> T`, returns an untyped
    /// integer.
    pub(crate) returns_untyped: bool,
}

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
fn call_result_ty(def: u32, source: &dyn FnSource) -> Result<NativeTy, Reject> {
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
            let callee = crate::devirtualize::prepare(callee, source, &[]);
            match inferred_return(def, &callee, source) {
                InferredReturn::Native { ret, .. } => Ok(ret),
                _ if returns_unit(&callee) => Ok(NativeTy::Unit),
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
fn call_returns_untyped(def: u32, source: &dyn FnSource) -> bool {
    let Some(callee) = source.signature(def) else {
        return false;
    };
    if callee.ret_type.is_some() || !callee.type_params.is_empty() {
        return false;
    }
    let callee = crate::devirtualize::prepare(callee, source, &[]);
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
enum InferredReturn {
    /// It compiles, returning this native type (an untyped integer, if
    /// `untyped`).
    Native { ret: NativeTy, untyped: bool },
    /// It can't compile, so it always runs in the VM.
    Uncompilable,
    /// It is already being inferred: a recursive call.
    InProgress,
}

/// The native type `function` (the body of `def`) returns, from its own
/// analysis.
fn inferred_return(def: u32, function: &Function, source: &dyn FnSource) -> InferredReturn {
    let entered = INFERRING_RETURN.with(|stack| {
        let mut stack = stack.borrow_mut();
        if stack.contains(&def) {
            return false;
        }
        stack.push(def);
        true
    });
    if !entered {
        return InferredReturn::InProgress;
    }
    let ret = match analyze(function, source) {
        Ok(analysis) => InferredReturn::Native {
            ret: analysis.ret,
            untyped: analysis.returns_untyped,
        },
        Err(_) => InferredReturn::Uncompilable,
    };
    INFERRING_RETURN.with(|stack| stack.borrow_mut().pop());
    ret
}

/// The native type a parameter declared as `ty` is held in. A type parameter
/// (`x: T`, lowered as no type) is held as `Heap`: a heap register is a whole
/// `Value` slot, so it holds whatever the caller passes, an int included, as
/// long as no native operation uses it (one that does pins the register to a
/// native type, and the conflict rejects the function). `None` for a declared
/// type the JIT can't hold (a raw pointer, unit).
fn param_native_ty(ty: Option<&RtType>) -> Option<NativeTy> {
    match ty {
        None | Some(RtType::Any) => Some(NativeTy::Heap),
        // The wrapper has no loader for a `()` argument (and one is rare).
        Some(RtType::Unit) => None,
        Some(ty) => native_ty(ty),
    }
}

/// Whether every `return` in `function` returns a `()` literal, as a body with
/// no tail value lowers (`r = (); return r`). Used to type a call to a
/// function declared without `-> T`, whose result is otherwise unknown:
/// `fn f() { 5 }` returns 5, but `fn f() { g(); }` returns `()`.
fn returns_unit(function: &Function) -> bool {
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
fn signature_types_from(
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

/// Analyses `function` for compilation, or returns `None` if it isn't in the
/// kernel. Checks the structural shape (kernel instructions/terminators),
/// infers every register's native type, and enforces the type-level rules:
/// operands of a binary op share a type, and `f64` only appears in the ops it
/// supports. `f64` values may cross calls (args and results), so a float-using
/// function may call and be called.
pub(crate) fn analyze(function: &Function, source: &dyn FnSource) -> Result<Analysis, Reject> {
    analyze_with_captures(function, source, &[], &[])
}

/// [`analyze`] for a closure body, whose `capture_types` are the types its
/// captured values are guaranteed to have (`None` for a heap value of any
/// type). A closure's inputs are its captures (registers `0..captures`)
/// followed by its parameters. `untyped_int_inputs` are the inputs the VM
/// observed holding untyped integers: they take their type from their uses,
/// as a literal does.
pub(crate) fn analyze_with_captures(
    function: &Function,
    source: &dyn FnSource,
    capture_types: &[Option<RtType>],
    untyped_int_inputs: &[u32],
) -> Result<Analysis, Reject> {
    let untyped_inputs: HashSet<usize> = untyped_int_inputs.iter().map(|&r| r as usize).collect();
    let captures: Vec<NativeTy> = capture_types
        .iter()
        .map(|ty| ty.as_ref().and_then(native_ty).unwrap_or(NativeTy::Heap))
        .collect();
    let captures = captures.as_slice();
    if function.captures as usize != captures.len() {
        return Err(Reject::Closure);
    }
    // A capture assigned in the body is written back to the closure after the
    // call (see `Analysis::writes_captures`).
    let assigned_captures: HashSet<usize> = function
        .blocks
        .iter()
        .flat_map(|block| &block.insts)
        .flat_map(|inst| crate::static_types::defined_registers(&inst.kind))
        .filter(|&reg| reg < captures.len())
        .collect();
    if (function.params as usize) != function.param_types.len() {
        return Err(Reject::ParamCount);
    }
    // Every parameter must have a native type (an int, float, bool or heap
    // value; a type parameter is heap).
    for (index, ty) in function.param_types.iter().enumerate() {
        if param_native_ty(ty.as_ref()).is_none() {
            return Err(Reject::UntypedParam { index });
        }
    }
    if function.blocks.is_empty() {
        return Err(Reject::NoBody);
    }
    // Fold integer-range `for` loops into native counters. The recognised
    // `Range`/`IterStart` instructions and `Next` terminators are then allowed
    // (and skipped by the per-instruction check); any that aren't part of a
    // clean recognised loop fail the checks below, so the function falls back.
    let range_loops = recognize_range_loops(function);
    for (bi, block) in function.blocks.iter().enumerate() {
        // A `Next` is allowed either as a folded range loop or as a general
        // collection loop (the `iter`'s type is checked below).
        let term_ok = matches!(
            block.term,
            Terminator::Goto(_)
                | Terminator::Branch { .. }
                | Terminator::BranchCmp { .. }
                | Terminator::Return(_)
                // `value?`: returns the propagated error after recording the
                // `?` location, exactly like the interpreter.
                | Terminator::TryReturn(_)
                | Terminator::Next { .. }
                // A failed match and dead-code tails: both raise a catchable
                // runtime error (see codegen), matching the interpreter.
                | Terminator::NoMatch
                | Terminator::Unreachable
        );
        if !term_ok {
            return Err(Reject::Terminator(variant_name(&block.term)));
        }
        for (ii, inst) in block.insts.iter().enumerate() {
            if range_loops.consumed.contains(&(bi, ii)) {
                continue; // a folded `Range`/`IterStart`
            }
            if !inst_supported(&inst.kind) {
                return Err(Reject::Instruction(variant_name(&inst.kind)));
            }
        }
    }
    let casts = find_casts(function);
    let inferred = register_types(
        function,
        source,
        &casts,
        captures,
        capture_types,
        &untyped_inputs,
    )?;
    // An untyped input used with a narrower integer would take its type at
    // that operation, range-checked, which the compiled code doesn't do.
    for &input in &untyped_inputs {
        if let Some(ty) = inferred[input].filter(|&ty| ty != NativeTy::I64) {
            return Err(Reject::UntypedIntInput {
                register: input as u32,
                ty: ty.name(),
            });
        }
    }
    // An integer literal is a number whatever its uses say: one typed `()` or
    // `bool` (a `return 1` beside a `()` return) would compile to the wrong
    // value.
    for inst in function.blocks.iter().flat_map(|block| &block.insts) {
        if let InstKind::Const {
            dst,
            value: Constant::Int(_),
        } = &inst.kind
            && let Some(ty @ (NativeTy::Unit | NativeTy::Bool)) = inferred[dst.0 as usize]
        {
            return Err(Reject::TypeConflict {
                register: dst.0,
                first: "an integer",
                second: ty.name(),
            });
        }
    }

    // A method call's result register that inference couldn't pin to a native
    // type is an *owned heap value*: it's used only as a receiver/arg (no native
    // use to type it), or it's dead. Mark such registers `Heap`, then propagate
    // `Heap` across `Copy`s (a `let u = <heap expr>` lowers to a copy whose
    // source is the untyped method result) to a fixpoint. Everything still
    // untyped is dead native state; default it to `i64`.
    let mut resolved = inferred;
    for block in &function.blocks {
        for inst in &block.insts {
            let producer_dst = match &inst.kind {
                InstKind::MethodCall { dst, .. }
                | InstKind::Call { dst, .. }
                | InstKind::Field { dst, .. }
                // An item loaded as a value: a function/constructor/module/
                // native-function value is heap; a numeric constant is pinned
                // native by its uses.
                | InstKind::Def { dst, .. }
                | InstKind::Index { dst, .. }
                // A projection's element may be heap (a tuple/variant/list field
                // that is a string/struct/…); if no native use pinned it, it is
                // an owned heap value.
                | InstKind::Project { dst, .. } => Some(dst),
                // The `?` test's unwrapped `inner` may be heap (the `#[try]`
                // variant's payload); if no native use pinned it, it is owned
                // heap. (Its `dst` flag is already pinned `Bool`.)
                InstKind::IsTryUnwrap { inner, .. } => Some(inner),
                // A non-loop range is a `Value::range`; a folded loop range's
                // dst is a native counter, not a heap value, so exclude it.
                InstKind::Range { dst, .. }
                    if !range_loops.iterable_to_iter.contains_key(&dst.0) =>
                {
                    Some(dst)
                }
                // A collection iterator (non-folded `IterStart`) is a
                // `Value::iterator` — always a heap value.
                InstKind::IterStart { dst, .. } if !range_loops.by_iter.contains_key(&dst.0) => {
                    Some(dst)
                }
                _ => None,
            };
            if let Some(dst) = producer_dst
                && resolved[dst.0 as usize].is_none()
            {
                resolved[dst.0 as usize] = Some(NativeTy::Heap);
            }
        }
        // A collection loop binds its `item` in the `Next` terminator. If no use
        // pinned a native type, default it to `Heap` — sound for any element
        // (a native element would have been pinned by its uses).
        if let Terminator::Next { iter, item, .. } = &block.term
            && !range_loops.by_iter.contains_key(&iter.0)
            && resolved[item.0 as usize].is_none()
        {
            resolved[item.0 as usize] = Some(NativeTy::Heap);
        }
    }
    // Spread those defaults to the registers that must share a type with
    // them and are still untyped: a `Copy`'s two sides, a binary operator's
    // operands (`w.len() > 10` compares the literal with a heap result), an
    // arithmetic result, and a fused compare's operands.
    loop {
        let mut changed = false;
        let mut share = |a: usize, b: usize| match (resolved[a], resolved[b]) {
            (Some(NativeTy::Heap), None) => {
                resolved[b] = Some(NativeTy::Heap);
                changed = true;
            }
            (None, Some(NativeTy::Heap)) => {
                resolved[a] = Some(NativeTy::Heap);
                changed = true;
            }
            _ => {}
        };
        for block in &function.blocks {
            for inst in &block.insts {
                match &inst.kind {
                    InstKind::Copy { dst, src } => share(dst.0 as usize, src.0 as usize),
                    InstKind::Binary { dst, op, lhs, rhs } => {
                        share(lhs.0 as usize, rhs.0 as usize);
                        if !is_comparison(*op) {
                            share(dst.0 as usize, lhs.0 as usize);
                            share(dst.0 as usize, rhs.0 as usize);
                        }
                    }
                    _ => {}
                }
            }
            if let Terminator::BranchCmp { lhs, rhs, .. } = &block.term {
                share(lhs.0 as usize, rhs.0 as usize);
            }
        }
        if !changed {
            break;
        }
    }
    let types: Vec<NativeTy> = resolved
        .iter()
        .map(|t| t.unwrap_or(NativeTy::I64))
        .collect();

    // Type-level checks over every operation.
    for block in &function.blocks {
        for inst in &block.insts {
            match &inst.kind {
                InstKind::Binary { op, lhs, rhs, .. } => {
                    // Binary operands must share a native type (no mixing). An
                    // integer literal has its operand's type, as when
                    // interpreted (it is untyped until it meets one).
                    let (lt, rt) = (types[lhs.0 as usize], types[rhs.0 as usize]);
                    if lt != rt {
                        return Err(Reject::MixedOperands {
                            lhs: lt.name(),
                            rhs: rt.name(),
                        });
                    }
                    // A heap operator (string/list `+`, a heap comparison, …)
                    // dispatches to the VM's `binary` (which also raises the
                    // exact error for an unsupported combo), so any op is fine;
                    // the float checks below don't apply.
                    if lt.is_heap() {
                        continue;
                    }
                    // `()` only compares equal to itself.
                    if lt == NativeTy::Unit && !matches!(op, BinOpKind::Eq | BinOpKind::Ne) {
                        return Err(Reject::UnitOp(variant_name(op)));
                    }
                    if lt.is_float() && !float_binop_ok(*op) {
                        return Err(Reject::FloatOp(variant_name(op)));
                    }
                    // Float `%` uses an f64 helper; f32 `%` would need f32
                    // rounding, so it falls back for now.
                    if lt == NativeTy::F32 && *op == BinOpKind::Rem {
                        return Err(Reject::FloatOp("f32 %".to_owned()));
                    }
                }
                InstKind::Unary { op, src, .. } => {
                    // `~`/`!` are int-only; `-` works on either.
                    if matches!(op, UnOp::BitNot | UnOp::Not) && types[src.0 as usize].is_float() {
                        return Err(Reject::FloatOp(variant_name(op)));
                    }
                }
                InstKind::Field { base, .. } => {
                    // A field read dispatches to the VM with `base` as a borrowed
                    // `*const Value`; a native scalar has no `*const Value` to
                    // pass (and no fields), so bail unless `base` is heap.
                    if !types[base.0 as usize].is_heap() {
                        return Err(Reject::ScalarBase("a field read"));
                    }
                }
                InstKind::Index { base, .. } => {
                    // Like `Field`: the base must be a heap collection. The index
                    // operand can be any type the trampoline marshals (an int, a
                    // range, a heap map key), so it needs no constraint here.
                    if !types[base.0 as usize].is_heap() {
                        return Err(Reject::ScalarBase("an index read"));
                    }
                }
                InstKind::SetIndex { base, .. } => {
                    // The base must be a heap collection; index and value are any
                    // marshalled type.
                    if !types[base.0 as usize].is_heap() {
                        return Err(Reject::ScalarBase("an index assignment"));
                    }
                }
                InstKind::SetField { base, .. } => {
                    // The base must be a heap struct; the value is any marshalled
                    // type.
                    if !types[base.0 as usize].is_heap() {
                        return Err(Reject::ScalarBase("a field assignment"));
                    }
                }
                InstKind::Call { callee, .. } => {
                    // The callee is a closure/fn value — a heap value.
                    if !types[callee.0 as usize].is_heap() {
                        return Err(Reject::ScalarBase("a call"));
                    }
                }
                InstKind::IsCtor { value, .. }
                | InstKind::IsTuple { value, .. }
                | InstKind::IsList { value, .. }
                | InstKind::IsRecord { value, .. }
                | InstKind::RecordArity { value, .. }
                | InstKind::IsTryUnwrap { value, .. }
                | InstKind::Project { value, .. } => {
                    // A pattern-match predicate tests, and a projection reads
                    // from, a borrowed `*const Value`; a native scalar has none
                    // to pass, so the value must be heap. (A native scalar is
                    // matched by `BranchCmp`, not a predicate, and has no
                    // positional fields.)
                    if !types[value.0 as usize].is_heap() {
                        return Err(Reject::ScalarBase("a pattern test"));
                    }
                }
                InstKind::IterStart { dst, iterable }
                    if !range_loops.by_iter.contains_key(&dst.0) =>
                {
                    // A collection iterator's source must be a heap value.
                    if !types[iterable.0 as usize].is_heap() {
                        return Err(Reject::ScalarBase("a loop"));
                    }
                }
                InstKind::Range {
                    dst, start, end, ..
                } if !range_loops.iterable_to_iter.contains_key(&dst.0) => {
                    // A non-loop range's bounds (if present) must be native
                    // integers — the VM's `Range` holds `Option<i64>`.
                    for bound in [start, end].into_iter().flatten() {
                        let t = types[bound.0 as usize];
                        if t.is_heap() || t.is_float() {
                            return Err(Reject::RangeBound);
                        }
                    }
                }
                InstKind::CheckType { value, ty, coerce } => {
                    if casts.contains_key(&value.0) {
                        // A recognised `as` cast: the checked conversion is
                        // emitted at the preceding `Copy`, so this is a no-op.
                        // The target width may differ from the source's.
                    } else if types[value.0 as usize].is_heap() && *coerce {
                        // An `as` on a heap value may make a new one (`xs as
                        // [u8]` copies), which the kernel has nowhere to put.
                        return Err(Reject::HeapCoercion);
                    } else if native_ty(ty) != Some(types[value.0 as usize]) {
                        // Otherwise a `check` is a no-op only if the target
                        // matches the register's native type; a real coercion we
                        // don't model falls back.
                        return Err(Reject::Coercion);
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
            return Err(Reject::MixedOperands {
                lhs: types[lhs.0 as usize].name(),
                rhs: types[rhs.0 as usize].name(),
            });
        }
        // A collection loop's `iter` must be a heap `Value::iterator`.
        if let Terminator::Next { iter, .. } = &block.term
            && !range_loops.by_iter.contains_key(&iter.0)
            && !types[iter.0 as usize].is_heap()
        {
            return Err(Reject::ScalarBase("a loop"));
        }
    }
    // A range loop yields i64 items whatever its bounds' width (`0..count`
    // with a `u16` count counts in i64), so its item must be i64 and each
    // bound an integer that widens to i64 exactly. A float range raises at
    // runtime and a u64 bound may not fit, so those stay interpreted.
    for lp in range_loops.by_iter.values() {
        if !types[lp.start.0 as usize].widens_to_i64()
            || !types[lp.end.0 as usize].widens_to_i64()
            || types[lp.item.0 as usize] != NativeTy::I64
        {
            return Err(Reject::RangeLoopType);
        }
    }
    let (params, ret) = signature_types_from(function, &types, captures);
    // A heap *return* (`-> str`) is compiled: the inner clones the returned
    // register's `Value` into the result slot (which is the wrapper's `out`,
    // passed in as the inner's `err_out`) and the wrapper skips its boxing step
    // (see codegen). The returned register is a heap register, so the
    // heap-register check below guarantees it is an owned slot or a borrowed
    // param — either way a valid `*const Value` to clone. A direct call to such
    // a function gives it a result slot of its own and moves the value out of
    // it (see codegen's `emit_call`).

    // Classify every heap register and give each *owned* one a spill slot.
    // Owned = produced by a heap-result method call, a string literal, or a
    // `Copy` of another heap value (a `let` binding — the copy clones, so each
    // owned register holds an independent `Value`). Owned slots live in the
    // native spill area and are dropped on exit. A heap *param* is borrowed (a
    // `*const Value` into the frame) and gets no slot. Any other heap register
    // is a producer we don't handle — fall back below.
    let mut heap_slots: Vec<Option<u32>> = vec![None; types.len()];
    let mut n_heap_slots: u32 = 0;
    for block in &function.blocks {
        for inst in &block.insts {
            let owned_dst = match &inst.kind {
                InstKind::MethodCall { dst, .. } if types[dst.0 as usize].is_heap() => Some(dst.0),
                // A dynamic call whose result is a heap value.
                InstKind::Call { dst, .. } if types[dst.0 as usize].is_heap() => Some(dst.0),
                // A direct call whose result is a heap value.
                InstKind::CallStatic { dst, .. } if types[dst.0 as usize].is_heap() => Some(dst.0),
                InstKind::Copy { dst, .. } if types[dst.0 as usize].is_heap() => Some(dst.0),
                // A heap-result binary operator (string/list `+` concatenation).
                InstKind::Binary { dst, .. } if types[dst.0 as usize].is_heap() => Some(dst.0),
                // A heap-result field read (a field that is a string/struct):
                // `Interp::field` returns an owned clone.
                InstKind::Field { dst, .. } if types[dst.0 as usize].is_heap() => Some(dst.0),
                // A heap-result `Def` (a function/constructor/module/native
                // function value, or a heap constant): the VM builds the owned
                // `Value`.
                InstKind::Def { dst, .. } if types[dst.0 as usize].is_heap() => Some(dst.0),
                // A heap-result index read (a list/string element, a slice):
                // the VM's `index` returns an owned clone.
                InstKind::Index { dst, .. } if types[dst.0 as usize].is_heap() => Some(dst.0),
                // A heap-result projection (a tuple/variant/list field that is
                // itself a string/struct/…): `project` returns an owned clone.
                InstKind::Project { dst, .. } if types[dst.0 as usize].is_heap() => Some(dst.0),
                // A heap `?`-inner (the `#[try]` payload is a string/struct/…):
                // `is_try_unwrap` stores an owned clone into the inner's slot.
                InstKind::IsTryUnwrap { inner, .. } if types[inner.0 as usize].is_heap() => {
                    Some(inner.0)
                }
                // A collection literal is a freshly-built owned heap value.
                InstKind::List { dst, .. }
                | InstKind::Tuple { dst, .. }
                | InstKind::Map { dst, .. } => Some(dst.0),
                // An ADT literal `ctor(fields…)` is a freshly-built owned value.
                InstKind::Adt { dst, .. } => Some(dst.0),
                // A record literal / native record is a freshly-built owned value.
                InstKind::RecordLit { dst, .. } | InstKind::Record { dst, .. } => Some(dst.0),
                // A closure is a freshly-built owned heap value.
                InstKind::Closure { dst, .. } => Some(dst.0),
                // A non-loop range is a freshly-built `Value::range`; a folded
                // loop range's dst is a native counter (not heap), so excluded.
                InstKind::Range { dst, .. } if types[dst.0 as usize].is_heap() => Some(dst.0),
                // A collection iterator is a freshly-built `Value::iterator`
                // held across the loop; a folded range iterator is not heap.
                InstKind::IterStart { dst, .. } if types[dst.0 as usize].is_heap() => Some(dst.0),
                // A field assignment stores the updated struct into dst's slot;
                // when dst == base this promotes a mutated struct (a param gets
                // a clone-initialised slot at entry).
                InstKind::SetField { dst, .. } => Some(dst.0),
                InstKind::Const {
                    dst,
                    value: Constant::Str(_) | Constant::Bytes(_),
                } => Some(dst.0),
                // A scalar literal whose register holds heap values (`id == 1`
                // with an untyped `id`) is built as an owned `Value`.
                InstKind::Const {
                    dst,
                    value:
                        Constant::Unit | Constant::Bool(_) | Constant::Int(_) | Constant::Float(_),
                } if types[dst.0 as usize].is_heap() => Some(dst.0),
                _ => None,
            };
            if let Some(d) = owned_dst
                && heap_slots[d as usize].is_none()
            {
                heap_slots[d as usize] = Some(n_heap_slots);
                n_heap_slots += 1;
            }
        }
        // A collection loop's `item`, when it is a heap value, is owned: the
        // `Next` helper stores each element into its slot (dropping the prior).
        if let Terminator::Next { iter, item, .. } = &block.term
            && !range_loops.by_iter.contains_key(&iter.0)
            && types[item.0 as usize].is_heap()
            && heap_slots[item.0 as usize].is_none()
        {
            heap_slots[item.0 as usize] = Some(n_heap_slots);
            n_heap_slots += 1;
        }
    }
    // The liveness mask is a `u64`.
    if n_heap_slots > 64 {
        return Err(Reject::TooManyHeapValues);
    }
    // Every heap register must now be an unassigned input (borrowed) or an
    // owned slot; a `Copy`-produced one was already rejected above, so anything
    // else is an unhandled producer. An assigned capture is owned: its slot is
    // filled with a clone of the capture at entry, as for a mutated param.
    for (r, t) in types.iter().enumerate() {
        let borrowed = r < inputs(function) && !assigned_captures.contains(&r);
        if t.is_heap() && !borrowed && heap_slots[r].is_none() {
            return Err(Reject::UnownedHeapValue { register: r as u32 });
        }
    }

    // Every recognised cast must convert *from* a native integer. A non-integer
    // source (an `f64 as i32` float→int cast, or a `bool`/heap source) isn't a
    // checked int retag — xur's `as` raises on it, so leave it to the
    // interpreter by bailing the whole function.
    for cast in casts.values() {
        let src = types[cast.src.0 as usize];
        if src.is_float() || src.is_heap() || matches!(src, NativeTy::Bool | NativeTy::Unit) {
            return Err(Reject::CastSource(src.name()));
        }
    }

    // An integer literal must fit the type it's inferred as: `300` passed to a
    // `u8` parameter raises when interpreted, so leave that to the interpreter.
    for inst in function.blocks.iter().flat_map(|block| &block.insts) {
        if let InstKind::Const {
            dst,
            value: Constant::Int(value),
        } = &inst.kind
        {
            let ty = types[dst.0 as usize];
            if ty.is_integer() && !ty.holds(*value) {
                return Err(Reject::LiteralOutOfRange {
                    value: *value,
                    ty: ty.name(),
                });
            }
        }
    }

    let untyped_ints =
        crate::untyped_ints::untyped_int_registers(function, &types, &untyped_inputs, |def| {
            call_returns_untyped(def, source)
        });
    // A function without `-> T` returns its value as it is, untyped or not;
    // the compiled code boxes every return one way.
    let returns_untyped = if function.ret_type.is_none() {
        let returned: Vec<bool> = function
            .blocks
            .iter()
            .filter_map(|block| match block.term {
                Terminator::Return(reg) | Terminator::TryReturn(reg) => {
                    Some(untyped_ints.contains(&(reg.0 as usize)))
                }
                _ => None,
            })
            .collect();
        if returned.iter().any(|&u| u) && !returned.iter().all(|&u| u) {
            return Err(Reject::MixedIntReturn);
        }
        returned.first().copied().unwrap_or(false)
    } else {
        false
    };

    let param_checks = crate::param_checks::plan(function, source, &types, capture_types);
    Ok(Analysis {
        types,
        params,
        ret,
        range_loops,
        heap_slots,
        n_heap_slots,
        casts,
        param_checks,
        assigned_captures: {
            let mut assigned: Vec<u32> = assigned_captures.iter().map(|&r| r as u32).collect();
            assigned.sort_unstable();
            assigned
        },
        untyped_ints,
        returns_untyped,
    })
}

/// Infers each register's native type by a bidirectional fixpoint. Types flow
/// forward from the seeds (params, constants, call results) and *backward* from
/// uses — a binary op's operands share a type, a `Return`ed register is the
/// function's return type, a branch condition is a `bool`, a call argument is
/// the callee's parameter type. The backward flow is what types a general
/// method call's result (whose type the JIT otherwise doesn't know): it is
/// pinned by how the result is used. Returns `None` on a type conflict; a
/// register that never gets a type stays `None` (dead, or — for a method result
/// — a heap/unused result the caller [`analyze`] then rejects).
fn register_types(
    function: &Function,
    source: &dyn FnSource,
    casts: &HashMap<u32, Cast>,
    captures: &[NativeTy],
    capture_types: &[Option<RtType>],
    untyped_inputs: &HashSet<usize>,
) -> Result<Vec<Option<NativeTy>>, Reject> {
    let n = function.registers as usize;
    let mut types: Vec<Option<NativeTy>> = vec![None; n];
    for (reg, ty) in captures.iter().enumerate() {
        types[reg] = Some(*ty);
    }
    for (index, ty) in function.param_types.iter().enumerate() {
        types[captures.len() + index] =
            Some(param_native_ty(ty.as_ref()).ok_or(Reject::UntypedParam { index })?);
    }
    // An untyped integer input starts with no type, like a literal.
    for &input in untyped_inputs {
        types[input] = None;
    }
    let ret_native = function.ret_type.as_ref().and_then(native_ty);
    // Each callee's result type, worked out once: an untyped callee's comes
    // from analysing it, which the fixpoint loop below would otherwise repeat.
    let mut call_results: HashMap<u32, Result<NativeTy, Reject>> = HashMap::new();
    let first_return = function.blocks.iter().find_map(|block| match block.term {
        Terminator::Return(reg) | Terminator::TryReturn(reg) => Some(reg.0 as usize),
        _ => None,
    });

    // The declared native param types of a callee, for typing a call's args.
    let param_native = |def: u32, i: usize| -> Option<NativeTy> {
        source
            .signature(def)?
            .param_types
            .get(i)?
            .as_ref()
            .and_then(native_ty)
    };

    // A field or index read takes the type its struct or list declares.
    let declared = crate::static_types::declared_types(function, source, capture_types);

    // Registers holding only a float or bool literal (their sole definition).
    // Such a literal compared with, or combined with, a heap value becomes a
    // heap value itself (`x == 0.5` with an untyped `x`), built as the same
    // `Value` the interpreter would build.
    let scalar_literals = literal_registers(function, |c| {
        matches!(c, Constant::Float(_) | Constant::Bool(_))
    });

    loop {
        let mut changed = false;
        // Set `types[reg] = ty`, or signal a conflict. Written as a macro so
        // each use can early-return the conflict from `register_types`.
        macro_rules! unify {
            ($reg:expr, $ty:expr) => {{
                let (reg, ty) = ($reg, $ty);
                match types[reg] {
                    Some(existing) if existing != ty => {
                        return Err(Reject::TypeConflict {
                            register: reg as u32,
                            first: existing.name(),
                            second: ty.name(),
                        });
                    }
                    Some(_) => {}
                    None => {
                        types[reg] = Some(ty);
                        changed = true;
                    }
                }
            }};
        }
        // Propagate a known type between two registers that must share one.
        macro_rules! equate {
            ($a:expr, $b:expr) => {{
                let (a, b) = ($a, $b);
                if let Some(t) = types[a] {
                    unify!(b, t);
                }
                if let Some(t) = types[b] {
                    unify!(a, t);
                }
            }};
        }
        for block in &function.blocks {
            for inst in &block.insts {
                match &inst.kind {
                    InstKind::Field { dst, .. } | InstKind::Index { dst, .. } => {
                        if let Some(ty) = declared[dst.0 as usize].as_ref().and_then(native_ty) {
                            unify!(dst.0 as usize, ty);
                        }
                    }
                    // A literal already made a heap value (below) stays one.
                    InstKind::Const { dst, .. }
                        if types[dst.0 as usize] == Some(NativeTy::Heap) => {}
                    InstKind::Const { dst, value } => match value {
                        Constant::Float(_) => unify!(dst.0 as usize, NativeTy::F64),
                        Constant::Bool(_) => unify!(dst.0 as usize, NativeTy::Bool),
                        // An integer literal has no width of its own: it adopts
                        // the width of whatever it is combined with (through the
                        // `equate!`s above), defaulting to i64 only when nothing
                        // constrains it. This lets `n + 1` compile when `n` is
                        // u64/usize or a narrow int, not just i64 — the literal
                        // picks up the operand's type instead of conflicting
                        // with it as a fixed i64 would.
                        Constant::Int(_) => {}
                        // A literal above `i64::MAX` is a typed `u64` value,
                        // which `inst_supported` leaves to the interpreter.
                        Constant::UInt(_) => {}
                        // Unit is a dead placeholder (clif i64), never read.
                        Constant::Unit => unify!(dst.0 as usize, NativeTy::Unit),
                        // String and bytes literals are owned heap values.
                        Constant::Str(_) | Constant::Bytes(_) => {
                            unify!(dst.0 as usize, NativeTy::Heap)
                        }
                    },
                    InstKind::Copy { dst, src } => {
                        if let Some(cast) = casts.get(&dst.0) {
                            // The dst of an `as` cast: pin it to the cast's
                            // target integer type. Do NOT equate it with `src`
                            // — the two differ in width/sign, and the `Copy` is
                            // lowered as a checked conversion, not a move. `src`
                            // is typed by whatever produced it.
                            unify!(dst.0 as usize, int_native_ty(cast.target));
                        } else {
                            equate!(dst.0 as usize, src.0 as usize);
                        }
                    }
                    InstKind::Unary { dst, op, src } => match op {
                        // `!` is a logical negation: both the result and the
                        // operand are bools (xur's `!` is defined on `bool`
                        // only). Pinning the source too means a non-bool source
                        // surfaces as a type conflict (the function then falls
                        // back, as the interpreter would raise), and a method
                        // result feeding `!x` marshals as a bool cell rather
                        // than defaulting to i64. `~` keeps the operand's type;
                        // `-` keeps its width but is always signed (negating a
                        // `u8` gives an `i8`, as the interpreter does).
                        UnOp::Not => {
                            unify!(dst.0 as usize, NativeTy::Bool);
                            unify!(src.0 as usize, NativeTy::Bool);
                        }
                        UnOp::BitNot => equate!(dst.0 as usize, src.0 as usize),
                        UnOp::Neg => match types[src.0 as usize] {
                            Some(operand) => unify!(dst.0 as usize, operand.negated()),
                            // An operand typed only by the result (`-5` as an
                            // `i8`): take the result's type.
                            None => equate!(dst.0 as usize, src.0 as usize),
                        },
                    },
                    InstKind::Binary { dst, op, lhs, rhs } => {
                        // A float/bool literal beside a heap operand is a heap
                        // value too, rather than a conflict.
                        for (literal, other) in [(rhs, lhs), (lhs, rhs)] {
                            let literal = literal.0 as usize;
                            if scalar_literals.contains(&literal)
                                && types[other.0 as usize] == Some(NativeTy::Heap)
                                && types[literal] != Some(NativeTy::Heap)
                            {
                                types[literal] = Some(NativeTy::Heap);
                                changed = true;
                            }
                        }
                        // Operands always share a type.
                        equate!(lhs.0 as usize, rhs.0 as usize);
                        if is_comparison(*op) {
                            unify!(dst.0 as usize, NativeTy::Bool);
                        } else {
                            // Arithmetic/bitwise: result shares the operand type.
                            equate!(dst.0 as usize, lhs.0 as usize);
                            equate!(dst.0 as usize, rhs.0 as usize);
                        }
                    }
                    // A call's result takes the callee's declared return native
                    // type; its args take the callee's param types.
                    InstKind::CallStatic { dst, def, args, .. } => {
                        let result = call_results
                            .entry(def.as_u32())
                            .or_insert_with(|| call_result_ty(def.as_u32(), source))
                            .clone()?;
                        unify!(dst.0 as usize, result);
                        for (i, arg) in args.iter().enumerate() {
                            if let Some(t) = param_native(def.as_u32(), i) {
                                unify!(arg.0 as usize, t);
                            }
                        }
                    }
                    // A numeric intrinsic (`to_float`/`sqrt`/…) has a known
                    // result type, as does a method written in xur on a
                    // receiver of known struct or enum type (its declared
                    // return type, from `static_types`). Any other method's
                    // result type is pinned by how the result is used (the
                    // backward rules above), not known here.
                    InstKind::MethodCall {
                        dst,
                        receiver,
                        method,
                        args,
                        type_args: _,
                    } => {
                        if let Some(ty) = declared[dst.0 as usize].as_ref().and_then(native_ty) {
                            unify!(dst.0 as usize, ty);
                        } else if args.is_empty()
                            && let Some(recv) = types[receiver.0 as usize]
                            && let Some(result) = numeric_intrinsic(recv, method.as_str())
                        {
                            unify!(dst.0 as usize, result);
                        }
                    }
                    // A collection literal is always an owned heap value.
                    InstKind::List { dst, .. }
                    | InstKind::Tuple { dst, .. }
                    | InstKind::Map { dst, .. } => unify!(dst.0 as usize, NativeTy::Heap),
                    InstKind::Closure { dst, .. } => unify!(dst.0 as usize, NativeTy::Heap),
                    // An ADT value `ctor(fields…)` is an owned heap value; its
                    // field args take the constructor's declared field types,
                    // the way a call's args take the callee's param types. This
                    // seeds a field whose value is otherwise untyped — e.g.
                    // `Code(n + 1)`, where `n` is projected and `1` is an
                    // untyped literal — so it gets a native type instead of
                    // being misinferred as heap.
                    InstKind::Adt { dst, ctor, fields } => {
                        unify!(dst.0 as usize, NativeTy::Heap);
                        let field_types = source.adt_field_types(ctor.as_u32());
                        for (i, arg) in fields.iter().enumerate() {
                            if let Some(Some(ty)) = field_types.get(i)
                                && let Some(nt) = native_ty(ty)
                            {
                                unify!(arg.0 as usize, nt);
                            }
                        }
                    }
                    // A field assignment produces the updated struct (heap).
                    InstKind::SetField { dst, .. } => unify!(dst.0 as usize, NativeTy::Heap),
                    // A record literal / native record is an owned heap value.
                    InstKind::RecordLit { dst, .. } | InstKind::Record { dst, .. } => {
                        unify!(dst.0 as usize, NativeTy::Heap)
                    }
                    // A pattern-match predicate always produces a bool.
                    InstKind::IsCtor { dst, .. }
                    | InstKind::IsTuple { dst, .. }
                    | InstKind::IsList { dst, .. }
                    | InstKind::IsRecord { dst, .. }
                    | InstKind::RecordArity { dst, .. } => unify!(dst.0 as usize, NativeTy::Bool),
                    // The `?` test's flag is a bool; its `inner` is typed by use
                    // (like a projection), joining the Heap fallback below.
                    InstKind::IsTryUnwrap { dst, .. } => unify!(dst.0 as usize, NativeTy::Bool),
                    InstKind::CheckType { .. } => {}
                    _ => {}
                }
            }
            match &block.term {
                Terminator::Return(reg) | Terminator::TryReturn(reg) => {
                    if let Some(rt) = ret_native {
                        unify!(reg.0 as usize, rt);
                    }
                    // With no `-> T` the returns still share one type (the
                    // compiled function boxes its result one way): `return 1`
                    // on one path and `()` on another conflicts.
                    if let Some(first) = first_return {
                        equate!(first, reg.0 as usize);
                    }
                }
                Terminator::Branch { cond, .. } => unify!(cond.0 as usize, NativeTy::Bool),
                Terminator::BranchCmp { lhs, rhs, .. } => {
                    equate!(lhs.0 as usize, rhs.0 as usize)
                }
                _ => {}
            }
        }
        if !changed {
            break;
        }
    }
    Ok(types)
}

/// Recognises the `as` cast pattern: a `CheckType { value, ty: int, .. }`
/// immediately preceded in the same block by a `Copy { dst: value, src }` (the
/// exact lowering of `x as T` — `crates/xur-bytecode/src/lower/expr.rs`). Keyed
/// by the dst register. The dst is fresh in that lowering, so pinning it to the
/// target integer type (rather than the source's) is sound: it is never read at
/// the source type. A non-int target (an int→float cast) is left unrecognised,
/// so the function falls back and the interpreter raises `as`'s own error.
fn find_casts(function: &Function) -> HashMap<u32, Cast> {
    let mut casts = HashMap::new();
    for block in &function.blocks {
        for (i, inst) in block.insts.iter().enumerate() {
            let InstKind::CheckType {
                value,
                ty: RtType::Prim(PrimTy::Int(target)),
                ..
            } = &inst.kind
            else {
                continue;
            };
            if i == 0 {
                continue;
            }
            if let InstKind::Copy { dst, src } = &block.insts[i - 1].kind
                && dst.0 == value.0
            {
                casts.insert(
                    value.0,
                    Cast {
                        src: *src,
                        target: *target,
                    },
                );
            }
        }
    }
    casts
}

/// How many registers a call fills before the body runs: a closure's captures,
/// then the parameters.
pub(crate) fn inputs(function: &Function) -> usize {
    (function.captures + function.params) as usize
}

/// The `DefId` indices this function calls directly (each `CallStatic` names
/// its callee). Empty if `function` makes no calls; used to grow the compile
/// group. Assumes [`analyze`] accepted `function`.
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
        // Int, float, bool and (dead) unit literals, plus string and bytes
        // literals (owned heap `Value`s: a string interned to a `Symbol`, a
        // bytes literal emitted as immediate stores into a stack buffer).
        // Not `Constant::UInt`: a function using a literal above `i64::MAX`
        // is interpreted.
        InstKind::Const {
            value:
                Constant::Int(_)
                | Constant::Float(_)
                | Constant::Unit
                | Constant::Bool(_)
                | Constant::Str(_)
                | Constant::Bytes(_),
            ..
        }
        | InstKind::Copy { .. } => true,
        // A `check` against a native type (i64/f64) is a no-op when it matches
        // the register's inferred type (verified in `analyze`); a real coercion
        // (e.g. `n as f64`) has a non-native or mismatched target and is
        // rejected, so the function falls back.
        InstKind::CheckType { ty, .. } => native_ty(ty).is_some(),
        InstKind::Unary {
            op: UnOp::Neg | UnOp::BitNot | UnOp::Not,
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
        // Any method call: a numeric intrinsic (`x.to_float()`, …) lowers inline,
        // every other method dispatches through the VM trampoline. Whether the
        // receiver/args/result actually type to native (B1) is decided by the
        // type checks in `analyze`; `is_intrinsic_name`/`numeric_intrinsic` only
        // pick the fast inline path. A turbofish method (`x.m::<T>()`) needs its
        // type args to reach the VM, which the trampoline doesn't carry, so fall
        // back to the interpreter — as `CallStatic` does above.
        InstKind::MethodCall { type_args, .. } => type_args.is_empty(),
        // A field/tuple-element read `base.field`, dispatched to `Interp::field`.
        // `analyze` requires `base` to be heap (you can't take a field of a
        // native scalar); the result types by use like a method result.
        InstKind::Field { .. } => true,
        // An item loaded as a value (`std::panic`, a function used as a value,
        // a constructor, a constant), dispatched to the VM's `def_value`, so
        // decorators run and constants are computed exactly as when
        // interpreted. The result types by use like a field result; calling it
        // goes through the dynamic `Call`.
        InstKind::Def { .. } => true,
        // An index read `base[index]`, dispatched to the VM's `index` (operands
        // marshalled as trampoline cells). Like `Field`, `analyze` requires a
        // heap `base`; the result types by use.
        InstKind::Index { .. } => true,
        // An index assignment `base[index] = value`, dispatched to the VM's
        // `set_index`. `analyze` requires a heap `base` (the mutation goes
        // through its shared `Arc`); it produces no result.
        InstKind::SetIndex { .. } => true,
        // A collection literal (`[..]`, a tuple, `#{..}`): the item registers
        // are marshalled as trampoline cells and the VM builds the owned heap
        // value into the dst's spill slot.
        // A list literal built as a written `[T]` has the VM check (and
        // retype) each item as it goes in, raising on a mismatch.
        InstKind::List { .. } | InstKind::Tuple { .. } | InstKind::Map { .. } => true,
        // A field assignment `base.field = value`, via the VM's `set_field`
        // (which returns the updated struct — it does not mutate `base`). The
        // result lands in the dst's owned slot; when dst == base, that is base's
        // own slot, so a mutated heap param is promoted to a clone-initialised
        // slot at entry (correct, since struct params are by-value).
        InstKind::SetField { .. } => true,
        // Starting a collection iterator (a non-range `for` loop). A folded
        // range `IterStart` is consumed before this check, so this only reaches
        // a collection loop; its iterable must be heap (checked in `analyze`).
        InstKind::IterStart { .. } => true,
        // A dynamic call `callee(args)` (the callee is a closure/fn value). The
        // JIT compiles only non-generic functions, so a generic call falls back.
        InstKind::Call { type_args, .. } => type_args.is_empty(),
        // A range used as a value (a slice bound like `s[1..3]`). A folded loop
        // range is consumed before this check, so this only reaches a non-loop
        // range; its bounds must be native integers (checked in `analyze`).
        InstKind::Range { .. } => true,
        // A closure literal (`|..| ..`): the captured registers are marshalled
        // as trampoline cells and the VM builds the owned `Value::closure` into
        // the dst's spill slot, resolving the body from the current function's
        // `closures[idx]`. The closure's body itself runs interpreted when
        // later called (e.g. inside a method it is passed to).
        InstKind::Closure { .. } => true,
        // Pattern-match predicates (a `match`/`if let` arm test): each tests a
        // heap receiver (checked in `analyze`) and produces a native bool via
        // an infallible VM trampoline.
        InstKind::IsCtor { .. }
        | InstKind::IsTuple { .. }
        | InstKind::IsList { .. }
        | InstKind::IsRecord { .. }
        | InstKind::RecordArity { .. } => true,
        // A positional projection `value.index` (a destructuring bind),
        // dispatched to the VM's `project`. `analyze` requires `value` to be
        // heap; the element types by use like a field result.
        InstKind::Project { .. } => true,
        // Building an ADT value `ctor(fields…)`: the field registers are
        // marshalled as cells and the VM builds the owned `Value::adt` into the
        // dst's spill slot. Infallible.
        InstKind::Adt { .. } => true,
        // An anonymous record `@{…}` (infallible) and a native-typed record
        // (checked against the Rust shape, fallible): the field names and values
        // are marshalled and the VM builds the owned record into the dst's slot.
        InstKind::RecordLit { .. } | InstKind::Record { .. } => true,
        // The `?` test: reads a borrowed `*const Value`, writes a bool flag and
        // the unwrapped inner (native or owned-heap); raises on a non-`#[try]`
        // value. Its `TryReturn` partner is allowed in `term_ok`.
        InstKind::IsTryUnwrap { .. } => true,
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

/// The registers whose only definition is a literal `is_kind` accepts, and
/// which no `check` retypes (`let x: u8 = 5` makes its literal a `u8`).
fn literal_registers(function: &Function, is_kind: fn(&Constant) -> bool) -> HashSet<usize> {
    let mut definitions = vec![0u32; function.registers as usize];
    let mut literals = HashSet::new();
    let mut checked = HashSet::new();
    for block in &function.blocks {
        if let Terminator::Next { item, .. } = &block.term {
            definitions[item.0 as usize] += 1;
        }
    }
    for inst in function.blocks.iter().flat_map(|block| &block.insts) {
        for r in crate::static_types::defined_registers(&inst.kind) {
            definitions[r] += 1;
        }
        match &inst.kind {
            InstKind::Const { dst, value } if is_kind(value) => {
                literals.insert(dst.0 as usize);
            }
            InstKind::CheckType { value, .. } => {
                checked.insert(value.0 as usize);
            }
            _ => {}
        }
    }
    // Inputs (captures and params) are defined on entry, never literal-only.
    literals.retain(|&r| definitions[r] == 1 && r >= inputs(function) && !checked.contains(&r));
    literals
}
