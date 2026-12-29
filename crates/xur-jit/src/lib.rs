//! A JIT compiler for Xur bytecode, using Cranelift.
//!
//! The bytecode was designed for this: a [`Function`] is already a control-flow
//! graph of basic blocks over virtual registers, which is how Cranelift's IR is
//! shaped. It compiles a **kernel** of the bytecode: native scalar work
//! (`i8`..`u64`/`usize`, `f32`/`f64`, `bool`, `()`) — arithmetic, comparisons,
//! bitwise ops, casts — plus control flow, direct and dynamic calls, and the
//! heap operations it can marshal across a runtime trampoline — field/index/
//! method access, collection and closure building, collection and
//! integer-range loops, pattern matching and ADT/record construction, and the
//! `?` operator. Methods compile like free functions (`self` has the impl's
//! type), and generic functions compile with each type-parameter value held as
//! an opaque heap value. A call to a function written without `-> T` takes
//! the type its body returns (`()` for one ending in a statement). A function
//! that uses anything outside the kernel gets
//! [`JitError::Unsupported`], whose [`Reject`] says why, and the VM interprets
//! it. Native scalars compile
//! to real Cranelift IR; every heap value is an opaque cell the compiled code
//! hands back to the VM through the helper ABI.
//!
//! Compilation is **group-wide**: [`Jit::compile_group`] starts from an entry
//! function and pulls in the transitive set of compilable functions it calls
//! directly (via a [`FnSource`]), so calls between them become direct native
//! calls with no VM re-entry. A call to a function that isn't compilable falls
//! back to the runtime trampoline.
//!
//! A closure body compiles the same way through [`Jit::compile_closure`], as
//! the entry of a group under an id no function has. Its inputs are its
//! captured values (in registers `0..captures`) and then its parameters.
//! The caller gives the types the captures, and any parameters written
//! without a type, are guaranteed to have (the VM uses a scalar's own type,
//! and a heap value's declared type, which [`Function::capture_types`]
//! records, or else its own), and must check a closure's inputs still have
//! them before running its code.
//! A closure that assigns one of its captures takes the frame it was called
//! with as one more argument, and stores those captures back into it on
//! every exit (an error included), for the caller to write back.
//!
//! [`Jit::emit_standalone`] takes a different path: it compiles a pure scalar
//! kernel to a self-contained, position-independent code blob with a natural C
//! ABI, callable without the VM (see [`StandaloneCode`]).
//!
//! [`JitOptions`] sets the optimisation level and the size of a group.
//! [`Jit::explain`] gives the verdict on a function and those it calls
//! without compiling anything, and [`Jit::set_ir_sink`] hands out the IR of
//! each function that is compiled. An error compiled code raises is built by
//! the VM (see [`Raised`]) and placed at the instruction that failed, so it
//! reads as the interpreter's.
//!
//! # What the JIT would do with a function
//!
//! ```
//! use std::path::Path;
//! use std::sync::Arc;
//!
//! use strum::IntoEnumIterator;
//! use xur_bytecode::{Function, ItemIndex, fold_copies, lower};
//! use xur_jit::{FnSource, Helper, Jit, ValueLayout};
//! use xur_resolve::{DefId, DefKind, Namespace, NativeModule, Program, Res};
//! use xur_span::{MemoryFileLoader, Symbol};
//!
//! /// The functions of a program, lowered when the JIT asks for them.
//! struct Functions<'a> {
//!     program: &'a Program,
//!     items: &'a ItemIndex,
//! }
//!
//! impl FnSource for Functions<'_> {
//!     fn get(&self, def: u32) -> Option<Arc<Function>> {
//!         let (mut function, _) = lower(self.program, self.items, DefId::from_u32(def))?;
//!         fold_copies(&mut function);
//!         Some(Arc::new(function))
//!     }
//! }
//!
//! let source = "
//!     fn double(n: i64) -> i64 { n * 2 }
//!     fn quadruple(n: i64) -> i64 { double(double(n)) }
//!     fn whole(x: f64) -> i64 { x as i64 }";
//! let (program, diagnostics) = Program::load(
//!     Path::new("main.xur"),
//!     Box::new(MemoryFileLoader::new([("main.xur", source)])),
//!     Box::new(Vec::<NativeModule>::new()),
//!     None,
//! )
//! .unwrap();
//! assert!(diagnostics.is_empty());
//! let functions = Functions { program: &program, items: &ItemIndex::new(&program) };
//! let id_of = |name| {
//!     let resolutions = program.resolutions();
//!     let root = resolutions.module_def(program.krate.root);
//!     match resolutions.lookup(root, Namespace::Value, Symbol::intern(name)) {
//!         Some(Res::Def(DefKind::Fn, id)) => id.as_u32(),
//!         _ => panic!("`{name}` is a function"),
//!     }
//! };
//!
//! // The VM gives the address of each helper compiled code calls. Nothing is
//! // compiled here, so none is called.
//! let helpers: Vec<_> = Helper::iter().map(|helper| (helper.name(), std::ptr::null())).collect();
//! let jit = Jit::new(&helpers, ValueLayout::of::<u64, Result<u64, String>>()).unwrap();
//!
//! // A function is compiled together with those it calls.
//! let verdicts = jit.explain(id_of("quadruple"), &functions);
//! assert_eq!(verdicts.len(), 2);
//! assert!(verdicts.iter().all(|(_, verdict)| verdict.is_ok()));
//!
//! let verdicts = jit.explain(id_of("whole"), &functions);
//! let reason = verdicts[0].1.as_ref().unwrap_err();
//! assert_eq!(reason.to_string(), "an `as` cast from f64");
//! ```
//!
//! # Where to look
//!
//! See `analysis` for the kernel/type check
//! and `codegen` for the two-entry (wrapper + inner) codegen and the
//! runtime-helper ABI ([`Helper`]).

mod abi;
mod analysis;
mod assignments;
mod codegen;
mod conversions;
mod devirtualize;
mod event;
mod explain;
mod field_access;
mod group;
#[cfg(test)]
mod group_tests;
mod guarded_variants;
mod integer_registers;
mod list_push;
mod loops;
mod memory;
mod options;
mod param_checks;
mod prune;
mod reject;
mod standalone;
mod static_types;
mod untyped_ints;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use cranelift::prelude::*;
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{Module, default_libcall_names};
use thiserror::Error;
use xur_bytecode::{Function, RtType};

pub use abi::{AbiTy, CellKind, Helper, Raised, ResultKind, ScalarConst};
pub use event::{JitEmitter, JitEvent, JitEventSink, JitOutcome};
pub use memory::MemoryUse;
pub use options::{InterpLayout, JitOptions, OptLevel};
pub use reject::Reject;
pub use standalone::{StandaloneCode, StandaloneError};
use strum::IntoEnumIterator;

