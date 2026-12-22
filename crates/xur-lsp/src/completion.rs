//! Completion of names, `module::` paths and `expr.` members.

use tower_lsp::lsp_types::*;

use xur_ast::visit::{self, Visitor};
use xur_ast::{Expr, ExprKind, NodeId};
use xur_resolve::{DefId, DefKind, Namespace, Program, Res};
use xur_span::Symbol;
use xur_types::MemberKind;

use crate::state::AnalysisState;
use crate::util::{find_file_by_uri, uri_to_path};

pub fn find_module_def(program: &Program, uri: &Url) -> Option<DefId> {
    let path = uri_to_path(uri)?;
    let resolutions = program.resolutions();
    for (i, module) in program.krate.modules.iter().enumerate() {
        if module.path == path {
            return resolutions.module_defs.get(i).copied();
        }
    }
    None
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

/// The text of the line `pos` is on, up to `pos`.
pub fn line_prefix(src: &str, pos: Position) -> Option<String> {
    let offset = crate::util::text_offset(src, pos)?;
    let line_start = src[..offset].rfind('\n').map_or(0, |newline| newline + 1);
    Some(src[line_start..offset].to_owned())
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

/// The fields and methods to offer for the member being typed at `offset`
/// in `src`, the text of the file `uri`, if a member is being typed.
/// `analyze` analyzes the program with that file reading the text given.
///
/// The name being typed is replaced by a placeholder so `expr.` parses as a
/// field access; if the line then doesn't parse (`expr.` followed by more
/// expressions), a `;` ends it.
pub fn complete_member(
    src: &str,
    offset: usize,
    uri: &Url,
    analyze: impl Fn(String) -> Option<AnalysisState>,
) -> Option<Vec<CompletionItem>> {
    let start = member_start(src, offset)?;
    for end in ["", ";"] {
        let patched = format!("{}{PLACEHOLDER}{end}{}", &src[..start], &src[offset..]);
        let Some(state) = analyze(patched) else {
            continue;
        };
        let Some(file) = find_file_by_uri(&state.program.krate.source_map, uri) else {
            continue;
        };
        if let Some(items) = member_completions(&state, file.start + start) {
            return Some(items);
        }
    }
    None
}

/// The fields and methods to offer for the placeholder member at the
/// global `offset`.
fn member_completions(state: &AnalysisState, offset: usize) -> Option<Vec<CompletionItem>> {
    let receiver = placeholder_receiver(&state.program, offset)?;
    let ty = state.types.expr_ty(receiver)?;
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

/// The receiver of the placeholder member whose name starts at `offset`.
fn placeholder_receiver(program: &Program, offset: usize) -> Option<NodeId> {
    struct Finder {
        offset: usize,
        found: Option<NodeId>,
    }
    impl<'ast> Visitor<'ast> for Finder {
        fn visit_expr(&mut self, expr: &'ast Expr) {
            let at = |ident: &xur_span::Ident| {
                ident.span.start == self.offset && ident.name.as_str() == PLACEHOLDER
            };
            match &expr.kind {
                ExprKind::Field(base, ident) if at(ident) => self.found = Some(base.id),
                ExprKind::MethodCall(call) if at(&call.seg.ident) => {
                    self.found = Some(call.receiver.id);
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
