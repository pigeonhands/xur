//! The declared type of each register, where the program states one or the
//! value it is given has one of its own.
//!
//! Inference types a register by how it is used, which leaves a field or index
//! read used only in arithmetic with nothing to go on: in `q.x + 1` both
//! operands are typed by each other. The declared types fill that gap: `q` is
//! a parameter of type `P`, so `q.x` has the type `P` declares for `x`.
//!
//! A variable needs no written type for that: `let q = P { x: 1 }` gives `q`
//! the type `P`, and `[q, q]` is a list of `P`s. A list of integers has none
//! here, as a literal's width is decided while the program runs.
//!
//! This is sound because the VM keeps values to their declared types: a struct
//! field is checked when the struct is built and when the field is assigned,
//! a list carries its element type, and a variable stays of the type of its
//! first value. A register given two different
//! declared types (a reused temporary) has none.

use xur_bytecode::{Function, InstKind, IntKind, LitElem, PrimTy, RtType, Terminator};

use std::collections::{HashMap, HashSet};

use crate::FnSource;

/// A register's declared type, as far as this pass can tell.
#[derive(Clone, PartialEq)]
enum Declared {
    /// No definition seen yet.
    Unseen,
    Known(RtType),
    /// Defined with no stated type, or with two different ones.
    Unknown,
}

/// The declared type of each of `function`'s registers, `None` where there is
/// none (or it is unclear). A closure body's captures (its first registers)
/// have the types in `captures`, which the caller guarantees.
pub(crate) fn declared_types(
    function: &Function,
    source: &dyn FnSource,
    captures: &[Option<RtType>],
) -> Vec<Option<RtType>> {
    let mut types = vec![Declared::Unseen; function.registers as usize];
    for (reg, capture) in types
        .iter_mut()
        .take(function.captures as usize)
        .enumerate()
    {
        *capture = match captures.get(reg) {
            Some(Some(ty)) if *ty != RtType::Any => Declared::Known(ty.clone()),
            _ => Declared::Unknown,
        };
    }
    for (index, ty) in function.param_types.iter().enumerate() {
        let reg = function.captures as usize + index;
        types[reg] = match ty {
            Some(ty) if *ty != RtType::Any => Declared::Known(ty.clone()),
            _ => Declared::Unknown,
        };
    }
    let variants = crate::guarded_variants::guarded_variants(function);
    // What each iterator register goes over, where one `for` loop made it.
    let mut iterables: HashMap<u32, usize> = HashMap::new();
    let mut reused: Vec<u32> = Vec::new();
    for inst in function.blocks.iter().flat_map(|block| &block.insts) {
        if let InstKind::IterStart { dst, iterable } = &inst.kind
            && iterables.insert(dst.0, iterable.0 as usize).is_some()
        {
            reused.push(dst.0);
        }
    }
    for iter in reused {
        iterables.remove(&iter);
    }
    let facts = Facts {
        function,
        source,
        variants,
        iterables,
    };
    let inputs = types.clone();
    types = facts.solve(inputs.clone(), &HashSet::new());
    // Where that leaves a list's item without a type, find out which registers
    // hold integers. An item's type can show another to hold one, so repeat.
    let mut integers = HashSet::new();
    while facts.has_unclear_index(&types, &integers) {
        let found = facts.integers(&types);
        if found == integers {
            break;
        }
        types = facts.solve(inputs.clone(), &found);
        integers = found;
    }
    types
        .into_iter()
        .map(|ty| match ty {
            Declared::Known(ty) => Some(ty),
            Declared::Unseen | Declared::Unknown => None,
        })
        .collect()
}

/// A function, and what is known of it whatever its registers' types.
struct Facts<'a> {
    function: &'a Function,
    source: &'a dyn FnSource,
    /// The variant a payload read reads (see `guarded_variants`).
    variants: HashMap<(usize, usize), u32>,
    /// What each iterator register goes over, where one `for` loop made it.
    iterables: HashMap<u32, usize>,
}

