//! Places: the targets of assignments such as `xs[i].count = 1` and
//! `xs[i].count += 1`.
//!
//! A place is lowered once into a [`Place`], evaluating the expressions it
//! contains (a list, an index) into registers. It can then be read and
//! written any number of times without running those expressions again.

use xur_ast::{BinOp, BinOpKind, Expr, ExprKind};
use xur_span::{Span, Symbol};

use super::Lowerer;
use crate::ir::{FieldSlot, InstKind, Reg};

/// A place whose sub-expressions have been evaluated.
pub(super) enum Place {
    /// A local variable, held in this register.
    Local(Reg),
    /// A field of another place. Structs are values, so writing the field
    /// builds an updated struct and writes that to `base`.
    Field { base: Box<Place>, field: Symbol },
    /// An element of the list, map or bytes in `base`; these are shared, so
    /// the element changes in place.
    Index { base: Reg, index: Reg },
    /// Not something that can be assigned to, at `span`.
    Invalid { message: &'static str, span: Span },
}

impl Lowerer<'_> {
    /// `place op= value`: reads the place, applies the operator and stores
    /// the result back, evaluating the place's sub-expressions once.
    pub(super) fn assign_op(&mut self, op: BinOp, place: &Expr, value: &Expr, span: Span) -> Reg {
        if matches!(op.kind, BinOpKind::And | BinOpKind::Or) {
            return self.error("this operator has no compound assignment", op.span);
        }
        let place = self.lower_place(place);
        let current = self.read_place(&place, span);
        let value = self.expr(value);
        let result = self.new_reg();
        self.emit(
            InstKind::Binary {
                dst: result,
                op: op.kind,
                lhs: current,
                rhs: value,
            },
            span,
        );
        self.write_place(&place, result, span);
        self.unit(span)
    }

    /// Evaluates the sub-expressions of `place`, leaving it ready to be read
    /// and written.
    pub(super) fn lower_place(&mut self, place: &Expr) -> Place {
        match &place.kind {
            ExprKind::Path(_) => match self.local_place(place) {
                Some(local) => Place::Local(local),
                None => Place::Invalid {
                    message: "only local variables can be assigned to",
                    span: place.span,
                },
            },
            ExprKind::Field(base, field) => Place::Field {
                base: Box::new(self.lower_place(base)),
                field: field.name,
            },
            ExprKind::Index(base, index) => Place::Index {
                base: self.expr(base),
                index: self.expr(index),
            },
            ExprKind::Paren(inner) => self.lower_place(inner),
            _ => Place::Invalid {
                message: "this cannot be assigned to",
                span: place.span,
            },
        }
    }

    /// The current value of `place`.
    pub(super) fn read_place(&mut self, place: &Place, span: Span) -> Reg {
        match place {
            &Place::Local(local) => local,
            Place::Field { base, field } => {
                let base = self.read_place(base, span);
                let dst = self.new_reg();
                self.emit(
                    InstKind::Field {
                        dst,
                        base,
                        field: *field,
                        slot: FieldSlot::default(),
                    },
                    span,
                );
                dst
            }
            &Place::Index { base, index } => {
                let dst = self.new_reg();
                self.emit(InstKind::Index { dst, base, index }, span);
                dst
            }
            &Place::Invalid { message, span } => self.error(message, span),
        }
    }

    /// Stores `value` in `place`.
    pub(super) fn write_place(&mut self, place: &Place, value: Reg, span: Span) {
        match place {
            &Place::Local(local) => self.emit(
                InstKind::Copy {
                    dst: local,
                    src: value,
                },
                span,
            ),
            Place::Field { base, field } => {
                // A field of a local is written in place (`dst == base`), so
                // the VM can update the struct without copying it.
                let (dst, current) = match **base {
                    Place::Local(local) => (local, local),
                    _ => (self.new_reg(), self.read_place(base, span)),
                };
                self.emit(
                    InstKind::SetField {
                        dst,
                        base: current,
                        field: *field,
                        value,
                        slot: FieldSlot::default(),
                    },
                    span,
                );
                if !matches!(**base, Place::Local(_)) {
                    self.write_place(base, dst, span);
                }
            }
            &Place::Index { base, index } => {
                self.emit(InstKind::SetIndex { base, index, value }, span);
            }
            // Reading the place already reported it.
            Place::Invalid { .. } => {}
        }
    }
}
