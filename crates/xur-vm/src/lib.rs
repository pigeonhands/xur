//! Running Xur programs: an interpreter for the bytecode of
//! [`xur_bytecode`].
//!
//! A [`Vm`] owns a resolved [`Program`] and the [`Registry`] of native
//! functions it can call. Functions are lowered to bytecode the first time
//! they are called and cached; each thread of a program runs its own
//! interpreter over the state they share. With the `jit` feature, hot
//! numeric and recursive functions are compiled to native code from the
//! same bytecode. With `jit-background` as well, a host can have that
//! compiling done on a thread of the VM's own ([`Vm::set_jit_thread`]), so
//! that no call waits for it.
//!
//! # Running a program
//!
//! ```
//! use std::path::Path;
//! use std::sync::Arc;
//!
//! use xur_resolve::Program;
//! use xur_runtime::Value;
//! use xur_span::MemoryFileLoader;
//! use xur_vm::{Vm, VmOptions};
//!
//! let source = "fn double(x: i64) -> i64 { x * 2 }\nfn main() -> i64 { double(21) }";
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
//! let vm = Vm::with_options(program, registry, VmOptions::default()).unwrap();
//! assert_eq!(vm.run_main().unwrap(), Value::int(42));
//! let doubled = vm.call_fn("double", vec![Value::int(4)]).unwrap();
//! assert_eq!(doubled.unwrap(), Value::int(8));
//! ```
//!
//! # Limits and stopping
//!
//! [`VmOptions`] sets where output goes, how deeply calls may nest and,
//! optionally, how many instructions the program may run.
//! [`Vm::interrupt_handle`] gives a handle that stops a running program
//! from another thread. Either way the program ends with a
//! [`RuntimeError`] whose [`kind`](RuntimeError::kind) says why.
//!
//! # Threads
//!
//! `std::thread::spawn` starts a thread with an interpreter of its own. The
//! error it ends in is raised by `join`; one that nothing joins is written
//! to the program's standard error, or given to the host's sink (see
//! [`Vm::set_unjoined_thread_errors`]).
//!
//! # Growing a program
//!
//! `std::import` loads a module while the program runs, and
//! [`Vm::ingest`] adds one from a string, which is how a REPL runs
//! each line. Diagnostics for modules loaded that way are collected by
//! [`Vm::take_diagnostics`].

mod context;
mod ctor_facts;
mod dispatch;
mod display;
mod import;
mod interp;
mod interrupt;
#[cfg(feature = "jit")]
mod jit_inspect;
#[cfg(feature = "jit")]
mod jit_mode;
#[cfg(feature = "jit-background")]
mod jit_worker;
mod keep_type;
mod method_cache;
mod ops;
mod options;
mod pointers;
mod records;
mod reflect;
mod repr;
mod struct_layouts;
#[cfg(test)]
mod test_memory;
mod thread_errors;
mod types;
mod world;

#[cfg(all(test, feature = "jit"))]
mod jit_differential_tests;
#[cfg(feature = "jit")]
mod jit_native_results;
#[cfg(all(test, feature = "jit-background"))]
mod jit_worker_tests;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};

use xur_bytecode::{Function, ItemIndex};
use xur_errors::Diag;
use xur_resolve::{DefId, DefKind, LangItems, ModuleIdx, Namespace, Program, Res};
use xur_runtime::{Registry, RunResult, RuntimeError, Value, lock};
use xur_span::Symbol;

use interp::Interp;

pub use interrupt::InterruptHandle;
#[cfg(feature = "jit")]
pub use jit_inspect::JitVerdict;
#[cfg(feature = "jit")]
pub use jit_mode::JitMode;
#[cfg(feature = "jit-background")]
pub use jit_worker::JitThread;
pub use options::{VmError, VmOptions};
pub use thread_errors::UnjoinedThreadErrorSink;

/// Re-exported so callers of [`SharedHandle::callee_param_types`] can name the
/// parameter types without depending on `xur-bytecode` directly.
pub use xur_bytecode::{FloatKind, IntKind, PrimTy, RtType};

/// The stack of threads a program spawns. Deep recursion in Xur recurses
/// in the interpreter too.
pub const THREAD_STACK_SIZE: usize = 64 << 20;

/// How deeply calls may nest by default. A program that reaches the limit
/// stops with an error instead of overflowing the native stack; the limit
/// suits a thread with a stack of [`THREAD_STACK_SIZE`].
pub const DEFAULT_MAX_CALL_DEPTH: usize = 10_000;

/// The JIT compilation event types, re-exported so consumers can install a
/// [`Vm::set_jit_events`] sink without depending on `xur-jit` directly.
#[cfg(feature = "jit")]
pub use xur_jit::{JitEvent, JitEventSink, JitOutcome, Reject as JitReject};

/// A loaded program, ready to run.
pub struct Vm {
    shared: Arc<Shared>,
}

