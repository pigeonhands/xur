//! Hover: what a name refers to, and the inferred types of variables,
//! fields and method calls.

use xur_ast::visit::{self, Visitor};
use xur_ast::{Expr, ExprKind, FnRetTy, NodeId, PatKind, VariantData};
use xur_bytecode::type_name;
use xur_resolve::{DefKind, ItemIndex, ItemRef, Program, Res, Resolutions};
use xur_runtime::Registry;
use xur_span::{SourceMap, Span};
use xur_types::MethodRes;

use crate::state::AnalysisState;

pub fn describe(
    res: Res,
    resolutions: &Resolutions,
    items: &ItemIndex,
    registry: &Registry,
    sm: &SourceMap,
) -> String {
    match res {
        Res::Def(DefKind::Fn, def) => {
            if let Some(ItemRef::Fn { item, .. }) = items.get(def) {
                let name = resolutions.def_path(def);
                let params: Vec<String> = item
                    .decl
                    .inputs
                    .iter()
                    .map(|p| {
                        let ty = type_name(resolutions, &p.ty);
                        if let PatKind::Ident(ident) = &p.pat.kind {
                            format!("{ident}: {ty}")
                        } else {
                            ty
                        }
                    })
                    .collect();
                let ret = match &item.decl.output {
                    FnRetTy::Ty(ty) => format!(" -> {}", type_name(resolutions, ty)),
                    FnRetTy::Default(_) => String::new(),
                };
                format!("fn {name}({}){ret}", params.join(", "))
            } else {
                resolutions.describe(res, sm).unwrap_or_default()
            }
        }
        Res::Def(DefKind::NativeFn(id), def) => {
            let name = resolutions.def_path(def);
            let native_fn = registry.function(id);
            if let Some(sig) = native_fn.signature.as_ref() {
                let params: Vec<String> = sig
                    .param_types
                    .iter()
                    .enumerate()
                    .map(|(i, desc)| {
                        let ty = registry.type_desc_name(desc);
                        if let Some(pname) = native_fn.param_names.get(i)
                            && !pname.is_empty()
                        {
                            return format!("{pname}: {ty}");
                        }
                        ty
                    })
                    .collect();
                let ret = registry.type_desc_name(&sig.ret_type);
                if ret == "()" {
                    format!("fn {name}({})", params.join(", "))
                } else {
                    format!("fn {name}({}) -> {ret}", params.join(", "))
                }
            } else if let Some(raw) = native_fn.raw_sig.as_ref() {
                format!("fn {name}{}", raw_signature(raw, registry))
            } else {
                format!("fn {name}(..)")
            }
        }
        Res::Def(DefKind::Struct | DefKind::NativeType(_), def) => {
            let name = resolutions.defs.get(def).name;
            if let Some(fields) = items.named_fields(def) {
                if fields.is_empty() {
                    format!("struct {name}")
                } else {
                    let fields_str: Vec<String> = fields
                        .iter()
                        .map(|f| {
                            let ty = type_name(resolutions, &f.ty);
                            if let Some(ident) = f.ident {
                                format!("    {ident}: {ty}")
                            } else {
                                format!("    {ty}")
                            }
                        })
                        .collect();
                    format!("struct {name} {{\n{}\n}}", fields_str.join("\n"))
                }
            } else if let Some(fields) = items.fields(def) {
                let types: Vec<String> = fields
                    .iter()
                    .map(|f| type_name(resolutions, &f.ty))
                    .collect();
                format!("struct {name}({})", types.join(", "))
            } else {
                format!("struct {name}")
            }
        }
        Res::Def(DefKind::Variant | DefKind::NativeVariant(_), def) => {
            let data = resolutions.defs.get(def);
            let variant_name = data.name;
            let enum_name = data
                .parent
                .map(|p| resolutions.defs.get(p).name.to_string())
                .unwrap_or_default();
            if let Some(ItemRef::Ctor { data: vdata, .. }) = items.get(def) {
                match vdata {
                    VariantData::Unit => format!("{enum_name}::{variant_name}"),
                    VariantData::Struct(fields) => {
                        let fields_str: Vec<String> = fields
                            .iter()
                            .map(|f| {
                                let ty = type_name(resolutions, &f.ty);
                                if let Some(ident) = f.ident {
                                    format!("{ident}: {ty}")
                                } else {
                                    ty
                                }
                            })
                            .collect();
                        format!(
                            "{enum_name}::{variant_name} {{ {} }}",
                            fields_str.join(", ")
                        )
                    }
                    VariantData::Tuple(fields) => {
                        let types: Vec<String> = fields
                            .iter()
                            .map(|f| type_name(resolutions, &f.ty))
                            .collect();
                        format!("{enum_name}::{variant_name}({})", types.join(", "))
                    }
                }
            } else {
                format!("{enum_name}::{variant_name}")
            }
        }
        Res::Def(DefKind::Enum, def) => {
            let name = resolutions.defs.get(def).name;
            let variants = resolutions.scope_entries(def, xur_resolve::Namespace::Value);
            if variants.is_empty() {
                format!("enum {name}")
            } else {
                let variant_names: Vec<String> = variants
                    .iter()
                    .map(|(sym, _)| format!("    {sym}"))
                    .collect();
                format!("enum {name} {{\n{}\n}}", variant_names.join("\n"))
            }
        }
        _ => resolutions.describe(res, sm).unwrap_or_default(),
    }
}