/// Compiles the examples of the README as tests.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct ReadmeExamples;

/// Supplies the bytecode of functions the JIT may pull into a compile group, by
/// their `DefId` index. `None` means a call to that function must go through the
/// trampoline (it is native, `#[jit(never)]`, missing, or otherwise off-limits).
pub trait FnSource {
    fn get(&self, def: u32) -> Option<Arc<Function>>;
    /// The function `def`, for its declared types (parameters, return)
    /// rather than to compile it: unlike [`get`](Self::get), also a function
    /// that must not be compiled (`#[jit(never)]`), whose calls still need
    /// typing. Defaults to [`get`](Self::get).
    fn signature(&self, def: u32) -> Option<Arc<Function>> {
        self.get(def)
    }

    /// A function's human-readable name, for JIT event reporting. Defaults to
    /// the raw def number; the VM overrides it with the resolved path. Only
    /// called when a [`JitEmitter`] sink is installed.
    fn name(&self, def: u32) -> String {
        def.to_string()
    }

    /// The declared types of the fields of the struct/variant constructor
    /// `ctor`, in order (`None` for a field whose type is absent or
    /// non-concrete). Used to type an `Adt` construction's field arguments, the
    /// way a call's arguments are typed from the callee's parameter types — so a
    /// projected-then-computed field (e.g. `Code(n + 1)`) gets a native type
    /// instead of being misinferred as heap. Defaults to empty (no seeding); the
    /// VM overrides it.
    fn adt_field_types(&self, _ctor: u32) -> Vec<Option<xur_bytecode::RtType>> {
        Vec::new()
    }

    /// The type of what the constructor `ctor` builds: the struct itself, or
    /// the enum a variant belongs to, without type arguments. Types a variable
    /// given a new struct, such as `let p = Point { x: 1 }`. Defaults to
    /// `None`; the VM overrides it.
    fn constructed_type(&self, _ctor: u32) -> Option<xur_bytecode::RtType> {
        None
    }

    /// For each field of the struct or variant `ctor`, which of its type's
    /// parameters the field's type is, when it is a bare one (`Some(T)`'s
    /// payload). A checked `Option<Game>` has a `Game` there. Defaults to
    /// empty; the VM overrides it.
    fn field_type_params(&self, _ctor: u32) -> Vec<Option<usize>> {
        Vec::new()
    }

    /// The declared type of the named field `field` of the struct `adt`, if
    /// it is written and concrete. Lets a field read used only in arithmetic
    /// (`p.x + 1`) be typed natively. Defaults to `None`; the VM overrides it.
    fn field_type(&self, _adt: u32, _field: xur_span::Symbol) -> Option<xur_bytecode::RtType> {
        None
    }

    /// Where the named field `field` of the struct `adt` is in memory, when
    /// that is in this process and compiled code may go there itself. Asked
    /// of a struct a pointer points at. Defaults to `None`, which leaves
    /// every such access to the VM; the VM overrides it from its registry.
    fn field_place(&self, _adt: u32, _field: xur_span::Symbol) -> Option<FieldPlace> {
        None
    }

    /// The xur function `receiver.method(..)` runs for a receiver of the
    /// struct or enum `adt`: its `impl` function named `method`, if it has
    /// one written in xur. Lets a method call's result be typed by the
    /// method's declared return type. Defaults to `None`; the VM overrides
    /// it.
    fn method(&self, _adt: u32, _method: xur_span::Symbol) -> Option<u32> {
        None
    }

    /// Whether `method`, called on a list, is now the one that adds an item
    /// to its end: compiled code then tries [`Helper::PushItem`] first, which
    /// checks that it still is. Defaults to `false`, which leaves every such
    /// call to the VM; the VM overrides it from its registry.
    fn is_list_push(&self, _method: xur_span::Symbol) -> bool {
        false
    }

    /// The type every call of the native method `receiver.method(..)`
    /// returns, for a receiver of type `receiver` (`bytes.read_u16_le(..)`
    /// is a `u16`), or `None` when it isn't a native method or its result
    /// type isn't fixed. Lets the result stay in a native register. Defaults
    /// to `None`; the VM overrides it from its registry.
    fn native_method_result(
        &self,
        _receiver: &RtType,
        _method: xur_span::Symbol,
    ) -> Option<RtType> {
        None
    }
}

/// Where a field of a struct in memory is, by its distance in bytes from the
/// start of the struct (see [`FnSource::field_place`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldPlace {
    /// A number or a bool of `size` bytes, in this machine's byte order. A
    /// bool is true if its byte isn't zero.
    Scalar { offset: u32, size: u32 },
    /// The struct `def`.
    Struct { offset: u32, def: u32 },
}

#[derive(Debug, Error)]
#[non_exhaustive]
pub enum JitError {
    #[error("the JIT can't compile `{name}` yet: {reason}")]
    Unsupported { name: String, reason: Reject },
    /// The function's body isn't available to the JIT (it is native or missing).
    #[error("the JIT can't compile `{0}`: its body isn't available")]
    NoBody(String),
    #[error("couldn't set up the JIT for this machine: {0}")]
    Setup(String),
    /// The VM gave no address for a helper compiled code calls.
    #[error("the JIT was given no address for its helper `{0}`")]
    MissingHelper(&'static str),
    /// The code generator refused the code made for a function: a fault of
    /// this crate, not of the program.
    #[error("the JIT failed to generate code for `{name}`: {message}")]
    Codegen { name: String, message: String },
}

/// What [`Jit::set_ir_sink`] installs: given a function's name and the text
/// of its IR.
pub type IrSink = Box<dyn Fn(&str, &str) + Send + Sync>;

/// The ABI of a JIT-compiled function. The pointers are opaque (`*mut u8`)
/// because this crate can't name the VM's types: the VM passes its `Interp`,
/// the call `Frame`, and an out-slot for the `RunResult<Value>` (which the
/// compiled code fills via runtime helpers before returning).
pub type JitEntry = unsafe extern "C" fn(interp: *mut u8, frame: *mut u8, out: *mut u8);

/// Machine code for one function, plus the entry point to call it. The code
/// lives in the owning [`Jit`]'s module, so a `CompiledFn` is valid only while
/// that `Jit` is alive.
pub struct CompiledFn {
    entry: JitEntry,
}

impl CompiledFn {
    /// Wraps a raw entry point. The caller guarantees it points at code with
    /// the [`JitEntry`] ABI that stays alive as long as this `CompiledFn`.
    pub fn from_entry(entry: JitEntry) -> Self {
        Self { entry }
    }