/// What every thread of a running program shares.
struct Shared {
    /// The program and the index of its items, which an import or a REPL
    /// line changes.
    world: world::WorldLock,
    registry: Arc<Registry>,
    lang: LangItems,
    /// Functions and constants lowered so far. Entries are only ever
    /// inserted, never replaced or removed, so each `Function` lives as long
    /// as this `Shared`: [`Shared::code_ref`] relies on it.
    code: RwLock<HashMap<DefId, Arc<Function>>>,
    /// The values of constants evaluated so far.
    consts: Mutex<HashMap<DefId, Value>>,
    /// What has been derived about each struct and variant so far.
    ctor_facts: ctor_facts::CtorFactsTable,
    struct_layouts: struct_layouts::StructLayouts,
    /// Decorated function values, cached after first application.
    decorated: Mutex<HashMap<DefId, Value>>,
    stdout: Mutex<Box<dyn Write + Send>>,
    /// Where `eprint` writes: the process's stderr unless redirected with
    /// [`Vm::set_stderr`].
    stderr: thread_errors::SharedStderr,
    /// Where the error of a thread nothing joined goes.
    unjoined_thread_errors: Arc<thread_errors::UnjoinedThreadErrors>,
    /// Diagnostics for modules imported while running.
    diags: Mutex<Vec<Diag>>,
    /// Whether to record where an error passed through `?`, shown if it
    /// reaches `main`. On by default; the runtime may turn it off.
    tracing: AtomicBool,
    /// How deeply calls may nest before the program is stopped with an
    /// error, rather than overflowing the native stack it runs on.
    max_call_depth: usize,
    /// The interrupt request and instruction budget that can stop the
    /// program from outside.
    limits: interrupt::Limits,
    /// The Cranelift JIT, if the host supports it. `None` means the JIT is
    /// unavailable and everything interprets.
    #[cfg(feature = "jit")]
    jit: jit_mode::LazyJit,
    /// Compiled code per function: `Some` is native code, `None` means the JIT
    /// tried and couldn't (so we don't retry and just interpret).
    #[cfg(feature = "jit")]
    jit_code: RwLock<HashMap<DefId, Option<Arc<xur_jit::CompiledFn>>>>,
    /// How often each function with no `#[jit]` attribute has been called,
    /// by every interpreter of this VM, until it is hot enough to compile.
    #[cfg(feature = "jit")]
    jit_call_counts: RwLock<HashMap<DefId, Arc<std::sync::atomic::AtomicU32>>>,
    /// Compiled closure bodies, by code (see [`interp::closure_jit`]).
    #[cfg(feature = "jit")]
    closure_jit: Mutex<interp::closure_jit::ClosureJitTable>,
    /// Loops made functions, to carry on with in compiled code (see
    /// [`interp::running_loop`]).
    #[cfg(feature = "jit")]
    running_loops: Mutex<interp::running_loop::RunningLoops>,
    /// When functions are compiled (see [`JitMode`]). Starts adaptive unless
    /// `XUR_JIT=off` or `#![disable_auto_jit]` says explicit only; with
    /// `#![disable_jit]` on the entrypoint file, or an instruction budget,
    /// nothing is ever compiled, even a function marked
    /// `#[jit(always|eager)]`, and in imported modules too.
    #[cfg(feature = "jit")]
    jit_switches: jit_mode::JitSwitches,
    /// The thread that compiles hot code when the host asks for one (see
    /// [`JitThread`]), and what is waiting for it.
    #[cfg(feature = "jit-background")]
    jit_worker: jit_worker::JitWorker,
}

/// Stops the VM's compile thread, if it started one, waiting for the compile
/// it is doing: the thread never outlives the VM it compiles for.
#[cfg(feature = "jit-background")]
impl Drop for Vm {
    fn drop(&mut self) {
        self.shared.jit_worker.stop();
    }
}

impl Vm {
    /// Prepares to run `program`, whose native modules come from `registry`
    /// (the same registry it was loaded with), printing to `stdout`. Every
    /// other setting is the default of [`VmOptions`].
    ///
    /// # Panics
    ///
    /// If `program` was loaded without a prelude defining `Option` and
    /// `Result`: values of both cross between scripts and native code.
    /// [`Vm::with_options`] returns an error instead.
    pub fn new(program: Program, registry: Arc<Registry>, stdout: Box<dyn Write + Send>) -> Self {
        let options = VmOptions {
            stdout,
            ..VmOptions::default()
        };
        match Self::with_options(program, registry, options) {
            Ok(vm) => vm,
            Err(error) => panic!("{error}"),
        }
    }

