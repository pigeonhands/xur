//! Executing bytecode.

pub(crate) mod built_values;
#[cfg(feature = "jit")]
pub(crate) mod closure_jit;
mod def_cache;
mod exec;
#[cfg(feature = "jit")]
pub(crate) mod jit_abi;
#[cfg(feature = "jit")]
mod loop_jit;
#[cfg(feature = "jit")]
pub(crate) mod running_loop;
mod stack;

use def_cache::DefCache;
use exec::constant_to_value;
use stack::{RegisterStack, Window};

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use xur_bytecode::{
    Constant, DefRef, FieldSlot, Function, InstKind, LitElem, RecordFields, Reg, RtType,
    Terminator, TypeArg,
};
#[cfg(feature = "jit")]
use xur_runtime::JitLevel;

use crate::ctor_facts::CtorFacts;
use crate::method_cache::{MethodCache, NativeFns};
use crate::records::RecordArgs;
use xur_resolve::{DefId, DefKind, ModuleIdx, NativeFnId, Res};
use xur_runtime::layout::Layout;
use xur_runtime::{
    Closure, Record, RunResult, RuntimeError, RuntimeErrorKind, TypeRef, Value, ValueIter, lock,
};
use xur_span::{Span, Symbol};

use crate::Shared;

thread_local! {
    /// The call depth of the interpreter that is running a native function
    /// on this thread, or 0 when none is. An interpreter created to run a
    /// callback from that native function starts counting from here, so a
    /// recursion that passes through native code still meets the depth limit.
    static NATIVE_CALLER_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The call depth a new interpreter on this thread starts from: that of
/// the interpreter whose native call it is nested in, if any.
pub(crate) fn inherited_depth() -> usize {
    NATIVE_CALLER_DEPTH.get()
}

/// What a call replaced of its caller's state, to put back when it returns.
#[must_use = "pass it to `leave_function` when the call returns"]
pub(crate) struct CallerState {
    /// The module the caller's code is in.
    module: Option<ModuleIdx>,
}

/// The error for a call of `function` with `arg_count` arguments, which
/// isn't how many it takes.
#[cold]
fn wrong_arg_count(function: &Function, arg_count: usize) -> RuntimeError {
    RuntimeError::of_kind(
        RuntimeErrorKind::Type,
        format!(
            "`{}` takes {} argument(s) but {} were supplied",
            function.name, function.params, arg_count
        ),
    )
}

/// The error for a call that would nest deeper than `max_call_depth`.
pub(crate) fn depth_exceeded(max_call_depth: usize) -> RuntimeError {
    RuntimeError::of_kind(
        RuntimeErrorKind::DepthExceeded,
        format!("calls nested more than {max_call_depth} deep; is there infinite recursion?"),
    )
}

/// A cached named-field layout for one struct/variant: the names of its
/// fields in declaration order (`None` = a positional/tuple ctor, indexed by
/// number instead).
type FieldLayout = Option<Rc<[Symbol]>>;

/// The declared field types of one struct/variant, one per field in
/// declaration order (`None` where the field's type is absent or non-concrete,
/// i.e. not checked on assignment). An `Rc` so a check can hold them while it
/// runs code that may fill the cache again.
type FieldTypes = Rc<[Option<RtType>]>;

/// One thread's interpreter.
pub(crate) struct Interp<'s> {
    pub(crate) shared: &'s Arc<Shared>,
    /// The module of the function running, for module-relative imports.
    pub(crate) module: Option<ModuleIdx>,
    /// The type arguments of the native function being called.
    pub(crate) native_type_args: Vec<TypeRef>,
    /// The call depth a native function last started a thread at, for the
    /// instruction that called it: whether the thread's handle is used is
    /// seen there. A call further out has another depth, and its result is
    /// not the handle.
    pub(crate) thread_started_at: Option<usize>,
    /// How many calls are running, counting those of the interpreters this
    /// one is nested in through native callbacks.
    pub(crate) depth: usize,
    /// The depth at which a call raises instead of running: the VM's
    /// `max_call_depth`, here beside `depth` for the code that checks it on
    /// every call (compiled code reads both by their place in this struct,
    /// see `jit_abi::interp_layout`).
    max_call_depth: usize,
    /// Set when the program has been asked to stop; checked at every call
    /// and loop iteration.
    interrupted: &'s std::sync::atomic::AtomicBool,
    /// Whether the program has an instruction budget to charge.
    budgeted: bool,
    /// The `?` locations an in-flight error has propagated through, with the
    /// call depth each fired at, innermost first. Only recorded while the
    /// program's tracing is on; read if an error reaches `main`.
    try_trail: Vec<(usize, Span)>,
    /// The registers of every running frame: a call opens a window at the
    /// top and closes it on return.
    stack: RegisterStack,
    /// Recently looked-up lowered functions, so a hot call skips the
    /// `shared.code` RwLock + HashMap, also when it alternates callees.
    code_cache: DefCache<&'s Function>,
    /// Recent `maybe_decorated` results, to skip the `decorated` Mutex +
    /// HashMap for a repeated call or `Def` of a function.
    decorated_cache: DefCache<Value>,
    /// The named fields of recently accessed structs/variants, by ctor, so
    /// field access skips the `shared.items` RwLock + HashMap, also when code
    /// alternates between several types. `None` records a positional/tuple
    /// ctor. A `RefCell` so the `&self`
    /// `set_field` path can update it too.
    field_cache: RefCell<DefCache<FieldLayout>>,
    /// The declared field types of recently assigned structs/variants, by
    /// ctor, so `p.field = v` skips re-deriving the types and taking the
    /// `items`/`program` locks (see `Shared::field_types`).
    field_type_cache: RefCell<DefCache<FieldTypes>>,
    /// How recently pointed-at structs are laid out in memory, so following a
    /// pointer takes no lock (see [`crate::struct_layouts`]).
    layout_cache: RefCell<DefCache<Layout>>,
    /// The facts about recently met structs and variants, so a type check or
    /// a `?` takes no lock (see [`crate::ctor_facts`]).
    ctor_facts_cache: RefCell<DefCache<&'s CtorFacts>>,
    /// The final JIT decisions for recently called functions: `Some` runs the
    /// compiled code, `None` interprets. A function still being counted isn't
    /// here. Like `code_cache`, it holds several, so code that alternates
    /// callees skips the `Shared` locks in [`Self::jit_decide`] too.
    #[cfg(feature = "jit")]
    jit_cache: DefCache<Option<Arc<xur_jit::CompiledFn>>>,
    /// The call counters of the functions with no `#[jit]` attribute this
    /// interpreter has called, until one gets hot and is compiled (adaptive
    /// JIT). The counters are the VM's, shared by every interpreter of it (a
    /// call from the host runs in one of its own); holding them here keeps
    /// locks off the counting path. A terminal decision moves to `jit_cache`
    /// and the shared `jit_code`.
    #[cfg(feature = "jit")]
    jit_counts: std::collections::HashMap<DefId, Arc<std::sync::atomic::AtomicU32>>,
    /// What this thread has decided for each closure's code (see
    /// [`closure_jit`]).
    #[cfg(feature = "jit")]
    closure_jit: std::collections::HashMap<usize, closure_jit::ClosureDecision>,
    /// The method of lists last found to be their own `push`, as its name's
    /// id, and the registry's epoch then: true while that is unchanged.
    #[cfg(feature = "jit")]
    list_push: std::cell::Cell<Option<(u64, u32)>>,
    /// How many more times this interpreter goes round loops before it
    /// counts them towards the function that is looping (see [`loop_jit`]).
    #[cfg(feature = "jit")]
    loop_rounds_left: u64,
    /// What `loop_rounds_left` last started from: how many rounds there are
    /// to count when it gets to 0.
    #[cfg(feature = "jit")]
    loop_rounds_awaited: u64,
    /// How hot each function's loops are, by the address of its code (see
    /// [`loop_jit`]).
    #[cfg(feature = "jit")]
    loop_heat: std::collections::HashMap<usize, loop_jit::LoopHeat>,
    /// The loops this interpreter has tried to carry on with in compiled
    /// code (see [`running_loop`]).
    #[cfg(feature = "jit")]
    running_loops: running_loop::RunningLoops,
    /// What `receiver.method()` resolved to, by receiver type and name.
    pub(crate) method_cache: MethodCache,
    /// Native functions already fetched from the registry, by id.
    pub(crate) native_fns: NativeFns,
}