    /// The entry point to invoke this compiled function.
    pub fn entry(&self) -> JitEntry {
        self.entry
    }
}

/// The memory layout of the VM's `Value` and of a call's result
/// (`RunResult<Value>`), which the JIT can't name (it doesn't depend on the
/// runtime): compiled code keeps owned values in `Value`-sized stack slots, and
/// gives a callee returning a heap value a result-sized slot to write it to.
#[derive(Clone, Copy, Debug)]
pub struct ValueLayout {
    pub value_size: u32,
    pub value_align: u32,
    pub result_size: u32,
    pub result_align: u32,
}

impl ValueLayout {
    /// The layout of `Value` and of `CallResult`, the VM's value and call
    /// result types.
    ///
    /// ```
    /// let layout = xur_jit::ValueLayout::of::<u64, Result<u64, String>>();
    /// assert_eq!(layout.value_size, 8);
    /// ```
    pub fn of<Value, CallResult>() -> Self {
        Self {
            value_size: std::mem::size_of::<Value>() as u32,
            value_align: std::mem::align_of::<Value>() as u32,
            result_size: std::mem::size_of::<CallResult>() as u32,
            result_align: std::mem::align_of::<CallResult>() as u32,
        }
    }
}

/// The id a closure body is compiled under: it has no `DefId`, and real ones
/// are dense from 0, so the top of the range is free.
const CLOSURE_ENTRY: u32 = u32::MAX;

/// A compiled closure body, with the functions it calls that were compiled
/// with it (by `DefId` index, as [`Jit::compile_group`] returns them).
pub struct CompiledClosure {
    pub closure: CompiledFn,
    pub callees: Vec<(u32, CompiledFn)>,
}

/// A [`FnSource`] that also has a closure body, under [`CLOSURE_ENTRY`].
struct ClosureSource<'a> {
    outer: &'a dyn FnSource,
    body: Arc<Function>,
}

impl FnSource for ClosureSource<'_> {
    fn get(&self, def: u32) -> Option<Arc<Function>> {
        if def == CLOSURE_ENTRY {
            Some(Arc::clone(&self.body))
        } else {
            self.outer.get(def)
        }
    }

    fn signature(&self, def: u32) -> Option<Arc<Function>> {
        if def == CLOSURE_ENTRY {
            Some(Arc::clone(&self.body))
        } else {
            self.outer.signature(def)
        }
    }

    fn name(&self, def: u32) -> String {
        if def == CLOSURE_ENTRY {
            self.body.name.clone()
        } else {
            self.outer.name(def)
        }
    }

    fn adt_field_types(&self, ctor: u32) -> Vec<Option<RtType>> {
        self.outer.adt_field_types(ctor)
    }

    fn constructed_type(&self, ctor: u32) -> Option<RtType> {
        self.outer.constructed_type(ctor)
    }

    fn field_type_params(&self, ctor: u32) -> Vec<Option<usize>> {
        self.outer.field_type_params(ctor)
    }

    fn field_type(&self, adt: u32, field: xur_span::Symbol) -> Option<RtType> {
        self.outer.field_type(adt, field)
    }

    fn field_place(&self, adt: u32, field: xur_span::Symbol) -> Option<FieldPlace> {
        self.outer.field_place(adt, field)
    }

    fn method(&self, adt: u32, method: xur_span::Symbol) -> Option<u32> {
        self.outer.method(adt, method)
    }

    fn is_list_push(&self, method: xur_span::Symbol) -> bool {
        self.outer.is_list_push(method)
    }

    fn native_method_result(&self, receiver: &RtType, method: xur_span::Symbol) -> Option<RtType> {
        self.outer.native_method_result(receiver, method)
    }
}

/// Compiles bytecode functions to machine code for the host.
pub struct Jit {
    module: JITModule,
    ctx: cranelift::codegen::Context,
    builder_ctx: FunctionBuilderContext,
    /// Makes each compiled function's symbol name unique.
    next_func: u32,
    /// The VM's value and call-result layout.
    layout: ValueLayout,
    /// Where the VM's interpreter keeps its call depth (see
    /// [`JitOptions::interp_layout`]).
    interp_layout: Option<InterpLayout>,
    /// What the memory of the functions compiled so far comes to.
    memory_use: MemoryUse,
    /// Reports each compile decision to a debugging sink, if one is installed.
    emitter: JitEmitter,
    /// The types compiled code checks heap values against, which it holds
    /// pointers to: boxed, so they stay put, and kept as long as the code.
    #[expect(
        clippy::vec_box,
        reason = "compiled code points at each type, so it mustn't move when the Vec grows"
    )]
    checked_types: Vec<Box<RtType>>,
    /// The bodies of the functions compiled so far: compiled code points into
    /// them (a closure is built from its function's `closures`), so they are
    /// kept as long as the code.
    bodies: Vec<Arc<Function>>,
    /// Set once a group stopped compiling part-way (see
    /// [`compile_group`](Self::compile_group)): nothing more is compiled.
    stopped: bool,
    /// Given the IR of each function as it is compiled (see
    /// [`set_ir_sink`](Self::set_ir_sink)).
    ir_sink: Option<IrSink>,
    /// The most functions compiled as one group (see
    /// [`JitOptions::max_group_size`]).
    max_group_size: usize,
    /// The functions compiled so far, by `DefId` index: a later group that
    /// reaches one calls its code instead of building it again.
    built: HashMap<u32, group::BuiltMember>,
    /// The member of the next group whose code generation is made to fail.
    #[cfg(test)]
    failing_member: Option<usize>,
}

impl Jit {
    /// Prepares to compile for the host with the default [`JitOptions`]. See
    /// [`with_options`](Self::with_options).
    pub fn new(symbols: &[(&str, *const u8)], layout: ValueLayout) -> Result<Self, JitError> {
        Self::with_options(symbols, layout, JitOptions::default())
    }