impl Facts<'_> {
    /// The types of the registers, starting from those of the `types` of the
    /// inputs. `integers` are registers known to hold an integer.
    fn solve(&self, mut types: Vec<Declared>, integers: &HashSet<usize>) -> Vec<Declared> {
        let Self {
            function,
            source,
            variants,
            iterables,
        } = self;
        // A copy can come before its source's definition in block order (a loop
        // back edge), so repeat until nothing changes.
        loop {
            let mut changed = false;
            let positioned = function.blocks.iter().enumerate().flat_map(|(block, b)| {
                b.insts
                    .iter()
                    .enumerate()
                    .map(move |(index, inst)| ((block, index), inst))
            });
            for (position, inst) in positioned {
                let variant = variants.get(&position).copied();
                // A number or pointer copied to be converted by the check that
                // follows is of the check's type.
                let (block, index) = position;
                let insts = &function.blocks[block].insts;
                if let Some(ty) =
                    converted_copy(insts, index).or_else(|| typed_pointer(insts, index))
                {
                    let InstKind::Copy { dst, .. } = &inst.kind else {
                        unreachable!("only a copy is a converted copy");
                    };
                    changed |= define(&mut types, dst.0 as usize, Declared::Known(ty.clone()));
                    continue;
                }
                for (dst, ty) in definition(&inst.kind, &types, *source, variant, integers) {
                    changed |= define(&mut types, dst, ty);
                }
            }
            // A `for` loop's item is an element of what the loop goes over.
            for block in &function.blocks {
                let Terminator::Next { iter, item, .. } = &block.term else {
                    continue;
                };
                let ty = match iterables.get(&iter.0) {
                    Some(iterable) => element(types[*iterable].clone()),
                    None => Declared::Unknown,
                };
                changed |= define(&mut types, item.0 as usize, ty);
            }
            if !changed {
                return types;
            }
        }
    }

    /// Whether an item is read from a list or `bytes` by an index that isn't
    /// known to be an integer.
    fn has_unclear_index(&self, types: &[Declared], integers: &HashSet<usize>) -> bool {
        let mut insts = self.function.blocks.iter().flat_map(|block| &block.insts);
        insts.any(|inst| {
            let InstKind::Index { base, index, .. } = &inst.kind else {
                return false;
            };
            let index = index.0 as usize;
            is_collection(&types[base.0 as usize])
                && !is_integer(&types[index])
                && !integers.contains(&index)
        })
    }

    /// The registers that hold only integers, going by the `types` found.
    fn integers(&self, types: &[Declared]) -> HashSet<usize> {
        let nothing_more = HashSet::new();
        let ranges = self.ranges();
        crate::integer_registers::integer_registers(
            self.function,
            |input| is_integer(&types[input]),
            |inst| {
                let defined = definition(inst, types, self.source, None, &nothing_more);
                defined.iter().all(|(_, ty)| is_integer(ty))
            },
            |iter| {
                self.iterables.get(&iter.0).is_some_and(|iterable| {
                    ranges.contains(iterable) || is_integer(&element(types[*iterable].clone()))
                })
            },
        )
    }

    /// The registers that hold only ranges.
    fn ranges(&self) -> HashSet<usize> {
        let mut ranges = HashSet::new();
        let mut others = HashSet::new();
        for inst in self.function.blocks.iter().flat_map(|block| &block.insts) {
            let kind = match &inst.kind {
                InstKind::Range { .. } => &mut ranges,
                _ => &mut others,
            };
            kind.extend(defined_registers(&inst.kind));
        }
        let inputs = (self.function.captures + self.function.params) as usize;
        ranges.retain(|reg| *reg >= inputs && !others.contains(reg));
        ranges
    }
}

fn is_integer(ty: &Declared) -> bool {
    matches!(ty, Declared::Known(RtType::Prim(PrimTy::Int(_))))
}

/// Whether a value of type `ty` gives an item for an integer index.
fn is_collection(ty: &Declared) -> bool {
    matches!(
        ty,
        Declared::Known(RtType::List(_) | RtType::Prim(PrimTy::Bytes))
    )
}

/// The number type the copy at `index` of `insts` is converted to: that of
/// the check of its register right after it. `None` for any other instruction.
pub(crate) fn converted_copy(insts: &[xur_bytecode::Inst], index: usize) -> Option<&RtType> {
    let InstKind::Copy { dst, .. } = &insts[index].kind else {
        return None;
    };
    match &insts.get(index + 1)?.kind {
        InstKind::CheckType { value, ty, .. }
            if value == dst && crate::conversions::is_number(ty) =>
        {
            Some(ty)
        }
        _ => None,
    }
}

