//! Whether a `u64` register holds a `u64` or a `usize`.
//!
//! The two are one native type, and what the interpreter computes from either
//! is a `u64`. They differ in the error for an untyped integer that takes the
//! type of the other operand and doesn't fit it, which names the type.
//!
//! `let total: usize = 0; total = total + i` holds first one and then the
//! other. Compiled code keeps the type of such a register beside it.

use super::*;

/// Which of `u64` and `usize` a register holds.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum UnsignedKind {
    /// Always this one.
    Known(IntKind),
    /// One after the other: each definition says which (see
    /// [`UnsignedKinds::defined`]).
    Changing,
    /// A value whose type nothing declares.
    Unknown,
}

/// Which of `u64` and `usize` each `u64` register holds.
pub(crate) struct UnsignedKinds(Vec<Option<UnsignedKind>>);

/// What a definition gives its register.
#[derive(Clone, Copy)]
pub(crate) enum DefinedKind {
    Is(IntKind),
    /// What this register holds.
    SameAs(Reg),
    /// What the register holds already.
    Unchanged,
}

impl UnsignedKinds {
    /// `declared` are the registers' declared types. An instruction that
    /// computes gives a `u64`, and a copy what it copies; any other result
    /// is one of the two only where its type is declared.
    pub(super) fn of(
        function: &Function,
        types: &[NativeTy],
        casts: &HashMap<u32, Cast>,
        declared: &[Option<RtType>],
    ) -> Self {
        let declared_kind = |reg: usize| match &declared[reg] {
            Some(RtType::Prim(PrimTy::Int(kind))) => UnsignedKind::Known(*kind),
            _ => UnsignedKind::Unknown,
        };
        // What the definitions seen so far say.
        let mut seen: Vec<Option<UnsignedKind>> = vec![None; types.len()];
        for (reg, seen) in seen.iter_mut().enumerate().take(inputs(function)) {
            *seen = Some(match Self::parameter(function, reg) {
                Some(kind) => UnsignedKind::Known(kind),
                None => declared_kind(reg),
            });
        }
        loop {
            let before = seen.clone();
            for block in &function.blocks {
                for inst in &block.insts {
                    for dst in crate::static_types::defined_registers(&inst.kind) {
                        let kind = match Self::defined(casts, &inst.kind) {
                            Some(DefinedKind::Is(kind)) => Some(UnsignedKind::Known(kind)),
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
        Self(seen)
    }

    /// The integer type `reg` starts as, if it is a parameter declared as one.
    pub(crate) fn parameter(function: &Function, reg: usize) -> Option<IntKind> {
        let index = reg.checked_sub(function.captures as usize)?;
        match function.param_types.get(index)? {
            Some(RtType::Prim(PrimTy::Int(kind))) => Some(*kind),
            _ => None,
        }
    }

    /// The type `reg`, a `u64` register, holds.
    pub(crate) fn kind(&self, reg: Reg) -> UnsignedKind {
        self.0[reg.0 as usize].unwrap_or(UnsignedKind::Unknown)
    }

    /// The registers whose type changes.
    pub(crate) fn changing(&self) -> impl Iterator<Item = usize> + '_ {
        (0..self.0.len()).filter(|&reg| self.0[reg] == Some(UnsignedKind::Changing))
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
            InstKind::Binary { .. } => Some(DefinedKind::Is(IntKind::U64)),
            _ => None,
        }
    }
}

/// What a register holds that has definitions of both `a` and `b`; `None` for
/// one not worked out yet.
fn join(a: Option<UnsignedKind>, b: Option<UnsignedKind>) -> Option<UnsignedKind> {
    match (a, b) {
        (None, kind) | (kind, None) => kind,
        (Some(a), Some(b)) if a == b => Some(a),
        (Some(UnsignedKind::Unknown), _) | (_, Some(UnsignedKind::Unknown)) => {
            Some(UnsignedKind::Unknown)
        }
        (Some(_), Some(_)) => Some(UnsignedKind::Changing),
    }
}
