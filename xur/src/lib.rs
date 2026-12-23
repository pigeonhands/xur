//! Re-exports of the xur workspace crates, so a Rust embedder can depend on the
//! single `xur` crate and reach each member under a short name:
//!
//! ```
//! use std::path::Path;
//! use std::sync::Arc;
//!
//! use xur::resolve::Program;
//! use xur::runtime::Value;
//! use xur::span::MemoryFileLoader;
//! use xur::vm::{Vm, VmOptions};
//!
//! let source = "fn main() -> i64 { [1, 2, 3].map(|n| n * n).sum() }";
//! let registry = Arc::new(xur::std::registry());
//! let (program, diagnostics) = Program::load(
//!     Path::new("main.xur"),
//!     Box::new(MemoryFileLoader::new([("main.xur", source)])),
//!     Box::new(Arc::clone(&registry)),
//!     Some(xur::std::PRELUDE),
//! )
//! .unwrap();
//! assert!(diagnostics.is_empty());
//! let vm = Vm::with_options(program, registry, VmOptions::default()).unwrap();
//! assert_eq!(vm.run_main().unwrap(), Value::int(14));
//! ```
//!
//! Each member is behind a feature of the same name (`ast`, `std`, `vm`, …);
//! the `cli` feature (on by default) enables them all plus the command-line
//! binary. xur-std's own features pass through (`re-dotnet`, `gui`, `json`, …).

/// Compiles the examples of the README as tests.
#[cfg(all(doctest, feature = "cli"))]
#[doc = include_str!("../README.md")]
struct ReadmeExamples;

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