    /// Prepares to run `program`, whose native modules come from `registry`
    /// (the same registry it was loaded with), with the output streams and
    /// limits in `options`.
    ///
    /// # Errors
    ///
    /// [`VmError::MissingLangItems`] if `program` was loaded without a
    /// prelude defining `Option` and `Result`.
    pub fn with_options(
        program: Program,
        registry: Arc<Registry>,
        options: VmOptions,
    ) -> Result<Self, VmError> {
        let lang = program.lang_items().ok_or(VmError::MissingLangItems)?;
        let limits = interrupt::Limits::new(options.instruction_budget);
        // Program-wide JIT switches, from inner attributes on the entrypoint
        // (root) module. `#![disable_jit]` turns the JIT off entirely;
        // `#![disable_auto_jit]` only stops adaptive hotpath detection.
        #[cfg(feature = "jit")]
        let (jit_never, auto_jit_off) = {
            use xur_resolve::AttrTarget;
            let resolutions = program.resolutions();
            let root = resolutions.module_def(program.krate.root);
            let disabled = resolutions
                .attribute::<xur_runtime::DisableJit>(AttrTarget::Module(root), "disable_jit")
                .is_some();
            let auto_off = resolutions
                .attribute::<xur_runtime::DisableAutoJit>(
                    AttrTarget::Module(root),
                    "disable_auto_jit",
                )
                .is_some();
            // Compiled code isn't counted against an instruction budget,
            // so a program with one only interprets.
            let never = if disabled {
                Some("the program's entry file has `#![disable_jit]`")
            } else if limits.is_budgeted() {
                Some("the VM has an instruction budget, which compiled code does not count against")
            } else {
                None
            };
            (never, auto_off)
        };
        let stderr = Arc::new(Mutex::new(options.stderr));
        let shared = Shared {
            world: world::WorldLock::new(program),
            registry,
            lang,
            code: RwLock::new(HashMap::new()),
            consts: Mutex::new(HashMap::new()),
            ctor_facts: ctor_facts::CtorFactsTable::default(),
            struct_layouts: struct_layouts::StructLayouts::default(),
            decorated: Mutex::new(HashMap::new()),
            stdout: Mutex::new(options.stdout),
            unjoined_thread_errors: Arc::new(thread_errors::UnjoinedThreadErrors::new(Arc::clone(
                &stderr,
            ))),
            stderr,
            diags: Mutex::new(Vec::new()),
            tracing: AtomicBool::new(options.tracing),
            max_call_depth: options.max_call_depth,
            limits,
            #[cfg(feature = "jit")]
            jit: jit_mode::LazyJit::new(),
            #[cfg(feature = "jit")]
            jit_code: RwLock::new(HashMap::new()),
            #[cfg(feature = "jit")]
            jit_call_counts: RwLock::new(HashMap::new()),
            #[cfg(feature = "jit")]
            closure_jit: Mutex::new(HashMap::new()),
            #[cfg(feature = "jit")]
            running_loops: Mutex::new(HashMap::new()),
            #[cfg(feature = "jit-background")]
            jit_worker: jit_worker::JitWorker::new(),
            #[cfg(feature = "jit")]
            jit_switches: jit_mode::JitSwitches::new(
                if std::env::var("XUR_JIT").as_deref() == Ok("off") || auto_jit_off {
                    JitMode::ExplicitOnly
                } else {
                    JitMode::Adaptive {
                        call_threshold: JitMode::DEFAULT_CALL_THRESHOLD,
                    }
                },
                jit_never,
            ),
        };
        Ok(Self {
            shared: Arc::new(shared),
        })
    }

    /// A handle that stops the running program from another thread.
    pub fn interrupt_handle(&self) -> InterruptHandle {
        self.shared.limits.handle()
    }

    /// Turns `?` error tracing on or off. It is on by default.
    pub fn set_tracing(&self, on: bool) {
        self.shared.tracing.store(on, Ordering::Relaxed);
    }

    /// Gives the errors of script threads that nothing joined to `sink`,
    /// instead of writing them to the program's standard error.
    ///
    /// A thread's error is its joiner's. It is reported once nothing can
    /// join the thread any more: when it fails, if its `JoinHandle` is gone
    /// by then, and otherwise when the last handle goes. A thread stopped
    /// by an [`interrupt_handle`](Self::interrupt_handle) or the
    /// instruction budget is not reported. `sink` runs on whichever thread
    /// that is, and must not run code in this `Vm`.
    ///
    /// It is also given the errors of script functions that native code
    /// called with no script waiting for them, such as a
    /// `std::native::Callback` run by a thread of a native library.
    ///
    /// ```
    /// # use xur_vm::Vm;
    /// fn log_thread_errors(vm: &Vm) {
    ///     vm.set_unjoined_thread_errors(Box::new(|error| eprintln!("script: {error}")));
    /// }
    /// ```
    pub fn set_unjoined_thread_errors(&self, sink: UnjoinedThreadErrorSink) {
        self.shared.unjoined_thread_errors.set_sink(sink);
    }

    /// Installs a sink notified with a [`xur_jit::JitEvent`] each time the JIT
    /// compiles a function or leaves one to the interpreter — a debugging view
    /// of the JIT's decisions. Install it before the program runs. A no-op if
    /// the JIT is unavailable on this machine. (Requires the `jit` feature.)
    #[cfg(feature = "jit")]
    pub fn set_jit_events(&self, sink: xur_jit::JitEventSink) {
        self.shared.jit.set_events(sink);
    }

    /// Sets when this VM compiles the functions it runs (see [`JitMode`]).
    /// Call it before the program runs. A VM that cannot compile (see
    /// [`jit_available`](Self::jit_available)) stays off. (Requires the
    /// `jit` feature.)
    ///
    /// ```
    /// # use xur_vm::{JitMode, Vm};
    /// fn compile_sooner(vm: &Vm) {
    ///     vm.set_jit_mode(JitMode::Adaptive { call_threshold: 10 });
    /// }
    /// ```
    #[cfg(feature = "jit")]
    pub fn set_jit_mode(&self, mode: JitMode) {
        self.shared.jit_switches.set(mode);
    }

