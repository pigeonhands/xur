//! Which instructions and operators the compiled kernel covers.

use super::*;

pub(crate) fn is_comparison(op: BinOpKind) -> bool {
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

/// Whether `op` is `<<` or `>>`, whose count has a type of its own.
pub(crate) fn is_shift(op: BinOpKind) -> bool {
    matches!(op, BinOpKind::Shl | BinOpKind::Shr)
}

/// Whether `op` is valid on `f64` operands in the kernel. Float `%` lowers to a
/// helper (there is no native Cranelift `frem`); bitwise/shift ops aren't
/// defined on floats, so those fall back to the interpreter.
pub(super) fn float_binop_ok(op: BinOpKind) -> bool {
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

/// Finds the conversions: a `Copy { dst, src }` right before a
/// `check dst: T` with `T` a number type, which is how `x as T` lowers and
/// what every other conversion is made into (see `conversions`). Keyed by the
/// dst register, which must have no other definition, so that all it ever
/// holds is of type `T`.
pub(super) fn find_casts(function: &Function) -> HashMap<u32, Cast> {
    let mut definitions = vec![0u32; function.registers as usize];
    for block in &function.blocks {
        if let Terminator::Next { item, .. } = &block.term {
            definitions[item.0 as usize] += 1;
        }
        for inst in &block.insts {
            for reg in crate::static_types::defined_registers(&inst.kind) {
                definitions[reg] += 1;
            }
        }
    }
    let mut casts = HashMap::new();
    for block in &function.blocks {
        for (index, inst) in block.insts.iter().enumerate() {
            let InstKind::Copy { dst, src } = &inst.kind else {
                continue;
            };
            let target = match crate::static_types::converted_copy(&block.insts, index) {
                Some(RtType::Prim(PrimTy::Int(kind))) => CastTarget::Int(*kind),
                Some(RtType::Prim(PrimTy::Float(kind))) => CastTarget::Float(*kind),
                _ => continue,
            };
            if definitions[dst.0 as usize] == 1 && dst.0 as usize >= inputs(function) {
                casts.insert(
                    dst.0,
                    Cast {
                        src: *src,
                        target,
                        check: block.insts[index + 1].span,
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

pub(super) fn inst_supported(kind: &InstKind) -> bool {
    match kind {
        // Int, float, bool and (dead) unit literals, plus string and bytes
        // literals (owned heap `Value`s the VM builds from the literal where
        // it is in the function).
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
        | InstKind::Copy { .. }
        | InstKind::Assign { .. } => true,
        // A `check` against a native type is a no-op when it matches the
        // register's inferred type (verified in `analyze`), and a conversion
        // right after a `Copy` (see `find_casts`); any other is rejected, so
        // the function falls back.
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
        // A literal above `i64::MAX`, and what needs the type arguments or
        // the type values of a call, a raw pointer, or an error the compiler
        // of the script found.
        InstKind::Const {
            value: Constant::UInt(_),
            ..
        }
        | InstKind::TyParamCall { .. }
        | InstKind::TypeLiteral { .. }
        | InstKind::Deref { .. }
        | InstKind::Error { .. }
        // Split before the analysis (see `assignments`).
        | InstKind::AssignBinary { .. } => false,
    }
}
