//! What the source tells of a variable's type: the one written for it, or that
//! of a first value whose type follows from literals and declared types alone.
//!
//! In `i = i + 1`, with `i` declared `i64`, the sum is an `i64` too, so
//! storing it needs no check. Loops are full of such assignments.

use xur_ast::{BinOpKind, Expr, ExprKind, LitKind, Local, UnOp};
use xur_resolve::{FloatKind, IntKind, PrimTy, Res};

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

fn is_float(ty: &RtType) -> bool {
    matches!(ty, RtType::Prim(PrimTy::Float(_)))
}

/// Whether `op` is one of `+ - * / %`.
fn is_arithmetic(op: BinOpKind) -> bool {
    matches!(
        op,
        BinOpKind::Add | BinOpKind::Sub | BinOpKind::Mul | BinOpKind::Div | BinOpKind::Rem
    )
}

impl Lowerer<'_> {
    /// Remembers what `local` says of the type of the variables it binds.
    ///
    /// A variable without a written type has that of its first value. Where
    /// that is a number of a type told here, it is as if it were written;
    /// anywhere else, assigning compares with the value the variable holds.
    pub(super) fn record_let_type(&mut self, local: &Local) {
        if let Some(ty) = &local.ty {
            self.record_binding_type(&local.pat, ty);
        }
        let Some(binding) = self.binding_of(&local.pat) else {
            return;
        };
        let Some(init) = local.init.as_deref() else {
            self.unset_locals.insert(binding);
            return;
        };
        if self.is_dynamic(binding) || self.local_types.contains_key(&binding) {
            return;
        }
        if let Some(ty) = self.first_number_type(init) {
            self.local_types.insert(binding, ty);
            return;
        }
        let word_types = [PrimTy::Str, PrimTy::Bool].map(RtType::Prim);
        if let Some(ty) = word_types.into_iter().find(|ty| self.is_known(init, ty)) {
            self.first_types.insert(binding, ty);
        }
    }

    /// Whether `expr`, if it has a value at all, is of exactly the type `ty`: a
    /// number, a string or a bool. `false` when the source doesn't tell.
    pub(super) fn is_known(&self, expr: &Expr, ty: &RtType) -> bool {
        match ty {
            RtType::Prim(PrimTy::Str) => self.is_known_str(expr),
            RtType::Prim(PrimTy::Bool) => self.is_known_bool(expr),
            _ => self.is_known_number(expr, ty),
        }
    }

    /// Whether `expr` names a variable that always holds a value of type `ty`.
    fn names_a(&self, expr: &Expr, ty: PrimTy) -> bool {
        let ExprKind::Path(path) = &expr.kind else {
            return false;
        };
        let Some(Res::Local(binding)) = self.resolutions.resolution_of(path.id) else {
            return false;
        };
        let known = self.local_types.get(&binding);
        known.or_else(|| self.first_types.get(&binding)) == Some(&RtType::Prim(ty))
            // It holds `()` until it is given one.
            && !self.unset_locals.contains(&binding)
    }

    fn is_known_str(&self, expr: &Expr) -> bool {
        match &expr.kind {
            ExprKind::Lit(lit) => matches!(lit.kind, LitKind::Str(_)),
            ExprKind::Paren(inner) => self.is_known_str(inner),
            ExprKind::Binary(op, lhs, rhs) => {
                op.kind == BinOpKind::Add && self.is_known_str(lhs) && self.is_known_str(rhs)
            }
            _ => self.names_a(expr, PrimTy::Str),
        }
    }

    fn is_known_bool(&self, expr: &Expr) -> bool {
        match &expr.kind {
            ExprKind::Lit(lit) => matches!(lit.kind, LitKind::Bool(_)),
            ExprKind::Paren(inner) => self.is_known_bool(inner),
            ExprKind::Unary(UnOp::Not, _) => true,
            ExprKind::Binary(op, lhs, rhs) => match op.kind {
                BinOpKind::Eq
                | BinOpKind::Ne
                | BinOpKind::Lt
                | BinOpKind::Le
                | BinOpKind::Gt
                | BinOpKind::Ge => true,
                // One of the operands.
                BinOpKind::And | BinOpKind::Or => {
                    self.is_known_bool(lhs) && self.is_known_bool(rhs)
                }
                BinOpKind::Add
                | BinOpKind::Sub
                | BinOpKind::Mul
                | BinOpKind::Div
                | BinOpKind::Rem
                | BinOpKind::BitAnd
                | BinOpKind::BitOr
                | BinOpKind::BitXor
                | BinOpKind::Shl
                | BinOpKind::Shr => false,
            },
            _ => self.names_a(expr, PrimTy::Bool),
        }
    }

    /// The type of `expr`, when it is a number of a type the source tells. An
    /// integer literal has none yet: it takes that of the integer it meets.
    fn first_number_type(&self, expr: &Expr) -> Option<RtType> {
        let float = |kind| RtType::Prim(PrimTy::Float(kind));
        let ty = match &expr.kind {
            ExprKind::Paren(inner) | ExprKind::Unary(UnOp::Neg, inner) => {
                self.first_number_type(inner)?
            }
            ExprKind::Lit(lit) if matches!(lit.kind, LitKind::Float(_)) => float(FloatKind::F64),
            ExprKind::Path(path) => match self.resolutions.resolution_of(path.id) {
                Some(Res::Local(binding)) => self.local_types.get(&binding)?.clone(),
                _ => return None,
            },
            ExprKind::Cast(_, ty) => self.rt_type(ty)?,
            ExprKind::Binary(op, lhs, rhs) => {
                let (left, right) = (self.first_number_type(lhs), self.first_number_type(rhs));
                let ty = left.clone().or_else(|| right.clone())?;
                if self.is_known_result(op.kind, lhs, rhs, &ty) {
                    ty
                } else if is_arithmetic(op.kind) && is_float(&left?) && is_float(&right?) {
                    // An `f32` beside an `f64` (a float literal is one).
                    float(FloatKind::F64)
                } else {
                    return None;
                }
            }
            _ => return None,
        };
        matches!(ty, RtType::Prim(PrimTy::Int(_) | PrimTy::Float(_))).then_some(ty)
    }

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
            ExprKind::Lit(lit) => {
                matches!(lit.kind, LitKind::Float(_))
                    && *ty == RtType::Prim(PrimTy::Float(FloatKind::F64))
            }
            ExprKind::Cast(_, cast) => self.rt_type(cast).as_ref() == Some(ty),
            _ => self.is_known_number(expr, ty),
        }
    }

    /// [`is_known`](Self::is_known) of the result of `lhs op rhs`.
    pub(super) fn is_known_result(
        &self,
        op: BinOpKind,
        lhs: &Expr,
        rhs: &Expr,
        ty: &RtType,
    ) -> bool {
        if *ty == RtType::Prim(PrimTy::Str) {
            return op == BinOpKind::Add && self.is_known_str(lhs) && self.is_known_str(rhs);
        }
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