/// The pointer type the copy at `index` of `insts` is given by the check of
/// its register right after it: `p as *T`, or `let q: *T = p`.
fn typed_pointer(insts: &[xur_bytecode::Inst], index: usize) -> Option<&RtType> {
    let InstKind::Copy { dst, .. } = &insts[index].kind else {
        return None;
    };
    match &insts.get(index + 1)?.kind {
        InstKind::CheckType {
            value,
            ty: ty @ RtType::Ptr(pointee),
            ..
        } if value == dst && **pointee != RtType::Any => Some(ty),
        _ => None,
    }
}

/// `ty` as the type of a value found inside another. A check of a list, tuple
/// or generic struct passes any pointer in it for one of any other type and
/// leaves it as it is, so what such a pointer points at isn't known.
fn contained(ty: RtType) -> RtType {
    match ty {
        RtType::Ptr(_) => RtType::Ptr(Box::new(RtType::Any)),
        ty => ty,
    }
}

/// Records one more definition of `dst`, of type `ty`; says whether that
/// changed what is known of it. Two different types leave it with none.
fn define(types: &mut [Declared], dst: usize, ty: Declared) -> bool {
    let merged = match (&types[dst], ty) {
        (Declared::Unseen, ty) => ty,
        (Declared::Known(a), Declared::Known(b)) if *a == b => return false,
        // One struct or enum, but not with the same type arguments: which it
        // has isn't known.
        (
            Declared::Known(RtType::Adt { def, name, .. }),
            Declared::Known(RtType::Adt { def: other, .. }),
        ) if *def == other => Declared::Known(RtType::Adt {
            def: *def,
            name: name.clone(),
            args: Vec::new(),
        }),
        (Declared::Unknown, _) => return false,
        // Still waiting on its source: keep what is known so far.
        (_, Declared::Unseen) => return false,
        _ => Declared::Unknown,
    };
    if types[dst] == merged {
        return false;
    }
    types[dst] = merged;
    true
}

/// The declared type of an element of a collection of declared type
/// `collection`: a list's element type, checked as written only down to each
/// struct's or enum's definition (not its type arguments), and a byte of
/// `bytes`.
fn element(collection: Declared) -> Declared {
    match collection {
        Declared::Known(RtType::List(elem)) => match without_type_args(*elem) {
            RtType::Any => Declared::Unknown,
            elem => Declared::Known(contained(elem)),
        },
        Declared::Known(RtType::Prim(PrimTy::Bytes)) => {
            Declared::Known(RtType::Prim(PrimTy::Int(IntKind::U8)))
        }
        Declared::Unseen => Declared::Unseen,
        Declared::Known(_) | Declared::Unknown => Declared::Unknown,
    }
}

/// The type of a list literal with items of the declared types `items`: the VM
/// makes it a list of the type they all have.
///
/// Only of types a value can't pass for without having. A number read from a
/// tuple may be of another width than is declared, and an integer or a list may
/// still be waiting for its type, so lists of those have none here.
fn list_of(items: impl Iterator<Item = Declared>) -> Declared {
    let mut elem = None;
    for item in items {
        let item = match item {
            Declared::Known(RtType::Adt { def, name, .. }) => RtType::Adt {
                def,
                name,
                args: Vec::new(),
            },
            Declared::Known(ty @ RtType::Prim(PrimTy::Bool | PrimTy::Str | PrimTy::Bytes)) => ty,
            Declared::Unseen => return Declared::Unseen,
            Declared::Known(_) | Declared::Unknown => return Declared::Unknown,
        };
        match &elem {
            None => elem = Some(item),
            Some(elem) if *elem == item => {}
            Some(_) => return Declared::Unknown,
        }
    }
    match elem {
        Some(elem) => Declared::Known(RtType::List(Box::new(elem))),
        None => Declared::Unknown,
    }
}

