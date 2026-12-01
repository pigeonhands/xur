//! Re-exports of the xur workspace crates, so a Rust embedder can depend on the
//! single `xur` crate and reach each member under a short name:
//!
//! ```
//! use xur::{ast, parser, resolve, runtime, std as xur_std, vm};
//! ```
//!
//! The command-line tool lives in the same package's binary.

pub use xur_ast as ast;
pub use xur_bytecode as bytecode;
pub use xur_errors as errors;
pub use xur_parser as parser;
pub use xur_resolve as resolve;
pub use xur_runtime as runtime;
pub use xur_span as span;
pub use xur_std as std;
pub use xur_vm as vm;
