//! Procedural macros for authoring Xur macro expanders.
//!
//! A [`MacroExpander`](../xur_resolve/macros/trait.MacroExpander.html) turns an
//! annotated item into **xur source text** that the compiler re-parses. Building
//! that text with `format!` means `{{`/`}}` brace-escaping, hand-managed indent,
//! and `\"` escapes. [`xur_quote!`] gives the `quote!` experience instead: write
//! xur inline and drop in `#var` interpolations.
//!
//! ```ignore
//! use xur_resolve::macros::{xur_quote, ToXur, Str};
//!
//! let name = "HealthComponent";
//! let asm = Str("RoR2");                 // wrap values that must be xur *string literals*
//! let fields = "health: 0, armor: 0";    // pre-joined repeated parts go in as one `#var`
//!
//! let src: String = xur_quote! {
//!     impl #name {
//!         fn from_runtime(rt: mono::Runtime) -> Result<#name> {
//!             let _asm = #asm;           // -> `let _asm = "RoR2";`
//!             Ok(#name { #fields })
//!         }
//!     }
//! };
//! ```
//!
//! ## What it supports (v1)
//! - **Literal xur** — re-emitted with spacing reconstructed by `proc_macro2`
//!   (so `::`, `->`, `@{` survive), tokenised independently of source newlines.
//! - **`#ident`** — interpolates `ident` via the [`ToXur`] trait the caller has in
//!   scope (`ToXur::to_xur(&ident, &mut out)`). Names/types/expressions interpolate
//!   as raw text; wrap a value in `Str(..)` to emit it as a quoted xur string literal.
//!
//! There is deliberately **no `#(...)*` repetition** yet: pre-join repeated parts
//! (`parts.join(", ")`) and interpolate the result as a single `#var`.
//!
//! `xur_quote!` expands to a `String` expression. It emits the trait name `ToXur`
//! unqualified, so the caller must have it in scope — `xur-resolve` re-exports both
//! the macro and the trait from `xur_resolve::macros`.
//!
//! [`ToXur`]: ../xur_resolve/macros/trait.ToXur.html

mod quote;

use proc_macro::TokenStream;

/// Build a xur source `String` from inline xur with `#ident` interpolation.
/// See the [crate docs](crate).
#[proc_macro]
pub fn xur_quote(input: TokenStream) -> TokenStream {
    quote::expand(input.into()).into()
}
