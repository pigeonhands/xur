use std::cell::OnceCell;
use std::fmt;
use std::io::{self, Write};
use std::ops::Range;
use std::sync::Arc;

use ariadne::{Cache, Color, Config, IndexType, Report, ReportKind, Source};
use xur_span::{SourceFile, SourceMap, Span};

use crate::{Diag, Level};

/// A span as ariadne sees it: a file index and a byte range within the file.
type ReportSpan = (usize, Range<usize>);

/// Renders diagnostics whose spans may point into any file of a source map.
pub struct Emitter<'a> {
    files: &'a [Arc<SourceFile>],
    /// Each file's text indexed by line, built when a diagnostic first
    /// shows the file.
    sources: Vec<OnceCell<Source<&'a str>>>,
    color: bool,
}

impl<'a> Emitter<'a> {
    pub fn new(source_map: &'a SourceMap) -> Self {
        let files = source_map.files();
        Self {
            files,
            sources: files.iter().map(|_| OnceCell::new()).collect(),
            color: false,
        }
    }

    pub fn with_color(mut self, color: bool) -> Self {
        self.color = color;
        self
    }

    /// Writes `diag` with the source it is about. A diagnostic whose span
    /// lies in none of the source map's files is written as its headline
    /// and notes alone, and labels with such spans are left out.
    pub fn emit(&self, diag: &Diag, out: &mut impl Write) -> io::Result<()> {
        let Some(primary) = self.locate(diag.span) else {
            return self.emit_without_source(diag, out);
        };
        let cache = Sources {
            files: self.files,
            sources: &self.sources,
        };
        self.report(diag, primary).write(cache, out)
    }

    /// `diag` as [`Emitter::emit`] writes it.
    pub fn render(&self, diag: &Diag) -> String {
        let mut out = Vec::new();
        self.emit(diag, &mut out)
            .expect("writing to memory cannot fail");
        String::from_utf8_lossy(&out).into_owned()
    }

    fn emit_without_source(&self, diag: &Diag, out: &mut impl Write) -> io::Result<()> {
        let kind = match diag.level {
            Level::Error => "Error",
            Level::Warning => "Warning",
        };
        writeln!(out, "{kind}: {}", diag.message)?;
        for note in &diag.notes {
            writeln!(out, "Note: {note}")?;
        }
        Ok(())
    }

    /// The file `span` lies in and its range there, if it lies in one.
    fn locate(&self, span: Span) -> Option<ReportSpan> {
        let after = self.files.partition_point(|file| file.start <= span.start);
        let index = after.checked_sub(1)?;
        let file = &self.files[index];
        (file.contains(span.start) && file.contains(span.end))
            .then(|| (index, span.start - file.start..span.end - file.start))
    }

    fn report(&self, diag: &Diag, primary: ReportSpan) -> Report<'_, ReportSpan> {
        let (kind, primary_color) = match diag.level {
            Level::Error => (ReportKind::Error, Color::Red),
            Level::Warning => (ReportKind::Warning, Color::Yellow),
        };
        let config = Config::default()
            .with_index_type(IndexType::Byte)
            .with_color(self.color);

        let mut report = Report::build(kind, primary)
            .with_config(config)
            .with_message(&diag.message);
        for label in &diag.labels {
            let Some(span) = self.locate(label.span) else {
                continue;
            };
            let color = if label.span == diag.span {
                primary_color
            } else {
                Color::Blue
            };
            report.add_label(
                ariadne::Label::new(span)
                    .with_message(&label.message)
                    .with_color(color),
            );
        }
        for note in &diag.notes {
            report.add_note(note);
        }
        report.finish()
    }
}

/// Gives ariadne access to every file's text, by file index.
struct Sources<'e, 'a> {
    files: &'a [Arc<SourceFile>],
    sources: &'e [OnceCell<Source<&'a str>>],
}

impl<'a> Cache<usize> for Sources<'_, 'a> {
    type Storage = &'a str;

    fn fetch(&mut self, id: &usize) -> Result<&Source<&'a str>, impl fmt::Debug> {
        let file = self.files.get(*id).ok_or("unknown source file")?;
        Ok::<_, &str>(self.sources[*id].get_or_init(|| Source::from(file.src.as_str())))
    }

    fn display<'b>(&self, id: &'b usize) -> Option<impl fmt::Display + 'b> {
        Some(self.files[*id].name.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render(map: &SourceMap, diag: &Diag) -> String {
        Emitter::new(map).render(diag)
    }

    #[test]
    fn a_span_in_no_file_is_reported_without_source() {
        let mut map = SourceMap::new();
        map.add_file("test.xur", "let x = 1;");
        let foreign = Span::new(500, 510);
        let diag = Diag::error("made elsewhere", foreign)
            .with_label(foreign, "here")
            .with_note("spans belong to one source map");
        assert_eq!(
            render(&map, &diag),
            "Error: made elsewhere\nNote: spans belong to one source map\n"
        );
        assert_eq!(
            render(
                &SourceMap::new(),
                &Diag::warning("no files at all", Span::new(0, 0))
            ),
            "Warning: no files at all\n"
        );
        // A label that lies in no file is dropped; the rest is shown.
        let diag = Diag::error("half known", Span::new(4, 5))
            .with_label(Span::new(4, 5), "kept")
            .with_label(foreign, "lost");
        let out = render(&map, &diag);
        assert!(
            out.contains("test.xur:1:5") && out.contains("kept"),
            "{out}"
        );
        assert!(!out.contains("lost"), "{out}");
    }

    #[test]
    fn renders_message_labels_and_notes() {
        let mut map = SourceMap::new();
        map.add_file("test.xur", "let x = $;");
        let diag = Diag::error("unexpected character `$`", Span::new(8, 9))
            .with_label(Span::new(8, 9), "not valid here")
            .with_note("remove it");
        let out = render(&map, &diag);
        assert!(out.starts_with("Error: unexpected character `$`"), "{out}");
        assert!(out.contains("test.xur:1:9"), "{out}");
        assert!(out.contains("not valid here"), "{out}");
        assert!(out.contains("Note: remove it"), "{out}");
    }

    #[test]
    fn labels_can_point_into_other_files() {
        let mut map = SourceMap::new();
        let a = map.add_file("a.xur", "fn f() {}");
        let b = map.add_file("b.xur", "fn f() {}");
        let in_a = Span::new(a.start + 3, a.start + 4);
        let in_b = Span::new(b.start + 3, b.start + 4);
        let diag = Diag::error("the name `f` is defined multiple times", in_b)
            .with_label(in_b, "redefined here")
            .with_label(in_a, "previous definition here");
        let out = render(&map, &diag);
        assert!(out.contains("b.xur:1:4"), "{out}");
        assert!(out.contains("a.xur:1:4"), "{out}");
    }
}