/// The registers `inst` defines, each with the declared type it gives it.
/// Instructions with no rule here give theirs `Unknown`. `integers` are
/// registers that hold an integer, though of what type isn't known.
fn definition(
    inst: &InstKind,
    types: &[Declared],
    source: &dyn FnSource,
    variant: Option<u32>,
    integers: &HashSet<usize>,
) -> Vec<(usize, Declared)> {
    let of = |reg: &xur_bytecode::Reg| types[reg.0 as usize].clone();
    let known = |ty: Option<RtType>| match ty {
        Some(ty) if ty != RtType::Any => Declared::Known(ty),
        _ => Declared::Unknown,
    };
    vec![match inst {
        InstKind::Copy { dst, src } | InstKind::Assign { dst, src, .. } => {
            (dst.0 as usize, of(src))
        }
        // A field assignment yields the same struct.
        InstKind::SetField { dst, base, .. } => (dst.0 as usize, of(base)),
        InstKind::Field {
            dst, base, field, ..
        } => {
            let ty = match of(base) {
                Declared::Known(RtType::Adt { def, .. }) => {
                    known(source.field_type(def.as_u32(), *field))
                }
                Declared::Known(RtType::Ptr(pointee)) => match *pointee {
                    RtType::Adt { def, .. } => known(source.field_type(def.as_u32(), *field)),
                    _ => Declared::Unknown,
                },
                Declared::Unseen => Declared::Unseen,
                Declared::Known(_) | Declared::Unknown => Declared::Unknown,
            };
            (dst.0 as usize, ty)
        }
        // A method of a struct or enum written in xur returns its declared
        // return type (which its body checks); a native method, its
        // registered one.
        InstKind::MethodCall {
            dst,
            receiver,
            method,
            ..
        } => {
            let ty = match of(receiver) {
                Declared::Known(RtType::Adt { def, .. }) => known(
                    source
                        .method(def.as_u32(), *method)
                        .and_then(|method| source.signature(method))
                        .and_then(|method| method.ret_type.clone()),
                ),
                // A builtin or registered type's method is native: its
                // registered return type, when that is fixed.
                Declared::Known(receiver) => known(source.native_method_result(&receiver, *method)),
                Declared::Unseen => Declared::Unseen,
                Declared::Unknown => Declared::Unknown,
            };
            (dst.0 as usize, ty)
        }
        InstKind::Index { dst, base, index } => {
            let ty = match (of(base), of(index)) {
                (Declared::Unseen, _) | (_, Declared::Unseen) => Declared::Unseen,
                // An element: the index is an integer, not a range.
                (collection, at) if is_integer(&at) || integers.contains(&(index.0 as usize)) => {
                    element(collection)
                }
                _ => Declared::Unknown,
            };
            (dst.0 as usize, ty)
        }
        InstKind::List {
            dst,
            elem: LitElem::Written(elem),
            ..
        } => (
            dst.0 as usize,
            Declared::Known(RtType::List(Box::new(elem.clone()))),
        ),
        InstKind::List {
            dst,
            items,
            elem: LitElem::Items,
        } => (dst.0 as usize, list_of(items.iter().map(of))),
        InstKind::Adt { dst, ctor, .. } => (
            dst.0 as usize,
            known(source.constructed_type(ctor.as_u32())),
        ),
        InstKind::CallStatic { dst, def, .. } => (
            dst.0 as usize,
            known(
                source
                    .signature(def.as_u32())
                    .and_then(|callee| callee.type_params.is_empty().then_some(callee))
                    .and_then(|callee| callee.ret_type.clone()),
            ),
        ),
        InstKind::Const { dst, value } => (dst.0 as usize, constant_type(value)),
        // An element of a tuple, or a field of a struct or of the variant a
        // `match` arm tested (see `guarded_variants`).
        InstKind::Project { dst, value, index } => {
            let index = *index as usize;
            let ty = match of(value) {
                Declared::Known(RtType::Tuple(items)) => {
                    known(items.get(index).cloned().map(contained))
                }
                Declared::Known(RtType::Adt { def, args, .. }) => known(projected_field(
                    source,
                    variant.unwrap_or(def.as_u32()),
                    index,
                    &args,
                )),
                Declared::Unseen => Declared::Unseen,
                Declared::Known(_) | Declared::Unknown => Declared::Unknown,
            };
            (dst.0 as usize, ty)
        }
        // `coerce r: T` converts `r` in place.
        InstKind::CheckType {
            value,
            ty,
            coerce: true,
        } => (value.0 as usize, Declared::Known(ty.clone())),
        other => {
            return defined_registers(other)
                .into_iter()
                .map(|reg| (reg, Declared::Unknown))
                .collect();
        }
    }]
}

