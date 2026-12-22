//! Source locations and interned names.
//!
//! A [`Span`] is a byte range in the [`SourceMap`]'s global position space.
//! Human-readable line/column positions are computed on demand, so the lexer
//! never has to track them.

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
