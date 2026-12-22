//! The parameters and `let` bindings in scope at a position.

use xur_ast::visit::{self, Visitor};
use xur_ast::{Arm, Block, Expr, ExprKind, FnDecl, Item, ItemKind, NodeId, Pat, PatKind, StmtKind};
use xur_span::{Ident, Span};

use crate::state::AnalysisState;

/// A variable: its name and the pattern that binds it.
#[derive(Debug, Clone, Copy)]
pub struct LocalBinding {
    pub ident: Ident,
    pub pattern: NodeId,
}

/// The variables code written at the global `offset` can name, innermost
/// last: the parameters of the functions and closures around it, and the
/// bindings made before it in the blocks, loops and match arms around it.
/// A name bound twice is listed once, as its innermost binding.
pub fn locals_in_scope(state: &AnalysisState, offset: usize) -> Vec<LocalBinding> {
    let Some(module) = state
        .program
        .krate
        .modules
        .iter()
        .find(|module| holds(module.ast.span, offset))
    else {
        return Vec::new();
    };
    let mut scope = Scope {
        offset,
        bindings: Vec::new(),
    };
    scope.visit_module(&module.ast);
    let mut innermost: Vec<LocalBinding> = Vec::new();
    for binding in scope.bindings.into_iter().rev() {
        if innermost.iter().all(|b| b.ident.name != binding.ident.name) {
            innermost.push(binding);
        }
    }
    innermost.reverse();
    innermost
}

fn holds(span: Span, offset: usize) -> bool {
    span.start <= offset && offset <= span.end
}

struct Scope {
    offset: usize,
    bindings: Vec<LocalBinding>,
}

impl Scope {
    /// Every name `pattern` binds.
    fn bind(&mut self, pattern: &Pat) {
        struct Names<'a>(&'a mut Vec<LocalBinding>);
        impl<'ast> Visitor<'ast> for Names<'_> {
            fn visit_pat(&mut self, pat: &'ast Pat) {
                if let PatKind::Ident(ident) = &pat.kind {
                    self.0.push(LocalBinding {
                        ident: *ident,
                        pattern: pat.id,
                    });
                }
                visit::walk_pat(self, pat);
            }
        }
        Names(&mut self.bindings).visit_pat(pattern);
    }

    fn bind_parameters(&mut self, decl: &FnDecl) {
        for parameter in &decl.inputs {
            self.bind(&parameter.pat);
        }
    }
}

impl<'ast> Visitor<'ast> for Scope {
    fn visit_item(&mut self, item: &'ast Item) {
        if !holds(item.span, self.offset) {
            return;
        }
        if let ItemKind::Fn(function) = &item.kind {
            // A function sees none of the variables around it.
            self.bindings.clear();
            self.bind_parameters(&function.decl);
        }
        visit::walk_item(self, item);
    }

    fn visit_block(&mut self, block: &'ast Block) {
        if !holds(block.span, self.offset) {
            return;
        }
        for statement in &block.stmts {
            if let StmtKind::Let(local) = &statement.kind
                && statement.span.end <= self.offset
            {
                self.bind(&local.pat);
            }
        }
        visit::walk_block(self, block);
    }

    fn visit_expr(&mut self, expr: &'ast Expr) {
        if !holds(expr.span, self.offset) {
            return;
        }
        match &expr.kind {
            ExprKind::Closure(closure) if holds(closure.body.span, self.offset) => {
                self.bind_parameters(&closure.decl);
            }
            ExprKind::ForLoop { pat, body, .. } if holds(body.span, self.offset) => {
                self.bind(pat);
            }
            _ => {}
        }
        visit::walk_expr(self, expr);
    }

    fn visit_arm(&mut self, arm: &'ast Arm) {
        if holds(arm.body.span, self.offset) {
            self.bind(&arm.pat);
        }
        visit::walk_arm(self, arm);
    }
}
