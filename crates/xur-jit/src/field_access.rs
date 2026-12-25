//! Fields read and written through a pointer, by compiled code itself.
//!
//! `p.health` through a `*Player` is at a fixed distance from the address `p`
//! holds. When that distance is known ([`FnSource::field_place`]) and the
//! field is a number or a bool, the code loads or stores it there. It asks the
//! VM only for the address, by a call that does nothing else. A field of a struct in the struct (`p.at.x`) is one access
//! at the two distances added up, though the bytecode reads `p.at` whole
//! first and, to assign, writes it back whole after.
//!
//! The instructions an access stands for are compiled too, and run instead
//! when it can't be made: `p` is null, or points at something other than its
//! declared type. They raise the error, or read the field `p` really has.

use std::collections::{HashMap, HashSet};

use xur_bytecode::{Function, Inst, InstKind, PrimTy, Reg, RtType};

use crate::analysis::{NativeTy, native_ty};
use crate::{FieldPlace, FnSource};

/// One load or store that stands for the `instructions` starting where it is
/// planned.
pub(crate) struct FieldAccess {
    /// The register holding the pointer.
    pub(crate) pointer: Reg,
    /// The struct it must point at.
    pub(crate) pointee: u32,
    /// How far from the address the field is, in bytes.
    pub(crate) offset: u32,
    /// The field's own type.
    pub(crate) ty: NativeTy,
    pub(crate) kind: AccessKind,
    pub(crate) instructions: usize,
}

pub(crate) enum AccessKind {
    /// Into this register, which is of the field's type.
    Load(Reg),
    /// From this register, of the field's type or a float of the other
    /// width.
    Store(Reg),
    /// This integer, which is in the field's range.
    StoreInt(i64),
}

/// The most distant field reached directly: any farther is left to the VM.
const MAX_OFFSET: u32 = i32::MAX as u32;

/// What is known of `function`'s registers.
pub(crate) struct Registers<'a> {
    pub(crate) types: &'a [NativeTy],
    pub(crate) declared: &'a [Option<RtType>],
    pub(crate) untyped_ints: &'a HashSet<usize>,
    pub(crate) int_literals: &'a HashMap<usize, i64>,
}

/// The accesses `function`'s code makes itself, by the block and instruction
/// each starts at.
pub(crate) fn plan(
    function: &Function,
    source: &dyn FnSource,
    registers: &Registers<'_>,
) -> HashMap<(usize, usize), FieldAccess> {
    let mut reads: HashMap<Reg, usize> = HashMap::new();
    for block in &function.blocks {
        let operands = block.insts.iter().flat_map(|inst| inst.kind.operands());
        for reg in operands.chain(block.term.operands()) {
            *reads.entry(reg).or_default() += 1;
        }
    }
    let planner = Planner {
        source,
        registers,
        reads,
    };
    let mut accesses = HashMap::new();
    for (block_index, block) in function.blocks.iter().enumerate() {
        let mut index = 0;
        while index < block.insts.len() {
            let access = planner.access(&block.insts[index..]);
            let next = access.as_ref().map_or(1, |access| access.instructions);
            if let Some(access) = access {
                accesses.insert((block_index, index), access);
            }
            index += next;
        }
    }
    accesses
}

struct Planner<'a> {
    source: &'a dyn FnSource,
    registers: &'a Registers<'a>,
    /// How many times each register is read.
    reads: HashMap<Reg, usize>,
}