    /// Sets the thread that compiles a function or closure once it is hot
    /// (see [`JitThread`]): the calling thread, which waits for the
    /// compiler, or a thread the VM starts for it, so that no call does.
    /// Call it before the program runs. (Requires the `jit-background`
    /// feature.)
    ///
    /// ```
    /// # use xur_vm::{JitThread, Vm};
    /// fn never_pause_a_call_to_compile(vm: &Vm) {
    ///     vm.set_jit_thread(JitThread::Background);
    /// }
    /// ```
    #[cfg(feature = "jit-background")]
    pub fn set_jit_thread(&self, thread: JitThread) {
        self.shared.jit_worker.set_thread(thread);
    }

    /// Whether this VM can compile functions; `Err` says why not: the
    /// program turned compiling off (`#![disable_jit]`), the VM has an
    /// instruction budget, or the compiler does not support this machine.
    /// Builds the compiler if it is not built yet. Without the `jit` feature
    /// there is no compiler, and this says so.
    pub fn jit_available(&self) -> Result<(), String> {
        #[cfg(feature = "jit")]
        {
            if let Some(why) = self.shared.jit_switches.never() {
                return Err(why.to_owned());
            }
            self.shared.jit.with(|_| ())
        }
        #[cfg(not(feature = "jit"))]
        Err("this build of the VM has no JIT (the `jit` feature is off)".to_owned())
    }

    /// Runs the root module's `main` function.
    pub fn run_main(&self) -> RunResult<Value> {
        self.run_fn("main")
            .unwrap_or_else(|| Err(RuntimeError::new("the program has no `main` function")))
    }

    /// Runs the root module's function `name`, if it exists. Returns
    /// `None` when no such function is defined.
    pub fn run_fn(&self, name: &str) -> Option<RunResult<Value>> {
        self.call_fn(name, Vec::new())
    }

    /// Calls the root module's function `name` with `args`, checked against
    /// its written parameter types as any call is. Returns `None` when no
    /// such function is defined. As with `main`, a returned `Err(..)`
    /// becomes a runtime error that carries the `?` trace.
    pub fn call_fn(&self, name: &str, args: Vec<Value>) -> Option<RunResult<Value>> {
        #[cfg(feature = "jit")]
        self.shared.compile_eager();
        let def = {
            let program = self.shared.program();
            let resolutions = program.resolutions();
            let root = resolutions.module_def(program.krate.root);
            match resolutions.lookup(root, Namespace::Value, Symbol::intern(name)) {
                Some(Res::Def(DefKind::Fn, def)) => def,
                _ => return None,
            }
        };
        let mut interp = Interp::new(&self.shared);
        let value = match interp.call_fn(def, &args, Vec::new()) {
            Ok(v) => v,
            Err(e) => return Some(Err(e)),
        };
        let returned =
            interp.returned_error(&value, |shown| format!("{name} returned an error: {shown}"));
        Some(match returned {
            Some(error) => Err(error),
            None => Ok(value),
        })
    }

    /// Sends the program's standard error (`eprint`, `eprintln`) to
    /// `stderr` instead of the process's stderr.
    pub fn set_stderr(&self, stderr: Box<dyn Write + Send>) {
        *lock(&self.shared.stderr) = stderr;
    }

    /// Flushes any buffered output.
    pub fn flush_stdout(&self) {
        let _ = lock(&self.shared.stdout).flush();
        let _ = lock(&self.shared.stderr).flush();
    }

    /// Diagnostics for modules imported while the program ran.
    pub fn take_diagnostics(&self) -> Vec<Diag> {
        std::mem::take(&mut lock(&self.shared.diags))
    }

    /// Reads the program, e.g. to render diagnostics with its source map.
    /// While the returned reference lives no module can be imported, so
    /// keep it short-lived; [`Vm::with_program`] scopes it for you.
    pub fn program(&self) -> ProgramRef<'_> {
        ProgramRef(self.shared.program())
    }

    /// Runs `inspect` on the program. The program is locked for reading
    /// meanwhile, so `inspect` must not run code in this `Vm`.
    pub fn with_program<R>(&self, inspect: impl FnOnce(&Program) -> R) -> R {
        inspect(&self.shared.program())
    }

    /// Calls `callee`, a function value that came out of this `Vm` (a
    /// function, closure, constructor or native function), with `args`.
    pub fn call_value(&self, callee: &Value, args: &[Value]) -> RunResult<Value> {
        Interp::new(&self.shared).call_value(callee, args, Vec::new(), xur_span::Span::default())
    }

    /// Appends REPL source `src` as a new module named `name` and resolves it,
    /// returning the new module and diagnostics (empty on success). Uses the
    /// same live-growth path as `std::import`; evaluates nothing.
    pub fn ingest(&self, name: &str, src: &str) -> (ModuleIdx, Vec<Diag>) {
        self.shared.world.add_source(name, src)
    }

    /// Promotes a module's top-level definitions into the prelude, so later
    /// `ingest`ed modules see them unqualified (REPL globals / shadowing).
    pub fn promote(&self, module: ModuleIdx) {
        self.shared.world.promote_to_prelude(module);
    }

    /// The value-namespace definition `name` declared at the top of `module`
    /// (a `const` or `fn`), if any — the entry a REPL line was wrapped in.
    pub fn module_value(&self, module: ModuleIdx, name: &str) -> Option<DefId> {
        let program = self.shared.program();
        let resolutions = program.resolutions();
        let module_def = *resolutions.module_defs().get(module.0)?;
        match resolutions.lookup(module_def, Namespace::Value, Symbol::intern(name)) {
            Some(Res::Def(DefKind::Const | DefKind::Fn, def)) => Some(def),
            _ => None,
        }
    }

    /// The value of the constant `def`, computed on first use and
    /// remembered: what a REPL binding that later lines can name evaluates
    /// to.
    pub fn eval_def(&self, def: DefId) -> RunResult<Value> {
        Interp::new(&self.shared).constant(def)
    }

    /// Computes the constant `def` without remembering its value: for a
    /// REPL line that is only shown, which nothing can name afterwards, so
    /// its value is dropped when the caller is done with it.
    pub fn eval_entry(&self, def: DefId) -> RunResult<Value> {
        Interp::new(&self.shared).call_fn(def, &[], Vec::new())
    }

    /// Renders `value` the way `print`/the REPL shows it (struct field names,
    /// enum variants, etc. — not the terse `Debug`).
    pub fn display(&self, value: &Value) -> String {
        Interp::new(&self.shared).display_value(value)
    }

    /// Names visible unqualified at the REPL prompt: everything in the prelude
    /// scope (built-ins plus the session's promoted definitions) and the
    /// top-level module names (`std`, …). Sorted and de-duplicated, for
    /// tab-completion.
    pub fn completions(&self) -> Vec<String> {
        let program = self.shared.program();
        let resolutions = program.resolutions();
        let prelude = program.krate.prelude.map(|idx| resolutions.module_def(idx));
        let mut names: Vec<String> = Vec::new();
        for ns in [Namespace::Type, Namespace::Value] {
            names.extend(
                prelude
                    .into_iter()
                    .flat_map(|prelude| resolutions.scope_entries(prelude, ns))
                    .map(|(name, _)| name.as_str().to_string()),
            );
        }
        names.extend(
            resolutions
                .root_modules()
                .map(|(name, _)| name.as_str().to_string()),
        );
        names.sort();
        names.dedup();
        names
    }
}