    /// Prepares to compile for the host. `symbols` are the runtime helpers the
    /// compiled code calls, by their [`Helper::name`]s, with their addresses:
    /// every [`Helper`] must be among them, or this fails with
    /// [`JitError::MissingHelper`]. `layout` is the VM's value and
    /// call-result layout.
    pub fn with_options(
        symbols: &[(&str, *const u8)],
        layout: ValueLayout,
        options: JitOptions,
    ) -> Result<Self, JitError> {
        // Compiled code is linked to its helpers by name when it is
        // finalized, where a missing one can only panic.
        if let Some(missing) =
            Helper::iter().find(|helper| !symbols.iter().any(|(name, _)| *name == helper.name()))
        {
            return Err(JitError::MissingHelper(missing.name()));
        }
        let mut flags = settings::builder();
        flags
            .set("opt_level", options.opt_level.setting())
            .map_err(|e| JitError::Setup(e.to_string()))?;
        flags
            .set(
                "enable_verifier",
                if options.verify { "true" } else { "false" },
            )
            .map_err(|e| JitError::Setup(e.to_string()))?;
        flags
            .set("use_colocated_libcalls", "false")
            .map_err(|e| JitError::Setup(e.to_string()))?;
        flags
            .set("is_pic", "false")
            .map_err(|e| JitError::Setup(e.to_string()))?;
        let isa_builder = cranelift_native::builder().map_err(|m| JitError::Setup(m.to_owned()))?;
        let isa = isa_builder
            .finish(settings::Flags::new(flags))
            .map_err(|e| JitError::Setup(e.to_string()))?;
        let mut builder = JITBuilder::with_isa(isa, default_libcall_names());
        for (name, ptr) in symbols {
            builder.symbol(*name, *ptr);
        }
        let memory_use = MemoryUse::default();
        builder.memory_provider(Box::new(memory::CountedMemory::new(memory_use.clone())));
        let module = JITModule::new(builder);
        let ctx = module.make_context();
        Ok(Self {
            module,
            ctx,
            builder_ctx: FunctionBuilderContext::new(),
            next_func: 0,
            layout,
            interp_layout: options.interp_layout,
            memory_use,
            emitter: JitEmitter::default(),
            checked_types: Vec::new(),
            bodies: Vec::new(),
            stopped: false,
            ir_sink: None,
            max_group_size: options.max_group_size.max(1),
            built: HashMap::new(),
            #[cfg(test)]
            failing_member: None,
        })
    }

    /// Keeps a copy of each of `types` for compiled code to point at, for as
    /// long as the code lives; returns their addresses in order.
    fn pin_types(&mut self, types: &[RtType]) -> Vec<*const RtType> {
        types
            .iter()
            .map(|ty| {
                let copy = Box::new(ty.clone());
                let address = &*copy as *const RtType;
                self.checked_types.push(copy);
                address
            })
            .collect()
    }

    /// Keeps a copy of each heap type `function` checks a value against, for
    /// its compiled code to point at; by the address of the type in
    /// `function`.
    fn pin_checked_types(&mut self, function: &Function) -> HashMap<*const RtType, *const RtType> {
        let mut pinned = HashMap::new();
        for inst in function.blocks.iter().flat_map(|block| &block.insts) {
            let ty = match &inst.kind {
                xur_bytecode::InstKind::CheckType { ty, .. }
                    if analysis::native_ty(ty) == Some(analysis::NativeTy::Heap) =>
                {
                    ty
                }
                // A list literal's written element type, which the VM checks
                // each item against.
                xur_bytecode::InstKind::List {
                    elem: xur_bytecode::LitElem::Written(elem),
                    ..
                } => elem,
                _ => continue,
            };
            let copy = Box::new(ty.clone());
            pinned.insert(ty as *const RtType, &*copy as *const RtType);
            self.checked_types.push(copy);
        }
        pinned
    }

    /// Installs a sink notified with a [`JitEvent`] each time a function is
    /// compiled or declined — a debugging view of the JIT's decisions. Meant to
    /// be set once before the program runs.
    pub fn set_jit_events(&mut self, sink: JitEventSink) {
        self.emitter.install(sink);
    }

    /// Installs a sink given the code generator's IR of each function as it
    /// is compiled: `sink(name, ir)`, with `ir` the text of the function's
    /// body (not of the wrapper the VM enters it through). A debugging view.
    pub fn set_ir_sink(&mut self, sink: IrSink) {
        self.ir_sink = Some(sink);
    }

    /// How much memory this `Jit` holds for what it compiled. The handle
    /// stays good after [`free`](Self::free), when it reads zero.
    pub fn memory_use(&self) -> MemoryUse {
        self.memory_use.clone()
    }

    /// Releases the memory of every function this `Jit` compiled.
    ///
    /// # Safety
    /// No function it compiled may be running, and none of their entries
    /// ([`CompiledFn::entry`]) may be called afterwards.
    pub unsafe fn free(self) {
        // SAFETY: the caller's guarantee is the module's requirement.
        unsafe { self.module.free_memory() };
    }

    /// Compiles the group of functions reachable from `entry` through direct
    /// calls, as far as they stay in the supported kernel, and returns a
    /// [`CompiledFn`] (the uniform wrapper entry) for each. Calls between group
    /// members are direct native calls; a call out of the group falls back to
    /// the trampoline. Reports [`JitError::Unsupported`] if `entry` itself isn't
    /// compilable (so the VM caches that and interprets it).
    ///
    /// A function an earlier group compiled is not compiled again: this group
    /// calls the code it already has, and it is not among those returned.
    ///
    /// The returned entries all live in this `Jit`'s module and are valid only
    /// while it is alive; the VM should cache every one (so a later call to any
    /// group member reuses it rather than recompiling).
    ///
    /// Reports the outcome to the installed [`JitEmitter`] sink, if any: one
    /// `Compiled` event per group member, or one `Fallback` for `entry` with the
    /// error's reason.
    pub fn compile_group(
        &mut self,
        entry: u32,
        source: &dyn FnSource,
    ) -> Result<Vec<(u32, CompiledFn)>, JitError> {
        self.compile_and_report(entry, source, EntryInputs::NONE)
    }

    /// Compiles the closure body `body` for captured values of `capture_types`
    /// and arguments of `param_types`, with the functions it calls directly.
    ///
    /// Each capture type is one the capture is guaranteed to have: a scalar's
    /// exact type, a heap value's type (which types a method call or field
    /// read on it), or `None` for a heap value of any type. Each parameter
    /// type is the same for a parameter written without one (`|x| x % 2`),
    /// or `None` to keep its declared type, which the compiled code checks on
    /// entry. The compiled code relies on the given types: the caller checks
    /// a closure's captures and arguments still have them before running it.
    ///
    /// `untyped_int_inputs` are the input registers (captures, then
    /// parameters) holding untyped integer literals, whose type comes from
    /// their uses; the caller checks they still hold untyped integers, and
    /// the other integer inputs typed ones.
    ///
    /// Reports to the installed [`JitEmitter`] sink as
    /// [`compile_group`](Self::compile_group) does, with no `def` for the
    /// closure itself.
    pub fn compile_closure(
        &mut self,
        body: &Arc<Function>,
        capture_types: &[Option<RtType>],
        param_types: &[Option<RtType>],
        untyped_int_inputs: &[u32],
        source: &dyn FnSource,
    ) -> Result<CompiledClosure, JitError> {
        // Compile a copy whose untyped parameters have the given types, so
        // they are typed exactly as declared ones (with no entry check: an
        // untyped parameter has no `check` instruction).
        let body = if param_types.iter().any(Option::is_some) {
            let mut typed = Function::clone(body);
            for (declared, given) in typed.param_types.iter_mut().zip(param_types) {
                if let Some(given) = given {
                    *declared = Some(given.clone());
                }
            }
            Arc::new(typed)
        } else {
            Arc::clone(body)
        };
        let overlay = ClosureSource {
            outer: source,
            body,
        };
        let inputs = EntryInputs {
            capture_types,
            untyped_ints: untyped_int_inputs,
        };
        let mut members = self.compile_and_report(CLOSURE_ENTRY, &overlay, inputs)?;
        let at = members
            .iter()
            .position(|(def, _)| *def == CLOSURE_ENTRY)
            .expect("the entry is always a member of its group");
        let (_, closure) = members.swap_remove(at);
        Ok(CompiledClosure {
            closure,
            callees: members,
        })
    }

