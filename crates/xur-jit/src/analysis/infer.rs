//! Inferring each register's native type from its definitions and uses.

use super::*;

/// Infers each register's native type by a bidirectional fixpoint. Types flow
/// forward from the seeds (params, constants, call results) and *backward* from
/// uses — a binary op's operands share a type, a `Return`ed register is the
/// function's return type, a branch condition is a `bool`, a call argument is
/// the callee's parameter type. The backward flow is what types a general
/// method call's result (whose type the JIT otherwise doesn't know): it is
/// pinned by how the result is used. Returns `None` on a type conflict; a
/// register that never gets a type stays `None` (dead, or — for a method result
/// — a heap/unused result the caller [`analyze`] then rejects).
///
/// `untyped` are the registers holding untyped integers. One takes the type
/// of what it is used with only in that use, so it never conflicts with
/// another integer type and gives none to what it is used with, except to a
/// value nothing else types: the entry of such a register is the first
/// integer type it met, a hint and not what it is held as.
pub(super) fn register_types(
    function: &Function,
    source: &dyn FnSource,
    casts: &HashMap<u32, Cast>,
    captures: &[NativeTy],
    declared: &[Option<RtType>],
    untyped: &HashSet<usize>,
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
    for &reg in untyped {
        types[reg] = None;
    }
    let ret_native = function.ret_type.as_ref().and_then(native_ty);
    // Each callee's result type, worked out once: an untyped callee's comes
    // from analysing it, which the fixpoint loop below would otherwise repeat.
    let mut call_results: HashMap<u32, Result<NativeTy, Reject>> = HashMap::new();
    let first_return = function.blocks.iter().find_map(|block| match block.term {
        Terminator::Return(reg) | Terminator::TryReturn(reg) => Some(reg.0 as usize),
        Terminator::Goto(_)
        | Terminator::Branch { .. }
        | Terminator::BranchCmp { .. }
        | Terminator::Next { .. }
        | Terminator::NoMatch
        | Terminator::Unreachable => None,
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

    let is_untyped = |reg: usize| untyped.contains(&reg);
    let rounded = rounded_results(function);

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
                    Some(existing)
                        if is_untyped(reg) && existing.is_integer() && ty.is_integer() => {}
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
        // An untyped integer passes none on to a typed register. Nor does
        // meeting an `f32` make an `f32` of a value nothing types: held as
        // one, an `f64` would be rounded before it is used.
        macro_rules! equate {
            ($a:expr, $b:expr) => {{
                let (a, b) = ($a, $b);
                for (from, to) in [(a, b), (b, a)] {
                    if let Some(ty) = types[from]
                        && (types[to].is_some() || ty != NativeTy::F32)
                        && (!is_untyped(from) || is_untyped(to) || !ty.is_integer())
                    {
                        unify!(to, ty);
                    }
                }
            }};
        }
        // The operands of an operator share a type, but floats of two widths
        // meet as `f64`s.
        macro_rules! equate_operands {
            ($a:expr, $b:expr) => {{
                let (a, b) = ($a, $b);
                if !floats_of_two_widths(types[a], types[b]) {
                    equate!(a, b);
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
                        // An integer literal has no width of its own: it takes
                        // that of whatever it is combined with, so `n + 1`
                        // compiles whatever the type of `n`. In a register
                        // that also holds typed integers it is made at theirs.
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
                            // The dst of a conversion: pin it to the target
                            // type. Do NOT equate it with `src` — the two can
                            // differ, and the `Copy` is lowered as the
                            // conversion, not a move. `src` is typed by
                            // whatever produced it.
                            unify!(dst.0 as usize, cast.target.native_ty());
                        } else {
                            let (dst, src) = (dst.0 as usize, src.0 as usize);
                            // A copy is what it copies, an `f32` too.
                            if let (None, Some(NativeTy::F32)) = (types[dst], types[src]) {
                                unify!(dst, NativeTy::F32);
                            }
                            equate!(dst, src);
                        }
                    }
                    InstKind::Assign { dst, src, .. } => {
                        let (dst, src) = (dst.0 as usize, src.0 as usize);
                        if let (None, Some(NativeTy::F32)) = (types[dst], types[src]) {
                            unify!(dst, NativeTy::F32);
                        }
                        equate!(dst, src);
                    }
                    InstKind::Unary { dst, op, src } => match op {
                        // `!` is a logical negation: both the result and the
                        // operand are bools (xur's `!` is defined on `bool`
                        // only). Pinning the source too means a non-bool source
                        // surfaces as a type conflict (the function then falls
                        // back, as the interpreter would raise), and a method
                        // result feeding `!x` marshals as a bool cell rather
                        // than defaulting to i64. `~` and `-` keep the
                        // operand's type (an unsigned one has no `-`, which
                        // the analysis turns down).
                        UnOp::Not => {
                            unify!(dst.0 as usize, NativeTy::Bool);
                            unify!(src.0 as usize, NativeTy::Bool);
                        }
                        UnOp::BitNot | UnOp::Neg => {
                            let (dst, src) = (dst.0 as usize, src.0 as usize);
                            if let (None, Some(NativeTy::F32)) = (types[dst], types[src]) {
                                unify!(dst, NativeTy::F32);
                            }
                            equate!(dst, src)
                        }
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
                        // Operands share a type, except a shift's: its
                        // count has its own, and the result the type of the
                        // value shifted.
                        let (dst, lhs, rhs) = (dst.0 as usize, lhs.0 as usize, rhs.0 as usize);
                        if !is_shift(*op) {
                            equate_operands!(lhs, rhs);
                        }
                        if is_comparison(*op) {
                            unify!(dst, NativeTy::Bool);
                        } else if is_shift(*op) {
                            equate!(dst, lhs);
                        } else if floats_of_two_widths(types[lhs], types[rhs]) {
                            unify!(dst, NativeTy::F64);
                        } else if types[lhs] == Some(NativeTy::F32)
                            && types[rhs] == Some(NativeTy::F32)
                        {
                            unify!(dst, NativeTy::F32);
                        } else {
                            // Arithmetic/bitwise: result shares the operand
                            // type (the typed one's, beside an untyped).
                            equate!(dst, lhs);
                            equate!(dst, rhs);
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
                            && let recv = if is_untyped(receiver.0 as usize) && recv.is_integer() {
                                NativeTy::I64
                            } else {
                                recv
                            }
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
                    // A result a check rounds as soon as it is produced can be
                    // held rounded from the start.
                    InstKind::CheckType { value, ty, .. } => {
                        if rounded.contains(&(value.0 as usize))
                            && let Some(ty) = native_ty(ty)
                        {
                            unify!(value.0 as usize, ty);
                        }
                    }
                    // A result typed by how it is used (a value loaded, called
                    // or projected), a heap value the caller of this function
                    // defaults, or an instruction with no result.
                    InstKind::Def { .. }
                    | InstKind::Call { .. }
                    | InstKind::Project { .. }
                    | InstKind::Range { .. }
                    | InstKind::IterStart { .. }
                    | InstKind::SetIndex { .. } => {}
                    // Outside the kernel: the function was turned down before
                    // its types are inferred.
                    InstKind::TyParamCall { .. }
                    | InstKind::TypeLiteral { .. }
                    | InstKind::Deref { .. }
                    | InstKind::Error { .. }
                    // Split before the analysis (see `assignments`).
                    | InstKind::AssignBinary { .. } => {}
                }
            }
            match &block.term {
                Terminator::Return(reg) | Terminator::TryReturn(reg) => {
                    if let Some(rt) = ret_native
                        && !is_untyped(reg.0 as usize)
                    {
                        unify!(reg.0 as usize, rt);
                    }
                    // With no `-> T` the returns still share one type (the
                    // compiled function boxes its result one way): `return 1`
                    // on one path and `()` on another conflicts.
                    if let Some(first) = first_return {
                        equate!(first, reg.0 as usize);
                    }
                }
                // A loop's item has the element type of a collection whose
                // type is declared.
                Terminator::Next { item, .. } => {
                    if let Some(ty) = declared[item.0 as usize].as_ref().and_then(native_ty) {
                        unify!(item.0 as usize, ty);
                    }
                }
                Terminator::Branch { cond, .. } => unify!(cond.0 as usize, NativeTy::Bool),
                Terminator::BranchCmp { lhs, rhs, .. } => {
                    equate_operands!(lhs.0 as usize, rhs.0 as usize)
                }
                Terminator::Goto(_) | Terminator::NoMatch | Terminator::Unreachable => {}
            }
        }
        if !changed && !take_hint(function, is_untyped, &mut types) {
            break;
        }
    }
    Ok(types)
}

fn floats_of_two_widths(a: Option<NativeTy>, b: Option<NativeTy>) -> bool {
    matches!((a, b), (Some(a), Some(b)) if a != b && a.is_float() && b.is_float())
}

/// Types one register nothing else types by the type declared for what it is
/// copied to, or by the type of the untyped integer it is used with; says
/// whether there was one. A VM helper that hands over a value of another type
/// raises.
///
/// An `as` says nothing of its operand, which can be of any number type. Nor
/// does a declared `f32`: the operand may be an `f64` that is used unrounded.
fn take_hint(
    function: &Function,
    is_untyped: impl Fn(usize) -> bool,
    types: &mut [Option<NativeTy>],
) -> bool {
    for pair in function
        .blocks
        .iter()
        .flat_map(|block| block.insts.windows(2))
    {
        if let InstKind::Copy { dst, src } = &pair[0].kind
            && let InstKind::CheckType {
                value,
                ty,
                coerce: false,
            } = &pair[1].kind
            && value == dst
            && let Some(ty) = native_ty(ty).filter(|ty| ty.is_integer() || *ty == NativeTy::F64)
            && types[src.0 as usize].is_none()
            && !is_untyped(src.0 as usize)
        {
            types[src.0 as usize] = Some(ty);
            return true;
        }
    }
    for block in &function.blocks {
        let operators = block.insts.iter().filter_map(|inst| match &inst.kind {
            InstKind::Binary { op, lhs, rhs, .. } if !is_shift(*op) => Some((*lhs, *rhs)),
            _ => None,
        });
        let compared = match &block.term {
            Terminator::BranchCmp { lhs, rhs, .. } => Some((*lhs, *rhs)),
            _ => None,
        };
        for (lhs, rhs) in operators.chain(compared) {
            for (from, to) in [(lhs, rhs), (rhs, lhs)] {
                if is_untyped(from.0 as usize)
                    && let Some(ty) = types[from.0 as usize].filter(|ty| ty.is_integer())
                    && types[to.0 as usize].is_none()
                    && !is_untyped(to.0 as usize)
                {
                    types[to.0 as usize] = Some(ty);
                    return true;
                }
            }
        }
    }
    false
}

/// The registers holding only results of VM helpers that a float check
/// converts right after the result.
fn rounded_results(function: &Function) -> HashSet<usize> {
    let is_float = |ty: &RtType| matches!(ty, RtType::Prim(PrimTy::Float(_)));
    let mut definitions = vec![0usize; function.registers as usize];
    for block in &function.blocks {
        for inst in &block.insts {
            for reg in crate::static_types::defined_registers(&inst.kind) {
                definitions[reg] += 1;
            }
        }
        for reg in block.term.defined() {
            definitions[reg.0 as usize] += 1;
        }
    }
    let mut rounded = HashSet::new();
    for pair in function
        .blocks
        .iter()
        .flat_map(|block| block.insts.windows(2))
    {
        if !matches!(pair[0].kind, InstKind::Binary { .. })
            && let Some(result) = declared_results::dynamic_result(&pair[0].kind)
            && definitions[result.0 as usize] == 1
            && let InstKind::CheckType { value, ty, .. } = &pair[1].kind
            && *value == result
            && is_float(ty)
        {
            rounded.insert(result.0 as usize);
        }
    }
    rounded
}

/// The value of each register whose only definition is an integer literal,
/// and which no `check` retypes.
pub(super) fn int_literals(function: &Function) -> HashMap<usize, i64> {
    let literals = literal_registers(function, |value| matches!(value, Constant::Int(_)));
    let instructions = function.blocks.iter().flat_map(|block| &block.insts);
    instructions
        .filter_map(|inst| match &inst.kind {
            InstKind::Const {
                dst,
                value: Constant::Int(value),
            } if literals.contains(&(dst.0 as usize)) => Some((dst.0 as usize, *value)),
            _ => None,
        })
        .collect()
}

/// The registers whose only definition is a literal `is_kind` accepts, and
/// which no `check` retypes (`let x: u8 = 5` makes its literal a `u8`).
pub(super) fn literal_registers(
    function: &Function,
    is_kind: fn(&Constant) -> bool,
) -> HashSet<usize> {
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
            // A literal of another kind, and everything that is no literal.
            InstKind::Const { .. }
            | InstKind::Copy { .. }
            | InstKind::Assign { .. }
            | InstKind::AssignBinary { .. }
            | InstKind::Def { .. }
            | InstKind::Unary { .. }
            | InstKind::Binary { .. }
            | InstKind::Call { .. }
            | InstKind::CallStatic { .. }
            | InstKind::MethodCall { .. }
            | InstKind::Field { .. }
            | InstKind::SetField { .. }
            | InstKind::Index { .. }
            | InstKind::SetIndex { .. }
            | InstKind::Tuple { .. }
            | InstKind::List { .. }
            | InstKind::Map { .. }
            | InstKind::Adt { .. }
            | InstKind::Range { .. }
            | InstKind::Closure { .. }
            | InstKind::IsCtor { .. }
            | InstKind::RecordLit { .. }
            | InstKind::Record { .. }
            | InstKind::IsRecord { .. }
            | InstKind::RecordArity { .. }
            | InstKind::IsTuple { .. }
            | InstKind::IsList { .. }
            | InstKind::Project { .. }
            | InstKind::IterStart { .. }
            | InstKind::TyParamCall { .. }
            | InstKind::TypeLiteral { .. }
            | InstKind::Deref { .. }
            | InstKind::IsTryUnwrap { .. }
            | InstKind::Error { .. } => {}
        }
    }
    // Inputs (captures and params) are defined on entry, never literal-only.
    literals.retain(|&r| definitions[r] == 1 && r >= inputs(function) && !checked.contains(&r));
    literals
}
