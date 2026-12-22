//! Conversions between an editor's positions and the compiler's.

use std::path::PathBuf;

use tower_lsp::lsp_types::*;

use xur_span::SourceFile;

pub fn uri_to_path(uri: &Url) -> Option<PathBuf> {
    uri.to_file_path().ok()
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
