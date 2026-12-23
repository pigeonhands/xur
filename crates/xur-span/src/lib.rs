//! Source locations and interned names.
//!
//! A [`Span`] is a byte range in the [`SourceMap`]'s global position space.
//! Human-readable line/column positions are computed on demand, so the lexer
//! never has to track them.
//!
//! A [`Symbol`] is an interned name, and an [`Ident`] a name with the place it
//! was written. A [`FileLoader`] is where source files come from.
//!
//! ```
//! use xur_span::{LineCol, SourceMap, Span, Symbol};
//!
//! let mut source_map = SourceMap::new();
//! let first = source_map.add_file("first.xur", "fn main() {}");
//! let second = source_map.add_file("second.xur", "let total = 1;\nlet α = total;");
//!
//! // A position belongs to one file, whichever it is.
//! let position = second.start + 19;
//! let file = source_map.lookup_file(position);
//! assert_eq!(file.name, "second.xur");
//! assert_eq!(file.line_col(position), LineCol { line: 2, col: 5 });
//! assert_eq!(file.offset_of(LineCol { line: 2, col: 5 }), Some(position));
//! assert_eq!(source_map.slice(Span::new(position, position + 2)), "α");
//! assert!(source_map.try_lookup_file(first.start).is_some());
//!
//! // Names are interned: equal text is the same small, copyable symbol.
//! assert_eq!(Symbol::intern("total"), Symbol::intern("total"));
//! assert_eq!(Symbol::intern("total").as_str(), "total");
//! ```

mod file_loader;
mod source_map;
mod span;
mod symbol;

pub use file_loader::{DirEntry, FileLoader, MemoryFileLoader, OverlayFileLoader, RealFileLoader};
pub use source_map::{LineCol, SourceFile, SourceMap};
pub use span::Span;
pub use symbol::{Ident, SpecialIdent, Symbol};

/// Compiles the examples of the README as tests.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct ReadmeExamples;
