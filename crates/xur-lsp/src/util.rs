use std::path::PathBuf;
use std::sync::Arc;

use tower_lsp::lsp_types::*;

use xur_resolve::Program;
use xur_span::{SourceFile, SourceMap, Span};

pub fn uri_to_path(uri: &Url) -> Option<PathBuf> {
    uri.to_file_path().ok()
}

pub fn find_file_by_uri<'a>(sm: &'a SourceMap, uri: &Url) -> Option<&'a Arc<SourceFile>> {
    let path = uri_to_path(uri)?;
    let path_str = path.to_str()?;
    sm.files().iter().find(|f| f.name == path_str)
}

pub fn uri_position_to_offset(sm: &SourceMap, uri: &Url, pos: Position) -> Option<usize> {
    let file = find_file_by_uri(sm, uri)?;
    position_to_offset(file, pos)
}

/// The global offset of the editor position `pos` in `file`. An editor
/// counts lines from 0 and columns in UTF-16 code units; a column past the
/// end of its line is the end of the line.
pub fn position_to_offset(file: &SourceFile, pos: Position) -> Option<usize> {
    let line = pos.line + 1;
    file.offset_of_utf16(line, pos.character + 1).or_else(|| {
        let line_start = file.offset_of_utf16(line, 1)?;
        let rest = &file.src[line_start - file.start..];
        let line_end = rest.find(['\r', '\n']).unwrap_or(rest.len());
        Some(line_start + line_end)
    })
}

/// The editor position of the global offset `offset` in `file`.
pub fn offset_to_position(file: &SourceFile, offset: usize) -> Position {
    let line_col = file.line_col_utf16(offset);
    Position::new(line_col.line - 1, line_col.col - 1)
}

pub fn name_at_offset(program: &Program, offset: usize) -> Option<xur_resolve::NameRef> {
    use xur_resolve::names;
    let mut best: Option<xur_resolve::NameRef> = None;
    for module in &program.krate.modules {
        for name in names(&module.ast) {
            if name.span.start <= offset
                && offset < name.span.end
                && best.as_ref().is_none_or(|b| name.span.len() < b.span.len())
            {
                best = Some(name);
            }
        }
    }
    best
}

pub fn span_to_range(sm: &SourceMap, span: Span) -> (Url, Range) {
    let file = sm.lookup_file(span.start);
    let uri = Url::from_file_path(&file.name)
        .unwrap_or_else(|_| Url::parse(&format!("file:///{}", file.name)).unwrap());
    let range = Range {
        start: offset_to_position(file, span.start),
        end: offset_to_position(file, span.end.min(file.end())),
    };
    (uri, range)
}

/// The byte offset of the editor position `pos` in the text `src`.
pub fn text_offset(src: &str, pos: Position) -> Option<usize> {
    let file = SourceMap::new().add_file("", src);
    position_to_offset(&file, pos)
}