/// The facet `///` doc comment for a hovered reflected type or enum variant, as
/// Markdown prose to render below the signature (outside the code fence). `None`
/// for non-reflected items — user-source types and free functions/methods have no
/// facet shape to read docs from.
pub fn doc_for(res: Res, resolutions: &Resolutions, registry: &Registry) -> Option<String> {
    match res {
        Res::Def(DefKind::NativeType(id), _) => registry.type_doc(id),
        Res::Def(DefKind::NativeVariant(id), def) => {
            let name = resolutions.defs.get(def).name;
            registry.variant_doc(id, name.as_str())
        }
        _ => None,
    }
}

/// `(a: T, b?: U, ..rest: V) -> R` for a raw function's declared signature.
pub fn raw_signature(sig: &xur_runtime::registry::RawSig, registry: &Registry) -> String {
    let params: Vec<String> = sig
        .params
        .iter()
        .map(|p| {
            let dots = if p.rest { ".." } else { "" };
            let opt = if p.optional && !p.rest { "?" } else { "" };
            format!("{dots}{}{opt}: {}", p.name, registry.type_desc_name(&p.ty))
        })
        .collect();
    match &sig.ret {
        Some(ret) => format!(
            "({}) -> {}",
            params.join(", "),
            registry.type_desc_name(ret)
        ),
        None => format!("({})", params.join(", ")),
    }
}

/// What hovering at `offset` shows, as Markdown, and the span it is about:
/// a method's signature for the receiver's type, a field's or variable's
/// type, or what a name refers to.
pub fn hover_at(state: &AnalysisState, offset: usize) -> Option<(String, Span)> {
    let program = &state.program;
    let resolutions = program.resolutions();
    let sm = &program.krate.source_map;

    match node_at(program, offset) {
        Some(Node::Method { id, name, span }) => {
            let method = state.types.method(id)?;
            return Some((fenced(&method_signature(state, method, &name)), span));
        }
        Some(Node::Field {
            id,
            name,
            base,
            span,
        }) => {
            let ty = state.types.expr_ty(id)?;
            let owner = state
                .types
                .expr_ty(base)
                .filter(|t| !t.is_unknown())
                .map(|t| format!("{}.", state.ty_str(t)))
                .unwrap_or_default();
            return Some((
                fenced(&format!("{owner}{name}: {}", state.ty_str(ty))),
                span,
            ));
        }
        None => {}
    }

    // In a `use` path each segment is described on its own.
    let (res, span) = match crate::use_nav::segment_at(state, offset) {
        Some(segment) => (segment.res?, segment.span),
        None => {
            let name = resolutions.name_at(offset)?;
            (*resolutions.res.get(&name.id)?, name.span)
        }
    };
    if let Res::Local(binding) = res {
        let ident = resolutions.locals.get(&binding)?;
        let ty = state
            .types
            .pat_ty(binding)
            .map_or_else(|| "_".to_owned(), |t| state.ty_str(t));
        return Some((fenced(&format!("let {}: {ty}", ident.name)), span));
    }
    let mut value = fenced(&describe(
        res,
        resolutions,
        &state.items,
        &state.registry,
        sm,
    ));
    // Reflected types and variants carry facet `///` docs; render them as
    // Markdown prose below the signature fence.
    if let Some(doc) = doc_for(res, resolutions, &state.registry) {
        value.push_str("\n\n");
        value.push_str(&doc);
    }
    Some((value, span))
}

fn fenced(code: &str) -> String {
    format!("```xur\n{code}\n```")
}

/// `fn Option<str>.unwrap() -> str`: the method with the receiver's type
/// arguments filled in.
fn method_signature(state: &AnalysisState, method: &MethodRes, name: &str) -> String {
    let params: Vec<String> = method
        .params
        .iter()
        .enumerate()
        .map(|(i, ty)| match method.param_names.get(i) {
            Some(n) if !n.is_empty() => format!("{n}: {}", state.ty_str(ty)),
            _ => state.ty_str(ty),
        })
        .collect();
    let receiver = state.ty_str(&method.receiver);
    let ret = match method.ret {
        xur_types::Ty::Unit => String::new(),
        ref ty => format!(" -> {}", state.ty_str(ty)),
    };
    format!("fn {receiver}.{name}({}){ret}", params.join(", "))
}

/// A method name or field name in an expression.
enum Node {
    Method {
        id: NodeId,
        name: String,
        span: Span,
    },
    Field {
        id: NodeId,
        name: String,
        base: NodeId,
        span: Span,
    },
}

/// The innermost method or field name at `offset`.
fn node_at(program: &Program, offset: usize) -> Option<Node> {
    struct Finder {
        offset: usize,
        found: Option<Node>,
    }
    impl<'ast> Visitor<'ast> for Finder {
        fn visit_expr(&mut self, expr: &'ast Expr) {
            let contains = |span: Span| span.start <= self.offset && self.offset < span.end;
            match &expr.kind {
                ExprKind::MethodCall(call) if contains(call.seg.ident.span) => {
                    self.found = Some(Node::Method {
                        id: expr.id,
                        name: call.seg.ident.name.to_string(),
                        span: call.seg.ident.span,
                    });
                }
                ExprKind::Field(base, ident) if contains(ident.span) => {
                    self.found = Some(Node::Field {
                        id: expr.id,
                        name: ident.name.to_string(),
                        base: base.id,
                        span: ident.span,
                    });
                }
                _ => {}
            }
            visit::walk_expr(self, expr);
        }
    }
    let mut finder = Finder {
        offset,
        found: None,
    };
    for module in &program.krate.modules {
        if module.ast.span.start <= offset && offset <= module.ast.span.end {
            finder.visit_module(&module.ast);
        }
    }
    finder.found
}
