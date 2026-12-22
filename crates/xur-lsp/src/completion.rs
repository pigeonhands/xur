//! Completion of names, `module::` paths and `expr.` members.

use tower_lsp::lsp_types::*;

use xur_ast::visit::{self, Visitor};
use xur_ast::{Expr, ExprKind};
use xur_resolve::{DefId, DefKind, Namespace, Program, Res};
use xur_span::{SourceFile, Symbol};
use xur_types::MemberKind;

use crate::state::AnalysisState;
use crate::util::uri_to_path;

/// The definition of the module the document `uri` is, in `program`.
pub fn find_module_def(program: &Program, uri: &Url) -> Option<DefId> {
    let module = program.module_at(&uri_to_path(uri)?)?;
    program.resolutions().module_defs.get(module.0).copied()
}

/// The completion items offered for the line `prefix` in file `uri`.
///
/// After a `module::` prefix it offers the names reachable in that scope —
/// for an imported module, only its public items, as only those can be named
/// by a `module::item` path. Otherwise it offers the current module's items
/// and the keywords.
pub fn completions(program: &Program, uri: &Url, prefix: Option<&str>) -> Vec<CompletionItem> {
    let resolutions = program.resolutions();
    let Some(module_def) = find_module_def(program, uri) else {
        return Vec::new();
    };
    let mut items = Vec::new();

    let path_scope = prefix.and_then(|pfx| resolve_path_prefix(pfx, module_def, resolutions));

    if let Some(scope) = path_scope {
        for ns in [Namespace::Value, Namespace::Type] {
            for (name, res) in resolutions.accessible_entries(scope, ns, module_def) {
                items.push(CompletionItem {
                    label: name.as_str().to_owned(),
                    kind: Some(completion_kind(res)),
                    ..Default::default()
                });
            }
        }
    } else {
        for ns in [Namespace::Value, Namespace::Type] {
            for (name, res) in resolutions.scope_entries(module_def, ns) {
                items.push(CompletionItem {
                    label: name.as_str().to_owned(),
                    kind: Some(completion_kind(res)),
                    ..Default::default()
                });
            }
        }
        for &kw in KEYWORDS {
            items.push(CompletionItem {
                label: kw.to_owned(),
                kind: Some(CompletionItemKind::KEYWORD),
                ..Default::default()
            });
        }
    }

    items
}

pub fn completion_kind(res: Res) -> CompletionItemKind {
    match res {
        Res::Def(DefKind::Fn | DefKind::NativeFn(_), _) => CompletionItemKind::FUNCTION,
        Res::Def(DefKind::Mod, _) => CompletionItemKind::MODULE,
        Res::Def(DefKind::Struct | DefKind::NativeType(_), _) => CompletionItemKind::STRUCT,
        Res::Def(DefKind::Enum, _) => CompletionItemKind::ENUM,
        Res::Def(DefKind::Variant | DefKind::NativeVariant(_), _) => {
            CompletionItemKind::ENUM_MEMBER
        }
        Res::Def(DefKind::Const, _) => CompletionItemKind::CONSTANT,
        Res::Def(DefKind::TyParam, _) => CompletionItemKind::TYPE_PARAMETER,
        Res::PrimTy(_) => CompletionItemKind::CLASS,
        Res::Local(_) => CompletionItemKind::VARIABLE,
        Res::TyParamAssoc(..) => CompletionItemKind::METHOD,
        Res::Err => CompletionItemKind::TEXT,
    }
}

/// The text of the line the global `offset` of `file` is on, up to it.
pub fn line_prefix(file: &SourceFile, offset: usize) -> &str {
    let before = &file.src[..offset - file.start];
    let line_start = before.rfind('\n').map_or(0, |newline| newline + 1);
    &before[line_start..]
}

pub fn resolve_path_prefix(
    prefix: &str,
    module_def: DefId,
    resolutions: &xur_resolve::Resolutions,
) -> Option<DefId> {
    let trimmed = prefix.trim_start();
    if !trimmed.ends_with("::") {
        return None;
    }
    let path_str = trimmed.trim_end_matches("::");
    let segments: Vec<&str> = path_str
        .rsplit("::")
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    let first = segments.first()?;
    let first = first.split_whitespace().last()?;
    if first.is_empty() {
        return None;
    }

    let first_sym = Symbol::intern(first);
    let first_res = resolutions
        .lookup(module_def, Namespace::Type, first_sym)
        .or_else(|| {
            resolutions
                .root_module(first_sym)
                .map(|id| Res::Def(DefKind::Mod, id))
        })?;
    let mut scope = first_res.scope()?;

    for &seg in &segments[1..] {
        let res = resolutions.lookup(scope, Namespace::Type, Symbol::intern(seg))?;
        scope = res.scope()?;
    }

    Some(scope)
}

pub const KEYWORDS: &[&str] = &[
    "as", "break", "const", "continue", "else", "enum", "false", "fn", "for", "if", "impl", "in",
    "is", "let", "loop", "match", "pub", "return", "struct", "true", "use", "while",
];

