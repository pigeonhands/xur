//! Completion in `use` paths that name script files.
//!
//! After `use ::`, `use self::` or `use super::` the next name is a file
//! or a directory, found by listing the directory the path has reached.
//! Once the path has named a file, the next name is a public item of that
//! file's module. The file need not be imported yet: the path typed so far
//! is resolved as an import of its own to find the module.

use tower_lsp::lsp_types::*;
use xur_ast::FileBase;
use xur_resolve::{DefId, DefKind, Namespace, Res, use_path};

use crate::completion::{completion_kind, find_module_def};
use crate::state::AnalysisState;
use crate::util::uri_to_path;

/// A file-naming `use` path being typed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileUse {
    /// Where the `use` keyword starts in the text.
    pub statement_start: usize,
    pub base: FileBase,
    /// The base as written, `::` included.
    base_text: String,
    /// The segments written in full before the name being typed, with the
    /// prefixes of the braces the name is in.
    pub segments: Vec<String>,
}

/// The file-naming `use` path being typed at the end of `before`, the text
/// of a file up to the cursor. `None` if the cursor is not in a `use`, or
/// the path starts with a name in scope (`use std::io`).
pub fn file_use_before(before: &str) -> Option<FileUse> {
    let statement_start = last_use_keyword(before)?;
    let written = before[statement_start + "use".len()..].trim_start();
    let (base, base_text, mut rest) = if let Some(rest) = written.strip_prefix("::") {
        (FileBase::ProjectRoot, "::".to_owned(), rest)
    } else if let Some(rest) = written.strip_prefix("self::") {
        (FileBase::ImporterDirectory, "self::".to_owned(), rest)
    } else {
        let mut levels = 0;
        let mut rest = written;
        while let Some(after) = rest.strip_prefix("super::") {
            levels += 1;
            rest = after;
        }
        if levels == 0 {
            return None;
        }
        let base = FileBase::Parent { levels };
        (base, "super::".repeat(levels as usize), rest)
    };

    // The path to the cursor: the prefixes of the open braces, then what
    // was typed since the last `{` or `,`.
    let mut prefixes: Vec<&str> = Vec::new();
    while let Some(index) = rest.find(['{', '}', ',']) {
        let (head, tail) = rest.split_at(index);
        match tail.as_bytes()[0] {
            b'{' => prefixes.push(head.trim()),
            b'}' => {
                prefixes.pop()?;
            }
            _ => {}
        }
        rest = &tail[1..];
    }
    let path = format!("{}{}", prefixes.concat(), rest.trim_start());
    let mut segments: Vec<String> = path.split("::").map(str::to_owned).collect();
    // The last is the name being typed, perhaps empty.
    let typed = segments.pop()?;
    let is_name = |name: &str| name.chars().all(|c| c.is_alphanumeric() || c == '_');
    if !is_name(&typed)
        || segments
            .iter()
            .any(|name| name.is_empty() || !is_name(name))
    {
        return None;
    }
    Some(FileUse {
        statement_start,
        base,
        base_text,
        segments,
    })
}

/// Where the last `use` keyword of `before` starts, if no `;` follows it.
fn last_use_keyword(before: &str) -> Option<usize> {
    let statement = before.rfind(';').map_or(0, |semicolon| semicolon + 1);
    let mut search_end = before.len();
    while let Some(found) = before[statement..search_end].rfind("use") {
        let start = statement + found;
        let word_before = before[..start]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_alphanumeric() || c == '_');
        let space_after = before[start + "use".len()..]
            .chars()
            .next()
            .is_some_and(char::is_whitespace);
        if !word_before && space_after {
            return Some(start);
        }
        search_end = start;
    }
    None
}

/// The files and directories that can be named next in `file_use`, typed
/// in the document `uri`.
pub fn file_names(state: &AnalysisState, uri: &Url, file_use: &FileUse) -> Vec<CompletionItem> {
    let Some(importer) = uri_to_path(uri) else {
        return Vec::new();
    };
    let program = &state.program;
    let directories: Vec<&str> = file_use.segments.iter().map(String::as_str).collect();
    use_path::candidates(
        program.file_loader(),
        program.project_root(),
        &importer,
        file_use.base,
        &directories,
    )
    .into_iter()
    .map(|entry| CompletionItem {
        label: entry.name,
        kind: Some(if entry.is_dir {
            CompletionItemKind::FOLDER
        } else {
            CompletionItemKind::FILE
        }),
        ..Default::default()
    })
    .collect()
}

/// The text `src` with the `use` being typed up to `cursor` replaced by an
/// import of the path written in full so far, for the resolver to say what
/// that path names. `None` if no segment is written in full yet.
pub fn text_importing_the_path(src: &str, file_use: &FileUse, cursor: usize) -> Option<String> {
    if file_use.segments.is_empty() {
        return None;
    }
    // The rest of the statement is dropped with it.
    let line_end = src[cursor..].find('\n').map_or(src.len(), |n| cursor + n);
    let statement_end = src[cursor..line_end]
        .find(';')
        .map_or(line_end, |semicolon| cursor + semicolon + 1);
    Some(format!(
        "{}use {}{};{}",
        &src[..file_use.statement_start],
        file_use.base_text,
        file_use.segments.join("::"),
        &src[statement_end..]
    ))
}

/// The public items of what the path of `file_use` names, in a program
/// analysed from [`text_importing_the_path`], where the statement starts
/// at the global `statement_start`. Empty if the path names no module or type.
pub fn items_of_the_path(
    state: &AnalysisState,
    uri: &Url,
    statement_start: usize,
    file_use: &FileUse,
) -> Vec<CompletionItem> {
    // As `text_importing_the_path` wrote it: `use `, the base, the path.
    let path_start = statement_start + "use ".len() + file_use.base_text.len();
    let Some(tree) = crate::use_nav::use_tree_at(state, path_start) else {
        return Vec::new();
    };
    let program = &state.program;
    let resolutions = program.resolutions();
    let last = tree.path.segments.len() - 1;
    let scope = resolutions
        .use_segment_res(tree.path.id, last)
        .and_then(Res::scope);
    match (scope, find_module_def(program, uri)) {
        (Some(scope), Some(from)) => public_items(state, scope, from),
        _ => Vec::new(),
    }
}

/// The items of the module or type `scope` that code in the module `from`
/// may name, by name.
pub fn public_items(state: &AnalysisState, scope: DefId, from: DefId) -> Vec<CompletionItem> {
    let resolutions = state.program.resolutions();
    let mut items: Vec<CompletionItem> = Vec::new();
    for namespace in [Namespace::Value, Namespace::Type] {
        for (name, res) in resolutions.accessible_entries(scope, namespace, from) {
            // An import of the module is not an item of it.
            let imported = matches!(res, Res::Def(DefKind::Mod, _));
            // A tuple struct is in both namespaces.
            if !imported && items.iter().all(|item| item.label != name.as_str()) {
                items.push(CompletionItem {
                    label: name.as_str().to_owned(),
                    kind: Some(completion_kind(res)),
                    ..Default::default()
                });
            }
        }
    }
    items.sort_by(|a, b| a.label.cmp(&b.label));
    items
}