    fn compile_and_report(
        &mut self,
        entry: u32,
        source: &dyn FnSource,
        entry_inputs: EntryInputs<'_>,
    ) -> Result<Vec<(u32, CompiledFn)>, JitError> {
        let started = std::time::Instant::now();
        let result = self.compile_group_inner(entry, source, entry_inputs);
        let group_compile_time = started.elapsed();
        let event_def = |def: u32| (def != CLOSURE_ENTRY).then_some(def);
        if self.emitter.is_enabled() {
            match &result {
                Ok(members) => {
                    for (def, _) in members {
                        self.emitter.emit(&JitEvent {
                            name: source.name(*def),
                            def: event_def(*def),
                            outcome: JitOutcome::Compiled,
                            group_compile_time,
                        });
                    }
                }
                Err(e) => self.emitter.emit(&JitEvent {
                    name: source.name(entry),
                    def: event_def(entry),
                    outcome: JitOutcome::Fallback {
                        // The event already names the function; give just why.
                        reason: match e {
                            JitError::Unsupported { reason, .. } => reason.to_string(),
                            other => other.to_string(),
                        },
                    },
                    group_compile_time,
                }),
            }
        }
        result
    }

    fn compile_group_inner(
        &mut self,
        entry: u32,
        source: &dyn FnSource,
        entry_inputs: EntryInputs<'_>,
    ) -> Result<Vec<(u32, CompiledFn)>, JitError> {
        // Each function is analysed once for the whole group, however many
        // members call it.
        let _session = analysis::session::Session::begin();
        let mut members = collect_group(
            entry,
            source,
            entry_inputs,
            self.max_group_size,
            &self.built,
        )?;
        group::settle(entry, &mut members, &|def| source.name(def)).map_err(|reason| {
            JitError::Unsupported {
                name: source.name(entry),
                reason,
            }
        })?;

        // Everything that can turn a function down is behind us. From here the
        // module is changed step by step, and a failure (the code generator
        // refusing a function, which is a fault of this crate) cannot be
        // taken back: the members defined so far refer to ones that never
        // will be, and finalizing the module again would resolve those
        // references. So a failure here ends compiling for good; the
        // functions compiled before it keep running.
        if self.stopped {
            return Err(JitError::Setup(
                "an earlier function failed in code generation, so nothing more is compiled"
                    .to_owned(),
            ));
        }
        let built = self.build_members(&members, source);
        if built.is_err() {
            self.module.clear_context(&mut self.ctx);
            self.stopped = true;
        }
        built
    }

    /// Generates and finalizes the code of a settled group.
    fn build_members(
        &mut self,
        members: &[group::Member],
        source: &dyn FnSource,
    ) -> Result<Vec<(u32, CompiledFn)>, JitError> {
        // Declare every member's inner + wrapper up front, so a member's inner
        // can reference the others' inner ids for direct calls.
        let mut inner_ids: HashMap<u32, cranelift_module::FuncId> = HashMap::new();
        let mut wrapper_ids: HashMap<u32, cranelift_module::FuncId> = HashMap::new();
        for member in members {
            if let Some(inner_id) = member.built {
                inner_ids.insert(member.def, inner_id);
                continue;
            }
            let unique = self.next_func;
            self.next_func += 1;
            let (inner_id, wrapper_id) = codegen::declare_member(
                &mut self.module,
                &source.name(member.def),
                unique,
                &member.analysis,
            )?;
            inner_ids.insert(member.def, inner_id);
            wrapper_ids.insert(member.def, wrapper_id);
        }

        // Define each member's inner, then its wrapper.
        for (index, member) in members.iter().enumerate() {
            #[cfg(test)]
            if self
                .failing_member
                .take_if(|failing| *failing == index)
                .is_some()
            {
                return Err(JitError::Setup("made to fail".to_owned()));
            }
            #[cfg(not(test))]
            let _ = index;
            if member.built.is_some() {
                continue;
            }
            let (def, function, analysis) = (&member.def, &member.function, &member.analysis);
            let checked_types = self.pin_checked_types(function);
            let param_types = self.pin_types(&analysis.param_checks.pinned);
            codegen::build_inner(
                function,
                inner_ids[def],
                &inner_ids,
                &member.direct_calls,
                analysis,
                self.layout,
                self.interp_layout,
                &checked_types,
                &param_types,
                &mut self.ctx,
                &mut self.builder_ctx,
                &mut self.module,
                self.ir_sink.as_ref().map(|sink| (source.name(*def), sink)),
            )
            .map_err(|error| codegen_error(error, source.name(*def)))?;
            codegen::build_wrapper(
                inner_ids[def],
                wrapper_ids[def],
                analysis,
                &param_types,
                &mut self.ctx,
                &mut self.builder_ctx,
                &mut self.module,
            )
            .map_err(|error| codegen_error(error, source.name(*def)))?;
        }

        let new_members = || members.iter().filter(|member| member.built.is_none());
        self.bodies
            .extend(new_members().map(|member| Arc::clone(&member.function)));
        self.module
            .finalize_definitions()
            .map_err(|e| JitError::Setup(e.to_string()))?;
        for member in new_members().filter(|member| member.def != CLOSURE_ENTRY) {
            let built = group::BuiltMember {
                body: Arc::clone(&member.body),
                function: Arc::clone(&member.function),
                analysis: Arc::clone(&member.analysis),
                inner: inner_ids[&member.def],
            };
            self.built.insert(member.def, built);
        }

        let compiled = new_members()
            .map(|member| {
                let def = &member.def;
                let code = self.module.get_finalized_function(wrapper_ids[def]);
                // SAFETY: `code` points at a finalized wrapper compiled with the
                // `JitEntry` ABI; it stays valid while `self.module` lives.
                let entry = unsafe { std::mem::transmute::<*const u8, JitEntry>(code) };
                (*def, CompiledFn::from_entry(entry))
            })
            .collect();
        Ok(compiled)
    }
}