/// The registers of a running function.
struct Frame<'f> {
    function: &'f Function,
    regs: Window,
    type_args: Vec<TypeRef>,
}

impl Frame<'_> {
    #[inline]
    fn get(&self, reg: Reg) -> &Value {
        let idx = reg.0 as usize;
        debug_assert!(idx < self.regs.len(), "register r{idx} out of range");
        // SAFETY: the bytecode lowerer sizes `function.registers` to cover every
        // `Reg` it emits, and `regs` is allocated to exactly that length (see
        // `RegisterStack::push` opens exactly that many), so `idx` is always in bounds. Bounds-
        // checked indexing here was ~69% of a tight loop's time.
        unsafe { self.regs.get_unchecked(idx) }
    }

    #[inline]
    fn set(&mut self, reg: Reg, value: Value) {
        let idx = reg.0 as usize;
        debug_assert!(idx < self.regs.len(), "register r{idx} out of range");
        // SAFETY: see `get`.
        unsafe {
            *self.regs.get_unchecked_mut(idx) = value;
        }
    }

    /// A mutable reference to a register's value, for mutating it in place
    /// (e.g. `Arc::make_mut` on a struct being field-assigned).
    #[inline]
    fn get_mut(&mut self, reg: Reg) -> &mut Value {
        let idx = reg.0 as usize;
        debug_assert!(idx < self.regs.len(), "register r{idx} out of range");
        // SAFETY: see `get`.
        unsafe { self.regs.get_unchecked_mut(idx) }
    }

    fn values(&self, regs: &[Reg]) -> Vec<Value> {
        regs.iter().map(|&reg| self.get(reg).clone()).collect()
    }

    /// Moves a register's value out, leaving `Unit` behind. Used for the return
    /// value, whose frame is discarded (recycled) immediately after, so moving
    /// avoids a clone of the returned value.
    #[inline]
    fn take(&mut self, reg: Reg) -> Value {
        let idx = reg.0 as usize;
        debug_assert!(idx < self.regs.len(), "register r{idx} out of range");
        // SAFETY: see `get`.
        unsafe { std::mem::replace(self.regs.get_unchecked_mut(idx), Value::Unit) }
    }

    /// The value a `return` of `reg` yields. Moved out (see [`Self::take`]),
    /// except from a closure's captured variable, which is written back to the
    /// closure after the call and so must keep its value.
    #[inline]
    fn take_returned(&mut self, reg: Reg) -> Value {
        if reg.0 < self.function.captures {
            self.get(reg).clone()
        } else {
            self.take(reg)
        }
    }
}

/// What one call into the VM from native code leaves for the next on the same
/// thread (each runs in a fresh [`Interp`]): its register stack to reuse and, for
/// the VM it ran in, the settled decisions about closures, so a callback
/// doesn't consult the shared table on every call.
#[derive(Default)]
pub(crate) struct CallPool {
    stack: RegisterStack,
    /// What the last call learnt about the VM it ran in.
    learnt: Option<(std::sync::Weak<Shared>, Learnt)>,
}

/// What an interpreter has worked out about its VM that the next one on the
/// same thread can start with, so a callback that calls a method doesn't
/// look it up in the registry every time it runs.
#[derive(Default)]
struct Learnt {
    method_cache: MethodCache,
    native_fns: NativeFns,
    /// Keyed by closure body address.
    #[cfg(feature = "jit")]
    closure_jit: std::collections::HashMap<usize, closure_jit::ClosureDecision>,
}