/// Stands in for the member name being typed, so `expr.` parses as a field
/// access whose receiver can be typed.
const PLACEHOLDER: &str = "__xur_member";

/// Where the member name being typed at `offset` starts, if the cursor
/// follows `expr.` and perhaps the start of a name.
pub fn member_start(src: &str, offset: usize) -> Option<usize> {
    let before = src.get(..offset)?;
    let name_len: usize = before
        .chars()
        .rev()
        .take_while(|c| c.is_alphanumeric() || *c == '_')
        .map(char::len_utf8)
        .sum();
    let start = offset - name_len;
    let head = &before[..start];
    // `a..b` is a range, not a member.
    (head.ends_with('.') && !head.ends_with("..")).then_some(start)
}

/// The text `src` with the member name being typed, from `start` to
/// `offset`, replaced by a placeholder, so `expr.` parses as a field access
/// whose receiver can be typed. Tried in order: if the first doesn't parse
/// (`expr.` followed by more expressions), the second ends it with a `;`.
pub fn member_placeholder_texts(src: &str, start: usize, offset: usize) -> [String; 2] {
    ["", ";"].map(|end| format!("{}{PLACEHOLDER}{end}{}", &src[..start], &src[offset..]))
}

/// The fields and methods to offer for the placeholder member at the
/// global `offset`.
pub fn member_completions(state: &AnalysisState, offset: usize) -> Option<Vec<CompletionItem>> {
    let receiver = placeholder_receiver(&state.program, offset)?;
    if let Some(items) = module_members(state, receiver, offset) {
        return Some(items);
    }
    let ty = state.types.expr_ty(receiver.id)?;
    let members = xur_types::members(
        &state.types,
        &state.program,
        &state.items,
        &state.registry,
        ty,
    );
    Some(
        members
            .into_iter()
            .map(|m| {
                let (kind, detail) = match m.kind {
                    MemberKind::Field => (CompletionItemKind::FIELD, state.ty_str(&m.ty)),
                    MemberKind::Method => (CompletionItemKind::METHOD, method_detail(state, &m)),
                };
                CompletionItem {
                    label: m.name,
                    kind: Some(kind),
                    detail: Some(detail),
                    ..Default::default()
                }
            })
            .collect(),
    )
}

/// `(name: str) -> i64` for a method.
fn method_detail(state: &AnalysisState, member: &xur_types::Member) -> String {
    let xur_types::Ty::Fn { params, ret } = &member.ty else {
        return state.ty_str(&member.ty);
    };
    let params: Vec<String> = params
        .iter()
        .enumerate()
        .map(|(i, ty)| match member.param_names.get(i) {
            Some(name) if !name.is_empty() => format!("{name}: {}", state.ty_str(ty)),
            _ => state.ty_str(ty),
        })
        .collect();
    match &**ret {
        xur_types::Ty::Unit => format!("fn({})", params.join(", ")),
        ret => format!("fn({}) -> {}", params.join(", "), state.ty_str(ret)),
    }
}

/// The public items of the module `receiver` names, if it names one:
/// what `module.` can be followed by. `offset` is where the member is
/// being typed.
fn module_members(
    state: &AnalysisState,
    receiver: &Expr,
    offset: usize,
) -> Option<Vec<CompletionItem>> {
    let ExprKind::Path(path) = &receiver.kind else {
        return None;
    };
    let program = &state.program;
    let resolutions = program.resolutions();
    let index = program.krate.modules.iter().position(|module| {
        let span = module.ast.span;
        span.start <= offset && offset <= span.end
    })?;
    let from = *resolutions.module_defs.get(index)?;
    // A module is named as a value by the constant an import is bound to,
    // and as a scope by the same name.
    let named = resolutions.res.get(&path.id).copied().or_else(|| {
        let [segment] = path.segments.as_slice() else {
            return None;
        };
        resolutions.lookup(from, Namespace::Type, segment.ident.name)
    });
    let scoped = match path.segments.as_slice() {
        [segment] => resolutions.lookup(from, Namespace::Type, segment.ident.name),
        _ => None,
    };
    let module = [named, scoped]
        .into_iter()
        .flatten()
        .find_map(|res| match res {
            Res::Def(DefKind::Mod, module) => Some(module),
            _ => None,
        })?;
    Some(crate::use_completion::public_items(state, module, from))
}

/// The receiver of the placeholder member whose name starts at `offset`.
fn placeholder_receiver(program: &Program, offset: usize) -> Option<&Expr> {
    struct Finder<'ast> {
        offset: usize,
        found: Option<&'ast Expr>,
    }
    impl<'ast> Visitor<'ast> for Finder<'ast> {
        fn visit_expr(&mut self, expr: &'ast Expr) {
            let at = |ident: &xur_span::Ident| {
                ident.span.start == self.offset && ident.name.as_str() == PLACEHOLDER
            };
            match &expr.kind {
                ExprKind::Field(base, ident) if at(ident) => self.found = Some(base),
                ExprKind::MethodCall(call) if at(&call.seg.ident) => {
                    self.found = Some(&call.receiver);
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
        finder.visit_module(&module.ast);
    }
    finder.found
}
