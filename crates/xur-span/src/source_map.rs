//! Every source file in a session.
//!
//! Files are laid out one after another in a single global space of byte
//! positions, so a [`Span`] identifies its file as well as its location and
//! spans from different files never collide.

use std::fmt;
use std::sync::Arc;

use crate::Span;

/// A 1-based line and column. The column counts characters, not bytes,
/// unless the function that produced it says otherwise.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LineCol {
    pub line: u32,
    pub col: u32,
}

impl fmt::Display for LineCol {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.line, self.col)
    }
}

/// A loaded source file and the global positions it occupies.
#[derive(Debug)]
pub struct SourceFile {
    /// The name shown in diagnostics, usually the path as given.
    pub name: String,
    pub src: String,
    /// Global position of the file's first byte.
    pub start: usize,
    /// Byte offset (within the file) at which each line starts.
    line_starts: Vec<usize>,
}

impl SourceFile {
    fn new(name: String, src: String, start: usize) -> Self {
        let line_starts = std::iter::once(0)
            .chain(src.match_indices('\n').map(|(i, _)| i + 1))
            .collect();
        Self {
            name,
            src,
            start,
            line_starts,
        }
    }

    /// Global position one past the file's last byte.
    pub fn end(&self) -> usize {
        self.start + self.src.len()
    }

    /// The span of the whole file.
    pub fn span(&self) -> Span {
        Span::new(self.start, self.end())
    }

    pub fn contains(&self, pos: usize) -> bool {
        (self.start..=self.end()).contains(&pos)
    }

    /// The source text covered by `span`, which must lie in this file.
    pub fn slice(&self, span: Span) -> &str {
        &self.src[span.start - self.start..span.end - self.start]
    }

    /// The line/column of global position `pos`, which may be the end of
    /// the file. A position outside the file is taken as its nearest end,
    /// and one inside a character as that character's start.
    pub fn line_col(&self, pos: usize) -> LineCol {
        let (line, before) = self.line_and_text_before(pos);
        LineCol {
            line,
            col: before.chars().count() as u32 + 1,
        }
    }

    /// Like [`SourceFile::line_col`], but the column counts UTF-16 code
    /// units, as editors speaking the language server protocol do.
    pub fn line_col_utf16(&self, pos: usize) -> LineCol {
        let (line, before) = self.line_and_text_before(pos);
        LineCol {
            line,
            col: before.encode_utf16().count() as u32 + 1,
        }
    }

    /// The 1-based line of global position `pos` and the text of that line
    /// before it.
    fn line_and_text_before(&self, pos: usize) -> (u32, &str) {
        let mut offset = pos.saturating_sub(self.start).min(self.src.len());
        while !self.src.is_char_boundary(offset) {
            offset -= 1;
        }
        let line = self.line_starts.partition_point(|&start| start <= offset) - 1;
        (line as u32 + 1, &self.src[self.line_starts[line]..offset])
    }

    /// The text of the 1-based `line`, without its line terminator.
    fn line_text(&self, line: u32) -> Option<(usize, &str)> {
        let index = (line as usize).checked_sub(1)?;
        let start = *self.line_starts.get(index)?;
        let end = self.line_starts.get(index + 1).copied();
        let text = &self.src[start..end.unwrap_or(self.src.len())];
        let text = text.strip_suffix('\n').unwrap_or(text);
        Some((start, text.strip_suffix('\r').unwrap_or(text)))
    }

    /// The global position of `line_col`, the inverse of
    /// [`SourceFile::line_col`]. The column may be one past the line's last
    /// character; `None` if the file has no such line or column.
    pub fn offset_of(&self, line_col: LineCol) -> Option<usize> {
        let (line_start, text) = self.line_text(line_col.line)?;
        let chars = (line_col.col as usize).checked_sub(1)?;
        let in_line = match text.char_indices().nth(chars) {
            Some((offset, _)) => offset,
            None if text.chars().count() == chars => text.len(),
            None => return None,
        };
        Some(self.start + line_start + in_line)
    }