/// An error from generating a function's code, naming the function.
fn codegen_error(error: JitError, name: String) -> JitError {
    match error {
        JitError::Setup(message) => JitError::Codegen { name, message },
        other => other,
    }
}

/// What a compile group's entry knows about its inputs beyond their declared
/// types: a closure's captured values' types, and which inputs hold untyped
/// integers. A plain function has neither.
#[derive(Clone, Copy)]
struct EntryInputs<'a> {
    capture_types: &'a [Option<RtType>],
    untyped_ints: &'a [u32],
}

impl EntryInputs<'_> {
    const NONE: EntryInputs<'static> = EntryInputs {
        capture_types: &[],
        untyped_ints: &[],
    };
}

/// Collects the compile group: `entry` plus the transitive set of functions it
/// reaches through direct calls that are themselves compilable. A callee that
/// can't be fetched or isn't in the kernel is left out (its call sites use the
/// trampoline). Errors only if `entry` itself isn't compilable.
fn collect_group(
    entry: u32,
    source: &dyn FnSource,
    entry_inputs: EntryInputs<'_>,
    max_group_size: usize,
    built: &HashMap<u32, group::BuiltMember>,
) -> Result<Vec<group::Member>, JitError> {
    let mut group = Vec::new();
    let mut to_build = 0;
    let mut seen = HashSet::new();
    let mut work = vec![entry];
    while let Some(def) = work.pop() {
        if !seen.insert(def) {
            continue;
        }
        let Some(body) = source.get(def) else {
            if def == entry {
                return Err(JitError::NoBody(source.name(entry)));
            }
            continue;
        };
        // A function an earlier group built is called where it is. (The
        // entry is always built: it is what was asked for.)
        if def != entry
            && let Some(built) = built.get(&def)
            && Arc::ptr_eq(&built.body, &body)
        {
            group.push(built.as_member(def));
            continue;
        }
        // A callee past the limit is called through the VM, where it is
        // compiled as the entry of its own group once it is hot.
        if to_build >= max_group_size {
            continue;
        }
        // Dead blocks must not constrain types (see `prune`), so a function
        // is analysed, and compiled, with them emptied.
        let knows_inputs = def == entry
            && !(entry_inputs.capture_types.is_empty() && entry_inputs.untyped_ints.is_empty());
        let (function, analysis) = if knows_inputs {
            let function =
                devirtualize::prepare(Arc::clone(&body), source, entry_inputs.capture_types);
            let analysis = analysis::analyze_with_captures(
                &function,
                source,
                entry_inputs.capture_types,
                entry_inputs.untyped_ints,
            );
            (function, analysis.map(Arc::new))
        } else {
            let analyzed = analysis::session::analyze_function(def, &body, source);
            (analyzed.function, analyzed.analysis)
        };
        let analysis = match analysis {
            Ok(analysis) => analysis,
            Err(reason) => {
                if def == entry {
                    return Err(JitError::Unsupported {
                        name: function.name.clone(),
                        reason,
                    });
                }
                continue;
            }
        };
        for callee in analysis::direct_callees(&function) {
            if !seen.contains(&callee) {
                work.push(callee);
            }
        }
        to_build += 1;
        group.push(group::Member {
            def,
            body,
            function,
            analysis,
            direct_calls: HashSet::new(),
            built: None,
        });
    }
    Ok(group)
}

#[cfg(test)]
mod tests {
    use super::*;
    use xur_bytecode::{Block, Constant, Inst, InstKind, IntKind, PrimTy, Reg, RtType, Terminator};

    fn i64_type() -> RtType {
        RtType::Prim(PrimTy::Int(IntKind::I64))
    }

    /// Serves a fixed set of functions by `DefId` index to `compile_group`.
    struct TestFns(HashMap<u32, Arc<Function>>);
    impl FnSource for TestFns {
        fn get(&self, def: u32) -> Option<Arc<Function>> {
            self.0.get(&def).cloned()
        }
    }

    /// A `Function` with `params` i64 params, `registers` registers, and one
    /// block of `insts` returning `ret`.
    fn int_fn(params: u32, registers: u32, insts: Vec<InstKind>, ret: Reg) -> Arc<Function> {
        let span = xur_span::Span::default();
        Arc::new(Function {
            name: "test".to_owned(),
            module: xur_resolve::ModuleIdx(0),
            captures: 0,
            params,
            registers,
            impl_type_param_count: 0,
            type_params: Vec::new(),
            type_param_required: Vec::new(),
            param_type_params: vec![None; params as usize],
            param_names: vec![None; params as usize],
            param_types: vec![Some(i64_type()); params as usize],
            capture_types: Vec::new(),
            assigns_captures: false,
            ret_type: Some(i64_type()),
            decorators: Vec::new(),
            blocks: vec![Block {
                insts: insts.into_iter().map(|kind| Inst { kind, span }).collect(),
                term: Terminator::Return(ret),
                term_span: span,
            }],
            closures: Vec::new(),
            span,
        })
    }

    // Test helpers mimicking the VM's ABI over a plain `[i64]` register array.
    // The wrapper reads params from the "frame" and writes the result to "out".
    extern "C" fn test_reg_i64(frame: *mut u8, reg: u32) -> i64 {
        unsafe { *(frame as *const i64).add(reg as usize) }
    }
    extern "C" fn test_return_int(out: *mut u8, bits: i64, _kind: u32) {
        unsafe { *(out as *mut i64) = bits }
    }
    // These arithmetic tests never hit the error path (proven against a real
    // `RunResult` in `xur-vm`) and pass a null interp, so the raise/enter/exit
    // stubs must not touch their pointers; `enter` returns 1 so the body runs.
    extern "C" fn test_raise(_interp: *mut u8, _out: *mut u8, _error: u32, _n: i64, _detail: u32) {}
    extern "C" fn test_error_at(_out: *mut u8, _start: i64, _end: i64) {}
    extern "C" fn test_raise_cast(
        _interp: *mut u8,
        _out: *mut u8,
        _tag: u32,
        _n: i64,
        _signed: u8,
    ) {
    }
    extern "C" fn test_enter(_interp: *mut u8, _err_out: *mut u8) -> u8 {
        1
    }
    extern "C" fn test_exit(_interp: *mut u8) {}
    // A stub so a compiled method trampoline links; the compile-only tests here
    // never invoke it (real dispatch is exercised by the xur-vm e2e tests).
    #[allow(clippy::too_many_arguments)]
    extern "C" fn test_method_call(
        _interp: *mut u8,
        _sym: u32,
        _args: *const i64,
        _kinds: *const u32,
        _n: u32,
        result: *mut i64,
        _result_kind: u32,
        _out: *mut u8,
    ) -> u8 {
        unsafe { *result = 0 };
        1
    }

