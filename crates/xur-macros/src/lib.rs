//! Procedural macros for authoring Xur macro expanders.
//!
//! A macro expander (`xur_resolve::macros::MacroExpander`) turns an annotated
//! item into **xur source text** that the compiler parses again. Building
//! that text with `format!` means `{{`/`}}` brace-escaping, hand-managed
//! indent, and `\"` escapes. [`xur_quote!`] gives the `quote!` experience
//! instead: write xur inline and drop in `#var` interpolations.
//!
//! `xur_quote!` expands to a `String` expression. It calls `ToXur::to_xur` on
//! each interpolated value, naming the trait unqualified, so a `ToXur` trait
//! must be in scope where the macro is used. Expanders use the one in
//! `xur_resolve::macros`, which re-exports this macro beside it, along with
//! `Str`, a wrapper that renders a value as a quoted xur string literal. The
//! example declares a small trait of its own to stand alone:
//!
//! ```
//! use xur_macros::xur_quote;
//!
//! trait ToXur {
//!     fn to_xur(&self, out: &mut String);
//! }
//!
//! impl ToXur for &str {
//!     fn to_xur(&self, out: &mut String) {
//!         out.push_str(self);
//!     }
//! }
//!
//! let name = "HealthComponent";
//! let fields = "health: 0, armor: 0"; // repeated parts are joined first
//!
//! let source: String = xur_quote! {
//!     #[derive(Debug)]
//!     impl #name {
//!         fn empty() -> #name {
//!             #name { #fields }
//!         }
//!     }
//! };
//!
//! let tokens: Vec<&str> = source.split_whitespace().collect();
//! assert_eq!(
//!     tokens.join(" "),
//!     "#[derive(Debug)] impl HealthComponent { fn empty() -> HealthComponent \
//!      { HealthComponent { health: 0, armor: 0 } } }"
//! );
//! ```
//!
//! ## What it supports
//!
//! - **Literal xur**, written out again token by token (so `::`, `->`, `@{`
//!   survive) with single spaces between tokens, whatever the line breaks of
//!   the template.
//! - **`#ident`** interpolates `ident` through the `ToXur` trait in scope
//!   (`ToXur::to_xur(&ident, &mut out)`). Names, types and expressions
//!   interpolate as raw text.
//! - **`#[..]`, `#![..]` and `#{..}`** are xur's attributes and map literal
//!   and pass through; any other use of `#` is an error.
//!
//! The template is lexed as Rust, so it can only hold tokens Rust has, and
//! the literals Rust has but xur lacks are rejected when the macro expands:
//! character literals, raw strings, C strings, number type suffixes
//! (`1u8`), and lifetimes.
//!
//! There is no `#(...)*` repetition: join repeated parts first
//! (`parts.join(", ")`) and interpolate the result as a single `#var`.

mod quote;

use proc_macro::TokenStream;

/// Build a xur source `String` from inline xur with `#ident` interpolation.
/// See the [crate docs](crate).
#[proc_macro]
pub fn xur_quote(input: TokenStream) -> TokenStream {
    quote::expand(input.into()).into()
}

/// Compiles the examples of the README as tests.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct ReadmeExamples;