/// The program of a [`Vm`], locked for reading for as long as this lives.
pub struct ProgramRef<'vm>(parking_lot::MappedRwLockReadGuard<'vm, Program>);

impl std::ops::Deref for ProgramRef<'_> {
    type Target = Program;

    fn deref(&self) -> &Program {
        &self.0
    }
}

/// A handle for calling Xur closures from outside the normal execution
/// path, such as from a native hook callback on any thread. Cheap to clone.
///
/// ```no_run
/// use xur_runtime::{RunResult, Value};
/// use xur_vm::Vm;
///
/// fn call_later(vm: &Vm, closure: Value) -> RunResult<Value> {
///     let handle = vm.shared_handle();
///     // The handle can be moved to another thread and used there.
///     handle.call_closure(&closure, &[Value::int(1)])
/// }
/// ```
#[derive(Clone)]
pub struct SharedHandle(pub(crate) Arc<Shared>);

impl Vm {
    /// Returns a handle for calling xur closures from outside the VM.
    pub fn shared_handle(&self) -> SharedHandle {
        SharedHandle(Arc::clone(&self.shared))
    }
}

// `CallHandle` / `ConvertCx` live on `Shared` itself, so the shared `Arc<Shared>`
// coerces straight to `Arc<dyn CallHandle>` with no wrapper allocation. `call` takes
// an `Arc<Self>` receiver so it can hand the `Arc` to a fresh interpreter.
impl xur_runtime::convert::ConvertCx for Shared {
    fn lang(&self) -> &LangItems {
        &self.lang
    }

    fn registry(&self) -> &Registry {
        &self.registry
    }

    fn describe_span(&self, span: xur_span::Span) -> String {
        self.program().krate.source_map.describe_pos(span)
    }

    fn repr_value(&self, def: xur_resolve::DefId) -> Option<i64> {
        self.program().resolutions().repr_value_of(def)
    }
}

thread_local! {
    /// Register files reused across callback invocations (`Shared::call`) on a
    /// thread, so a callback invoked in a loop (e.g. `list.map`) doesn't allocate a
    /// fresh register file each call. Separate from the main interpreter's own pool.
    static CALL_POOL: std::cell::RefCell<interp::CallPool> =
        std::cell::RefCell::new(interp::CallPool::default());
}

impl xur_runtime::convert::CallHandle for Shared {
    fn call(self: Arc<Self>, callee: &Value, args: &[Value]) -> RunResult<Value> {
        self.with_pooled_interp(|interp| {
            interp.call_value(callee, args, Vec::new(), xur_span::Span::default())
        })
    }

    fn call_raising_err(self: Arc<Self>, callee: &Value, args: &[Value]) -> RunResult<Value> {
        self.with_pooled_interp(|interp| {
            let returned =
                interp.call_value(callee, args, Vec::new(), xur_span::Span::default())?;
            match interp.returned_error(&returned, str::to_owned) {
                Some(error) => Err(error),
                None => Ok(returned),
            }
        })
    }

    fn report_error(&self, error: &RuntimeError) {
        // The program was stopped from outside, and the callback with it.
        if error.kind() != xur_runtime::RuntimeErrorKind::Interrupted {
            let described = xur_runtime::marshal::describe_error(self, error);
            self.unjoined_thread_errors
                .report_in("a callback", &described);
        }
    }

