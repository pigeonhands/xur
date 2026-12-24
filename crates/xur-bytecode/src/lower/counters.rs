//! Variables that only ever hold untyped integers.
//!
//! In `let i = 0; while i < n { i = i + 1; }` everything assigned to `i` is
//! made of integer literals and `i` itself. Such a value has no width of its
//! own, whichever way the program goes, so assigning it needs no check. This
//! finds those variables, those that count with each other included
//! (`total = total + i`).

use std::collections::{HashMap, HashSet};

use xur_ast::visit::{self, Visitor};
use xur_ast::{BinOpKind, Block, Expr, ExprKind, LitKind, NodeId, PatKind, Stmt, StmtKind, UnOp};
use xur_resolve::{Res, Resolutions};

/// The variables of `body`, and of the closures in it, that only ever hold
/// untyped integers.
pub(super) fn untyped_counters(body: &Block, resolutions: &Resolutions) -> HashSet<NodeId> {
    let mut assigned = AssignedValues {
        resolutions,
        lets: HashMap::new(),
        assignments: Vec::new(),
    };
    assigned.visit_block(body);
    let mut counters: HashSet<NodeId> = assigned.lets.keys().copied().collect();
    // Dropping one may make another's values typed.
    loop {
        let is_untyped = |expr: &Expr| is_untyped_int(expr, &counters, resolutions);
        let typed: Vec<NodeId> = assigned
            .lets
            .iter()
            .map(|(&binding, &init)| (binding, is_untyped(init)))
            .chain(assigned.assignments.iter().map(|&(binding, op, value)| {
                (binding, op.is_none_or(keeps_untyped) && is_untyped(value))
            }))
            .filter(|&(binding, untyped)| !untyped && counters.contains(&binding))
            .map(|(binding, _)| binding)
            .collect();
        if typed.is_empty() {
            return counters;
        }
        for binding in typed {
            counters.remove(&binding);
        }
    }
}

/// Whether `expr` is an untyped integer whenever `counters` hold them.
fn is_untyped_int(expr: &Expr, counters: &HashSet<NodeId>, resolutions: &Resolutions) -> bool {
    let is_untyped = |expr: &Expr| is_untyped_int(expr, counters, resolutions);
    match &expr.kind {
        // A literal above `i64::MAX` is a `u64`.
        ExprKind::Lit(lit) => {
            matches!(lit.kind, LitKind::Int(value) if i64::try_from(value).is_ok())
        }
        ExprKind::Paren(inner) | ExprKind::Unary(UnOp::Neg, inner) => is_untyped(inner),
        ExprKind::Binary(op, lhs, rhs) => {
            keeps_untyped(op.kind) && is_untyped(lhs) && is_untyped(rhs)
        }
        ExprKind::Path(path) => matches!(
            resolutions.resolution_of(path.id),
            Some(Res::Local(binding)) if counters.contains(&binding)
        ),
        _ => false,
    }
}

/// Whether `op` on two untyped integers gives another.
fn keeps_untyped(op: BinOpKind) -> bool {
    match op {
        BinOpKind::Add
        | BinOpKind::Sub
        | BinOpKind::Mul
        | BinOpKind::Div
        | BinOpKind::Rem
        | BinOpKind::BitAnd
        | BinOpKind::BitOr
        | BinOpKind::BitXor
        | BinOpKind::Shl
        | BinOpKind::Shr => true,
        BinOpKind::And
        | BinOpKind::Or
        | BinOpKind::Eq
        | BinOpKind::Ne
        | BinOpKind::Lt
        | BinOpKind::Le
        | BinOpKind::Gt
        | BinOpKind::Ge => false,
    }
}

/// What a body's variables are given.
struct AssignedValues<'ast, 'r> {
    resolutions: &'r Resolutions,
    /// The first value of each variable without a written type.
    lets: HashMap<NodeId, &'ast Expr>,
    /// Each assignment to a variable, with the operator of a compound one.
    assignments: Vec<(NodeId, Option<BinOpKind>, &'ast Expr)>,
}

impl<'ast> AssignedValues<'ast, '_> {
    fn assign(&mut self, place: &Expr, op: Option<BinOpKind>, value: &'ast Expr) {
        match &place.kind {
            ExprKind::Paren(inner) => self.assign(inner, op, value),
            ExprKind::Path(path) => {
                if let Some(Res::Local(binding)) = self.resolutions.resolution_of(path.id) {
                    self.assignments.push((binding, op, value));
                }
            }
            // A field or an element: an integer has none.
            _ => {}
        }
    }
}

impl<'ast> Visitor<'ast> for AssignedValues<'ast, '_> {
    fn visit_stmt(&mut self, stmt: &'ast Stmt) {
        if let StmtKind::Let(local) = &stmt.kind
            && let (PatKind::Ident(_), None, Some(init)) =
                (&local.pat.kind, &local.ty, local.init.as_deref())
            && self.resolutions.resolution_of(local.pat.id) == Some(Res::Local(local.pat.id))
        {
            self.lets.insert(local.pat.id, init);
        }
        visit::walk_stmt(self, stmt);
    }

    fn visit_expr(&mut self, expr: &'ast Expr) {
        match &expr.kind {
            ExprKind::Assign(place, value, _) => self.assign(place, None, value),
            ExprKind::AssignOp(op, place, value) => self.assign(place, Some(op.kind), value),
            _ => {}
        }
        visit::walk_expr(self, expr);
    }
}