    fn test_layout() -> ValueLayout {
        ValueLayout {
            value_size: 16,
            value_align: 8,
            result_size: 24,
            result_align: 8,
        }
    }

    /// Stands in for a helper no test here has compiled code call.
    extern "C" fn test_helper_not_called() {
        std::process::abort();
    }

    fn jit() -> Jit {
        let given: Vec<(&str, *const u8)> = vec![
            (Helper::RegI64.name(), test_reg_i64 as *const u8),
            (Helper::ReturnInt.name(), test_return_int as *const u8),
            (Helper::Raise.name(), test_raise as *const u8),
            (Helper::ErrorAt.name(), test_error_at as *const u8),
            (Helper::RaiseCast.name(), test_raise_cast as *const u8),
            (Helper::Enter.name(), test_enter as *const u8),
            (Helper::Exit.name(), test_exit as *const u8),
            (Helper::MethodCall.name(), test_method_call as *const u8),
        ];
        let symbols: Vec<(&str, *const u8)> = Helper::iter()
            .map(|helper| {
                let address = given
                    .iter()
                    .find(|(name, _)| *name == helper.name())
                    .map_or(test_helper_not_called as *const u8, |(_, address)| *address);
                (helper.name(), address)
            })
            .collect();
        // The compile-only tests here never produce owned heap values, so the
        // layout is unused; any plausible size/align works.
        Jit::new(&symbols, test_layout()).expect("the host is supported by Cranelift")
    }

    /// Compiles `function` (as a one-member group, def index 0) and runs it over
    /// `regs`, returning what it returned.
    fn run(jit: &mut Jit, function: &Arc<Function>, mut regs: Vec<i64>) -> i64 {
        let source = TestFns(HashMap::from([(0u32, Arc::clone(function))]));
        let compiled = jit.compile_group(0, &source).expect("compiles");
        let entry = compiled
            .into_iter()
            .find(|(def, _)| *def == 0)
            .expect("the entry is compiled")
            .1
            .entry();
        let mut out: i64 = 0;
        // SAFETY: the test helpers match the ABI; `regs`/`out` outlive the call.
        unsafe {
            entry(
                std::ptr::null_mut(),
                regs.as_mut_ptr().cast(),
                std::ptr::from_mut(&mut out).cast(),
            );
        }
        out
    }

    #[test]
    fn compiles_and_runs_integer_arithmetic() {
        use xur_bytecode::BinOpKind::*;
        let mut jit = jit();

        // fn(a, b) -> a + b * 2   (r2 = b*2; r3 = a+r2; return r3)
        let f = int_fn(
            2,
            5,
            vec![
                InstKind::Const {
                    dst: Reg(4),
                    value: Constant::Int(2),
                },
                InstKind::Binary {
                    dst: Reg(2),
                    op: Mul,
                    lhs: Reg(1),
                    rhs: Reg(4),
                },
                InstKind::Binary {
                    dst: Reg(3),
                    op: Add,
                    lhs: Reg(0),
                    rhs: Reg(2),
                },
            ],
            Reg(3),
        );
        assert_eq!(run(&mut jit, &f, vec![10, 16, 0, 0, 0]), 42);

        // Wrapping: i64::MAX + 1 == i64::MIN.
        let add = int_fn(
            2,
            3,
            vec![InstKind::Binary {
                dst: Reg(2),
                op: Add,
                lhs: Reg(0),
                rhs: Reg(1),
            }],
            Reg(2),
        );
        assert_eq!(run(&mut jit, &add, vec![i64::MAX, 1, 0]), i64::MIN);
    }

    /// `fn(a, b) -> a <op> b` over registers 0,1 → 2.
    fn binop_fn(op: xur_bytecode::BinOpKind) -> Arc<Function> {
        int_fn(
            2,
            3,
            vec![InstKind::Binary {
                dst: Reg(2),
                op,
                lhs: Reg(0),
                rhs: Reg(1),
            }],
            Reg(2),
        )
    }

    #[test]
    fn compiles_division_and_remainder() {
        use xur_bytecode::BinOpKind::{Div, Rem};
        let mut jit = jit();
        let div = binop_fn(Div);
        let rem = binop_fn(Rem);
        assert_eq!(run(&mut jit, &div, vec![17, 5, 0]), 3);
        assert_eq!(run(&mut jit, &rem, vec![17, 5, 0]), 2);
        assert_eq!(run(&mut jit, &div, vec![-17, 5, 0]), -3); // truncates toward zero
        assert_eq!(run(&mut jit, &rem, vec![-17, 5, 0]), -2);
        // `i64::MIN / -1` wraps to `i64::MIN` (and `% -1` to 0) rather than
        // trapping, matching the interpreter.
        assert_eq!(run(&mut jit, &div, vec![i64::MIN, -1, 0]), i64::MIN);
        assert_eq!(run(&mut jit, &rem, vec![i64::MIN, -1, 0]), 0);
    }

    #[test]
    fn compiles_shifts_with_count_masking() {
        use xur_bytecode::BinOpKind::{Shl, Shr};
        let mut jit = jit();
        let shl = binop_fn(Shl);
        let shr = binop_fn(Shr);
        assert_eq!(run(&mut jit, &shl, vec![1, 4, 0]), 16);
        // The count is masked modulo 64: `1 << 64` is `1 << 0`.
        assert_eq!(run(&mut jit, &shl, vec![1, 64, 0]), 1);
        assert_eq!(run(&mut jit, &shl, vec![1, 65, 0]), 2);
        // `>>` is arithmetic for signed i64 (sign-extends).
        assert_eq!(run(&mut jit, &shr, vec![-8, 1, 0]), -4);
        assert_eq!(run(&mut jit, &shr, vec![256, 2, 0]), 64);
    }

    #[test]
    fn an_int_abs_method_compiles_through_the_trampoline() {
        // `i64::abs` isn't a kernel *inline* intrinsic (it raises on overflow),
        // but it still compiles: a `MethodCall` with a native result dispatches
        // through the VM method trampoline, which reproduces the raise. The
        // result register is typed `i64` here by the `Return`. Execution (incl.
        // the `i64::MIN` raise) is covered by the xur-vm e2e tests, which wire up
        // the real trampoline ABI.
        let mut jit = jit();
        let f = int_fn(
            1,
            2,
            vec![InstKind::MethodCall {
                dst: Reg(1),
                receiver: Reg(0),
                method: xur_span::Symbol::intern("abs"),
                args: Vec::new(),
                type_args: Vec::new(),
            }],
            Reg(1),
        );
        let source = TestFns(HashMap::from([(0u32, f)]));
        assert!(jit.compile_group(0, &source).is_ok());
    }