    fn param_types(&self, callee: &Value) -> Option<Vec<Option<xur_bytecode::RtType>>> {
        let function = match callee {
            Value::Closure(c) => Arc::clone(&c.code).downcast::<Function>().ok()?,
            Value::Fn(def) => self.code(*def).ok()?,
            _ => return None,
        };
        Some(function.param_types.clone())
    }

    fn return_type(&self, callee: &Value) -> Option<xur_bytecode::RtType> {
        let function = match callee {
            Value::Closure(c) => Arc::clone(&c.code).downcast::<Function>().ok()?,
            Value::Fn(def) => self.code(*def).ok()?,
            _ => return None,
        };
        function.ret_type.clone()
    }

    fn option_item_type(&self, ty: &xur_bytecode::RtType) -> Option<xur_bytecode::RtType> {
        let xur_bytecode::RtType::Adt { def, args, .. } = ty else {
            return None;
        };
        let option = self.ctor_facts(self.lang.none).ty;
        match args.as_slice() {
            [item] if *def == option => Some(item.clone()),
            _ => None,
        }
    }
}

impl xur_runtime::convert::ConvertCx for SharedHandle {
    fn lang(&self) -> &LangItems {
        &self.0.lang
    }

    fn registry(&self) -> &Registry {
        &self.0.registry
    }

    fn call_handle(&self) -> Option<Arc<dyn xur_runtime::convert::CallHandle>> {
        let shared = Arc::clone(&self.0);
        let handle: Arc<dyn xur_runtime::convert::CallHandle> = shared;
        Some(handle)
    }

    fn describe_span(&self, span: xur_span::Span) -> String {
        self.0.describe_span(span)
    }

    fn repr_value(&self, def: xur_resolve::DefId) -> Option<i64> {
        self.0.repr_value(def)
    }
}

impl SharedHandle {
    /// Calls the xur closure `callee` with `args`, using a temporary interpreter.
    /// Safe to call from any thread.
    pub fn call_closure(&self, callee: &Value, args: &[Value]) -> RunResult<Value> {
        use xur_runtime::convert::CallHandle;
        Arc::clone(&self.0).call(callee, args)
    }

    /// The declared parameter types of a xur closure or function `callee`, one entry
    /// per parameter (`None` where a type was left to be inferred); `None` for a
    /// non-callable or whose code is unavailable.
    pub fn callee_param_types(&self, callee: &Value) -> Option<Vec<Option<xur_bytecode::RtType>>> {
        use xur_runtime::convert::CallHandle;
        self.0.param_types(callee)
    }
}

/// Locks `lock` for reading. A panic while it was held for writing doesn't
/// make the data unreadable.
pub(crate) fn read<T: ?Sized>(lock: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    lock.read().unwrap_or_else(PoisonError::into_inner)
}

/// Locks `lock` for writing; see [`read`].
pub(crate) fn write<T: ?Sized>(lock: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    lock.write().unwrap_or_else(PoisonError::into_inner)
}

impl Shared {
    /// Runs `run` with an interpreter of its own, for a call that comes from
    /// outside any running one.
    fn with_pooled_interp<R>(self: &Arc<Self>, run: impl FnOnce(&mut Interp) -> R) -> R {
        // Reuse a per-thread register-file pool across calls. The borrows are short
        // (never held across the call), so a reentrant call safely takes the
        // then-empty pool and restores its own; we keep the larger pool.
        let pool = CALL_POOL.with(|c| std::mem::take(&mut *c.borrow_mut()));
        let mut interp = Interp::new_pooled(self, pool);
        let result = run(&mut interp);
        let pool = interp.into_pool();
        CALL_POOL.with(|c| c.borrow_mut().keep(pool));
        result
    }

    /// Runs `inspect` on the program and the index of its items.
    pub(crate) fn with_world<R>(&self, inspect: impl FnOnce(&Program, &ItemIndex) -> R) -> R {
        let world = self.world.read();
        inspect(&world.program, &world.items)
    }

