//! Inferring the types in one body.
//!
//! Types flow both ways: each expression is checked against what its
//! context expects (a closure passed where `fn(T) -> U` is wanted learns
//! its parameter types from that), and inference variables collect what
//! the rest of the body says about the types not written down.

mod compat;
mod expr;
mod method;
mod pat;
mod table;

use std::collections::{HashMap, HashSet};

use xur_ast::{Block, FnRetTy, NodeId, Pat, PatKind, StmtKind, TyKind};
use xur_resolve::DefId;
use xur_span::Span;

use crate::env::{Body, Env};
use crate::results::TypeckResults;
use crate::ty::Ty;

pub(crate) use compat::{Conv, erase_params};

pub(crate) use method::builtin_of;
pub(crate) use table::{Table, VarKind};

/// Checks `body`, adding what it finds to the environment's results.
pub(crate) fn check_body(env: &Env<'_>, body: Body) {
    let mut fcx = FnCtxt::new(env);
    fcx.has_dynamic_typing = env.resolutions.has_dynamic_typing(body.def());
    match body {
        Body::Fn { def, item, imp } => {
            fcx.self_ty = imp.map(|imp| env.impl_self_ty(imp));
            for param in &item.decl.inputs {
                let ty = fcx.lower(&param.ty);
                fcx.check_pat(&param.pat, &ty);
                fcx.note_written(&param.pat, &param.ty, &ty);
            }
            let written = matches!(item.decl.output, FnRetTy::Ty(_));
            let ret = match &item.decl.output {
                FnRetTy::Ty(ty) => fcx.lower(ty),
                FnRetTy::Default(_) => fcx.table.fresh(),
            };
            let checked = written.then(|| erase_params(&ret));
            fcx.ret_stack.push(Ret {
                ty: ret.clone(),
                checked: checked.clone(),
            });
            let body_ty = fcx.check_block(&item.body, Some(&ret));
            fcx.table.unify(&ret, &body_ty);
            if let Some(checked) = &checked {
                let span = tail_span(&item.body);
                fcx.require(span, checked, &body_ty, Conv::Xur);
            }
            let ret = fcx.table.resolve(&ret);
            let results = fcx.finish();
            let mut state = env.state.borrow_mut();
            if !written {
                state.results.fn_returns.insert(def, ret);
            }
            state.results.extend(results);
        }
        Body::Const { def, item } => {
            let expected = item.ty.as_ref().map(|ty| fcx.lower(ty));
            let ty = fcx.check_expr(&item.expr, expected.as_ref());
            if let Some(expected) = &expected {
                fcx.require(item.expr.span, &erase_params(expected), &ty, Conv::Xur);
            }
            let ty = fcx.table.resolve(expected.as_ref().unwrap_or(&ty));
            let results = fcx.finish();
            let mut state = env.state.borrow_mut();
            state.results.const_tys.insert(def, ty);
            state.results.extend(results);
        }
    }
}

/// What the enclosing function or closure returns.
#[derive(Debug, Clone)]
pub(crate) struct Ret {
    pub ty: Ty,
    /// The written return type as the runtime checks it, if one is written.
    pub checked: Option<Ty>,
}

/// The span a block's value comes from: its trailing expression's, else
/// the block's.
fn tail_span(block: &Block) -> Span {
    match block.stmts.last().map(|stmt| &stmt.kind) {
        Some(StmtKind::Expr(expr)) => expr.span,
        _ => block.span,
    }
}

pub(crate) struct FnCtxt<'e, 'p> {
    pub env: &'e Env<'p>,
    pub table: Table,
    /// The type of each local variable, by the pattern binding it.
    pub locals: HashMap<NodeId, Ty>,
    /// The written types of the local variables that have one, as the
    /// runtime checks them: what assigning to them requires.
    pub written: HashMap<NodeId, Ty>,
    /// The local variables that may change type, as `let x: _` says.
    pub dynamic: HashSet<NodeId>,
    /// Whether the body's file says `#![dynamic_typing]`.
    pub has_dynamic_typing: bool,
    /// The enclosing function and closures.
    pub ret_stack: Vec<Ret>,
    /// The enclosing loops: what `break` gives each, and whether one does.
    pub loops: Vec<(Ty, bool)>,
    pub self_ty: Option<Ty>,
    results: TypeckResults,
}

impl<'e, 'p> FnCtxt<'e, 'p> {
    pub fn new(env: &'e Env<'p>) -> Self {
        Self {
            env,
            table: Table::default(),
            locals: HashMap::new(),
            written: HashMap::new(),
            dynamic: HashSet::new(),
            has_dynamic_typing: false,
            ret_stack: Vec::new(),
            loops: Vec::new(),
            self_ty: None,
            results: TypeckResults::default(),
        }
    }