    #[test]
    fn a_group_that_fails_in_code_generation_ends_compiling() {
        use xur_bytecode::BinOpKind::Add;
        let mut jit = jit();
        let double = int_fn(
            1,
            2,
            vec![InstKind::Binary {
                dst: Reg(1),
                op: Add,
                lhs: Reg(0),
                rhs: Reg(0),
            }],
            Reg(1),
        );
        assert_eq!(run(&mut jit, &double, vec![21, 0]), 42);
        let earlier = TestFns(HashMap::from([(0u32, Arc::clone(&double))]));
        let earlier = jit.compile_group(0, &earlier).expect("compiles");

        // `caller` calls `double` directly; `double`'s code fails after
        // `caller`'s is defined, with its call to `double` unresolved.
        let caller = int_fn(
            1,
            2,
            vec![InstKind::CallStatic {
                dst: Reg(1),
                def: xur_resolve::DefId::from_u32(1),
                args: vec![Reg(0)],
                type_args: Vec::new(),
            }],
            Reg(1),
        );
        let group = TestFns(HashMap::from([(0u32, caller), (1u32, Arc::clone(&double))]));
        jit.failing_member = Some(1);
        assert!(matches!(
            jit.compile_group(0, &group),
            Err(JitError::Setup(_))
        ));

        // Nothing more is compiled, and what was compiled still runs.
        let later = TestFns(HashMap::from([(0u32, Arc::clone(&double))]));
        assert!(matches!(
            jit.compile_group(0, &later),
            Err(JitError::Setup(_))
        ));
        let mut regs = vec![4i64, 0];
        let mut out = 0i64;
        // SAFETY: the test helpers match the ABI; `regs`/`out` outlive the call.
        unsafe {
            (earlier[0].1.entry())(
                std::ptr::null_mut(),
                regs.as_mut_ptr().cast(),
                std::ptr::from_mut(&mut out).cast(),
            );
        }
        assert_eq!(out, 8);
    }

    #[test]
    fn explain_gives_a_verdict_for_each_function_reached() {
        use xur_bytecode::BinOpKind::Add;
        let jit = jit();
        let double = int_fn(
            1,
            2,
            vec![InstKind::Binary {
                dst: Reg(1),
                op: Add,
                lhs: Reg(0),
                rhs: Reg(0),
            }],
            Reg(1),
        );
        let call = |def: u32| {
            int_fn(
                1,
                2,
                vec![InstKind::CallStatic {
                    dst: Reg(1),
                    def: xur_resolve::DefId::from_u32(def),
                    args: vec![Reg(0)],
                    type_args: Vec::new(),
                }],
                Reg(1),
            )
        };
        // A function with no blocks is one the JIT turns down.
        let mut empty = (*double).clone();
        empty.blocks.clear();
        let source = TestFns(HashMap::from([
            (0u32, call(1)),
            (1u32, double),
            (2u32, call(3)),
            (3u32, Arc::new(empty)),
        ]));
        assert_eq!(jit.explain(0, &source), [(0, Ok(())), (1, Ok(()))]);
        let verdicts = jit.explain(2, &source);
        assert_eq!(verdicts[0], (2, Ok(())));
        assert!(matches!(verdicts[1], (3, Err(_))), "{verdicts:?}");
        // A function with no body is not listed.
        assert_eq!(jit.explain(9, &source), []);
    }

    #[test]
    fn the_ir_sink_is_given_each_compiled_function() {
        use xur_bytecode::BinOpKind::Add;
        let mut jit = jit();
        let seen: Arc<std::sync::Mutex<Vec<(String, String)>>> = Arc::default();
        let sink = Arc::clone(&seen);
        jit.set_ir_sink(Box::new(move |name, ir| {
            sink.lock().unwrap().push((name.to_owned(), ir.to_owned()));
        }));
        let double = int_fn(
            1,
            2,
            vec![InstKind::Binary {
                dst: Reg(1),
                op: Add,
                lhs: Reg(0),
                rhs: Reg(0),
            }],
            Reg(1),
        );
        assert_eq!(run(&mut jit, &double, vec![21, 0]), 42);
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert!(seen[0].1.contains("iadd"), "{}", seen[0].1);
    }

    #[test]
    fn a_missing_helper_is_refused_up_front() {
        let symbols: Vec<(&str, *const u8)> = Helper::iter()
            .filter(|helper| *helper != Helper::Exit)
            .map(|helper| (helper.name(), test_helper_not_called as *const u8))
            .collect();
        assert!(matches!(
            Jit::new(&symbols, test_layout()),
            Err(JitError::MissingHelper("xur_jit_exit"))
        ));
    }

    #[test]
    fn an_int_cast_compiles() {
        // `x as u8` lowers to `Copy(dst, x); CheckType(dst, u8, coerce)`; the
        // pair compiles to a checked native conversion. Here the cast dst is a
        // dead temporary (the function still returns its i64 param), so the
        // function's i64 return type doesn't conflict with the u8 cast dst.
        // Execution + the out-of-range raise are covered by the xur-vm e2e tests.
        let mut jit = jit();
        let f = int_fn(
            1,
            2,
            vec![
                InstKind::Copy {
                    dst: Reg(1),
                    src: Reg(0),
                },
                InstKind::CheckType {
                    value: Reg(1),
                    ty: RtType::Prim(PrimTy::Int(IntKind::U8)),
                    coerce: true,
                },
            ],
            Reg(0),
        );
        let source = TestFns(HashMap::from([(0u32, f)]));
        assert!(jit.compile_group(0, &source).is_ok());
    }

    #[test]
    fn an_empty_function_is_unsupported() {
        let mut jit = jit();
        let function = Arc::new(Function {
            name: "f".to_owned(),
            module: xur_resolve::ModuleIdx(0),
            captures: 0,
            params: 0,
            registers: 0,
            impl_type_param_count: 0,
            type_params: Vec::new(),
            type_param_required: Vec::new(),
            param_type_params: Vec::new(),
            param_names: Vec::new(),
            param_types: Vec::new(),
            capture_types: Vec::new(),
            assigns_captures: false,
            ret_type: None,
            decorators: Vec::new(),
            blocks: Vec::new(),
            closures: Vec::new(),
            span: xur_span::Span::default(),
        });
        let source = TestFns(HashMap::from([(0u32, function)]));
        assert_eq!(
            jit.compile_group(0, &source).err().map(|e| e.to_string()),
            Some("the JIT can't compile `f` yet: it has no body".to_owned())
        );
    }
}
