//! The part of Xur that Rust code talks to: the values a program works
//! with, the registry of functions and types implemented in Rust, and the
//! conversions between Rust values and Xur values.
//!
//! The interpreter (`xur-vm`) runs programs over these values and calls into
//! the registry; the standard library (`xur-std`) is an ordinary client of
//! the registry, written with nothing but what this crate exports. An
//! embedder does the same to give scripts its own modules.
//!
//! # Values
//!
//! A [`Value`] carries what it is. Lists, maps, byte buffers and native
//! objects are shared and mutable, so every value referring to one sees a
//! change to it; everything else is immutable. Cloning a value is cheap, and
//! values are `Send + Sync`: a program's threads share them. Integers and
//! floats keep the width they were made with ([`IntValue`], [`FloatValue`]).
//!
//! # The registry
//!
//! A [`Registry`] holds modules of native functions and types.
//! [`Registry::module`] gives a [`ModuleBuilder`] to fill one in:
//!
//! - [`function`](ModuleBuilder::function) registers any `Fn(A, B, ..) -> R`
//!   whose argument and return types implement [`facet::Facet`]. Arguments
//!   are converted from Xur values and the result back.
//! - [`ty`](ModuleBuilder::ty) registers a `#[derive(Facet)]` type. Its
//!   values live in Xur as the Rust value itself (a [`NativeObject`]), so a
//!   method taking `&mut self` changes it in place. The [`TypeBuilder`] it
//!   returns adds associated functions and methods.
//! - [`raw_function`](ModuleBuilder::raw_function) and
//!   [`raw_function_sig`](ModuleBuilder::raw_function_sig) register a
//!   function that works on [`Value`]s directly and can use the running
//!   program through its [`Context`]: call a callback, import a module,
//!   print.
//! - [`Registry::builtin`] adds methods to the built-in types (`list`,
//!   `str`, ...), and [`Registry::lazy_module`] registers a module whose
//!   contents are only built when a program first looks inside it.
//!
//! A registry is shared, behind an `Arc`, by name resolution and by every
//! thread of a running program. It can be added to at any time;
//! [`Registry::epoch`] tells a cache when it has changed.
//!
//! # Conversions
//!
//! [`convert`] turns Rust values into Xur values and back by walking their
//! facet shapes: integers are range-checked, `Vec<T>` is a list,
//! `Option`/`Result` are the prelude's, registered types are native objects
//! and other structs are records. [`marshal`] has the argument and return
//! types for what a shape cannot express: [`XurList`], [`XurStr`] and
//! [`XurBytes`] borrow a value without copying it, [`XurFn`] is a script
//! callback, [`OptionalArg`] a trailing argument that may be left out, [`Rest`] all
//! the remaining ones,
//! [`OneOf`] an argument of one of several types, and [`Opt`], [`Res`] and
//! [`Raise`] are returns.
//!
//! # Memory
//!
//! A [`Layout`](layout::Layout) says where a struct's fields are in memory,
//! from its attributes, and reads and writes them in a buffer or at a
//! [`Place`]. A program reaches this process's memory through its pointers
//! only if its host calls [`Registry::allow_memory_access`], as `std::mem`
//! does. A native function can also give it a pointer into other memory, a
//! [`ForeignPtr`] into anything that is a [`Memory`]: another process, or a
//! dump.
//!
//! # Errors
//!
//! A native function fails with a [`RuntimeError`], which unwinds the
//! script; returning `Result<T, String>` instead hands the script a `Result`
//! value it can handle. An error has a [`RuntimeErrorKind`], a message, the
//! span of the call that reached it once known, and notes.
//!
//! # Example
//!
//! Register a module with a function and a type, then call them. A script
//! would write `demo::double(21)`, `demo::Counter::new()` and
//! `counter.add(5)`; here [`testing::TestCx`] stands in for the interpreter,
//! which is how native functions are unit-tested. It needs the `testing`
//! feature.
//!
#![cfg_attr(feature = "testing", doc = "```")]
#![cfg_attr(not(feature = "testing"), doc = "```ignore")]
//! use facet::Facet;
//! use xur_runtime::testing::{TestCx, fn_id};
//! use xur_runtime::{Registry, Value};
//!
//! /// A running total.
//! #[derive(Facet, Clone)]
//! struct Counter {
//!     total: i64,
//! }
//!
//! let registry = Registry::new();
//! let mut demo = registry.module("demo");
//! demo.function("double", |n: i64| n * 2);
//! demo.ty::<Counter>()
//!     .function("new", || Counter { total: 0 })
//!     .method("total", |counter: &Counter| counter.total)
//!     .method_mut("add", |counter: &mut Counter, n: i64| counter.total += n);
//!
//! let mut cx = TestCx::with_minimal_prelude(&registry);
//! let double = fn_id(&registry, "demo::double");
//! assert_eq!(cx.call(double, &[Value::int(21)]), Ok(Value::int(42)));
//!
//! // The counter is one Rust value, shared: `add` changes it in place.
//! let counter = cx.call(fn_id(&registry, "demo::Counter::new"), &[]).unwrap();
//! let add = fn_id(&registry, "demo::Counter::add");
//! cx.call(add, &[counter.clone(), Value::int(5)]).unwrap();
//! let total = fn_id(&registry, "demo::Counter::total");
//! assert_eq!(cx.call(total, &[counter]), Ok(Value::int(5)));
//! ```
//!
//! To run whole programs against a registry, load one with `xur-resolve`
//! and run it with `xur-vm`, passing the registry to both.
//! To check a program's types against it, pass the registry to `xur-types`:
//! a [`Registry`] is a `NativeSignatures` (see [`signatures`]).
//!
//! # Features
//!
//! - `testing`: the [`testing`] module.
//! - `serde`: [`doc::DocTree`], a description of everything a registry
//!   provides, serializes.