/// The declared type of field `index` of the struct or variant `ctor`, in a
/// value whose type has the arguments `args`: a field of type `T` has `T`'s
/// argument.
fn projected_field(
    source: &dyn FnSource,
    ctor: u32,
    index: usize,
    args: &[RtType],
) -> Option<RtType> {
    let param = source.field_type_params(ctor).get(index).copied().flatten();
    match param {
        Some(param) => args.get(param).cloned().map(contained),
        None => source.adt_field_types(ctor).get(index).cloned().flatten(),
    }
}

/// `ty` with every struct's and enum's type arguments dropped.
fn without_type_args(ty: RtType) -> RtType {
    match ty {
        RtType::Adt { def, name, .. } => RtType::Adt {
            def,
            name,
            args: Vec::new(),
        },
        RtType::List(elem) => RtType::List(Box::new(without_type_args(*elem))),
        RtType::Tuple(items) => RtType::Tuple(items.into_iter().map(without_type_args).collect()),
        RtType::Fn { params, ret } => RtType::Fn {
            params: params.into_iter().map(without_type_args).collect(),
            ret: Box::new(without_type_args(*ret)),
        },
        RtType::Ptr(pointee) => RtType::Ptr(Box::new(without_type_args(*pointee))),
        RtType::Prim(_) | RtType::Any | RtType::Unit | RtType::Native { .. } => ty,
    }
}

/// Every register `inst` writes. Exhaustive on purpose: a register written by
/// an instruction this misses could keep a declared type it no longer has.
pub(crate) fn defined_registers(inst: &InstKind) -> Vec<usize> {
    match inst {
        InstKind::Const { dst, .. }
        | InstKind::Copy { dst, .. }
        | InstKind::Assign { dst, .. }
        | InstKind::AssignBinary { dst, .. }
        | InstKind::Def { dst, .. }
        | InstKind::Unary { dst, .. }
        | InstKind::Binary { dst, .. }
        | InstKind::Call { dst, .. }
        | InstKind::CallStatic { dst, .. }
        | InstKind::MethodCall { dst, .. }
        | InstKind::Field { dst, .. }
        | InstKind::SetField { dst, .. }
        | InstKind::Index { dst, .. }
        | InstKind::Tuple { dst, .. }
        | InstKind::List { dst, .. }
        | InstKind::Map { dst, .. }
        | InstKind::Adt { dst, .. }
        | InstKind::Range { dst, .. }
        | InstKind::Closure { dst, .. }
        | InstKind::IsCtor { dst, .. }
        | InstKind::RecordLit { dst, .. }
        | InstKind::Record { dst, .. }
        | InstKind::IsRecord { dst, .. }
        | InstKind::RecordArity { dst, .. }
        | InstKind::IsTuple { dst, .. }
        | InstKind::IsList { dst, .. }
        | InstKind::Project { dst, .. }
        | InstKind::IterStart { dst, .. }
        | InstKind::TyParamCall { dst, .. }
        | InstKind::TypeLiteral { dst, .. }
        | InstKind::Deref { dst, .. } => vec![dst.0 as usize],
        InstKind::IsTryUnwrap { dst, inner, .. } => vec![dst.0 as usize, inner.0 as usize],
        // `check r: T` without coercion only tests `r`; `x[i] = v` changes an
        // element, not the list's type.
        InstKind::CheckType { .. } | InstKind::SetIndex { .. } | InstKind::Error { .. } => {
            Vec::new()
        }
    }
}

/// The declared type of a constant: an integer literal's width is decided by
/// its use, so only the self-evident ones count.
fn constant_type(value: &xur_bytecode::Constant) -> Declared {
    use xur_bytecode::Constant;
    match value {
        Constant::Bool(_) => Declared::Known(RtType::Prim(PrimTy::Bool)),
        Constant::Str(_) => Declared::Known(RtType::Prim(PrimTy::Str)),
        Constant::Unit => Declared::Known(RtType::Unit),
        // An integer is a valid list index whatever its width.
        Constant::Int(_) => Declared::Known(RtType::Prim(PrimTy::Int(IntKind::I64))),
        Constant::Bytes(_) => Declared::Known(RtType::Prim(PrimTy::Bytes)),
        // Typed by inference, and a `UInt` left to the interpreter.
        Constant::Float(_) | Constant::UInt(_) => Declared::Unknown,
    }
}