impl Planner<'_> {
    /// The access the first of `insts` starts, if they start one.
    fn access(&self, insts: &[Inst]) -> Option<FieldAccess> {
        let pointer = match insts.first()?.kind {
            InstKind::Field { base, .. } | InstKind::SetField { base, .. } => base,
            _ => return None,
        };
        let Some(RtType::Ptr(pointee)) = &self.registers.declared[pointer.0 as usize] else {
            return None;
        };
        let RtType::Adt { def: pointee, .. } = **pointee else {
            return None;
        };
        let pointee = pointee.as_u32();
        // Each struct read on the way to the field, as `(it, what it was read
        // from, the name it has there)`.
        let mut structs: Vec<(Reg, Reg, xur_span::Symbol)> = Vec::new();
        let mut holder = pointer;
        let mut holder_def = pointee;
        let mut offset = 0u32;
        loop {
            let depth = structs.len();
            match &insts.get(depth)?.kind {
                InstKind::Field {
                    dst, base, field, ..
                } if *base == holder => match self.source.field_place(holder_def, *field)? {
                    FieldPlace::Struct { offset: at, def } if self.reads.get(dst) == Some(&1) => {
                        offset = offset.checked_add(at)?;
                        structs.push((*dst, *base, *field));
                        (holder, holder_def) = (*dst, def);
                    }
                    FieldPlace::Struct { .. } => return None,
                    FieldPlace::Scalar { offset: at, size } => {
                        let ty = self.scalar(holder_def, *field, size)?;
                        return (self.registers.types[dst.0 as usize] == ty)
                            .then_some(AccessKind::Load(*dst))
                            .and_then(|kind| {
                                self.finish(
                                    pointer,
                                    pointee,
                                    offset.checked_add(at)?,
                                    ty,
                                    kind,
                                    depth + 1,
                                )
                            });
                    }
                },
                InstKind::SetField {
                    dst,
                    base,
                    field,
                    value,
                    ..
                } if *base == holder => {
                    let FieldPlace::Scalar { offset: at, size } =
                        self.source.field_place(holder_def, *field)?
                    else {
                        return None;
                    };
                    let ty = self.scalar(holder_def, *field, size)?;
                    let kind = self.stored(*value, ty)?;
                    // The structs are put back one in the other, the outermost
                    // where the pointer points.
                    let mut changed = *dst;
                    let writes_back = structs.iter().rev().enumerate().all(|(i, read)| {
                        let (_, from, name) = *read;
                        let back = insts.get(depth + 1 + i).map(|inst| &inst.kind);
                        let Some(InstKind::SetField {
                            dst,
                            base,
                            field,
                            value,
                            ..
                        }) = back
                        else {
                            return false;
                        };
                        let whole = *base == from
                            && *field == name
                            && *value == changed
                            && self.reads.get(value) == Some(&1);
                        changed = *dst;
                        whole
                    });
                    // What is left is the pointer, in its own variable.
                    return (writes_back && changed == pointer)
                        .then(|| offset.checked_add(at))
                        .flatten()
                        .and_then(|offset| {
                            self.finish(pointer, pointee, offset, ty, kind, 2 * depth + 1)
                        });
                }
                _ => return None,
            }
        }
    }

    fn finish(
        &self,
        pointer: Reg,
        pointee: u32,
        offset: u32,
        ty: NativeTy,
        kind: AccessKind,
        instructions: usize,
    ) -> Option<FieldAccess> {
        (offset <= MAX_OFFSET).then_some(FieldAccess {
            pointer,
            pointee,
            offset,
            ty,
            kind,
            instructions,
        })
    }

    /// The native type of the field `field` of `adt`, which is `size` bytes in
    /// memory: a number or a bool.
    fn scalar(&self, adt: u32, field: xur_span::Symbol, size: u32) -> Option<NativeTy> {
        let declared = self.source.field_type(adt, field)?;
        let ty = match declared {
            RtType::Prim(PrimTy::Int(_) | PrimTy::Float(_) | PrimTy::Bool) => native_ty(&declared)?,
            _ => return None,
        };
        let held = if ty == NativeTy::Bool {
            1
        } else {
            u32::from(ty.byte_width())
        };
        (held == size).then_some(ty)
    }

    /// How `value` is stored in a field of type `ty`, if converting it takes
    /// no check at run time.
    fn stored(&self, value: Reg, ty: NativeTy) -> Option<AccessKind> {
        let register = value.0 as usize;
        if ty.is_integer()
            && let Some(&literal) = self.registers.int_literals.get(&register)
        {
            return ty.holds(literal).then_some(AccessKind::StoreInt(literal));
        }
        let held = self.registers.types[register];
        let same = held == ty && !self.registers.untyped_ints.contains(&register);
        (same || (held.is_float() && ty.is_float())).then_some(AccessKind::Store(value))
    }
}