impl CallPool {
    /// Keeps what a finished call leaves, over what this holds: the larger
    /// register stack (a reentrant call took this one's and gives back its
    /// own), and the newest closure decisions.
    pub(crate) fn keep(&mut self, newer: CallPool) {
        if self.stack.capacity() < newer.stack.capacity() {
            self.stack = newer.stack;
        }
        self.learnt = newer.learnt;
    }
}

impl<'s> Interp<'s> {
    pub(crate) fn new(shared: &'s Arc<Shared>) -> Self {
        Self::starting_with(shared, RegisterStack::default(), Learnt::default())
    }

    /// An interpreter that reuses `stack` and starts out knowing `learnt`.
    fn starting_with(shared: &'s Arc<Shared>, stack: RegisterStack, learnt: Learnt) -> Self {
        let limits: &'s crate::interrupt::Limits = &shared.limits;
        Self {
            shared,
            module: None,
            native_type_args: Vec::new(),
            thread_started_at: None,
            depth: inherited_depth(),
            max_call_depth: shared.max_call_depth,
            interrupted: limits.interrupted(),
            budgeted: limits.is_budgeted(),
            try_trail: Vec::new(),
            stack,
            code_cache: DefCache::new(),
            decorated_cache: DefCache::new(),
            field_cache: RefCell::new(DefCache::new()),
            field_type_cache: RefCell::new(DefCache::new()),
            layout_cache: RefCell::new(DefCache::new()),
            ctor_facts_cache: RefCell::new(DefCache::new()),
            #[cfg(feature = "jit")]
            jit_cache: DefCache::new(),
            #[cfg(feature = "jit")]
            jit_counts: std::collections::HashMap::new(),
            #[cfg(feature = "jit")]
            closure_jit: learnt.closure_jit,
            #[cfg(feature = "jit")]
            list_push: std::cell::Cell::new(None),
            #[cfg(feature = "jit")]
            loop_rounds_left: loop_jit::ROUNDS_PER_COUNT,
            #[cfg(feature = "jit")]
            loop_rounds_awaited: loop_jit::ROUNDS_PER_COUNT,
            #[cfg(feature = "jit")]
            loop_heat: std::collections::HashMap::new(),
            #[cfg(feature = "jit")]
            running_loops: running_loop::RunningLoops::new(),
            method_cache: learnt.method_cache,
            native_fns: learnt.native_fns,
        }
    }

    /// Like [`new`](Self::new) but seeded with a register stack to reuse, so
    /// repeated out-of-band calls share its chunks (see `SharedHandle::call_closure`).
    pub(crate) fn new_pooled(shared: &'s Arc<Shared>, pool: CallPool) -> Self {
        let learnt = match pool.learnt {
            Some((vm, learnt)) if std::ptr::eq(vm.as_ptr(), Arc::as_ptr(shared)) => learnt,
            Some(_) | None => Learnt::default(),
        };
        Self::starting_with(shared, pool.stack, learnt)
    }

    /// Takes back the state a later call on this thread can reuse.
    pub(crate) fn into_pool(self) -> CallPool {
        let learnt = Learnt {
            method_cache: self.method_cache,
            native_fns: self.native_fns,
            #[cfg(feature = "jit")]
            closure_jit: self.closure_jit,
        };
        CallPool {
            stack: self.stack,
            learnt: Some((Arc::downgrade(self.shared), learnt)),
        }
    }

