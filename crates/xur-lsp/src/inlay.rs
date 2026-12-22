//! Inlay hints: the inferred types of bindings and of method chains split
//! over lines, and the parameter names of call arguments.
//!
//! Every type comes from the program's [`TypeckResults`]
//! (xur_types::TypeckResults), computed once per change; this module
//! only decides where a hint is worth showing.

use tower_lsp::lsp_types::*;

use xur_ast::visit::{self, Visitor};
use xur_ast::{Expr, ExprKind, Local, Pat, PatKind, TyKind};
use xur_resolve::{DefKind, Res};
use xur_span::{SourceFile, Span, SpecialIdent};
use xur_types::Ty;

use crate::state::AnalysisState;
use crate::util::find_file_by_uri;

/// Every hint for the file `uri`.
pub fn inlay_hints(state: &AnalysisState, uri: &Url) -> Option<Vec<InlayHint>> {
    let file = find_file_by_uri(&state.program.krate.source_map, uri)?;
    let mut collector = Collector {
        state,
        file,
        hints: Vec::new(),
    };
    for module in &state.program.krate.modules {
        if collector.in_file(module.ast.span) {
            collector.visit_module(&module.ast);
        }
    }
    Some(collector.hints)
}

struct Collector<'a> {
    state: &'a AnalysisState,
    file: &'a SourceFile,
    hints: Vec<InlayHint>,
}

impl Collector<'_> {
    fn in_file(&self, span: Span) -> bool {
        self.file.start <= span.start && span.start <= self.file.end()
    }

    fn push(&mut self, offset: usize, label: String, kind: InlayHintKind) {
        if !self.in_file(Span::new(offset, offset)) {
            return;
        }
        let pos = self.file.line_col(offset);
        self.hints.push(InlayHint {
            position: Position::new(pos.line - 1, pos.col - 1),
            label: InlayHintLabel::String(label),
            kind: Some(kind),
            text_edits: None,
            tooltip: None,
            padding_left: None,
            padding_right: None,
            data: None,
        });
    }

    /// A type worth showing: something is known about it.
    fn shown(&self, ty: Option<&Ty>) -> Option<String> {
        match ty? {
            Ty::Unknown | Ty::Never | Ty::Module => None,
            ty => Some(self.state.ty_str(ty)),
        }
    }

    /// `: T` after each variable `pat` binds.
    fn binding_hints(&mut self, pat: &Pat) {
        match &pat.kind {
            PatKind::Ident(ident) => {
                let binds = matches!(
                    self.state.program.resolutions().res.get(&pat.id),
                    Some(Res::Local(id)) if *id == pat.id
                );
                if binds
                    && ident.name != SpecialIdent::SelfValue.symbol()
                    && let Some(ty) = self.shown(self.state.types.pat_ty(pat.id))
                {
                    self.push(pat.span.end, format!(": {ty}"), InlayHintKind::TYPE);
                }
            }
            PatKind::TupleStruct(_, pats) | PatKind::Tuple(pats) | PatKind::List(pats, _) => {
                for sub in pats {
                    self.binding_hints(sub);
                }
            }
            PatKind::Struct { fields, .. } => {
                for field in fields {
                    self.binding_hints(&field.pat);
                }
            }
            PatKind::Paren(inner) => self.binding_hints(inner),
            PatKind::Wild | PatKind::Lit(_) | PatKind::Path(_) | PatKind::Err => {}
        }
    }

    /// `name: ` before each argument, from the callee's parameter names.
    fn param_hints(&mut self, args: &[Expr], names: &[String]) {
        for (arg, name) in args.iter().zip(names) {
            if name.is_empty() || name == "_" || name == "self" {
                continue;
            }
            // `f(count)` for a parameter `count` says it already.
            if let ExprKind::Path(path) = &arg.kind
                && path.as_ident().is_some_and(|i| i.name.as_str() == name)
            {
                continue;
            }
            self.push(
                arg.span.start,
                format!("{name}: "),
                InlayHintKind::PARAMETER,
            );
        }
    }

    /// The parameter names of the function a path call calls.
    fn path_call_names(&self, callee: &Expr) -> Vec<String> {
        let ExprKind::Path(path) = &callee.kind else {
            return Vec::new();
        };
        let state = self.state;
        match state.program.resolutions().res.get(&path.id) {
            Some(&Res::Def(DefKind::Fn, def)) => match state.items.get(def) {
                Some(xur_resolve::ItemRef::Fn { item, .. }) => item
                    .decl
                    .inputs
                    .iter()
                    .map(|p| match &p.pat.kind {
                        PatKind::Ident(ident) => ident.name.to_string(),
                        _ => String::new(),
                    })
                    .collect(),
                _ => Vec::new(),
            },
            Some(&Res::Def(DefKind::NativeFn(id), _)) => {
                let f = state.registry.function(id);
                match &f.raw_sig {
                    Some(raw) if f.param_names.is_empty() => {
                        raw.params.iter().map(|p| p.name.to_owned()).collect()
                    }
                    _ => f.param_names.clone(),
                }
            }
            _ => Vec::new(),
        }
    }
}

impl<'ast> Visitor<'ast> for Collector<'_> {
    fn visit_local(&mut self, local: &'ast Local) {
        if local.ty.is_none() {
            self.binding_hints(&local.pat);
        }
        visit::walk_local(self, local);
    }

    fn visit_expr(&mut self, expr: &'ast Expr) {
        match &expr.kind {
            ExprKind::ForLoop { pat, .. } => self.binding_hints(pat),
            ExprKind::Match(_, arms) => {
                for arm in arms {
                    self.binding_hints(&arm.pat);
                }
            }
            ExprKind::Is(_, pat) => self.binding_hints(pat),
            ExprKind::Closure(closure) => {
                for param in &closure.decl.inputs {
                    if matches!(param.ty.kind, TyKind::Infer) {
                        self.binding_hints(&param.pat);
                    }
                }
            }
            ExprKind::Call(callee, args) => {
                let names = self.path_call_names(callee);
                self.param_hints(args, &names);
            }
            ExprKind::MethodCall(call) => {
                if let Some(method) = self.state.types.method(expr.id) {
                    let names = method.param_names.clone();
                    self.param_hints(&call.args, &names);
                }
                // A chain split over lines: the type at the end of each line.
                let receiver = &call.receiver;
                let chained = matches!(
                    receiver.kind,
                    ExprKind::MethodCall(_) | ExprKind::Call(..) | ExprKind::Try(_)
                );
                if chained
                    && self.in_file(receiver.span)
                    && self.file.line_col(receiver.span.end).line
                        != self.file.line_col(call.seg.ident.span.start).line
                    && let Some(ty) = self.shown(self.state.types.expr_ty(receiver.id))
                {
                    self.push(receiver.span.end, format!(" {ty}"), InlayHintKind::TYPE);
                }
            }
            _ => {}
        }
        visit::walk_expr(self, expr);
    }
}
