//! Whether a `u64` register holds a `u64` or a `usize`.
//!
//! The two are one native type, and what the interpreter computes from either
//! is a `u64`. They differ in the error for an untyped integer that takes the
//! type of the other operand and doesn't fit it, which names the type.

use super::*;

/// Which of `u64` and `usize` each `u64` register holds.
pub(crate) struct UnsignedKinds(Vec<Option<IntKind>>);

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
        /// What the definitions seen so far say.
        #[derive(Clone, Copy, PartialEq)]
        enum Seen {
            Nothing,
            Only(IntKind),
            Unclear,
        }
        let declared_kind = |reg: usize| match &declared[reg] {
            Some(RtType::Prim(PrimTy::Int(kind))) => Seen::Only(*kind),
            _ => Seen::Unclear,
        };
        let mut seen = vec![Seen::Nothing; types.len()];
        for (reg, seen) in seen.iter_mut().enumerate().take(inputs(function)) {
            *seen = declared_kind(reg);
        }
        loop {
            let before = seen.clone();
            for block in &function.blocks {
                for inst in &block.insts {
                    for dst in crate::static_types::defined_registers(&inst.kind) {
                        let kind = match &inst.kind {
                            InstKind::Copy { .. } if let Some(cast) = casts.get(&(dst as u32)) => {
                                match cast.target {
                                    CastTarget::Int(kind) => Seen::Only(kind),
                                    CastTarget::Float(_) => Seen::Unclear,
                                }
                            }
                            InstKind::Copy { src, .. }
                            | InstKind::Unary {
                                op: UnOp::BitNot,
                                src,
                                ..
                            } => seen[src.0 as usize],
                            InstKind::Binary { .. } => Seen::Only(IntKind::U64),
                            _ => declared_kind(dst),
                        };
                        seen[dst] = match (seen[dst], kind) {
                            (Seen::Nothing, kind) | (kind, Seen::Nothing) => kind,
                            (a, b) if a == b => a,
                            _ => Seen::Unclear,
                        };
                    }
                }
                if let Terminator::Next { item, .. } = &block.term {
                    seen[item.0 as usize] = declared_kind(item.0 as usize);
                }
            }
            if seen == before {
                break;
            }
        }
        Self(
            seen.into_iter()
                .map(|seen| match seen {
                    Seen::Only(kind) => Some(kind),
                    Seen::Nothing | Seen::Unclear => None,
                })
                .collect(),
        )
    }

    /// The type `reg`, a `u64` register, holds; `None` if that isn't clear.
    pub(crate) fn kind(&self, reg: Reg) -> Option<IntKind> {
        self.0[reg.0 as usize]
    }
}
