//! Re-exports of the xur workspace crates, so a Rust embedder can depend on the
//! single `xur` crate and reach each member under a short name:
//!
//! ```
//! use xur::{ast, parser, resolve, runtime, std as xur_std, vm};
//! ```
//!
//! Each member is behind a feature of the same name (`ast`, `std`, `vm`, …);
//! the `cli` feature (on by default) enables them all plus the command-line
//! binary. xur-std's own features pass through (`re-dotnet`, `gui`, `json`, …).

#[cfg(feature = "ast")]
pub use xur_ast as ast;
#[cfg(feature = "bytecode")]
pub use xur_bytecode as bytecode;
#[cfg(feature = "errors")]
pub use xur_errors as errors;
#[cfg(feature = "parser")]
pub use xur_parser as parser;
#[cfg(feature = "resolve")]
pub use xur_resolve as resolve;
#[cfg(feature = "runtime")]
pub use xur_runtime as runtime;
#[cfg(feature = "span")]
pub use xur_span as span;
#[cfg(feature = "std")]
pub use xur_std as std;
#[cfg(feature = "types")]
pub use xur_types as types;
#[cfg(feature = "vm")]
pub use xur_vm as vm;

#[cfg(all(
    feature = "bytecode",
    feature = "parser",
    feature = "resolve",
    feature = "span"
))]
pub mod stages;

/// The command-line interface's clap definition, for tools that document it.
#[cfg(feature = "cli")]
pub mod cli;
