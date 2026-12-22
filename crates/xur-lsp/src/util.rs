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

pub fn position_to_offset(file: &SourceFile, pos: Position) -> Option<usize> {
    let target_line = pos.line as usize;
    let target_col = pos.character as usize;
    let mut line = 0;
    let mut col = 0;
    for (i, ch) in file.src.char_indices() {
        if line == target_line && col == target_col {
            return Some(file.start + i);
        }
        if ch == '\n' {
            if line == target_line {
                return Some(file.start + i);
            }
            line += 1;
            col = 0;
        } else {
            col += 1;
        }
    }
    if line == target_line && col == target_col {
        Some(file.start + file.src.len())
    } else {
        None
    }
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
    let start_lc = file.line_col(span.start);
    let end_lc = file.line_col(span.end.min(file.end()));
    let uri = Url::from_file_path(&file.name)
        .unwrap_or_else(|_| Url::parse(&format!("file:///{}", file.name)).unwrap());
    let range = Range {
        start: Position::new(start_lc.line - 1, start_lc.col - 1),
        end: Position::new(end_lc.line - 1, end_lc.col - 1),
    };
    (uri, range)
}

/// The byte offset of `pos` in `src`, counting columns in characters.
pub fn text_offset(src: &str, pos: Position) -> Option<usize> {
    let mut line_start = 0;
    for _ in 0..pos.line {
        line_start += src[line_start..].find('\n')? + 1;
    }
    let line = &src[line_start..];
    let line = &line[..line.find('\n').unwrap_or(line.len())];
    let col = line
        .char_indices()
        .nth(pos.character as usize)
        .map_or(line.len(), |(i, _)| i);
    Some(line_start + col)
}