    fn program(&self) -> parking_lot::MappedRwLockReadGuard<'_, Program> {
        self.world.program()
    }

    fn items(&self) -> parking_lot::MappedRwLockReadGuard<'_, ItemIndex> {
        self.world.items()
    }

    /// The registry's and the program's change counters, for validating
    /// cached dispatch results.
    fn epochs(&self) -> method_cache::Epochs {
        method_cache::Epochs {
            registry: self.registry.epoch(),
            program: self.world.epoch(),
        }
    }

    /// The field names of the struct or variant `ctor`, if it has named
    /// fields.
    fn field_names(&self, ctor: DefId) -> Option<Vec<Symbol>> {
        let items = self.items();
        let fields = items.named_fields(ctor)?;
        Some(
            fields
                .iter()
                .filter_map(|field| field.ident)
                .map(|i| i.name)
                .collect(),
        )
    }

    /// The declared types of `ctor`'s fields, in declaration order, each
    /// resolved once (`None` where a field's type is absent or non-concrete).
    /// Like [`Self::field_type`] but for the whole struct at once, so the
    /// interpreter can cache it per ctor and stop re-deriving + re-locking on
    /// every field write.
    fn field_types(&self, ctor: DefId) -> Box<[Option<xur_bytecode::RtType>]> {
        self.with_world(|program, items| {
            let resolutions = program.resolutions();
            items
                .fields(ctor)
                .unwrap_or_default()
                .iter()
                .map(|field| xur_bytecode::rt_type(resolutions, &field.ty))
                .collect()
        })
    }

    fn tracing(&self) -> bool {
        self.tracing.load(Ordering::Relaxed)
    }

    /// What `method` names among the `impl` functions of the struct or enum
    /// that `ctor` (the struct, or one of the enum's variants) belongs to.
    fn adt_method_res(&self, ctor: DefId, method: Symbol) -> Option<Res> {
        let ty = self.ctor_facts(ctor).ty;
        self.program().resolutions().assoc_fn(ty, method)
    }

    /// The runtime check for the declared type of field `index` of the
    /// struct or variant `ctor`, if it is written and concrete. Used to
    /// check assignments to a field, as a struct literal checks its fields.
    fn field_type(&self, ctor: DefId, index: usize) -> Option<xur_bytecode::RtType> {
        self.with_world(|program, items| {
            let ty = &items.fields(ctor)?.get(index)?.ty;
            xur_bytecode::rt_type(program.resolutions(), ty)
        })
    }

    /// The bytecode of the function or constant `def`, lowered on first use.
    pub(crate) fn code(&self, def: DefId) -> RunResult<Arc<Function>> {
        if let Some(function) = self
            .code
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&def)
        {
            return Ok(Arc::clone(function));
        }
        let function = self
            .with_world(|program, items| xur_bytecode::lower(program, items, def))
            .ok_or_else(|| RuntimeError::new("this definition has no code"))?
            .0;
        let mut function = function;
        xur_bytecode::fold_copies(&mut function);
        xur_bytecode::hoist_constants(&mut function);
        let function = Arc::new(function);
        let mut code = self.code.write().unwrap_or_else(PoisonError::into_inner);
        Ok(Arc::clone(code.entry(def).or_insert(function)))
    }

    /// The lowered code for `def`, borrowed for as long as `self` lives, so a
    /// caller can hold it across a call without counting a reference.
    pub(crate) fn code_ref(&self, def: DefId) -> RunResult<&Function> {
        let function = self.code(def)?;
        // SAFETY: `self.code` keeps its own clone of this `Arc` until `self` is
        // dropped (its entries are never replaced or removed, see the field),
        // so the `Function` outlives the returned borrow of `self`.
        Ok(unsafe { &*Arc::as_ptr(&function) })
    }

    /// The VM-wide call counter of `def`, made on first use.
    #[cfg(feature = "jit")]
    fn jit_call_counter(&self, def: DefId) -> Arc<std::sync::atomic::AtomicU32> {
        if let Some(count) = self
            .jit_call_counts
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&def)
        {
            return Arc::clone(count);
        }
        Arc::clone(
            self.jit_call_counts
                .write()
                .unwrap_or_else(PoisonError::into_inner)
                .entry(def)
                .or_default(),
        )
    }

    /// Native code for `def`, compiling on first request. Compiles the whole
    /// group of directly-reachable compilable functions at once (so calls
    /// between them are direct native calls) and caches a [`CompiledFn`] for
    /// every member. `None` means the JIT is unavailable or `def` itself isn't
    /// compilable (cached so we don't retry); the caller interprets instead.
    #[cfg(feature = "jit")]
    fn jit_compiled(self: &Arc<Self>, def: DefId) -> Option<Arc<xur_jit::CompiledFn>> {
        if let Some(cached) = self
            .jit_code
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&def)
        {
            return cached.clone();
        }
        // Compile the group under the jit lock; the source fetches callee bodies
        // from `self` (a different lock) as the group is discovered.
        let outcome = {
            let source = JitFns(self);
            self.jit
                .with(|jit| jit.compile_group(def.as_u32(), &source))
                .ok()
        };
        let mut cache = self
            .jit_code
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        // The JIT reports compile/fallback events to its own sink (if the VM
        // installed one via `set_jit_events`); here we only cache the outcome.
        match outcome {
            Some(Ok(members)) => {
                // Cache every compiled member; return the entry's.
                let mut entry = None;
                for (member_def, compiled) in members {
                    let compiled = Arc::new(compiled);
                    let member_def = DefId::from_u32(member_def);
                    if member_def == def {
                        entry = Some(Arc::clone(&compiled));
                    }
                    cache.insert(member_def, Some(compiled));
                }
                entry
            }
            // Entry unsupported, or the JIT isn't available: remember so we
            // don't retry, and interpret.
            Some(Err(_)) | None => {
                cache.insert(def, None);
                None
            }
        }
    }

    /// The decision for the hot function `def`: compiled code, or `None` to
    /// interpret it for good. Always settled here; with the `jit-background`
    /// feature it can be still in progress instead (see `jit_worker`).
    #[cfg(all(feature = "jit", not(feature = "jit-background")))]
    fn jit_compiled_when_hot(
        self: &Arc<Self>,
        def: DefId,
    ) -> Option<Option<Arc<xur_jit::CompiledFn>>> {
        Some(self.jit_compiled(def))
    }

    /// Caches functions compiled as part of another's group (a closure's
    /// callees), so calling them runs their compiled code.
    #[cfg(feature = "jit")]
    fn record_compiled(&self, members: Vec<(u32, xur_jit::CompiledFn)>) {
        let mut cache = self
            .jit_code
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        for (def, compiled) in members {
            cache.insert(DefId::from_u32(def), Some(Arc::new(compiled)));
        }
    }

    /// The terminal JIT decision already cached for `def`: `Some(Some(c))` = run
    /// native, `Some(None)` = interpret (decided un-compilable); `None` = not yet
    /// decided (still counting / not seen).
    #[cfg(feature = "jit")]
    fn jit_decided(&self, def: DefId) -> Option<Option<Arc<xur_jit::CompiledFn>>> {
        self.jit_code
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&def)
            .cloned()
    }

    /// Records that `def` won't be JIT-compiled, so it interprets from now on.
    #[cfg(feature = "jit")]
    fn jit_mark_interpret(&self, def: DefId) {
        self.jit_code
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(def, None);
    }

    /// Compiles every `#[jit(eager)]` function up front, before any code runs.
    /// A function's `#[jit(...)]` level, from the registered-attribute store.
    #[cfg(feature = "jit")]
    fn jit_level(&self, def: DefId) -> Option<xur_runtime::JitLevel> {
        self.program()
            .resolutions()
            .attribute::<xur_runtime::JitLevel>(xur_resolve::AttrTarget::Item(def), "jit")
            .copied()
    }

    #[cfg(feature = "jit")]
    fn compile_eager(self: &Arc<Self>) {
        if self.jit_switches.is_off() {
            return;
        }
        let candidates: Vec<DefId> = {
            let items = self.items();
            items.iter().map(|(def, _)| def).collect()
        };
        for def in candidates {
            if self.jit_level(def) == Some(xur_runtime::JitLevel::Eager) {
                self.jit_compiled(def);
            }
        }
    }
}

