//! Giving the registers an instruction names other numbers.

use crate::ir::{InstKind, RecordFields, Reg, Terminator};

impl InstKind {
    /// Replaces every register this instruction reads or writes with
    /// `renumber` of it.
    pub(crate) fn renumber(&mut self, renumber: &impl Fn(Reg) -> Reg) {
        let one = |reg: &mut Reg| *reg = renumber(*reg);
        let all = |regs: &mut Vec<Reg>| regs.iter_mut().for_each(one);
        match self {
            InstKind::Const { dst, value: _ }
            | InstKind::Def { dst, def: _ }
            | InstKind::TypeLiteral { dst, ty: _ } => one(dst),
            InstKind::Copy { dst, src }
            | InstKind::Assign {
                dst,
                src,
                may_be_unset: _,
            }
            | InstKind::Unary { dst, op: _, src } => [dst, src].into_iter().for_each(one),
            InstKind::AssignBinary {
                dst,
                op: _,
                lhs,
                rhs,
            }
            | InstKind::Binary {
                dst,
                op: _,
                lhs,
                rhs,
            } => [dst, lhs, rhs].into_iter().for_each(one),
            InstKind::Call {
                dst,
                callee,
                args,
                type_args: _,
            } => {
                [dst, callee].into_iter().for_each(one);
                all(args);
            }
            InstKind::CallStatic {
                dst,
                def: _,
                args,
                type_args: _,
            }
            | InstKind::TyParamCall {
                dst,
                type_param: _,
                method: _,
                args,
            } => {
                one(dst);
                all(args);
            }
            InstKind::MethodCall {
                dst,
                receiver,
                method: _,
                args,
                type_args: _,
            } => {
                [dst, receiver].into_iter().for_each(one);
                all(args);
            }
            InstKind::Field {
                dst,
                base,
                field: _,
                slot: _,
            } => [dst, base].into_iter().for_each(one),
            InstKind::SetField {
                dst,
                base,
                field: _,
                value,
                slot: _,
            } => [dst, base, value].into_iter().for_each(one),
            InstKind::Index { dst, base, index } => [dst, base, index].into_iter().for_each(one),
            InstKind::SetIndex { base, index, value } => {
                [base, index, value].into_iter().for_each(one);
            }
            InstKind::Tuple { dst, items }
            | InstKind::List {
                dst,
                items,
                elem: _,
            }
            | InstKind::Map {
                dst,
                entries: items,
            }
            | InstKind::Adt {
                dst,
                ctor: _,
                fields: items,
            }
            | InstKind::Closure {
                dst,
                function: _,
                captures: items,
            } => {
                one(dst);
                all(items);
            }
            InstKind::Range {
                dst,
                start,
                end,
                inclusive: _,
            } => {
                one(dst);
                start.iter_mut().chain(end).for_each(one);
            }
            InstKind::RecordLit { dst, fields } => {
                one(dst);
                fields.iter_mut().for_each(|(_, reg)| one(reg));
            }
            InstKind::Record {
                dst,
                ty: _,
                variant: _,
                fields,
            } => {
                one(dst);
                match fields {
                    RecordFields::Positional(regs) => all(regs),
                    RecordFields::Named(fields) => {
                        fields.iter_mut().for_each(|(_, reg)| one(reg));
                    }
                }
            }
            InstKind::IsCtor {
                dst,
                value,
                ctor: _,
            }
            | InstKind::IsRecord {
                dst,
                value,
                ty: _,
                variant: _,
            }
            | InstKind::RecordArity { dst, value, len: _ }
            | InstKind::IsTuple { dst, value, len: _ }
            | InstKind::IsList {
                dst,
                value,
                len: _,
                at_least: _,
            }
            | InstKind::Project {
                dst,
                value,
                index: _,
            } => [dst, value].into_iter().for_each(one),
            InstKind::CheckType {
                value,
                ty: _,
                coerce: _,
            } => one(value),
            InstKind::IterStart { dst, iterable } => [dst, iterable].into_iter().for_each(one),
            InstKind::Deref { dst, ptr } => [dst, ptr].into_iter().for_each(one),
            InstKind::IsTryUnwrap { dst, inner, value } => {
                [dst, inner, value].into_iter().for_each(one);
            }
            InstKind::Error { message: _ } => {}
        }
    }
}

impl Terminator {
    /// Replaces every register this terminator reads or writes with
    /// `renumber` of it.
    pub(crate) fn renumber(&mut self, renumber: &impl Fn(Reg) -> Reg) {
        let one = |reg: &mut Reg| *reg = renumber(*reg);
        match self {
            Terminator::Branch { cond, .. } => one(cond),
            Terminator::BranchCmp { lhs, rhs, .. } => [lhs, rhs].into_iter().for_each(one),
            Terminator::Return(value) | Terminator::TryReturn(value) => one(value),
            Terminator::Next { iter, item, .. } => [iter, item].into_iter().for_each(one),
            Terminator::Goto(_) | Terminator::NoMatch | Terminator::Unreachable => {}
        }
    }
}