#![warn(missing_debug_implementations)]

pub mod attrs;
pub mod convert;
pub mod doc;
pub(crate) mod erased;
mod error;
pub mod jit;
pub mod layout;
pub mod marshal;
pub mod memory;
mod reflect;
pub mod registry;
mod script_thread;
pub mod signatures;
mod value;

pub use attrs::{DisableAutoJit, DisableJit, DynamicTyping, JitLevel};
pub use convert::{CallHandle, ConvertCx};
pub use error::{RunResult, RuntimeError, RuntimeErrorKind};
pub use jit::{JitVerdict, StandaloneCode};
pub use marshal::{
    Describe, Dyn, FromArg, FromValue, IntoXurValue, Nested, OneOf, OneOfVariants, Opt,
    OptionalArg, Raise, RaiseExt, Res, Rest, TypeDesc, XurBytes, XurCallback, XurFn, XurList,
    XurPtr, XurStr, desc,
};
pub use memory::{Memory, Place};
pub use reflect::{AdtInfo, FieldInfo, FnCall, FnCallKind, FnInfo, TypeRef};
pub use registry::{
    BuiltinBuilder, Context, ElemHint, ModuleBuilder, NativeFn, RawParam, RawSig, RecordCtor,
    Registry, ReturnHint, Signature, TypeBuilder, XurType,
};
pub use script_thread::{ScriptThread, ThreadValue, UnjoinedErrorReport};
pub use value::{
    Adt, BuiltinType, Closure, FloatValue, ForeignPtr, IntValue, ListData, ListElem, MapKey,
    NativeObject, Pointee, Pointer, Range, Record, Value, ValueIter, lock, with_pair,
};
pub use xur_resolve::LangItems;

#[cfg(any(test, feature = "testing"))]
pub mod testing;

/// Compiles the README's example as a test.
#[cfg(all(doctest, feature = "testing"))]
#[doc = include_str!("../README.md")]
struct ReadmeExample;
