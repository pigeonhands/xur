//! The Xur lexer and parser: source text to an [`xur_ast`] tree.
//!
//! [`parse_file`] parses a whole file of a [`SourceMap`](xur_span::SourceMap).
//! It always returns a tree: where the source is wrong the tree has `Err`
//! nodes and the problems come back as diagnostics, so later stages and
//! editors can still work with the rest of the file.
//!
//! ```
//! use xur_ast::{ItemKind, NodeIdGen};
//! use xur_parser::parse_file;
//! use xur_span::SourceMap;
//!
//! let mut source_map = SourceMap::new();
//! let file = source_map.add_file("main.xur", "fn double(x: i64) -> i64 { x * 2 }");
//!
//! let mut node_ids = NodeIdGen::default();
//! let (module, diags) = parse_file(&file, &mut node_ids);
//! assert!(diags.is_empty());
//! let ItemKind::Fn(function) = &module.items[0].kind else {
//!     panic!("expected a function");
//! };
//! assert_eq!(function.ident.name.as_str(), "double");
//! ```
//!
//! A [`Parser`] parses one piece of syntax at a time: an expression, a
//! pattern, a type, a statement or an item. Parsers made with
//! [`Parser::with_ids`] number their nodes from one shared generator, so
//! their trees can be used together.
//!
//! ```
//! use xur_ast::ExprKind;
//! use xur_parser::Parser;
//!
//! let mut parser = Parser::new("total += price * 2");
//! let expr = parser.parse_expr().unwrap();
//! assert!(parser.is_at_end());
//! assert!(matches!(expr.kind, ExprKind::AssignOp(..)));
//! assert!(parser.finish().is_empty());
//! ```
//!
//! # What the parser decides
//!
//! * Compound assignment is `+=`, `-=`, `*=`, `/=`, `%=`, `<<=` and `>>=`.
//!   Each is kept as one [`ExprKind::AssignOp`](xur_ast::ExprKind::AssignOp)
//!   node, so the place assigned to is written, and later evaluated, once.
//! * `as` and `is` bind tighter than every binary operator and looser
//!   than a prefix `-`, `!`, `~` or `*`: `-x as u8` is `(-x) as u8` and
//!   `!x is Some(_)` is `(!x) is Some(_)`. Write `-(x as i64)` to negate the
//!   cast value. A postfix operator after the type or pattern applies to
//!   the result: `x as i64.abs()` is `(x as i64).abs()`.
//! * In the condition of `if`, `while`, `match` and `for`, a `{` starts the
//!   body, so a struct literal or struct pattern there needs parentheses:
//!   `if p is (Point { x, y }) { .. }`.
//! * `if let P = e { .. } else { .. }` is rewritten to a `match`; nothing
//!   else is rewritten.
//! * Nesting is limited to [`parser::MAX_NESTING_DEPTH`] levels and operator
//!   chains to [`parser::MAX_CHAIN_LENGTH`] links; deeper input is reported
//!   as an error rather than parsed.

pub mod error;
pub mod lexer;
pub mod parser;
pub mod token;
pub mod unescape;

pub use error::{LexError, LexErrorKind};
pub use lexer::Lexer;
pub use parser::{PResult, Parser, PathStyle, parse_file, parse_items};
pub use token::{Keyword, Token, TokenKind};

/// Compiles the examples of the README as tests.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct ReadmeExamples;
