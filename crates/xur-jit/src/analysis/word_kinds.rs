//! Whether a 64-bit register holds a `u64` or a `usize`, an `i64` or an
//! `isize`.
//!
//! The two are one native type, and what the interpreter computes from either
//! is a `u64` (an `i64`). They differ as values: where one leaves compiled
//! code, for a list or a call or the caller, it has to be of its own type. So
//! does the error for an untyped integer that takes the type of the other
//! operand and doesn't fit it, which names the type.
//!
//! `let total: usize = 0; total = total + i` holds first one and then the
//! other. Compiled code keeps the type of such a register beside it.

use super::*;

/// Which of `u64` and `usize`, or of `i64` and `isize`, a register holds.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum WordKind {
    /// Always this one.
    Known(IntKind),
    /// One after the other: each definition says which (see
    /// [`WordKinds::defined`]).
    Changing,
    /// A value whose type nothing declares.
    Unknown,
}

/// Which type each 64-bit integer register holds.
pub(crate) struct WordKinds {
    kinds: Vec<Option<WordKind>>,
    /// What each capture and parameter starts as, where that is known.
    inputs: Vec<Option<IntKind>>,
}

/// What a definition gives its register.
#[derive(Clone, Copy)]
pub(crate) enum DefinedKind {
    Is(IntKind),
    /// The type numbers of its native type are computed in.
    Computed,
    /// What this register holds.
    SameAs(Reg),
    /// What the register holds already.
    Unchanged,
}

impl WordKinds {
    /// `declared` are the registers' declared types. An instruction that
    /// computes gives a `u64` or an `i64`, and a copy what it copies; any other result
    /// is one of the two only where its type is declared.
    pub(super) fn of(
        function: &Function,
        types: &[NativeTy],
        casts: &HashMap<u32, Cast>,
        declared: &[Option<RtType>],
    ) -> Self {
        let declared_kind = |reg: usize| match &declared[reg] {
            Some(RtType::Prim(PrimTy::Int(kind))) => WordKind::Known(*kind),
            _ => WordKind::Unknown,
        };
        // What the definitions seen so far say.
        let mut seen: Vec<Option<WordKind>> = vec![None; types.len()];
        for (reg, seen) in seen.iter_mut().enumerate().take(inputs(function)) {
            *seen = Some(match Self::parameter(function, reg) {
                Some(kind) => WordKind::Known(kind),
                None => declared_kind(reg),
            });
        }
        let inputs = seen
            .iter()
            .map(|kind| match kind {
                Some(WordKind::Known(kind)) => Some(*kind),
                Some(WordKind::Changing | WordKind::Unknown) | None => None,
            })
            .collect();
        loop {
            let before = seen.clone();
            for block in &function.blocks {
                for inst in &block.insts {
                    for dst in crate::static_types::defined_registers(&inst.kind) {
                        let kind = match Self::defined(casts, &inst.kind) {
                            Some(DefinedKind::Computed) => {
                                computed_kind(types[dst]).map(WordKind::Known)
                            }
                            Some(DefinedKind::Is(kind)) => Some(WordKind::Known(kind)),
                            Some(DefinedKind::SameAs(reg)) => seen[reg.0 as usize],
                            Some(DefinedKind::Unchanged) => None,
                            None => Some(declared_kind(dst)),
                        };
                        seen[dst] = join(seen[dst], kind);
                    }
                }
                if let Terminator::Next { item, .. } = &block.term {
                    let item = item.0 as usize;
                    seen[item] = join(seen[item], Some(declared_kind(item)));
                }
            }
            if seen == before {
                break;
            }
        }
        Self {
            kinds: seen,
            inputs,
        }
    }

    /// The integer type `reg` starts as, if it is a parameter declared as one.
    fn parameter(function: &Function, reg: usize) -> Option<IntKind> {
        let index = reg.checked_sub(function.captures as usize)?;
        match function.param_types.get(index)? {
            Some(RtType::Prim(PrimTy::Int(kind))) => Some(*kind),
            _ => None,
        }
    }

    /// The type `reg`, a capture or parameter, starts as, if that is known.
    pub(crate) fn input(&self, reg: usize) -> Option<IntKind> {
        self.inputs.get(reg).copied().flatten()
    }

    /// The type `reg`, a 64-bit integer register, holds.
    pub(crate) fn kind(&self, reg: Reg) -> WordKind {
        self.kinds[reg.0 as usize].unwrap_or(WordKind::Unknown)
    }

    /// The registers whose type changes.
    pub(crate) fn changing(&self) -> impl Iterator<Item = usize> + '_ {
        (0..self.kinds.len()).filter(|&reg| self.kinds[reg] == Some(WordKind::Changing))
    }

    /// The type `inst` gives the register it writes, if it is one that
    /// computes or copies: any other says nothing of it.
    pub(crate) fn defined(casts: &HashMap<u32, Cast>, inst: &InstKind) -> Option<DefinedKind> {
        match inst {
            InstKind::Copy { dst, .. } if let Some(cast) = casts.get(&dst.0) => match cast.target {
                CastTarget::Int(kind) => Some(DefinedKind::Is(kind)),
                CastTarget::Float(_) => None,
            },
            InstKind::Copy { src, .. }
            | InstKind::Unary {
                op: UnOp::BitNot,
                src,
                ..
            } => Some(DefinedKind::SameAs(*src)),
            InstKind::Assign { .. } => Some(DefinedKind::Unchanged),
            InstKind::Binary { .. } => Some(DefinedKind::Computed),
            _ => None,
        }
    }
}

/// The type a number computed in `ty` has; `None` if that isn't a 64-bit
/// integer, which only has one type.
pub(crate) fn computed_kind(ty: NativeTy) -> Option<IntKind> {
    match ty {
        NativeTy::I64 => Some(IntKind::I64),
        NativeTy::U64 => Some(IntKind::U64),
        NativeTy::I8
        | NativeTy::I16
        | NativeTy::I32
        | NativeTy::U8
        | NativeTy::U16
        | NativeTy::U32
        | NativeTy::F32
        | NativeTy::F64
        | NativeTy::Bool
        | NativeTy::Heap
        | NativeTy::Unit => None,
    }
}

/// The integer type the function returns, where it returns a 64-bit one: the
/// type it declares, or the one all the registers it returns hold.
pub(super) fn returned_kind(
    function: &Function,
    kinds: &WordKinds,
    ret: NativeTy,
) -> Option<IntKind> {
    let computed = computed_kind(ret)?;
    if let Some(RtType::Prim(PrimTy::Int(declared))) = &function.ret_type {
        return Some(*declared);
    }
    let returned = function.blocks.iter().filter_map(|block| match block.term {
        Terminator::Return(reg) => Some(kinds.kind(reg)),
        _ => None,
    });
    let returned = returned.map(Some).fold(None, join);
    match returned {
        Some(WordKind::Known(kind)) => Some(kind),
        Some(WordKind::Changing | WordKind::Unknown) | None => Some(computed),
    }
}

/// What a register holds that has definitions of both `a` and `b`; `None` for
/// one not worked out yet.
fn join(a: Option<WordKind>, b: Option<WordKind>) -> Option<WordKind> {
    match (a, b) {
        (None, kind) | (kind, None) => kind,
        (Some(a), Some(b)) if a == b => Some(a),
        (Some(WordKind::Unknown), _) | (_, Some(WordKind::Unknown)) => Some(WordKind::Unknown),
        (Some(_), Some(_)) => Some(WordKind::Changing),
    }
}