    /// The global position of the 1-based `line` and `utf16_column`, the
    /// inverse of [`SourceFile::line_col_utf16`]. A column inside a
    /// character that takes two code units names that character's start;
    /// `None` if the file has no such line or column.
    pub fn offset_of_utf16(&self, line: u32, utf16_column: u32) -> Option<usize> {
        let (line_start, text) = self.line_text(line)?;
        let mut units_left = (utf16_column as usize).checked_sub(1)?;
        let mut in_line = text.len();
        for (offset, ch) in text.char_indices() {
            if units_left < ch.len_utf16() {
                in_line = offset;
                units_left = 0;
                break;
            }
            units_left -= ch.len_utf16();
        }
        (units_left == 0).then_some(self.start + line_start + in_line)
    }
}

#[derive(Debug, Default, Clone)]
pub struct SourceMap {
    files: Vec<Arc<SourceFile>>,
}

impl SourceMap {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a file after all existing ones. A one-byte gap is left between
    /// files so that the end-of-file position of one is not the start of
    /// the next.
    pub fn add_file(&mut self, name: impl Into<String>, src: impl Into<String>) -> Arc<SourceFile> {
        let start = self.files.last().map_or(0, |file| file.end() + 1);
        let file = Arc::new(SourceFile::new(name.into(), src.into(), start));
        self.files.push(Arc::clone(&file));
        file
    }

    pub fn files(&self) -> &[Arc<SourceFile>] {
        &self.files
    }

    /// The file containing global `position`, if one does. The end of a
    /// file is in it; a position past the last file is in none, and an
    /// empty map has no positions.
    pub fn try_lookup_file(&self, position: usize) -> Option<&Arc<SourceFile>> {
        let index = self.files.partition_point(|file| file.start <= position);
        let file = &self.files[index.checked_sub(1)?];
        file.contains(position).then_some(file)
    }

    /// The file containing global position `pos`.
    ///
    /// # Panics
    ///
    /// If no file does: positions come from spans, and a span made for one
    /// source map means nothing in another. Use
    /// [`SourceMap::try_lookup_file`] when the position may be foreign.
    pub fn lookup_file(&self, pos: usize) -> &Arc<SourceFile> {
        self.try_lookup_file(pos)
            .unwrap_or_else(|| panic!("position {pos} is in no source file"))
    }

    /// The first file added under `name`.
    pub fn file_by_name(&self, name: &str) -> Option<&Arc<SourceFile>> {
        self.files.iter().find(|file| file.name == name)
    }

    /// The source text covered by `span`.
    pub fn slice(&self, span: Span) -> &str {
        self.lookup_file(span.start).slice(span)
    }