    /// The results with every variable resolved.
    fn finish(mut self) -> TypeckResults {
        let table = &self.table;
        let mut results = std::mem::take(&mut self.results);
        for ty in results.expr.values_mut().chain(results.pat.values_mut()) {
            *ty = table.resolve(ty);
        }
        for method in results.methods.values_mut() {
            method.receiver = table.resolve(&method.receiver);
            method.ret = table.resolve(&method.ret);
            for p in &mut method.params {
                *p = table.resolve(p);
            }
        }
        for error in &mut results.errors {
            for ty in error.kind.types_mut() {
                *ty = table.resolve(ty);
            }
        }
        results
    }

    /// A written type, with what it leaves out (`_`, missing generic
    /// arguments) left to inference.
    pub fn lower(&mut self, ty: &xur_ast::Ty) -> Ty {
        let ty = self.env.lower_ty(ty, self.self_ty.as_ref());
        self.table.freshen(&ty)
    }

    /// Fresh variables for the type parameters `params`.
    pub fn instantiate(&mut self, params: &[DefId]) -> Vec<(DefId, Ty)> {
        params.iter().map(|&p| (p, self.table.fresh())).collect()
    }

    /// What the context suggests `found` is: learned from where it can be,
    /// never an error.
    pub fn hint(&mut self, expected: &Ty, found: &Ty) {
        self.table.unify(expected, found);
    }

    /// Notes the written type of the variable `pat` binds, if it binds one
    /// variable and a type is written for it.
    pub fn note_written(&mut self, pat: &Pat, written: &xur_ast::Ty, ty: &Ty) {
        if written.is_written_placeholder() {
            self.note_dynamic(pat);
        } else if let (PatKind::Tuple(pats), TyKind::Tuple(tys)) = (&pat.kind, &written.kind) {
            for (pat, _) in pats
                .iter()
                .zip(tys)
                .filter(|(_, ty)| ty.is_written_placeholder())
            {
                self.note_dynamic(pat);
            }
        } else if !matches!(written.kind, TyKind::Infer)
            && let PatKind::Ident(_) = pat.kind
        {
            self.written.insert(pat.id, erase_params(ty));
        }
    }

    fn note_dynamic(&mut self, pat: &Pat) {
        if let PatKind::Ident(_) = pat.kind {
            self.dynamic.insert(pat.id);
        }
    }

    pub fn record_expr(&mut self, id: NodeId, ty: &Ty) {
        self.results.expr.insert(id, ty.clone());
    }

    pub fn record_pat(&mut self, id: NodeId, ty: &Ty) {
        self.results.pat.insert(id, ty.clone());
    }

    pub fn record_method(&mut self, id: NodeId, method: crate::MethodRes) {
        self.results.methods.insert(id, method);
    }

    /// The type of a block: its trailing expression's, `!` if a statement
    /// never finishes, else `()`.
    pub fn check_block(&mut self, block: &Block, expected: Option<&Ty>) -> Ty {
        let mut diverges = false;
        let last = block.stmts.len().checked_sub(1);
        for (i, stmt) in block.stmts.iter().enumerate() {
            match &stmt.kind {
                StmtKind::Let(local) => {
                    let annotated = local.ty.as_ref().map(|ty| self.lower(ty));
                    let ty = match &local.init {
                        Some(init) => {
                            let found = self.check_expr(init, annotated.as_ref());
                            if let Some(annotated) = &annotated {
                                let checked = erase_params(annotated);
                                self.require(init.span, &checked, &found, Conv::Xur);
                            }
                            annotated.clone().unwrap_or(found)
                        }
                        None => annotated.clone().unwrap_or_else(|| self.table.fresh()),
                    };
                    self.check_pat(&local.pat, &ty);
                    if let (Some(written), Some(annotated)) = (&local.ty, &annotated) {
                        self.note_written(&local.pat, written, annotated);
                    }
                }
                StmtKind::Expr(expr) if Some(i) == last => {
                    let ty = self.check_expr(expr, expected);
                    return if diverges { Ty::Never } else { ty };
                }
                StmtKind::Expr(expr) | StmtKind::Semi(expr) => {
                    let ty = self.check_expr(expr, None);
                    diverges |= matches!(self.table.shallow(&ty), Ty::Never);
                }
                // Nested items are bodies of their own.
                StmtKind::Item(_) | StmtKind::Empty => {}
            }
        }
        if diverges { Ty::Never } else { Ty::Unit }
    }
}
