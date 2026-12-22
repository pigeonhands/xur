use std::fmt;

use xur_errors::Diag;
use xur_span::Span;

/// An error raised while running a program, such as a type mismatch that could
/// only be detected at runtime.
///
/// The payload is boxed so `RuntimeError` is one pointer wide. That keeps
/// `RunResult<T>` — returned and `?`-propagated on essentially every fallible
/// VM operation — small; the unboxed form made it ~72 bytes, and moving that
/// Result around showed up prominently in profiles.
#[derive(Debug, Clone, PartialEq)]
pub struct RuntimeError(Box<RuntimeErrorData>);

#[derive(Debug, Clone, PartialEq)]
struct RuntimeErrorData {
    kind: RuntimeErrorKind,
    message: String,
    /// Where the error happened, once known. Errors raised inside native
    /// functions get the span of the call that reached them.
    span: Option<Span>,
    notes: Vec<String>,
}

/// What went wrong, in broad terms, for an embedder that handles some
/// errors differently from others (a cancelled run is not a bug in the
/// script) without reading messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum RuntimeErrorKind {
    /// A value of the wrong type, or one that doesn't fit the type asked
    /// for: a string where an integer is needed, 300 as a `u8`, the wrong
    /// number of arguments.
    Type,
    /// Arithmetic that has no result: division by zero, an overflowing
    /// shift.
    Arithmetic,
    /// An index or key that isn't there.
    Index,
    /// No arm of a `match` (or pattern of a `let`) matched the value.
    NoMatch,
    /// Calls nested deeper than the engine allows.
    DepthExceeded,
    /// The run was stopped from outside: interrupted, or out of its budget.
    Interrupted,
    /// A module could not be imported.
    Import,
    /// A native function failed. What an error is unless it says otherwise.
    Native,
    /// The program raised the error itself, as with a failed assertion or a
    /// panic.
    User,
}

pub type RunResult<T> = Result<T, RuntimeError>;

impl RuntimeError {
    /// An error raised by a native function ([`RuntimeErrorKind::Native`]).
    pub fn new(message: impl Into<String>) -> Self {
        Self::of_kind(RuntimeErrorKind::Native, message)
    }

    /// An error of the given kind.
    pub fn of_kind(kind: RuntimeErrorKind, message: impl Into<String>) -> Self {
        Self(Box::new(RuntimeErrorData {
            kind,
            message: message.into(),
            span: None,
            notes: Vec::new(),
        }))
    }

    /// The same error, as one of the given kind.
    pub fn with_kind(mut self, kind: RuntimeErrorKind) -> Self {
        self.0.kind = kind;
        self
    }

    /// What went wrong, in broad terms.
    pub fn kind(&self) -> RuntimeErrorKind {
        self.0.kind
    }

    /// Records `span` as where the error happened, unless a location is
    /// already known. The default span (`0..0`) is what a call made from
    /// outside any source passes, a callback run by a native function for
    /// one, and says nothing: it is ignored, so the first real span on the
    /// way out is the one recorded.
    pub fn at(mut self, span: Span) -> Self {
        if span != Span::default() {
            self.0.span.get_or_insert(span);
        }
        self
    }

    pub fn with_note(mut self, note: impl Into<String>) -> Self {
        self.0.notes.push(note.into());
        self
    }

    /// The error message.
    pub fn message(&self) -> &str {
        &self.0.message
    }

    /// The error message, consuming the error.
    pub fn into_message(self) -> String {
        self.0.message
    }

    /// Where the error happened, if known.
    pub fn span(&self) -> Option<Span> {
        self.0.span
    }

    /// The `?`-propagation notes attached to the error.
    pub fn notes(&self) -> &[String] {
        &self.0.notes
    }

    /// The error as a diagnostic, located at its span or else `fallback`.
    pub fn into_diag(self, fallback: Span) -> Diag {
        let data = *self.0;
        let span = data.span.unwrap_or(fallback);
        let mut diag = Diag::error(data.message, span).with_label(span, "error happened here");
        for note in data.notes {
            diag = diag.with_note(note);
        }
        diag
    }
}

impl fmt::Display for RuntimeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0.message)
    }
}

impl std::error::Error for RuntimeError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_placeholder_span_does_not_stand_in_for_a_real_one() {
        let error = RuntimeError::new("boom").at(Span::default());
        assert_eq!(error.span(), None);
        let located = error.at(Span::new(3, 5)).at(Span::new(8, 9));
        assert_eq!(located.span(), Some(Span::new(3, 5)));
    }

    #[test]
    fn an_error_has_a_kind() {
        assert_eq!(RuntimeError::new("boom").kind(), RuntimeErrorKind::Native);
        let typed = RuntimeError::of_kind(RuntimeErrorKind::Type, "expected an int");
        assert_eq!(typed.kind(), RuntimeErrorKind::Type);
        assert_eq!(typed.message(), "expected an int");
        let raised = RuntimeError::new("stop").with_kind(RuntimeErrorKind::User);
        assert_eq!(raised.kind(), RuntimeErrorKind::User);
        // Where and why it happened don't change what kind it is.
        let located = raised.at(Span::new(1, 2)).with_note("while stopping");
        assert_eq!(located.kind(), RuntimeErrorKind::User);
    }

    #[test]
    fn an_error_stays_one_pointer_wide() {
        assert_eq!(size_of::<RuntimeError>(), size_of::<usize>());
    }
}