    /// `name:line:col` for the start of `span`.
    pub fn describe_pos(&self, span: Span) -> String {
        let file = self.lookup_file(span.start);
        format!("{}:{}", file.name, file.line_col(span.start))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn single(src: &str) -> Arc<SourceFile> {
        SourceMap::new().add_file("test.xur", src)
    }

    #[test]
    fn line_col_first_line() {
        let file = single("let x");
        assert_eq!(file.line_col(0), LineCol { line: 1, col: 1 });
        assert_eq!(file.line_col(4), LineCol { line: 1, col: 5 });
    }

    #[test]
    fn line_col_after_newlines() {
        let file = single("a\nbc\n\nd");
        assert_eq!(file.line_col(2), LineCol { line: 2, col: 1 });
        assert_eq!(file.line_col(3), LineCol { line: 2, col: 2 });
        assert_eq!(file.line_col(5), LineCol { line: 3, col: 1 });
        assert_eq!(file.line_col(6), LineCol { line: 4, col: 1 });
    }

    #[test]
    fn line_col_counts_chars_not_bytes() {
        // `α` is two bytes wide.
        assert_eq!(single("α = 1").line_col(3), LineCol { line: 1, col: 3 });
    }

    #[test]
    fn line_col_at_end_of_input() {
        let file = single("a\nb");
        assert_eq!(file.line_col(file.end()), LineCol { line: 2, col: 2 });
    }

    #[test]
    fn line_col_clamps_positions_it_cannot_name() {
        let mut map = SourceMap::new();
        map.add_file("first.xur", "pad");
        let file = map.add_file("test.xur", "aα\nb");
        // Inside `α`, before the file and after it.
        assert_eq!(file.line_col(file.start + 2), LineCol { line: 1, col: 2 });
        assert_eq!(file.line_col(0), LineCol { line: 1, col: 1 });
        assert_eq!(file.line_col(file.end() + 9), LineCol { line: 2, col: 2 });
    }

    #[test]
    fn positions_convert_to_lines_and_columns_and_back() {
        let mut map = SourceMap::new();
        map.add_file("first.xur", "pad");
        // `𝒳` is four bytes and two UTF-16 code units; `α` two and one.
        let file = map.add_file("test.xur", "a𝒳b\r\nαc\n");
        for (offset, _) in file.src.char_indices().chain([(file.src.len(), ' ')]) {
            let pos = file.start + offset;
            // The `\n` of a `\r\n` is not a column of its line.
            if file.src[..offset].ends_with('\r') {
                continue;
            }
            assert_eq!(file.offset_of(file.line_col(pos)), Some(pos));
            let utf16 = file.line_col_utf16(pos);
            assert_eq!(file.offset_of_utf16(utf16.line, utf16.col), Some(pos));
        }
        let after_wide = file.start + 5;
        assert_eq!(file.line_col(after_wide), LineCol { line: 1, col: 3 });
        assert_eq!(file.line_col_utf16(after_wide), LineCol { line: 1, col: 4 });
        // The second code unit of `𝒳` names its start.
        assert_eq!(file.offset_of_utf16(1, 3), Some(file.start + 1));
        // One past the end of a line is a position; further is not.
        assert_eq!(
            file.offset_of(LineCol { line: 1, col: 4 }),
            Some(file.start + 6)
        );
        assert_eq!(file.offset_of(LineCol { line: 1, col: 5 }), None);
        assert_eq!(file.offset_of_utf16(1, 6), None);
        assert_eq!(
            file.offset_of(LineCol { line: 3, col: 1 }),
            Some(file.end())
        );
        assert_eq!(file.offset_of(LineCol { line: 4, col: 1 }), None);
        assert_eq!(file.offset_of(LineCol { line: 0, col: 1 }), None);
        assert_eq!(file.offset_of(LineCol { line: 1, col: 0 }), None);
        assert_eq!(file.offset_of_utf16(0, 1), None);
    }

    #[test]
    fn positions_in_no_file_are_not_looked_up() {
        assert!(SourceMap::new().try_lookup_file(0).is_none());
        let mut map = SourceMap::new();
        let a = map.add_file("a.xur", "let a");
        let b = map.add_file("b.xur", "");
        let c = map.add_file("c.xur", "let c");
        assert_eq!(map.try_lookup_file(a.end()).unwrap().name, "a.xur");
        // An empty file still has its one position.
        assert_eq!(map.try_lookup_file(b.start).unwrap().name, "b.xur");
        assert_eq!(map.try_lookup_file(c.start).unwrap().name, "c.xur");
        assert!(map.try_lookup_file(c.end() + 1).is_none());
        assert_eq!(map.file_by_name("c.xur").unwrap().start, c.start);
        assert!(map.file_by_name("d.xur").is_none());
    }

    #[test]
    #[should_panic(expected = "is in no source file")]
    fn looking_up_a_foreign_position_panics_with_a_reason() {
        SourceMap::new().lookup_file(3);
    }

    #[test]
    fn files_occupy_disjoint_positions() {
        let mut map = SourceMap::new();
        let a = map.add_file("a.xur", "let a");
        let b = map.add_file("b.xur", "let bb");
        assert_eq!(a.span(), Span::new(0, 5));
        assert_eq!(b.span(), Span::new(6, 12));
        assert_eq!(map.lookup_file(5).name, "a.xur");
        assert_eq!(map.lookup_file(6).name, "b.xur");
        assert_eq!(map.slice(Span::new(10, 12)), "bb");
        assert_eq!(b.line_col(10), LineCol { line: 1, col: 5 });
        assert_eq!(map.describe_pos(Span::new(10, 12)), "b.xur:1:5");
    }
}
