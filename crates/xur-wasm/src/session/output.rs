//! What a session reports: a run's output, a widget's form, a compiler
//! stage's listing, and the diagnostics of each.

use std::io::{self, Write};
use std::sync::{Arc, Mutex, PoisonError};

use serde::Serialize;
use xur::errors::{Diag, Emitter};
use xur::span::{SourceMap, Span};

use crate::vfs::Change;
use crate::web::Event;
use crate::widget::Field;

/// A diagnostic, rendered for the console and located for the editor.
#[derive(Clone, Debug, Serialize)]
pub struct Diagnostic {
    /// `"error"` or `"warning"`.
    pub level: String,
    pub message: String,
    /// ariadne's report, with ANSI colours.
    pub rendered: String,
    /// The file the primary span is in, if it has one.
    pub file: Option<String>,
    /// UTF-16 offsets into that file, as editors count.
    pub from: usize,
    pub to: usize,
}

#[derive(Clone, Debug, Serialize)]
pub struct RunOutput {
    /// Whether the program compiled and `main` returned without error.
    pub ok: bool,
    pub stdout: String,
    pub stderr: String,
    /// What the program rendered with `web::show`, in order.
    pub html: Vec<String>,
    pub diagnostics: Vec<Diagnostic>,
    /// Files the program wrote or removed.
    pub changes: Vec<Change>,
    /// What the program sent with `web::emit`, in order.
    pub events: Vec<Event>,
    pub millis: f64,
}

impl RunOutput {
    /// The output of a call that was not made, because of `error`.
    pub fn refused(error: &str) -> Self {
        Self {
            ok: false,
            stdout: String::new(),
            stderr: format!("\x1b[31mError:\x1b[0m {error}\n"),
            html: Vec::new(),
            diagnostics: Vec::new(),
            changes: Vec::new(),
            events: Vec::new(),
            millis: 0.0,
        }
    }
}

/// The form for a widget script, from [`Session::widget_schema`].
#[derive(Clone, Debug, Serialize)]
pub struct WidgetSchema {
    /// Whether it compiled and has a `web_widget` function.
    pub ok: bool,
    /// Why not, if not.
    pub error: Option<String>,
    /// One field per parameter of `web_widget`.
    pub params: Vec<Field>,
    pub diagnostics: Vec<Diagnostic>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Inspection {
    pub text: String,
    pub diagnostics: Vec<Diagnostic>,
}

/// A growable buffer the VM writes into, readable afterwards.
#[derive(Clone, Default)]
pub(super) struct Captured(Arc<Mutex<Vec<u8>>>);

impl Captured {
    pub(super) fn take(&self) -> String {
        let bytes = std::mem::take(&mut *self.0.lock().unwrap_or_else(PoisonError::into_inner));
        String::from_utf8_lossy(&bytes).into_owned()
    }
}

impl Write for Captured {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
pub(crate) fn diagnostics(source_map: &SourceMap, diags: &[Diag]) -> Vec<Diagnostic> {
    let emitter = Emitter::new(source_map).with_color(true);
    diags
        .iter()
        .map(|diag| {
            let mut rendered = Vec::new();
            // Writing to a Vec can't fail; a rendering bug shouldn't hide the message.
            if emitter.emit(diag, &mut rendered).is_err() || rendered.is_empty() {
                rendered = format!("{}: {}\n", diag.level, diag.message).into_bytes();
            }
            let (file, from, to) = locate(source_map, diag.span);
            Diagnostic {
                level: diag.level.to_string(),
                message: diag.message.clone(),
                rendered: String::from_utf8_lossy(&rendered).into_owned(),
                file,
                from,
                to,
            }
        })
        .collect()
}

/// The file `span` is in and its UTF-16 offsets within it. The prelude and
/// spans that point nowhere come back without a file.
fn locate(source_map: &SourceMap, span: Span) -> (Option<String>, usize, usize) {
    if source_map.files().is_empty() || (span.start == 0 && span.end == 0) {
        return (None, 0, 0);
    }
    let file = source_map.lookup_file(span.start);
    if !file.contains(span.start) && span.start != file.end() {
        return (None, 0, 0);
    }
    let utf16 = |pos: usize| {
        let local = pos.saturating_sub(file.start).min(file.src.len());
        let local = (0..=local)
            .rev()
            .find(|&i| file.src.is_char_boundary(i))
            .unwrap_or(0);
        file.src[..local].encode_utf16().count()
    };
    let end = span.end.clamp(span.start, file.end());
    (Some(file.name.clone()), utf16(span.start), utf16(end))
}
