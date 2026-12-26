//! Xur's bytecode, and lowering resolved syntax to it.
//!
//! Each function becomes a control-flow graph of basic blocks over virtual
//! registers (see [`ir`]): a [`Function`] is a list of [`Block`]s, each a
//! run of [`Inst`]s ended by a [`Terminator`]. The interpreter runs this
//! code and the JIT compiles the same code, so both agree on what a program
//! means.
//!
//! [`lower`] lowers one function or constant, which is how a VM lowers code
//! the first time it runs; [`lower_program`] lowers everything, for a
//! checker. Both return the mistakes that only lowering finds (a struct
//! literal missing a field, `break` outside a loop) as diagnostics, and
//! lower the offending code to an instruction that raises the same message
//! if it is run. Two optimisations follow, in this order: [`fold_copies`]
//! removes the copies lowering leaves behind, and [`hoist_constants`] loads the
//! numbers a loop uses once, before it. [`display_function`] prints a function
//! as text. [`extract_loops`] makes functions of the loops around a block, for
//! a VM that compiles a loop while it runs.
//!
//! # Lowering a function
//!
//! ```
//! use std::path::Path;
//!
//! use xur_bytecode::{ItemIndex, display_function, fold_copies, hoist_constants, lower};
//! use xur_resolve::{DefKind, Namespace, Program, Res};
//! use xur_span::{MemoryFileLoader, Symbol};
//!
//! let source = "fn double(x: i64) -> i64 { x * 2 }";
//! let (program, diags) = Program::load(
//!     Path::new("main.xur"),
//!     Box::new(MemoryFileLoader::new([("main.xur", source)])),
//!     Box::new(xur_std::registry()),
//!     None,
//! )
//! .unwrap();
//! assert!(diags.is_empty());
//!
//! let resolutions = program.resolutions();
//! let root = resolutions.module_def(program.krate.root);
//! let name = Symbol::intern("double");
//! let Some(Res::Def(DefKind::Fn, double)) = resolutions.lookup(root, Namespace::Value, name)
//! else {
//!     panic!("`double` is a function");
//! };
//!
//! let items = ItemIndex::new(&program);
//! let (mut function, diags) = lower(&program, &items, double).unwrap();
//! assert!(diags.is_empty());
//! fold_copies(&mut function);
//! hoist_constants(&mut function);
//! assert_eq!(function.params, 1);
//! let listing = display_function(&function, resolutions);
//! assert!(listing.contains("r0 * r"), "{listing}");
//! ```

mod display;
mod extract_loop;
mod fold;
mod hoist;
pub mod ir;
mod liveness;
mod lower;
mod renumber;
mod signature;
mod types;

pub use display::display_function;
pub use extract_loop::{ExtractedLoop, LoopInput, extract_loops};
pub use fold::fold_copies;
pub use hoist::hoist_constants;
pub use ir::{
    Block, BlockId, Constant, Decorator, DefRef, FieldSlot, Function, Inst, InstKind, LitElem,
    RecordFields, Reg, RtType, Terminator, TypeArg,
};
pub use lower::{LoweredProgram, lower, lower_program};
pub use signature::{FieldSig, FnSig, ParamSig, TypeSig, VariantSig, fn_signature};
pub use types::{field_type_param, rt_type, type_def, type_name};
pub use xur_ast::{BinOpKind, UnOp};
pub use xur_resolve::{FloatKind, IntKind, PrimTy};
pub use xur_resolve::{ItemIndex, ItemRef};

#[cfg(test)]
mod tests;

/// Compiles the examples of the README as tests.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct ReadmeExamples;
