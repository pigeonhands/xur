//! Static type inference for Xur.
//!
//! Xur checks types when values arrive at runtime, so a program needs no
//! static types to run. This crate infers them anyway, for tools: every
//! expression and pattern gets a [`Ty`], and every method call the
//! function it calls with its signature filled in for the receiver
//! (`unwrap` on an `Option<str>` returns `str`). Where nothing can be
//! known the type is [`Ty::Unknown`], which agrees with every type.
//!
//! The language server shows these types. Where the program writes a type
//! (a parameter, a return type, a field, an annotated variable) the value
//! there must be one, as the runtime checks it; [`TypeError`]s record where
//! it can't be. A variable without one keeps the type of its first value,
//! unless it is declared `let x: _` or its file says `#![dynamic_typing]`. Inference itself never complains: what the context expects
//! of an expression only guides its type.
//!
//! What native functions take and return, and the fields and methods of
//! native types, the checker asks a [`NativeSignatures`]. The runtime's
//! registry is one (used below); anything that can describe its functions
//! as [`NativeSignature`]s may be another.
//!
//! ```
//! use std::path::Path;
//! use std::sync::Arc;
//!
//! use xur_resolve::{ItemIndex, Program};
//! use xur_span::MemoryFileLoader;
//! use xur_types::DisplayCx;
//!
//! let source = "fn greeting() { \"hello\" }\nfn main() { let text = greeting(); }";
//! let registry = Arc::new(xur_std::registry());
//! let (program, diags) = Program::load(
//!     Path::new("main.xur"),
//!     Box::new(MemoryFileLoader::new([("main.xur", source)])),
//!     Box::new(Arc::clone(&registry)),
//!     Some(xur_std::PRELUDE),
//! )
//! .unwrap();
//! assert!(diags.is_empty());
//!
//! let items = ItemIndex::new(&program);
//! let types = xur_types::check_program(&program, &items, &registry);
//! assert!(types.errors.is_empty());
//!
//! // The type of the variable `text`, which the program never writes.
//! let resolutions = program.resolutions();
//! let (binding, _) = resolutions
//!     .local_bindings()
//!     .find(|(_, name)| name.name.as_str() == "text")
//!     .unwrap();
//! let cx = DisplayCx {
//!     resolutions,
//!     natives: &registry,
//! };
//! let ty = types.pat_ty(binding).unwrap();
//! assert_eq!(ty.display(&cx).to_string(), "str");
//! ```

mod env;
mod infer;
mod lower;
mod members;
mod native;
mod results;
mod signatures;
mod ty;

use xur_resolve::{ItemIndex, Program};

pub use members::{Member, MemberKind, members};
pub use results::{Callee, MethodRes, TypeError, TypeErrorKind, TypeckResults};
pub use signatures::{
    BuiltinReceiver, NativeParam, NativeParameters, NativeSignature, NativeSignatures, NativeTy,
};
pub use ty::{DisplayCx, Ty, TyDisplay, TyVid};

/// Infers the types in every function and constant of `program`.
pub fn check_program(
    program: &Program,
    items: &ItemIndex,
    natives: &dyn NativeSignatures,
) -> TypeckResults {
    check_program_with(program, items, natives, Options::default())
}

/// How strictly to check.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Options {
    /// Also report what is only suspicious, not sure to fail: branches or
    /// list elements of different types. By default these make the value
    /// `_`, as at runtime.
    pub strict: bool,
}

/// [`check_program`] with `options`.
pub fn check_program_with(
    program: &Program,
    items: &ItemIndex,
    natives: &dyn NativeSignatures,
    options: Options,
) -> TypeckResults {
    let mut env = env::Env::new(program, items, natives);
    env.options = options;
    for body in env.bodies.clone() {
        env.ensure_checked(body.def());
    }
    let mut results = env.state.into_inner().results;
    // In source order, each mistake once: a body can be reached, and so
    // checked, along more than one path.
    results
        .errors
        .sort_by_key(|error| (error.span.start, error.span.end));
    results.errors.dedup();
    results
}

/// Compiles the examples of the README as tests.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct ReadmeExamples;