/// Supplies callee bodies to the JIT when it builds a compile group. A
/// `#[jit(never)]` function is withheld (its calls stay on the trampoline); so
/// is anything without Xur bytecode (native functions, missing defs).
#[cfg(feature = "jit")]
struct JitFns<'a>(&'a Arc<Shared>);

#[cfg(feature = "jit")]
impl xur_jit::FnSource for JitFns<'_> {
    fn get(&self, def: u32) -> Option<Arc<Function>> {
        let def = DefId::from_u32(def);
        if self.0.jit_level(def) == Some(xur_runtime::JitLevel::Never) {
            return None;
        }
        self.0.code(def).ok()
    }

    fn signature(&self, def: u32) -> Option<Arc<Function>> {
        self.0.code(DefId::from_u32(def)).ok()
    }

    fn name(&self, def: u32) -> String {
        self.0
            .program()
            .resolutions()
            .def_path(DefId::from_u32(def))
    }

    fn adt_field_types(&self, ctor: u32) -> Vec<Option<xur_bytecode::RtType>> {
        self.0.field_types(DefId::from_u32(ctor)).into_vec()
    }

    fn constructed_type(&self, ctor: u32) -> Option<xur_bytecode::RtType> {
        let def = self.0.ctor_facts(DefId::from_u32(ctor)).ty;
        Some(xur_bytecode::RtType::Adt {
            def,
            name: self.0.program().resolutions().def_path(def),
            args: Vec::new(),
        })
    }

    fn field_type_params(&self, ctor: u32) -> Vec<Option<usize>> {
        let facts = self.0.ctor_facts(DefId::from_u32(ctor));
        facts.field_type_params.to_vec()
    }

    fn method(&self, adt: u32, method: Symbol) -> Option<u32> {
        match self.0.adt_method_res(DefId::from_u32(adt), method)? {
            Res::Def(DefKind::Fn, def) => Some(def.as_u32()),
            _ => None,
        }
    }

    fn is_list_push(&self, method: Symbol) -> bool {
        jit_native_results::is_list_push(&self.0.registry, method)
    }

    fn native_method_result(
        &self,
        receiver: &xur_bytecode::RtType,
        method: Symbol,
    ) -> Option<xur_bytecode::RtType> {
        jit_native_results::native_method_result(&self.0.registry, receiver, method)
    }

    fn field_type(&self, adt: u32, field: Symbol) -> Option<xur_bytecode::RtType> {
        let adt = DefId::from_u32(adt);
        let index = self
            .0
            .field_names(adt)?
            .iter()
            .position(|name| *name == field)?;
        self.0.field_type(adt, index)
    }

    fn field_place(&self, adt: u32, field: Symbol) -> Option<xur_jit::FieldPlace> {
        if !self.0.registry.allows_memory_access() {
            return None;
        }
        let adt = DefId::from_u32(adt);
        let index = self
            .0
            .field_names(adt)?
            .iter()
            .position(|name| *name == field)?;
        // Laying a struct out reads its attributes and runs no script code,
        // so it can be done while compiling. A struct that can't be laid out
        // raises when the program gets there.
        let layout = Interp::new(self.0).struct_layout(adt).ok()?;
        Some(match layout.field_place(index)? {
            xur_runtime::layout::FieldPlace::Scalar { offset, size } => {
                xur_jit::FieldPlace::Scalar {
                    offset: offset.try_into().ok()?,
                    size: size.try_into().ok()?,
                }
            }
            xur_runtime::layout::FieldPlace::Struct { offset, def } => {
                xur_jit::FieldPlace::Struct {
                    offset: offset.try_into().ok()?,
                    def: def.as_u32(),
                }
            }
        })
    }
}

/// Compiles the examples of the README as tests.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct ReadmeExamples;