    /// The lowered code for `def`, via a small cache over `shared.code`. It
    /// is borrowed from `shared` for the interpreter's whole life, so a call
    /// holds it without counting a reference.
    fn code(&mut self, def: DefId) -> RunResult<&'s Function> {
        if let Some(&function) = self.code_cache.get(def) {
            return Ok(function);
        }
        let shared: &'s Shared = self.shared;
        let function = shared.code_ref(def)?;
        self.code_cache.insert(def, function);
        Ok(function)
    }

    /// The facts about the struct or variant `ctor`, through a small cache
    /// over the shared table.
    #[inline]
    pub(crate) fn ctor_facts(&self, ctor: DefId) -> &'s CtorFacts {
        if let Some(&facts) = self.ctor_facts_cache.borrow().get(ctor) {
            return facts;
        }
        let shared: &'s Shared = self.shared;
        let facts = shared.ctor_facts(ctor);
        self.ctor_facts_cache.borrow_mut().insert(ctor, facts);
        facts
    }

    /// Runs `inspect` on the names of the fields of struct/variant `ctor`,
    /// in declaration order, through a per-ctor cache over `shared.items`.
    /// `None` means `ctor` has positional (tuple) fields: index it by number
    /// instead. A repeat for the same `ctor` neither locks nor allocates.
    pub(crate) fn with_named_fields<R>(
        &self,
        ctor: DefId,
        inspect: impl FnOnce(Option<&[Symbol]>) -> R,
    ) -> R {
        if let Some(names) = self.field_cache.borrow().get(ctor) {
            return inspect(names.as_deref());
        }
        let names: FieldLayout = self.shared.field_names(ctor).map(Rc::from);
        let result = inspect(names.as_deref());
        self.field_cache.borrow_mut().insert(ctor, names);
        result
    }

    /// Coerce `value` to the declared type of field `index` of `ctor` (as a
    /// struct literal checks its fields), via a per-ctor cache of the field
    /// types so repeated writes skip re-deriving the type and re-taking
    /// the `items`/`program` locks. Returns the value unchanged when the field
    /// has no concrete declared type.
    pub(crate) fn coerce_field(&self, ctor: DefId, index: usize, value: Value) -> RunResult<Value> {
        let cached = self.field_type_cache.borrow().get(ctor).cloned();
        let types = match cached {
            Some(types) => types,
            None => {
                let types: FieldTypes = self.shared.field_types(ctor).into();
                self.field_type_cache
                    .borrow_mut()
                    .insert(ctor, Rc::clone(&types));
                types
            }
        };
        match types.get(index) {
            Some(Some(ty)) if crate::types::is_exact_number(&value, ty) => Ok(value),
            Some(Some(ty)) => Ok(self.strict_check_type(&value, ty)?.unwrap_or(value)),
            _ => Ok(value),
        }
    }

    /// The layout of the struct `def`, via a small cache over the program's
    /// table.
    pub(crate) fn struct_layout(&self, def: DefId) -> RunResult<Layout> {
        if let Some(layout) = self.layout_cache.borrow().get(def) {
            return Ok(layout.clone());
        }
        let layout = self.shared.struct_layout(self, def)?;
        self.layout_cache.borrow_mut().insert(def, layout.clone());
        Ok(layout)
    }

    /// `reg.field = value`, mutating the struct in place in its register (see
    /// [`set_field_of`](Self::set_field_of)). The lowerer emits `dst == base`
    /// (this path) only when the assignment target is a local.
    fn set_field_in_place(
        &self,
        frame: &mut Frame<'_>,
        reg: Reg,
        field: Symbol,
        slot: &FieldSlot,
        value: Value,
    ) -> RunResult<()> {
        self.set_field_of(frame.get_mut(reg), field, slot, value)
    }

    /// `target.field = value`, mutating the struct in place when it is
    /// uniquely owned: `Arc::make_mut` deep-clones the `Adt` only when it is
    /// shared (e.g. after `let q = p`), so value semantics are preserved. Any
    /// non-struct value falls back to the copying `set_field`. `slot` is the
    /// assignment's own cache of where the field is. On an error `target` is
    /// as it was.
    #[inline]
    pub(crate) fn set_field_of(
        &self,
        target: &mut Value,
        field: Symbol,
        slot: &FieldSlot,
        value: Value,
    ) -> RunResult<()> {
        // Resolve ctor + index from the instruction's cache when it was
        // filled for this type.
        let resolved = if let Value::Adt(adt) = &*target {
            slot.index_for(adt.ctor)
                .filter(|&index| index < adt.fields.len())
                .or_else(|| {
                    let index = self.adt_field_index(adt.ctor, field, adt.fields.len())?;
                    slot.remember(adt.ctor, index);
                    Some(index)
                })
                .map(|index| (adt.ctor, index))
                .ok_or(())
        } else {
            Err(())
        };
        let (ctor, index) = match resolved {
            Ok(ci) => ci,
            // Not a struct, or no such field: the copying path produces the
            // right value (for a record/tuple) or the right error.
            Err(()) => {
                *target = self.set_field(target, field, value)?;
                return Ok(());
            }
        };
        let value = self.coerce_field(ctor, index, value)?;
        if let Value::Adt(adt) = target {
            Arc::make_mut(adt).fields[index] = value;
        }
        Ok(())
    }

    /// Records a `?` early-return at `span` in the current frame. A new
    /// propagation (one not continuing to unwind to a shallower frame)
    /// clears the trail first.
    fn record_try(&mut self, span: Span) {
        if !self.shared.tracing() {
            return;
        }
        if self
            .try_trail
            .last()
            .is_some_and(|&(depth, _)| self.depth >= depth)
        {
            self.try_trail.clear();
        }
        self.try_trail.push((self.depth, span));
    }

    /// The trail of `?` locations as human-readable notes, outermost last.
    pub(crate) fn try_trace(&self) -> Vec<String> {
        let program = self.shared.program();
        let source_map = &program.krate.source_map;
        self.try_trail
            .iter()
            .map(|&(_, span)| format!("propagated with `?` at {}", source_map.describe_pos(span)))
            .collect()
    }

    /// The runtime error an `Err(..)` returned to the host stands for, with
    /// the `?` trace. `message` words it, given what the `Err` holds as text.
    pub(crate) fn returned_error(
        &mut self,
        returned: &Value,
        message: impl FnOnce(&str) -> String,
    ) -> Option<RuntimeError> {
        let Value::Adt(adt) = returned else {
            return None;
        };
        if adt.ctor != self.shared.lang.err {
            return None;
        }
        let held = adt.fields.first().cloned().unwrap_or(Value::Unit);
        let error = RuntimeError::new(message(&self.display_value(&held)));
        Some(
            self.try_trace()
                .into_iter()
                .fold(error, RuntimeError::with_note),
        )
    }

    /// Calls the function `def` written in Xur.
    pub(crate) fn call_fn(
        &mut self,
        def: DefId,
        args: &[Value],
        type_args: Vec<TypeRef>,
    ) -> RunResult<Value> {
        let function = self.code(def)?;
        // JIT dispatch: an opted-in function runs its compiled code if the JIT
        // could compile it; otherwise (and for generic calls) it interprets.
        #[cfg(feature = "jit")]
        if type_args.is_empty()
            && let Some(compiled) = self.jit_decide(def)
        {
            let (result, window) = self.run_compiled(&compiled, function, args);
            if let Some(window) = window {
                self.stack.pop(window);
            }
            return result;
        }
        let (result, window) = self.run(function, args, type_args);
        if let Some(window) = window {
            self.stack.pop(window);
        }
        result
    }

    /// Decides whether to run `def` as compiled code, driving adaptive JIT.
    ///
    /// `Some(compiled)` runs native; `None` interprets. A hot or recursive call
    /// hits `jit_cache`. An un-annotated function is counted and
    /// compiled once it crosses the hotness threshold; `#[jit(always|eager)]`
    /// compiles immediately, while `#[jit(never)]` and `XUR_JIT=off` never
    /// auto-compile.
    #[cfg(feature = "jit")]
    fn jit_decide(&mut self, def: DefId) -> Option<Arc<xur_jit::CompiledFn>> {
        // 0. `#![disable_jit]` on the entrypoint turns the JIT off for the whole
        //    program, overriding even an explicit `#[jit(always|eager)]`.
        if self.shared.jit_switches.is_off() {
            return None;
        }
        let call_threshold = self.shared.jit_switches.call_threshold();
        // 1. Decided and called recently: the fast path for tight loops and
        //    recursion (no shared locks, no counting).
        if let Some(decision) = self.jit_cache.get(def) {
            return decision.clone();
        }
        // 2. Already counting this function: bump the count, and compile only
        //    once it gets hot. Purely local until then.
        use std::sync::atomic::Ordering;
        let counting_hot = self
            .jit_counts
            .get(&def)
            .map(|count| count.fetch_add(1, Ordering::Relaxed) + 1 >= call_threshold);
        match counting_hot {
            Some(false) => return None, // still warming up; interpret
            Some(true) => return self.jit_hot(def, call_threshold),
            None => {} // not counting yet — first time seen this run
        }
        // 3. First encounter. A decision already in the shared table (e.g. the
        //    function was compiled as part of another's group) wins; otherwise
        //    the `#[jit]` attribute decides, or adaptive counting begins.
        if let Some(decided) = self.shared.jit_decided(def) {
            self.jit_cache.insert(def, decided.clone());
            return decided;
        }
        match self.shared.jit_level(def) {
            Some(JitLevel::Always | JitLevel::Eager) => {
                let compiled = self.shared.jit_compiled(def);
                self.jit_cache.insert(def, compiled.clone());
                compiled
            }
            Some(JitLevel::Never) => {
                self.shared.jit_mark_interpret(def);
                self.jit_cache.insert(def, None);
                None
            }
            None if self.shared.jit_switches.is_adaptive() => {
                // Other interpreters of this VM may have counted it already.
                let count = self.shared.jit_call_counter(def);
                let hot = count.fetch_add(1, Ordering::Relaxed) + 1 >= call_threshold;
                self.jit_counts.insert(def, count);
                if hot {
                    return self.jit_hot(def, call_threshold);
                }
                None // this call interprets
            }
            None => {
                self.shared.jit_mark_interpret(def);
                self.jit_cache.insert(def, None);
                None
            }
        }
    }

    /// The decision for `def`, which this interpreter is counting and has
    /// just found hot. Usually it is settled here, by compiling the function
    /// now. When the VM compiles on a thread of its own it may still be in
    /// progress: this call is then interpreted, and the count is set back a
    /// little so the function is asked about again a few calls on.
    #[cfg(feature = "jit")]
    fn jit_hot(&mut self, def: DefId, call_threshold: u32) -> Option<Arc<xur_jit::CompiledFn>> {
        /// Calls of a function between two looks at whether its compile on
        /// the VM's compile thread has finished.
        const CALLS_BETWEEN_CHECKS: u32 = 8;

        match self.shared.jit_compiled_when_hot(def) {
            Some(decision) => {
                self.jit_counts.remove(&def);
                self.jit_cache.insert(def, decision.clone());
                decision
            }
            None => {
                if let Some(count) = self.jit_counts.get(&def) {
                    count.store(
                        call_threshold.saturating_sub(CALLS_BETWEEN_CHECKS),
                        std::sync::atomic::Ordering::Relaxed,
                    );
                }
                None
            }
        }
    }

    /// Runs a JIT-compiled function: after the [call
    /// prologue](Self::enter_function), opens its registers with `args`
    /// exactly as [`Interp::run`] does, then runs the compiled code in them.
    /// The window is returned open, for the caller to close; there is none
    /// if the prologue refused the call.
    #[cfg(feature = "jit")]
    fn run_compiled(
        &mut self,
        compiled: &xur_jit::CompiledFn,
        function: &Function,
        args: &[Value],
    ) -> (RunResult<Value>, Option<Window>) {
        let caller = match self.enter_function(function, args.len()) {
            Ok(caller) => caller,
            Err(error) => return (Err(error), None),
        };
        let mut type_args = Vec::new();
        let regs = match self.check_generic_call(function, args, &mut type_args) {
            Ok(Some(checked)) => self.open_registers(function, &[], &checked),
            Ok(None) => self.open_registers(function, &[], args),
            Err(error) => {
                self.leave_function(caller);
                return (Err(error), None);
            }
        };
        let (result, window) = self.run_compiled_in_window(compiled, function, regs, type_args);
        self.leave_function(caller);
        (result, Some(window))
    }

    /// Runs the compiled code of `function` in `regs`, which already hold its
    /// captures and arguments: calls the native entry point, which fills the
    /// result slot via runtime helpers. The call prologue has run. The window
    /// is returned open, for the caller to close.
    #[cfg(feature = "jit")]
    fn run_compiled_in_window(
        &mut self,
        compiled: &xur_jit::CompiledFn,
        function: &Function,
        regs: Window,
        type_args: Vec<TypeRef>,
    ) -> (RunResult<Value>, Window) {
        // The recursion-depth guard lives in the compiled code itself (each
        // inner function counts itself in and out), so it covers
        // native-to-native recursion too; this doesn't guard.
        let mut frame = Frame {
            function,
            regs,
            type_args,
        };
        let mut out: std::mem::MaybeUninit<RunResult<Value>> = std::mem::MaybeUninit::uninit();
        let entry = compiled.entry();
        // SAFETY: `entry` is JIT-compiled code with the agreed ABI: it writes a
        // complete `RunResult<Value>` through `out` before returning, using the
        // `Interp` and `Frame` pointers (both of which outlive this call) only
        // through the registered runtime helpers.
        unsafe {
            entry(
                std::ptr::from_mut(self).cast(),
                std::ptr::from_mut(&mut frame).cast(),
                out.as_mut_ptr().cast(),
            );
        }
        // SAFETY: the compiled code initialized `out` on every path.
        let result = unsafe { out.assume_init() };
        // A panic under a helper waited for the compiled code to return;
        // from here it unwinds as it would have from the interpreter.
        if let Some(panic) = jit_abi::take_panic() {
            drop(result);
            drop(frame);
            std::panic::resume_unwind(panic);
        }
        (result, frame.regs)
    }

    /// Opens a window for a call of `function`, with `captures` and then
    /// `args` in its first registers.
    #[inline]
    fn open_registers(
        &mut self,
        function: &Function,
        captures: &[Value],
        args: &[Value],
    ) -> Window {
        let mut regs = self.stack.push(function.registers as usize);
        regs.as_mut_slice()
            .iter_mut()
            .zip(captures.iter().chain(args))
            .for_each(|(reg, value)| *reg = value.clone());
        regs
    }

    /// What every call of a function written in Xur does before its body
    /// runs, interpreted or compiled: checks the number of arguments, and
    /// makes the function's module the current one, which a relative
    /// `std::import` in the body starts from. Returns what
    /// [`leave_function`](Self::leave_function) restores once the body has
    /// run.
    #[inline]
    pub(crate) fn enter_function(
        &mut self,
        function: &Function,
        arg_count: usize,
    ) -> RunResult<CallerState> {
        if arg_count != function.params as usize {
            return Err(wrong_arg_count(function, arg_count));
        }
        Ok(CallerState {
            module: self.module.replace(function.module),
        })
    }

    /// Restores the caller's state after the body of a call that
    /// [`enter_function`](Self::enter_function) admitted.
    #[inline]
    pub(crate) fn leave_function(&mut self, caller: CallerState) {
        self.module = caller.module;
    }

    /// Calls `closure` with `args`.
    ///
    /// The call works on a copy of the captured values, and a closure that
    /// assigns any of them has the copies stored back when it returns. So
    /// while a call is running, another call of the same closure (from the
    /// closure itself, or from another thread) starts from the values of
    /// before it, and of two overlapping calls the one that returns last
    /// decides what the captures hold.
    pub(crate) fn call_closure(&mut self, closure: &Closure, args: &[Value]) -> RunResult<Value> {
        let function = closure
            .code
            .downcast_ref::<Function>()
            .ok_or_else(|| RuntimeError::new("this closure was created by another engine"))?;
        let caller = self.enter_function(function, args.len())?;
        let mut type_args = closure.type_args.clone();
        let checked_args = match self.check_generic_call(function, args, &mut type_args) {
            Ok(checked_args) => checked_args,
            Err(error) => {
                self.leave_function(caller);
                return Err(error);
            }
        };
        let args = checked_args.as_deref().unwrap_or(args);
        // The captures are copied straight into the registers, and unlocked
        // before the body runs: it may call the closure again.
        let captures = lock(&closure.captures);
        let num_captures = captures.len();
        // A hot closure runs as compiled code, with its captures then its
        // arguments as inputs.
        #[cfg(feature = "jit")]
        let (compiled, regs) = {
            use closure_jit::KnownDecision;
            let known = if type_args.is_empty() {
                self.closure_jit_known(function, &captures, args)
            } else {
                KnownDecision::Decided(None)
            };
            match known {
                KnownDecision::Decided(compiled) => {
                    let regs = self.open_registers(function, &captures, args);
                    drop(captures);
                    (compiled, regs)
                }
                // This may compile the closure: other threads can call it
                // meanwhile. The code is chosen for these values, so the call
                // runs on them.
                KnownDecision::Unknown => {
                    let copied = captures.clone();
                    drop(captures);
                    let compiled = Arc::clone(&closure.code)
                        .downcast::<Function>()
                        .ok()
                        .and_then(|body| self.closure_jit_decide(&body, &copied, args));
                    (compiled, self.open_registers(function, &copied, args))
                }
            }
        };
        #[cfg(feature = "jit")]
        let (result, mut window) = match compiled {
            Some(compiled) => self.run_compiled_in_window(&compiled, function, regs, type_args),
            None => self.run_in_window(function, regs, type_args),
        };
        #[cfg(not(feature = "jit"))]
        let (result, mut window) = {
            let regs = self.open_registers(function, &captures, args);
            drop(captures);
            self.run_in_window(function, regs, type_args)
        };
        self.leave_function(caller);
        // Compiled code that assigns a capture stores it back into the
        // frame, so this serves both.
        if function.assigns_captures {
            let mut captures = lock(&closure.captures);
            for (capture, reg) in captures
                .iter_mut()
                .zip(&mut window.as_mut_slice()[..num_captures])
            {
                *capture = std::mem::replace(reg, Value::Unit);
            }
        }
        self.stack.pop(window);
        result
    }

    /// The value of the constant `def`, computed on first use.
    pub(crate) fn constant(&mut self, def: DefId) -> RunResult<Value> {
        if let Some(value) = lock(&self.shared.consts).get(&def) {
            return Ok(value.clone());
        }
        let value = self.call_fn(def, &[], Vec::new())?;
        lock(&self.shared.consts).insert(def, value.clone());
        Ok(value)
    }

    /// The value a `Def` instruction loads: the function (decorated, if it has
    /// decorators), constructor, constant (computed on first use), module or
    /// native function `def` names.
    pub(crate) fn def_value(&mut self, def: DefRef) -> RunResult<Value> {
        Ok(match def {
            DefRef::Fn(def) => self.maybe_decorated(def)?,
            DefRef::Ctor(def) => Value::Ctor(def),
            DefRef::Const(def) => self.constant(def)?,
            DefRef::Module(def) => Value::Module(def),
            DefRef::Native(id) => Value::NativeFn(id),
        })
    }

    /// Returns the function value for `def`, applying decorators if present.
    pub(crate) fn maybe_decorated(&mut self, def: DefId) -> RunResult<Value> {
        if let Some(value) = self.decorated_cache.get(def) {
            return Ok(value.clone());
        }
        if let Some(value) = lock(&self.shared.decorated).get(&def) {
            self.decorated_cache.insert(def, value.clone());
            return Ok(value.clone());
        }
        let function = self.code(def)?;
        if function.decorators.is_empty() {
            // The common no-decorator result is just `Value::Fn(def)`; cache it
            // (both globally and in the one-entry cache) so later `Def`s of this
            // function skip the Mutex + lookup entirely.
            let value = Value::Fn(def);
            lock(&self.shared.decorated).insert(def, value.clone());
            self.decorated_cache.insert(def, value.clone());
            return Ok(value);
        }
        let mut value = Value::Fn(def);
        for decorator in &function.decorators {
            let decorator_value = match decorator.def {
                DefRef::Fn(d) => self.maybe_decorated(d)?,
                DefRef::Const(d) => self.constant(d)?,
                DefRef::Native(id) => Value::NativeFn(id),
                _ => return Err(RuntimeError::new("decorator must be a function")),
            };
            let args: Vec<Value> = decorator.args.iter().map(constant_to_value).collect();
            if args.is_empty() {
                value = self.call_value(&decorator_value, &[value], Vec::new(), function.span)?;
            } else {
                let factory =
                    self.call_value(&decorator_value, &args, Vec::new(), function.span)?;
                value = self.call_value(&factory, &[value], Vec::new(), function.span)?;
            }
        }
        lock(&self.shared.decorated).insert(def, value.clone());
        Ok(value)
    }

    /// Interprets `function` with `args`. The window of its registers is
    /// returned open, for the caller to close; there is none if the call was
    /// refused before the body ran.
    fn run(
        &mut self,
        function: &Function,
        args: &[Value],
        mut type_args: Vec<TypeRef>,
    ) -> (RunResult<Value>, Option<Window>) {
        let caller = match self.enter_function(function, args.len()) {
            Ok(caller) => caller,
            Err(error) => return (Err(error), None),
        };
        let regs = match self.check_generic_call(function, args, &mut type_args) {
            Ok(Some(checked)) => self.open_registers(function, &[], &checked),
            Ok(None) => self.open_registers(function, &[], args),
            Err(error) => {
                self.leave_function(caller);
                return (Err(error), None);
            }
        };
        let (result, window) = self.run_in_window(function, regs, type_args);
        self.leave_function(caller);
        (result, Some(window))
    }

    /// Checks a call of a generic `function`: its type arguments, inferred
    /// from `args` where missing. The arguments may be converted by the
    /// check, so they come back as `Some`; for a function without type
    /// parameters it is `None`, and `args` are used as given.
    fn check_generic_call(
        &mut self,
        function: &Function,
        args: &[Value],
        type_args: &mut Vec<TypeRef>,
    ) -> RunResult<Option<Vec<Value>>> {
        if function.type_params.is_empty() {
            return Ok(None);
        }
        if type_args.len() < function.type_params.len() {
            self.infer_type_args(function, args, type_args);
        }
        for (i, required) in function.type_param_required.iter().enumerate() {
            if *required {
                let is_concrete = type_args.get(i).is_some_and(|t| t.def.is_some());
                if !is_concrete {
                    return Err(RuntimeError::of_kind(
                        RuntimeErrorKind::Type,
                        format!(
                            "`{}` requires an explicit type for `{}`",
                            function.name, function.type_params[i],
                        ),
                    ));
                }
            }
        }
        let mut owned = args.to_vec();
        self.check_generic_args(function, &mut owned, type_args)?;
        Ok(Some(owned))
    }

    /// Runs the body of `function` in `regs`, which already hold its
    /// captures and arguments, guarding the call depth. The call prologue
    /// has run. The window is returned open, for the caller to close.
    fn run_in_window(
        &mut self,
        function: &Function,
        regs: Window,
        type_args: Vec<TypeRef>,
    ) -> (RunResult<Value>, Window) {
        if let Err(error) = self.poll_interrupt() {
            return (Err(error), regs);
        }
        if self.depth >= self.max_call_depth {
            return (Err(depth_exceeded(self.max_call_depth)), regs);
        }
        self.depth += 1;
        let mut frame = Frame {
            function,
            regs,
            type_args,
        };
        let result = self.run_frame(&mut frame);
        self.depth -= 1;
        (result, frame.regs)
    }

    /// Calls the function `def` with the values of the caller's registers
    /// `args`, cloning each straight into the callee's registers. A generic
    /// callee or a wrong number of arguments take `call_fn`.
    fn call_fn_from_frame(
        &mut self,
        def: DefId,
        caller: &Frame<'_>,
        args: &[Reg],
    ) -> RunResult<Value> {
        self.call_fn_with_leading(def, caller, None, args)
    }

    /// Calls the method `def` on the caller's register `receiver`, with the
    /// caller's registers `args`: the receiver is the first parameter, so this
    /// is [`call_fn_from_frame`](Self::call_fn_from_frame) with one more
    /// register in front.
    fn call_fn_from_registers(
        &mut self,
        def: DefId,
        caller: &Frame<'_>,
        receiver: Reg,
        args: &[Reg],
    ) -> RunResult<Value> {
        self.call_fn_with_leading(def, caller, Some(receiver), args)
    }

    /// Calls `def` with the caller's register `leading` (if any) followed by
    /// its registers `args`, cloning each straight into the callee's
    /// registers, whether its code is interpreted or compiled. A generic
    /// callee or a wrong number of arguments take `call_fn`.
    #[inline]
    fn call_fn_with_leading(
        &mut self,
        def: DefId,
        caller: &Frame<'_>,
        leading: Option<Reg>,
        args: &[Reg],
    ) -> RunResult<Value> {
        let registers = || leading.into_iter().chain(args.iter().copied());
        let count = usize::from(leading.is_some()) + args.len();
        let function = self.code(def)?;
        if !function.type_params.is_empty() || count != function.params as usize {
            let values: Vec<Value> = registers().map(|reg| caller.get(reg).clone()).collect();
            return self.call_fn(def, &values, Vec::new());
        }
        #[cfg(feature = "jit")]
        let compiled = self.jit_decide(def);
        let caller_state = self.enter_function(function, count)?;
        let mut regs = self.stack.push(function.registers as usize);
        // The leading register into the first slot, then the rest as a plain
        // slice-to-slice copy: the static-call path stays a simple loop.
        let mut slots = regs.as_mut_slice();
        if let Some(reg) = leading {
            slots[0] = caller.get(reg).clone();
            slots = &mut slots[1..];
        }
        for (slot, &reg) in slots.iter_mut().zip(args) {
            *slot = caller.get(reg).clone();
        }
        #[cfg(feature = "jit")]
        let (result, window) = match compiled {
            Some(compiled) => self.run_compiled_in_window(&compiled, function, regs, Vec::new()),
            None => self.run_in_window(function, regs, Vec::new()),
        };
        #[cfg(not(feature = "jit"))]
        let (result, window) = self.run_in_window(function, regs, Vec::new());
        self.leave_function(caller_state);
        self.stack.pop(window);
        result
    }

    /// Calls the native function `id` on the caller's register `receiver`,
    /// with its registers `args`. The arguments are cloned into a window on
    /// the register stack rather than a heap `Vec`; a native that calls back
    /// into Xur opens its windows above this one and closes them before it
    /// returns, so this window is still the top one to close.
    fn call_native_from_registers(
        &mut self,
        id: NativeFnId,
        caller: &Frame<'_>,
        receiver: Reg,
        args: &[Reg],
        type_args: Vec<TypeRef>,
        span: Span,
    ) -> RunResult<Value> {
        let mut window = self.stack.push(1 + args.len());
        let registers = std::iter::once(receiver).chain(args.iter().copied());
        for (slot, reg) in window.as_mut_slice().iter_mut().zip(registers) {
            *slot = caller.get(reg).clone();
        }
        let result = self.call_native(id, window.as_mut_slice(), type_args, span);
        self.stack.pop(window);
        result
    }

    fn infer_type_args(&self, function: &Function, args: &[Value], type_args: &mut Vec<TypeRef>) {
        type_args.resize(function.type_params.len(), TypeRef::named("_"));
        for (i, arg) in args.iter().enumerate() {
            if let Some(tp_index) = function.param_type_params.get(i).copied().flatten() {
                let idx = tp_index as usize;
                if idx < type_args.len()
                    && type_args[idx].def.is_none()
                    && !type_args[idx].is_record()
                    && let Some(tr) = self.type_ref_of(arg)
                {
                    type_args[idx] = tr;
                }
            }
        }
    }

    fn check_generic_args(
        &self,
        function: &Function,
        args: &mut [Value],
        type_args: &[TypeRef],
    ) -> RunResult<()> {
        for (i, arg) in args.iter_mut().enumerate() {
            let Some(tp_index) = function.param_type_params.get(i).copied().flatten() else {
                continue;
            };
            let idx = tp_index as usize;
            let Some(expected) = type_args.get(idx) else {
                continue;
            };
            if expected.is_record() {
                *arg = self.value_to_record(arg)?;
                continue;
            }
            let Some(expected_def) = expected.def else {
                continue;
            };
            let program = self.shared.program();
            let name = program.resolutions().def_path(expected_def);
            let ty = xur_bytecode::RtType::Adt {
                def: expected_def,
                name,
                args: Vec::new(),
            };
            match self.check_type(arg, &ty) {
                Ok(Some(coerced)) => *arg = coerced,
                Ok(None) => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    pub(crate) fn value_to_record(&self, value: &Value) -> RunResult<Value> {
        match value {
            Value::Record(_) => Ok(value.clone()),
            Value::Adt(adt) => {
                let names = self.shared.field_names(adt.ctor).unwrap_or_default();
                let fields: Vec<_> = names.into_iter().zip(adt.fields.iter().cloned()).collect();
                Ok(Value::record(Record::new(fields)))
            }
            // A reflected type held natively still offers its fields as a record.
            Value::Native(object) => {
                match xur_runtime::convert::native_object_to_record(self, object)? {
                    Some(record) => Ok(Value::record(record)),
                    None => Err(RuntimeError::new(format!(
                        "cannot coerce {} to a record",
                        self.describe_type(value),
                    ))),
                }
            }
            Value::NativeEnum(ne) => Ok(Value::record(Record {
                ty: Some(ne.object.ty),
                variant: Some(ne.variant),
                fields: ne.fields.clone(),
            })),
            _ => Err(RuntimeError::new(format!(
                "cannot coerce {} to a record",
                self.describe_type(value),
            ))),
        }
    }

    fn type_ref_of(&self, value: &Value) -> Option<TypeRef> {
        match value {
            Value::Adt(adt) => {
                let def = self.ctor_facts(adt.ctor).ty;
                let program = self.shared.program();
                let name = program.resolutions().definitions().get(def).name;
                Some(TypeRef {
                    name: name.to_string(),
                    def: Some(def),
                    ty: None,
                })
            }
            Value::Native(object) => {
                let name = self.shared.registry.type_name(object.ty);
                Some(TypeRef {
                    name: name.to_owned(),
                    def: None,
                    ty: None,
                })
            }
            Value::NativeEnum(ne) => {
                let name = self.shared.registry.type_name(ne.object.ty);
                Some(TypeRef {
                    name: name.to_owned(),
                    def: None,
                    ty: None,
                })
            }
            _ => None,
        }
    }
}

impl Interp<'_> {
    /// Fails if the program has been asked to stop.
    #[inline(always)]
    pub(super) fn poll_interrupt(&self) -> RunResult<()> {
        if self.interrupted.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(crate::interrupt::interrupted());
        }
        Ok(())
    }

    /// Charges `count` instructions to the program's budget, if it has one.
    #[inline(always)]
    pub(super) fn charge_instructions(&self, count: usize) -> RunResult<()> {
        if self.budgeted {
            return self.shared.limits.charge(count as u64);
        }
        Ok(())
    }

    /// Runs `native_call`, a call out to native code, with this
    /// interpreter's call depth published for the interpreters that the
    /// native code's callbacks run in.
    #[inline]
    pub(crate) fn while_in_native<R>(&mut self, native_call: impl FnOnce(&mut Self) -> R) -> R {
        let outer = NATIVE_CALLER_DEPTH.replace(self.depth);
        let result = native_call(self);
        NATIVE_CALLER_DEPTH.set(outer);
        result
    }
}
