//! Completion of names and `module::` paths.

use tower_lsp::lsp_types::*;

use xur_resolve::{DefId, DefKind, Namespace, Program, Res};
use xur_span::Symbol;

use crate::util::uri_to_path;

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

pub fn line_prefix(src: &str, pos: Position) -> Option<String> {
    let line = src.lines().nth(pos.line as usize)?;
    let col = (pos.character as usize).min(line.len());
    Some(line[..col].to_owned())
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
