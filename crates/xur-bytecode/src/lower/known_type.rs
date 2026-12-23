//! Expressions whose number type follows from the declared types alone.
//!
//! In `i = i + 1`, with `i` declared `i64`, the sum is an `i64` too, so
//! storing it needs no check. Loops are full of such assignments.

use xur_ast::{BinOpKind, Expr, ExprKind, LitKind, UnOp};
use xur_resolve::{IntKind, PrimTy, Res};

use super::Lowerer;
use crate::ir::RtType;

/// Whether an operator on two numbers of the type `ty` gives another. On the
/// pointer-sized integers it gives an `i64` or a `u64`.
fn keeps_operand_type(ty: &RtType) -> bool {
    match ty {
        RtType::Prim(PrimTy::Int(kind)) => !matches!(kind, IntKind::Isize | IntKind::Usize),
        RtType::Prim(PrimTy::Float(_)) => true,
        _ => false,
    }
}

impl Lowerer<'_> {
    /// Whether the value of `expr`, if it has one at all, is a number of
    /// exactly the type `ty`. `false` when that can't be told from the
    /// declared types.
    ///
    /// Only the result of an operator is known: a variable named alone may be
    /// one declared without a value, which holds `()`.
    pub(super) fn is_known_number(&self, expr: &Expr, ty: &RtType) -> bool {
        if !keeps_operand_type(ty) {
            return false;
        }
        match &expr.kind {
            ExprKind::Paren(inner) => self.is_known_number(inner, ty),
            ExprKind::Unary(UnOp::Neg, inner) => self.is_known_operand(inner, ty),
            ExprKind::Binary(op, lhs, rhs) => self.is_known_result(op.kind, lhs, rhs, ty),
            _ => false,
        }
    }

    /// Whether an operator that accepts `expr` has a `ty` in it.
    fn is_known_operand(&self, expr: &Expr, ty: &RtType) -> bool {
        match &expr.kind {
            ExprKind::Paren(inner) => self.is_known_operand(inner, ty),
            ExprKind::Path(path) => match self.resolutions.resolution_of(path.id) {
                Some(Res::Local(binding)) => self.local_types.get(&binding) == Some(ty),
                _ => false,
            },
            _ => self.is_known_number(expr, ty),
        }
    }

    /// [`is_known_number`](Self::is_known_number) of `lhs op rhs`, for a number
    /// type `ty`.
    pub(super) fn is_known_result(
        &self,
        op: BinOpKind,
        lhs: &Expr,
        rhs: &Expr,
        ty: &RtType,
    ) -> bool {
        let keeps_type = match op {
            BinOpKind::Add
            | BinOpKind::Sub
            | BinOpKind::Mul
            | BinOpKind::Div
            | BinOpKind::Rem
            | BinOpKind::BitAnd
            | BinOpKind::BitOr
            | BinOpKind::BitXor => true,
            BinOpKind::Shl
            | BinOpKind::Shr
            | BinOpKind::And
            | BinOpKind::Or
            | BinOpKind::Eq
            | BinOpKind::Ne
            | BinOpKind::Lt
            | BinOpKind::Le
            | BinOpKind::Gt
            | BinOpKind::Ge => false,
        };
        // An integer literal takes the type of the typed integer beside it.
        let joins = |expr: &Expr| {
            matches!(ty, RtType::Prim(PrimTy::Int(_)))
                && matches!(&expr.kind, ExprKind::Lit(lit) if matches!(lit.kind, LitKind::Int(_)))
        };
        let known = |expr: &Expr| self.is_known_operand(expr, ty);
        let (known_lhs, known_rhs) = (known(lhs), known(rhs));
        keeps_operand_type(ty)
            && keeps_type
            && (known_lhs || known_rhs)
            && (known_lhs || joins(lhs))
            && (known_rhs || joins(rhs))
    }
}
