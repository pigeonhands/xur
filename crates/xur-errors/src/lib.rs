//! Compiler diagnostics.
//!
//! Every compiler stage reports problems as a [`Diag`]; the [`Emitter`] turns
//! them into annotated source snippets. Building a diagnostic and rendering
//! it are separate, so stages need no access to the source text.
//!
//! ```
//! use xur_errors::{Diag, Emitter};
//! use xur_span::{SourceMap, Span};
//!
//! let mut source_map = SourceMap::new();
//! source_map.add_file("main.xur", "let x = $;");
//!
//! let diag = Diag::error("unexpected character `$`", Span::new(8, 9))
//!     .with_label(Span::new(8, 9), "not valid here")
//!     .with_note("remove it");
//! assert_eq!(diag.to_string(), "error: unexpected character `$`");
//!
//! let rendered = Emitter::new(&source_map).render(&diag);
//! assert!(rendered.contains("main.xur:1:9"));
//! assert!(rendered.contains("not valid here"));
//! ```

mod diag;
mod emitter;

pub use diag::{Diag, Label, Level};
pub use emitter::Emitter;

/// Compiles the examples of the README as tests.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct ReadmeExamples;
