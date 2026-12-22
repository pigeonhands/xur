//! The operands of one operation, evaluated left to right.
//!
//! A local variable is read by naming its register, with no instruction.
//! That is only right if the variable still holds the same value when the
//! operation runs: in `x + { x = 10; x }` the left operand is the `x` from
//! before the block. So an operand that is a local variable is copied to a
//! register of its own when an operand evaluated after it assigns that
//! variable. Nothing is copied otherwise, which is nearly always.

use xur_ast::visit::{self, Visitor};
use xur_ast::{Expr, ExprKind, NodeId};
use xur_resolve::{Res, Resolutions};

use super::Lowerer;
use crate::ir::{InstKind, Reg};

impl Lowerer<'_> {
    /// Lowers `expr`, an operand evaluated before the operands `later` of
    /// the same operation, returning a register that still holds its value
    /// once those have run.
    pub(super) fn operand_before<'e>(
        &mut self,
        expr: &Expr,
        later: impl IntoIterator<Item = &'e Expr>,
    ) -> Reg {
        let reg = self.expr(expr);
        self.keep_through(expr, reg, later)
    }

    /// The register to read `expr`'s value from after `later` has run,
    /// given that it is in `reg` now.
    pub(super) fn keep_through<'e>(
        &mut self,
        expr: &Expr,
        reg: Reg,
        later: impl IntoIterator<Item = &'e Expr>,
    ) -> Reg {
        let Some(local) = self.local_read_by(expr) else {
            return reg;
        };
        let mut search = AssignmentSearch {
            resolutions: self.resolutions,
            local,
            found: false,
        };
        for expr in later {
            search.visit_expr(expr);
        }
        if !search.found {
            return reg;
        }
        let dst = self.new_reg();
        self.emit(InstKind::Copy { dst, src: reg }, expr.span);
        dst
    }

    /// Lowers `exprs`, the operands of one operation, in order.
    pub(super) fn operands(&mut self, exprs: &[Expr]) -> Vec<Reg> {
        exprs
            .iter()
            .enumerate()
            .map(|(index, expr)| self.operand_before(expr, &exprs[index + 1..]))
            .collect()
    }

    /// The local variable `expr` reads, if that is all it does.
    fn local_read_by(&self, expr: &Expr) -> Option<NodeId> {
        match &expr.kind {
            ExprKind::Paren(inner) => self.local_read_by(inner),
            ExprKind::Path(path) => match self.resolutions.resolution_of(path.id) {
                Some(Res::Local(binding)) => Some(binding),
                _ => None,
            },
            _ => None,
        }
    }
}

/// Looks for an assignment to one local variable, or to a part of it.
struct AssignmentSearch<'a> {
    resolutions: &'a Resolutions,
    local: NodeId,
    found: bool,
}

impl AssignmentSearch<'_> {
    /// Whether `place` is the variable or a field or element of it.
    fn is_in_local(&self, place: &Expr) -> bool {
        match &place.kind {
            ExprKind::Paren(inner) | ExprKind::Field(inner, _) | ExprKind::Index(inner, _) => {
                self.is_in_local(inner)
            }
            ExprKind::Path(path) => {
                self.resolutions.resolution_of(path.id) == Some(Res::Local(self.local))
            }
            _ => false,
        }
    }
}

impl<'ast> Visitor<'ast> for AssignmentSearch<'_> {
    fn visit_expr(&mut self, expr: &'ast Expr) {
        if self.found {
            return;
        }
        match &expr.kind {
            ExprKind::Assign(place, ..) | ExprKind::AssignOp(_, place, _)
                if self.is_in_local(place) =>
            {
                self.found = true;
            }
            _ => visit::walk_expr(self, expr),
        }
    }
}
