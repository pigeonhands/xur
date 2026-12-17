//! Executing bytecode.

use std::cell::{Cell, RefCell};
use std::sync::{Arc, Mutex};

use xur_bytecode::{
    Constant, DefRef, Function, InstKind, RecordFields, Reg, RtType, Terminator, TypeArg,
};
#[cfg(feature = "jit")]
use xur_runtime::JitLevel;

use crate::method_cache::{MethodCache, NativeFns};
use crate::records::RecordArgs;
use xur_resolve::{DefId, DefKind, ModuleIdx, Res};
use xur_runtime::{
    Closure, Range, Record, RunResult, RuntimeError, TypeRef, Value, ValueIter, lock,
};
use xur_span::{Span, Symbol};

use crate::Shared;

/// Counts calls that ran JIT-compiled code, so tests can tell native execution
/// from interpreter fallback.
#[cfg(all(test, feature = "jit"))]
pub(crate) static JIT_RUNS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// How deeply calls may nest before the program is stopped, rather than
/// overflowing the interpreter's own stack.
const MAX_DEPTH: usize = 10_000;

/// A cached named-field layout for one struct/variant: its `DefId` and its
/// fields as a `&'static` slice (`None` = a positional/tuple ctor, indexed by
/// number instead). `&'static` because module ASTs live for the process.
type FieldLayout = (DefId, Option<&'static [xur_ast::FieldDef]>);

/// A cached set of declared field types for one struct/variant: its `DefId`
/// and one resolved type per field in declaration order (`None` where the
/// field's type is absent or non-concrete, i.e. not checked on assignment).
type FieldTypes = (DefId, Box<[Option<RtType>]>);

/// One thread's interpreter.
pub(crate) struct Interp<'s> {
    pub(crate) shared: &'s Arc<Shared>,
    /// The module of the function running, for module-relative imports.
    pub(crate) module: Option<ModuleIdx>,
    /// The type arguments of the native function being called.
    pub(crate) native_type_args: Vec<TypeRef>,
    depth: usize,
    /// The `?` locations an in-flight error has propagated through, with the
    /// call depth each fired at, innermost first. Only recorded while the
    /// program's tracing is on; read if an error reaches `main`.
    try_trail: Vec<(usize, Span)>,
    /// Registers from the last completed `run`, so `call_closure` can write
    /// back mutated captures.
    last_regs: Option<Vec<Value>>,
    /// Freed register files, reused across calls instead of allocating a fresh
    /// `Vec` per call. Calls form a LIFO stack on one interpreter, so this
    /// bounds register-file allocations by recursion depth, not call count.
    reg_pool: Vec<Vec<Value>>,
    /// One-entry cache of the most recently looked-up lowered function, so a
    /// hot or recursive call to the same `def` skips the `shared.code`
    /// RwLock + HashMap each time (100% hit for self-recursion / tight loops).
    code_cache: Option<(DefId, Arc<Function>)>,
    /// One-entry cache of the most recent `maybe_decorated` result, to skip the
    /// `decorated` Mutex + HashMap for a repeated `Def` of the same function.
    decorated_cache: Option<(DefId, Value)>,
    /// One-entry cache of the most recent struct/variant's named fields, so
    /// repeated field access to the same type skips the `shared.items` RwLock +
    /// HashMap (100% hit for a tight loop over one struct). The slice is
    /// `&'static` because module ASTs live for the process, so no allocation or
    /// `Arc` is needed. `Some((ctor, None))` records a positional/tuple ctor;
    /// the outer `None` is an empty cache. A `Cell` so the `&self` `set_field`
    /// path can update it too.
    field_cache: Cell<Option<FieldLayout>>,
    /// One-entry cache of the most recent struct/variant's declared field
    /// types, so repeated `p.field = v` on the same type skips re-deriving the
    /// type + the `items`/`program` locks (see `Shared::field_types`). A
    /// `RefCell` because `RtType` is not `Copy`.
    field_type_cache: RefCell<Option<FieldTypes>>,
    /// One-entry cache of the terminal JIT decision for the most recent `def`
    /// (mirrors `code_cache`): `Some(c)` runs native, `None` interprets. A
    /// still-counting function is not cached here. Lets a hot or recursive call
    /// to the same function skip the `Shared` locks in [`Self::jit_decide`].
    #[cfg(feature = "jit")]
    jit_cache: Option<(DefId, Option<Arc<xur_jit::CompiledFn>>)>,
    /// Per-function call counts for functions that have no `#[jit]` attribute,
    /// until one gets hot and is compiled (adaptive JIT). Per-`Interp`, so no
    /// lock on the counting path; a terminal decision moves to `jit_cache` +
    /// the shared `jit_code`.
    #[cfg(feature = "jit")]
    jit_counts: std::collections::HashMap<DefId, u32>,
    /// What `receiver.method()` resolved to, by receiver type and name.
    pub(crate) method_cache: MethodCache,
    /// Native functions already fetched from the registry, by id.
    pub(crate) native_fns: NativeFns,
}

/// The registers of a running function.
struct Frame<'f> {
    function: &'f Function,
    regs: Vec<Value>,
    type_args: Vec<TypeRef>,
}

impl Frame<'_> {
    #[inline]
    fn get(&self, reg: Reg) -> &Value {
        let idx = reg.0 as usize;
        debug_assert!(idx < self.regs.len(), "register r{idx} out of range");
        // SAFETY: the bytecode lowerer sizes `function.registers` to cover every
        // `Reg` it emits, and `regs` is allocated to exactly that length (see
        // `Interp::take_regs` / `run`), so `idx` is always in bounds. Bounds-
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
}

impl<'s> Interp<'s> {
    pub(crate) fn new(shared: &'s Arc<Shared>) -> Self {
        Self {
            shared,
            module: None,
            native_type_args: Vec::new(),
            depth: 0,
            try_trail: Vec::new(),
            last_regs: None,
            reg_pool: Vec::new(),
            code_cache: None,
            decorated_cache: None,
            field_cache: Cell::new(None),
            field_type_cache: RefCell::new(None),
            #[cfg(feature = "jit")]
            jit_cache: None,
            #[cfg(feature = "jit")]
            jit_counts: std::collections::HashMap::new(),
            method_cache: MethodCache::default(),
            native_fns: NativeFns::default(),
        }
    }

    /// Like [`new`](Self::new) but seeded with a register-file pool to reuse, so
    /// repeated out-of-band calls share buffers (see `SharedHandle::call_closure`).
    pub(crate) fn new_pooled(shared: &'s Arc<Shared>, pool: Vec<Vec<Value>>) -> Self {
        let mut interp = Self::new(shared);
        interp.reg_pool = pool;
        interp
    }

    /// Takes back the register-file pool for a later run to reuse.
    pub(crate) fn into_pool(self) -> Vec<Vec<Value>> {
        self.reg_pool
    }

    /// The lowered code for `def`, via a one-entry cache over `shared.code`.
    fn code(&mut self, def: DefId) -> RunResult<Arc<Function>> {
        if let Some((cached, function)) = &self.code_cache
            && *cached == def
        {
            return Ok(Arc::clone(function));
        }
        let function = self.shared.code(def)?;
        self.code_cache = Some((def, Arc::clone(&function)));
        Ok(function)
    }

    /// The named fields of struct/variant `ctor` as a borrowed `'static` slice,
    /// via a one-entry cache over `shared.items`. `None` means `ctor` has
    /// positional (tuple) fields — index it by number instead. Allocates
    /// nothing (unlike [`Shared::field_names`]); callers scan the slice.
    pub(crate) fn named_fields_cached(&self, ctor: DefId) -> Option<&'static [xur_ast::FieldDef]> {
        if let Some((cached, fields)) = self.field_cache.get()
            && cached == ctor
        {
            return fields;
        }
        let fields = self.shared.named_fields_static(ctor);
        self.field_cache.set(Some((ctor, fields)));
        fields
    }

    /// Coerce `value` to the declared type of field `index` of `ctor` (as a
    /// struct literal checks its fields), via a one-entry per-ctor cache of the
    /// field types so repeated writes skip re-deriving the type and re-taking
    /// the `items`/`program` locks. Returns the value unchanged when the field
    /// has no concrete declared type.
    pub(crate) fn coerce_field(&self, ctor: DefId, index: usize, value: Value) -> RunResult<Value> {
        let stale = match &*self.field_type_cache.borrow() {
            Some((cached, _)) => *cached != ctor,
            None => true,
        };
        if stale {
            let types = self.shared.field_types(ctor);
            *self.field_type_cache.borrow_mut() = Some((ctor, types));
        }
        let cache = self.field_type_cache.borrow();
        let types = &cache.as_ref().expect("cache just filled").1;
        match types.get(index) {
            Some(Some(ty)) => Ok(self.strict_check_type(&value, ty)?.unwrap_or(value)),
            _ => Ok(value),
        }
    }

    /// `reg.field = value`, mutating the struct in place in its register when it
    /// is uniquely owned — `Arc::make_mut` deep-clones the `Adt` only when it is
    /// shared (e.g. after `let q = p`), so value semantics are preserved. The
    /// lowerer emits `dst == base` (this path) only when the assignment target
    /// is a local; any non-struct value falls back to the copying `set_field`.
    fn set_field_in_place(
        &self,
        frame: &mut Frame<'_>,
        reg: Reg,
        field: Symbol,
        value: Value,
    ) -> RunResult<()> {
        // Resolve ctor + index under a short shared borrow of the register.
        let resolved = if let Value::Adt(adt) = frame.get(reg) {
            self.adt_field_index(adt.ctor, field, adt.fields.len())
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
                let updated = self.set_field(frame.get(reg), field, value)?;
                frame.set(reg, updated);
                return Ok(());
            }
        };
        let value = self.coerce_field(ctor, index, value)?;
        if let Value::Adt(adt) = frame.get_mut(reg) {
            Arc::make_mut(adt).fields[index] = value;
        }
        Ok(())
    }

    /// A register file of `len` `Unit`s, reused from the pool when possible.
    fn take_regs(&mut self, len: usize) -> Vec<Value> {
        let mut regs = self.reg_pool.pop().unwrap_or_default();
        regs.clear();
        // `resize_with` constructs each `Unit` in place; `resize(.., Unit)`
        // instead clones a template `Value` per slot, which profiled as a hot
        // out-of-line `Value::clone` (the register file is refilled every call).
        regs.resize_with(len, || Value::Unit);
        regs
    }

    /// Return a finished register file to the pool for reuse.
    fn recycle_regs(&mut self, regs: Vec<Value>) {
        // Cap the pool so a deep one-off recursion doesn't hold memory forever.
        if self.reg_pool.len() < 256 {
            self.reg_pool.push(regs);
        }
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
            let result = self.run_compiled(&compiled, &function, args);
            if let Some(regs) = self.last_regs.take() {
                self.recycle_regs(regs);
            }
            return result;
        }
        let result = self.run(&function, Vec::new(), args, type_args);
        if let Some(regs) = self.last_regs.take() {
            self.recycle_regs(regs);
        }
        result
    }

    /// Decides whether to run `def` as compiled code, driving adaptive JIT.
    ///
    /// `Some(compiled)` runs native; `None` interprets. A hot or recursive call
    /// hits the one-entry `jit_cache`. An un-annotated function is counted and
    /// compiled once it crosses the hotness threshold; `#[jit(always|eager)]`
    /// compiles immediately, while `#[jit(never)]` and `XUR_JIT=off` never
    /// auto-compile.
    #[cfg(feature = "jit")]
    fn jit_decide(&mut self, def: DefId) -> Option<Arc<xur_jit::CompiledFn>> {
        /// Calls after which an un-annotated function is compiled.
        const HOTNESS_THRESHOLD: u32 = 100;

        // 1. One-entry terminal-decision cache: the fast path for tight loops
        //    and recursion (no shared locks, no counting).
        if let Some((cached, decision)) = &self.jit_cache
            && *cached == def
        {
            return decision.clone();
        }
        // 2. Already counting this function: bump the count, and compile only
        //    once it gets hot. Purely local until then.
        let counting_hot = self.jit_counts.get_mut(&def).map(|count| {
            *count += 1;
            *count >= HOTNESS_THRESHOLD
        });
        match counting_hot {
            Some(false) => return None, // still warming up; interpret
            Some(true) => {
                self.jit_counts.remove(&def);
                let compiled = self.shared.jit_compiled(def);
                self.jit_cache = Some((def, compiled.clone()));
                return compiled;
            }
            None => {} // not counting yet — first time seen this run
        }
        // 3. First encounter. A decision already in the shared table (e.g. the
        //    function was compiled as part of another's group) wins; otherwise
        //    the `#[jit]` attribute decides, or adaptive counting begins.
        if let Some(decided) = self.shared.jit_decided(def) {
            self.jit_cache = Some((def, decided.clone()));
            return decided;
        }
        match self.shared.jit_level(def) {
            Some(JitLevel::Always | JitLevel::Eager) => {
                let compiled = self.shared.jit_compiled(def);
                self.jit_cache = Some((def, compiled.clone()));
                compiled
            }
            Some(JitLevel::Never) => {
                self.shared.jit_mark_interpret(def);
                self.jit_cache = Some((def, None));
                None
            }
            None if self.shared.adaptive_jit => {
                self.jit_counts.insert(def, 1); // this call interprets
                None
            }
            None => {
                self.shared.jit_mark_interpret(def);
                self.jit_cache = Some((def, None));
                None
            }
        }
    }

    /// Runs a JIT-compiled function: sets up the register file exactly as
    /// [`Interp::run`] does, then calls the native entry point, which fills the
    /// result slot via runtime helpers.
    #[cfg(feature = "jit")]
    fn run_compiled(
        &mut self,
        compiled: &xur_jit::CompiledFn,
        function: &Function,
        args: &[Value],
    ) -> RunResult<Value> {
        #[cfg(test)]
        JIT_RUNS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        // The recursion-depth guard lives in the compiled code itself (the
        // `xur_jit_enter`/`exit` helpers around each inner function), so it
        // covers native-to-native recursion too; `run_compiled` doesn't guard.
        let mut regs = self.take_regs(function.registers as usize);
        for (reg, value) in regs.iter_mut().zip(args.iter().cloned()) {
            *reg = value;
        }
        let mut frame = Frame {
            function,
            regs,
            type_args: Vec::new(),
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
        self.last_regs = Some(frame.regs);
        // SAFETY: the compiled code initialized `out` on every path.
        unsafe { out.assume_init() }
    }

    pub(crate) fn call_closure(&mut self, closure: &Closure, args: &[Value]) -> RunResult<Value> {
        let function = Arc::clone(&closure.code)
            .downcast::<Function>()
            .map_err(|_| RuntimeError::new("this closure was created by another engine"))?;
        let captures = lock(&closure.captures).clone();
        let num_captures = captures.len();
        let result = self.run(&function, captures, args, closure.type_args.clone());
        if let Some(mut frame_regs) = self.last_regs.take() {
            {
                let mut caps = lock(&closure.captures);
                for i in 0..num_captures {
                    caps[i] = std::mem::replace(&mut frame_regs[i], Value::Unit);
                }
            }
            self.recycle_regs(frame_regs);
        }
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

    /// Returns the function value for `def`, applying decorators if present.
    fn maybe_decorated(&mut self, def: DefId) -> RunResult<Value> {
        if let Some((cached, value)) = &self.decorated_cache
            && *cached == def
        {
            return Ok(value.clone());
        }
        if let Some(value) = lock(&self.shared.decorated).get(&def) {
            self.decorated_cache = Some((def, value.clone()));
            return Ok(value.clone());
        }
        let function = self.code(def)?;
        if function.decorators.is_empty() {
            // The common no-decorator result is just `Value::Fn(def)`; cache it
            // (both globally and in the one-entry cache) so later `Def`s of this
            // function skip the Mutex + lookup entirely.
            let value = Value::Fn(def);
            lock(&self.shared.decorated).insert(def, value.clone());
            self.decorated_cache = Some((def, value.clone()));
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

    fn run(
        &mut self,
        function: &Function,
        captures: Vec<Value>,
        args: &[Value],
        mut type_args: Vec<TypeRef>,
    ) -> RunResult<Value> {
        if args.len() != function.params as usize {
            return Err(RuntimeError::new(format!(
                "`{}` takes {} argument(s) but {} were supplied",
                function.name,
                function.params,
                args.len()
            )));
        }
        if !function.type_params.is_empty() {
            if type_args.len() < function.type_params.len() {
                self.infer_type_args(function, args, &mut type_args);
            }
            for (i, required) in function.type_param_required.iter().enumerate() {
                if *required {
                    let is_concrete = type_args.get(i).is_some_and(|t| t.def.is_some());
                    if !is_concrete {
                        return Err(RuntimeError::new(format!(
                            "`{}` requires an explicit type for `{}`",
                            function.name, function.type_params[i],
                        )));
                    }
                }
            }
            let mut owned = args.to_vec();
            self.check_generic_args(function, &mut owned, &type_args)?;
            if self.depth >= MAX_DEPTH {
                return Err(RuntimeError::new(format!(
                    "calls nested more than {MAX_DEPTH} deep; is there infinite recursion?"
                )));
            }
            self.depth += 1;
            let caller_module = self.module.replace(function.module);

            let mut regs = self.take_regs(function.registers as usize);
            for (reg, value) in regs.iter_mut().zip(captures.into_iter().chain(owned)) {
                *reg = value;
            }
            let mut frame = Frame {
                function,
                regs,
                type_args,
            };
            let result = self.run_frame(&mut frame);

            self.last_regs = Some(frame.regs);
            self.module = caller_module;
            self.depth -= 1;
            return result;
        }
        if self.depth >= MAX_DEPTH {
            return Err(RuntimeError::new(format!(
                "calls nested more than {MAX_DEPTH} deep; is there infinite recursion?"
            )));
        }
        self.depth += 1;
        let caller_module = self.module.replace(function.module);

        let mut regs = self.take_regs(function.registers as usize);
        for (reg, value) in regs
            .iter_mut()
            .zip(captures.into_iter().chain(args.iter().cloned()))
        {
            *reg = value;
        }
        let mut frame = Frame {
            function,
            regs,
            type_args,
        };
        let result = self.run_frame(&mut frame);

        self.last_regs = Some(frame.regs);
        self.module = caller_module;
        self.depth -= 1;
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
                let program = self.shared.program();
                let defs = &program.resolutions().defs;
                let def_data = defs.get(adt.ctor);
                let (name, def) = match def_data.kind {
                    DefKind::Variant => {
                        let parent = def_data.parent?;
                        (defs.get(parent).name, parent)
                    }
                    _ => (def_data.name, adt.ctor),
                };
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

    fn run_frame(&mut self, frame: &mut Frame<'_>) -> RunResult<Value> {
        let function = frame.function;
        let mut block = &function.blocks[0];
        loop {
            for inst in &block.insts {
                self.exec(frame, &inst.kind, inst.span)
                    .map_err(|error| error.at(inst.span))?;
            }
            let span = block.term_span;
            let next = match &block.term {
                Terminator::Goto(target) => *target,
                Terminator::Branch {
                    cond,
                    then,
                    otherwise,
                } => match frame.get(*cond) {
                    Value::Bool(true) => *then,
                    Value::Bool(false) => *otherwise,
                    other => {
                        let message = format!("expected a bool condition, found {}", other.kind());
                        return Err(RuntimeError::new(message).at(span));
                    }
                },
                Terminator::BranchCmp {
                    lhs,
                    op,
                    rhs,
                    then,
                    otherwise,
                } => {
                    // The comparison, evaluated inline, without a boolean
                    // register. Reuses `binary` so the result (and a float
                    // NaN-compare raise) matches the general path exactly.
                    let result = self
                        .binary(*op, frame.get(*lhs), frame.get(*rhs))
                        .map_err(|error| error.at(span))?;
                    match result {
                        Value::Bool(true) => *then,
                        Value::Bool(false) => *otherwise,
                        other => {
                            let message =
                                format!("expected a bool condition, found {}", other.kind());
                            return Err(RuntimeError::new(message).at(span));
                        }
                    }
                }
                Terminator::Return(value) => return Ok(frame.take(*value)),
                Terminator::TryReturn(value) => {
                    self.record_try(span);
                    return Ok(frame.take(*value));
                }
                Terminator::Next {
                    iter,
                    item,
                    body,
                    done,
                } => {
                    let Value::Iterator(iter) = frame.get(*iter) else {
                        unreachable!("`next` is only used on iterators")
                    };
                    match iter.next() {
                        Some(value) => {
                            frame.set(*item, value);
                            *body
                        }
                        None => *done,
                    }
                }
                Terminator::NoMatch => {
                    return Err(RuntimeError::new("no pattern matched the value").at(span));
                }
                Terminator::Unreachable => {
                    return Err(
                        RuntimeError::new("reached code that should be unreachable").at(span)
                    );
                }
            };
            block = &function.blocks[next.0 as usize];
        }
    }

    fn exec(&mut self, frame: &mut Frame<'_>, inst: &InstKind, span: Span) -> RunResult<()> {
        match inst {
            InstKind::Const { dst, value } => {
                let value = match value {
                    Constant::Unit => Value::Unit,
                    Constant::Bool(b) => Value::Bool(*b),
                    Constant::Int(i) => Value::int(*i),
                    Constant::Float(f) => Value::float(*f),
                    Constant::Str(s) => Value::str_shared(Arc::clone(s)),
                    // Each evaluation makes a new buffer, so changing one
                    // doesn't change the literal.
                    Constant::Bytes(bytes) => Value::bytes(bytes.to_vec()),
                };
                frame.set(*dst, value);
            }
            InstKind::Copy { dst, src } => {
                let value = frame.get(*src).clone();
                frame.set(*dst, value);
            }
            InstKind::Binary { dst, op, lhs, rhs } => {
                let value = self.binary(*op, frame.get(*lhs), frame.get(*rhs))?;
                frame.set(*dst, value);
            }
            InstKind::CallStatic {
                dst,
                def,
                args,
                type_args,
            } => {
                // Fused `Def`+`Call`: the callee is a known `DefId`, so no
                // function value is materialised. Dispatch is identical (via
                // `maybe_decorated` + `call_value`) so decorators and generic
                // type-args behave exactly as the general call.
                let args = frame.values(args);
                let type_args = resolve_type_args(frame, type_args);
                let callee = self.maybe_decorated(*def)?;
                let value = self.call_value(&callee, &args, type_args, span)?;
                frame.set(*dst, value);
            }
            InstKind::Field { dst, base, field } => {
                let value = self.field(frame.get(*base), *field)?;
                frame.set(*dst, value);
            }
            InstKind::SetField {
                dst,
                base,
                field,
                value,
            } => {
                let new = frame.get(*value).clone();
                if dst == base {
                    // Assigning to a local's field (lowering guarantees dst ==
                    // base here): mutate the struct in place.
                    self.set_field_in_place(frame, *base, *field, new)?;
                } else {
                    let updated = self.set_field(frame.get(*base), *field, new)?;
                    frame.set(*dst, updated);
                }
            }
            _ => return self.exec_cold(frame, inst, span),
        }
        Ok(())
    }

    /// The cold instruction handlers — every kind the hot inner loops don't
    /// touch. Kept out-of-line (`#[cold]`/`#[inline(never)]`) so the hot `exec`
    /// (and the `run_frame` loop it inlines into) stays a tight dispatch over
    /// the few hot kinds instead of a ~300-line match that bloats the loop.
    #[cold]
    #[inline(never)]
    fn exec_cold(&mut self, frame: &mut Frame<'_>, inst: &InstKind, span: Span) -> RunResult<()> {
        match inst {
            InstKind::Def { dst, def } => {
                let value = match *def {
                    DefRef::Fn(def) => self.maybe_decorated(def)?,
                    DefRef::Ctor(def) => Value::Ctor(def),
                    DefRef::Const(def) => self.constant(def)?,
                    DefRef::Module(def) => Value::Module(def),
                    DefRef::Native(id) => Value::NativeFn(id),
                };
                frame.set(*dst, value);
            }
            InstKind::Unary { dst, op, src } => {
                let operand = frame.get(*src);
                let coerced = self.coerce_repr(operand);
                let value = crate::ops::unary(*op, coerced.as_ref().unwrap_or(operand))?;
                frame.set(*dst, value);
            }
            InstKind::Call {
                dst,
                callee,
                args,
                type_args,
            } => {
                let callee = frame.get(*callee).clone();
                let args = frame.values(args);
                let type_args = resolve_type_args(frame, type_args);
                let value = self.call_value(&callee, &args, type_args, span)?;
                frame.set(*dst, value);
            }
            InstKind::TyParamCall {
                dst,
                type_param,
                method,
                args,
            } => {
                let type_arg = frame.type_args.get(*type_param as usize);
                let args = frame.values(args);
                let value = if type_arg.is_some_and(|t| t.is_record()) {
                    if method.as_str() == "new" {
                        Value::record(Record::new(Vec::new()))
                    } else {
                        return Err(RuntimeError::new(format!(
                            "cannot call `{method}` on `@` (record mode only supports `new`)",
                        )));
                    }
                } else {
                    match type_arg.and_then(|t| t.def) {
                        Some(ty_def) => {
                            let program = self.shared.program();
                            let resolutions = program.resolutions();
                            let callee = match resolutions.assoc_fn(ty_def, *method) {
                                Some(Res::Def(DefKind::Fn, def)) => Value::Fn(def),
                                Some(Res::Def(DefKind::NativeFn(id), _)) => Value::NativeFn(id),
                                _ => {
                                    let ty_name = resolutions.def_path(ty_def);
                                    return Err(RuntimeError::new(format!(
                                        "no function `{method}` on `{ty_name}`",
                                    )));
                                }
                            };
                            self.call_value(&callee, &args, Vec::new(), span)?
                        }
                        None => {
                            return Err(RuntimeError::new(format!(
                                "cannot call `{method}` on an unresolved type parameter",
                            )));
                        }
                    }
                };
                frame.set(*dst, value);
            }
            InstKind::MethodCall {
                dst,
                receiver,
                method,
                args,
                type_args,
            } => {
                // The receiver followed by the arguments, as the callee takes them.
                let mut full = Vec::with_capacity(1 + args.len());
                full.push(frame.get(*receiver).clone());
                full.extend(args.iter().map(|&reg| frame.get(reg).clone()));
                let type_args = resolve_type_args(frame, type_args);
                let value = self.call_method_with_receiver(full, *method, type_args, span)?;
                frame.set(*dst, value);
            }
            InstKind::Index { dst, base, index } => {
                let value = crate::ops::index(frame.get(*base), frame.get(*index))?;
                frame.set(*dst, value);
            }
            InstKind::SetIndex { base, index, value } => {
                crate::ops::set_index(
                    frame.get(*base),
                    frame.get(*index),
                    frame.get(*value).clone(),
                )?;
            }
            InstKind::Tuple { dst, items } => {
                let value = Value::tuple(frame.values(items));
                frame.set(*dst, value);
            }
            InstKind::List { dst, items } => {
                let value = Value::list(frame.values(items));
                frame.set(*dst, value);
            }
            InstKind::Map { dst, entries } => {
                let regs = frame.values(entries);
                let pairs: Vec<(Value, Value)> = regs
                    .chunks(2)
                    .map(|chunk| (chunk[0].clone(), chunk[1].clone()))
                    .collect();
                frame.set(*dst, Value::map(pairs)?);
            }
            InstKind::Adt { dst, ctor, fields } => {
                let value = Value::adt(*ctor, frame.values(fields));
                frame.set(*dst, value);
            }
            InstKind::Range {
                dst,
                start,
                end,
                inclusive,
            } => {
                let bound = |reg: &Option<Reg>| -> RunResult<Option<i64>> {
                    match reg.map(|reg| frame.get(reg)) {
                        None => Ok(None),
                        Some(Value::Int(i)) => i.to_i64().map(Some).ok_or_else(|| {
                            RuntimeError::new(format!("{i} does not fit in a range bound"))
                        }),
                        Some(other) => Err(RuntimeError::new(format!(
                            "range bounds must be integers, found {}",
                            other.kind()
                        ))),
                    }
                };
                let range = Range {
                    start: bound(start)?,
                    end: bound(end)?,
                    inclusive: *inclusive,
                };
                frame.set(*dst, Value::range(range));
            }
            InstKind::Closure {
                dst,
                function,
                captures,
            } => {
                let code = Arc::clone(&frame.function.closures[*function as usize]);
                let closure = Closure {
                    code,
                    captures: Mutex::new(frame.values(captures)),
                    type_args: frame.type_args.clone(),
                };
                frame.set(*dst, Value::closure(closure));
            }
            InstKind::IsCtor { dst, value, ctor } => {
                let is = matches!(frame.get(*value), Value::Adt(adt) if adt.ctor == *ctor);
                frame.set(*dst, Value::Bool(is));
            }
            InstKind::RecordLit { dst, fields } => {
                let fields: Vec<_> = fields
                    .iter()
                    .map(|(name, reg)| (*name, frame.get(*reg).clone()))
                    .collect();
                frame.set(*dst, Value::record(Record::new(fields)));
            }
            InstKind::Record {
                dst,
                ty,
                variant,
                fields,
            } => {
                let fields = match fields {
                    RecordFields::Positional(regs) => RecordArgs::Positional(frame.values(regs)),
                    RecordFields::Named(fields) => RecordArgs::Named(
                        fields
                            .iter()
                            .map(|(name, reg)| (*name, frame.get(*reg).clone()))
                            .collect(),
                    ),
                };
                let record = self.build_record(*ty, *variant, fields)?;
                frame.set(*dst, record);
            }
            InstKind::IsRecord {
                dst,
                value,
                ty,
                variant,
            } => {
                let is = match frame.get(*value) {
                    Value::Record(record) => {
                        record.ty == Some(*ty) && (variant.is_none() || record.variant == *variant)
                    }
                    Value::NativeEnum(ne) => {
                        ne.object.ty == *ty && (variant.is_none() || Some(ne.variant) == *variant)
                    }
                    // A reflected struct held natively: no variant to match.
                    Value::Native(object) => object.ty == *ty && variant.is_none(),
                    _ => false,
                };
                frame.set(*dst, Value::Bool(is));
            }
            InstKind::RecordArity { dst, value, len } => {
                let is = match frame.get(*value) {
                    Value::Record(record) => record.fields.len() == *len as usize,
                    Value::NativeEnum(ne) => ne.fields.len() == *len as usize,
                    // A reflected struct held natively: arity is its shape's
                    // field count.
                    Value::Native(object) => self
                        .shared
                        .registry
                        .record_ctor(object.ty, None)
                        .is_some_and(|ctor| ctor.fields.len() == *len as usize),
                    _ => false,
                };
                frame.set(*dst, Value::Bool(is));
            }
            InstKind::IsTuple { dst, value, len } => {
                let is = match (frame.get(*value), *len) {
                    (Value::Unit, 0) => true,
                    (Value::Tuple(items), n) => items.len() == n as usize,
                    _ => false,
                };
                frame.set(*dst, Value::Bool(is));
            }
            InstKind::IsList {
                dst,
                value,
                len,
                at_least,
            } => {
                let is = match frame.get(*value) {
                    Value::List(list) => {
                        let list = list.lock().unwrap();
                        if *at_least {
                            list.len() >= *len as usize
                        } else {
                            list.len() == *len as usize
                        }
                    }
                    _ => false,
                };
                frame.set(*dst, Value::Bool(is));
            }
            InstKind::Project { dst, value, index } => {
                let index = *index as usize;
                let element = match frame.get(*value) {
                    Value::Tuple(items) => items.get(index).cloned(),
                    Value::Adt(adt) => adt.fields.get(index).cloned(),
                    Value::List(list) => list.lock().unwrap().get(index).cloned(),
                    _ => None,
                };
                let element =
                    element.ok_or_else(|| RuntimeError::new(format!("no field {index}")))?;
                frame.set(*dst, element);
            }
            InstKind::CheckType { value, ty, coerce } => {
                let result = if *coerce {
                    self.check_type(frame.get(*value), ty)?
                } else {
                    self.strict_check_type(frame.get(*value), ty)?
                };
                if let Some(coerced) = result {
                    frame.set(*value, coerced);
                }
            }
            InstKind::IterStart { dst, iterable } => {
                let iter = iterate(frame.get(*iterable))?;
                frame.set(*dst, Value::iterator(iter));
            }
            InstKind::TypeLiteral { dst, ty } => {
                frame.set(*dst, Value::ty(ty.clone()));
            }
            InstKind::IsTryUnwrap { dst, inner, value } => {
                let (is, unwrapped) = self.is_try_unwrap(frame.get(*value))?;
                frame.set(*dst, Value::Bool(is));
                if let Some(v) = unwrapped {
                    frame.set(*inner, v);
                }
            }
            InstKind::Deref { dst, ptr } => {
                let Value::Ptr(addr) = frame.get(*ptr) else {
                    return Err(RuntimeError::new(format!(
                        "cannot dereference {}",
                        frame.get(*ptr).kind()
                    )));
                };
                frame.set(*dst, Value::Int((*addr).into()));
            }
            InstKind::Error { message } => return Err(RuntimeError::new(message.clone())),
            // The hot kinds are handled inline by `exec` and never delegate here.
            InstKind::Const { .. }
            | InstKind::Copy { .. }
            | InstKind::Binary { .. }
            | InstKind::CallStatic { .. }
            | InstKind::Field { .. }
            | InstKind::SetField { .. } => {
                unreachable!("hot instruction kinds are handled by `exec`")
            }
        }
        Ok(())
    }

    fn is_try_unwrap(&self, value: &Value) -> RunResult<(bool, Option<Value>)> {
        let Value::Adt(adt) = value else {
            return Err(RuntimeError::new(format!(
                "cannot apply `?` to {}",
                value.kind()
            )));
        };
        let program = self.shared.program.read().unwrap();
        let resolutions = program.resolutions();
        let variant_def = resolutions.defs.get(adt.ctor);
        let enum_def = variant_def
            .parent
            .ok_or_else(|| RuntimeError::new("cannot apply `?` to this value"))?;

        let items = self.shared.items.read().unwrap();
        let attrs = match items.get(enum_def) {
            Some(xur_bytecode::ItemRef::Enum { attrs }) => attrs,
            _ => {
                return Err(RuntimeError::new(
                    "cannot apply `?`: type has no #[try(unwrap)] attribute",
                ));
            }
        };

        let unwrap_name = find_try_unwrap_attr(attrs).ok_or_else(|| {
            let name = resolutions.def_path(enum_def);
            RuntimeError::new(format!(
                "cannot apply `?` to `{name}`: add #[try(unwrap = VariantName)]"
            ))
        })?;

        let unwrap_sym = xur_span::Symbol::intern(unwrap_name);
        let unwrap_def = resolutions
            .lookup(enum_def, xur_resolve::Namespace::Value, unwrap_sym)
            .and_then(|res| match res {
                xur_resolve::Res::Def(DefKind::Variant, def) => Some(def),
                _ => None,
            })
            .ok_or_else(|| {
                RuntimeError::new(format!(
                    "`?` attribute names variant `{unwrap_name}` which does not exist"
                ))
            })?;

        if adt.ctor == unwrap_def {
            let inner = adt.fields.first().cloned().unwrap_or(Value::Unit);
            Ok((true, Some(inner)))
        } else {
            Ok((false, None))
        }
    }
}

fn find_try_unwrap_attr(attrs: &[xur_ast::Attribute]) -> Option<&str> {
    use xur_ast::{LitKind, MetaItemInner, MetaItemKind};
    for attr in attrs {
        let is_try = attr
            .meta
            .path
            .as_ident()
            .is_some_and(|id| id.name.as_str() == "try");
        if !is_try {
            continue;
        }
        if let MetaItemKind::List(items) = &attr.meta.kind {
            for item in items {
                if let MetaItemInner::MetaItem(meta) = item
                    && meta
                        .path
                        .as_ident()
                        .is_some_and(|id| id.name.as_str() == "unwrap")
                    && let MetaItemKind::NameValue(lit) = &meta.kind
                    && let LitKind::Str(name) = &lit.kind
                {
                    return Some(name.as_str());
                }
            }
        }
    }
    None
}

/// An iterator over a list (a snapshot of it), a range or a string's
/// characters.
fn iterate(value: &Value) -> RunResult<Arc<ValueIter>> {
    let iter = match value {
        Value::Iterator(iter) => return Ok(Arc::clone(iter)),
        Value::List(items) => ValueIter::new(lock(items).clone().into_iter()),
        Value::Bytes(bytes) => {
            let bytes = lock(bytes).clone();
            ValueIter::new(bytes.into_iter().map(|byte| Value::Int(byte.into())))
        }
        Value::Tuple(items) => {
            ValueIter::new(items.iter().cloned().collect::<Vec<_>>().into_iter())
        }
        Value::Str(s) => {
            let chars: Vec<_> = s
                .chars()
                .map(|c| Value::str(c.encode_utf8(&mut [0; 4])))
                .collect();
            ValueIter::new(chars.into_iter())
        }
        Value::Range(range) => {
            let start = range
                .start
                .ok_or_else(|| RuntimeError::new("cannot iterate a range without a start"))?;
            match (range.end, range.inclusive) {
                (Some(end), false) => ValueIter::new((start..end).map(Value::int)),
                (Some(end), true) => ValueIter::new((start..=end).map(Value::int)),
                (None, _) => ValueIter::new((start..).map(Value::int)),
            }
        }
        other => {
            return Err(RuntimeError::new(format!(
                "{} is not iterable",
                other.kind()
            )));
        }
    };
    Ok(Arc::new(iter))
}

fn constant_to_value(c: &Constant) -> Value {
    match c {
        Constant::Unit => Value::Unit,
        Constant::Bool(b) => Value::Bool(*b),
        Constant::Int(i) => Value::int(*i),
        Constant::Float(f) => Value::float(*f),
        Constant::Str(s) => Value::str_shared(Arc::clone(s)),
        Constant::Bytes(b) => Value::bytes(b.to_vec()),
    }
}

/// Resolves a call's bytecode type-arguments to runtime [`TypeRef`]s. The empty
/// case — every non-generic call, i.e. almost all of them — returns without
/// touching the iterator machinery or allocating.
fn resolve_type_args(frame: &Frame, type_args: &[TypeArg]) -> Vec<TypeRef> {
    if type_args.is_empty() {
        return Vec::new();
    }
    type_args
        .iter()
        .map(|arg| match arg {
            TypeArg::Named { name, def, ty } => TypeRef {
                name: name.clone(),
                def: *def,
                ty: Some(ty.clone()),
            },
            TypeArg::Param(index) => frame
                .type_args
                .get(*index as usize)
                .cloned()
                .unwrap_or_else(|| TypeRef::named("_")),
            TypeArg::Record => TypeRef::record(),
        })
        .collect()
}

/// Runtime helpers the JIT-compiled code calls back into. Their addresses are
/// registered with Cranelift by the `HELPER_*` names in `xur_jit`.
#[cfg(feature = "jit")]
pub(crate) mod jit_abi {
    use super::{Frame, Interp};
    use std::sync::{Arc, Mutex};
    use xur_resolve::DefId;
    use xur_runtime::{Closure, RunResult, RuntimeError, Value};
    use xur_span::Span;

    /// Reads register `reg`'s integer as its raw `i64` bit pattern — the value
    /// for `i64` and narrower, the low 64 bits for `u64`/`usize`. The compiled
    /// code narrows it to the parameter's width. A non-int (which shouldn't
    /// occur) reads as 0.
    extern "C" fn reg_i64(frame: *mut u8, reg: u32) -> i64 {
        // SAFETY: the VM passes a live `*mut Frame` for the duration of the
        // compiled call; this only reads it.
        let frame = unsafe { &*(frame as *const Frame) };
        match &frame.regs[reg as usize] {
            Value::Int(int) => int.to_i128() as i64,
            Value::Bool(b) => *b as i64,
            _ => 0,
        }
    }

    /// Reads register `reg` of the frame as an f64. The JIT only emits this for
    /// registers its analysis proved hold an f64; a non-float reads as 0.0.
    extern "C" fn reg_f64(frame: *mut u8, reg: u32) -> f64 {
        // SAFETY: as in `reg_i64`.
        let frame = unsafe { &*(frame as *const Frame) };
        match &frame.regs[reg as usize] {
            Value::Float(f) => f.as_f64(),
            _ => 0.0,
        }
    }

    /// Writes `Ok(Value::Int(..))` of the given width and signedness into the
    /// uninitialized result slot. `bits` is the inner result sign/zero-extended
    /// to i64; `byte_width` ∈ {1,2,4,8} and `signed` pick the `IntValue` variant
    /// (via `IntValue::wrap` — so width-8 `usize`/`isize` box as `U64`/`I64`,
    /// matching the interpreter's own arithmetic).
    extern "C" fn return_int(out: *mut u8, bits: i64, byte_width: u32, signed: u8) {
        let value = if signed != 0 {
            bits as i128
        } else {
            (bits as u64) as i128
        };
        let iv = xur_runtime::IntValue::wrap(value, signed != 0, byte_width as u8);
        // SAFETY: `out` is the uninitialized `RunResult<Value>` slot the VM set
        // up in `run_compiled`; the compiled code initializes it exactly once.
        unsafe { (out as *mut RunResult<Value>).write(Ok(Value::Int(iv))) };
    }

    /// Writes `Ok(Value::float(v))` into the uninitialized result slot.
    extern "C" fn return_float(out: *mut u8, v: f64) {
        // SAFETY: as in `return_int`.
        unsafe { (out as *mut RunResult<Value>).write(Ok(Value::float(v))) };
    }

    /// Writes `Ok(Value::Float(FloatValue::F32(v)))` into the result slot.
    extern "C" fn return_f32(out: *mut u8, v: f32) {
        // SAFETY: as in `return_int`.
        unsafe {
            (out as *mut RunResult<Value>).write(Ok(Value::Float(xur_runtime::FloatValue::F32(v))));
        };
    }

    /// Writes `Ok(Value::Bool(v != 0))` into the result slot (the JIT holds a
    /// bool as a 0/1 i64, but it must box as `Value::Bool`).
    extern "C" fn return_bool(out: *mut u8, v: i64) {
        // SAFETY: as in `return_int`.
        unsafe { (out as *mut RunResult<Value>).write(Ok(Value::Bool(v != 0))) };
    }

    /// Writes a heap result — `Ok((*value_ptr).clone())` — into the result slot,
    /// for a function that returns a heap `Value` (`-> str`). `value_ptr` is the
    /// returned register's live `Value`: an owned spill slot or a borrowed frame
    /// param, so a clone is correct for both (the owned slot, if any, is still
    /// dropped by [`drop_values`] on the same exit path — this only took a copy).
    ///
    /// # Safety
    /// `value_ptr` points at a live, initialised `Value`; `out` is the
    /// uninitialised result slot, written exactly once (the compiled code returns
    /// immediately after).
    extern "C" fn return_value(out: *mut u8, value_ptr: *const u8) {
        let value = unsafe { (*(value_ptr as *const Value)).clone() };
        unsafe { (out as *mut RunResult<Value>).write(Ok(value)) };
    }

    /// Reconstructs the `&str` the compiled code passed as `(ptr, len)`.
    ///
    /// # Safety
    /// `ptr`/`len` must describe a live, valid-UTF-8 byte range. The JIT only
    /// emits `&'static str` literals from its own rodata, so this holds.
    unsafe fn message<'a>(ptr: *const u8, len: usize) -> &'a str {
        // SAFETY: guaranteed by the caller (the JIT passes a `&'static str`).
        unsafe { std::str::from_utf8_unchecked(std::slice::from_raw_parts(ptr, len)) }
    }

    /// Writes `Err(RuntimeError::new(msg))` into the result slot. `msg` is a
    /// `(ptr, len)` pair into the JIT's rodata (see [`message`]).
    extern "C" fn raise(out: *mut u8, ptr: *const u8, len: usize) {
        // SAFETY: `out` is the uninitialized result slot; the compiled code
        // returns immediately after this, so it is initialized exactly once.
        let msg = unsafe { message(ptr, len) };
        unsafe { (out as *mut RunResult<Value>).write(Err(RuntimeError::new(msg))) };
    }

    /// Like [`raise`] but appends `": {n}"`, reproducing messages that quote a
    /// runtime value (e.g. `"invalid shift amount: {n}"`).
    extern "C" fn raise_int(out: *mut u8, ptr: *const u8, len: usize, n: i64) {
        // SAFETY: as in `raise`.
        let msg = unsafe { message(ptr, len) };
        unsafe {
            (out as *mut RunResult<Value>).write(Err(RuntimeError::new(format!("{msg}: {n}"))));
        };
    }

    /// Raises the exact out-of-range `as` error the interpreter produces,
    /// `` expected `{target}`, found {n} ``. `target_tag` is the target kind's
    /// `IntKind` discriminant (`IntKind::from_repr`, kept distinct for
    /// `isize`/`usize` so the message names the exact target); `n` is the source
    /// value's bits, printed signed iff `src_signed != 0` — reproducing the
    /// source `IntValue`'s own decimal.
    extern "C" fn raise_cast(out: *mut u8, target_tag: u32, n: i64, src_signed: u8) {
        let target = xur_bytecode::IntKind::from_repr(target_tag).expect("a valid cast target tag");
        let found: i128 = if src_signed != 0 {
            n as i128
        } else {
            (n as u64) as i128
        };
        let msg = format!("expected `{}`, found {found}", target.name());
        // SAFETY: `out` is the uninitialised result slot; the compiled code
        // returns immediately after, so it is written exactly once.
        unsafe { (out as *mut RunResult<Value>).write(Err(RuntimeError::new(msg))) };
    }

    /// The `(signed, byte_width)` an integer argument/result kind tag names, or
    /// `None` for the float tag. Must match `NativeTy::tag` in xur-jit.
    fn jit_int_kind(tag: u32) -> Option<(bool, u8)> {
        match tag {
            0 => Some((true, 1)),
            1 => Some((true, 2)),
            2 => Some((true, 4)),
            3 => Some((true, 8)),
            4 => Some((false, 1)),
            5 => Some((false, 2)),
            6 => Some((false, 4)),
            7 => Some((false, 8)),
            _ => None, // 8/9 = f32/f64, 10 = bool, 11 = heap
        }
    }

    /// Rebuilds a `Value` from a trampoline arg cell + its kind tag (see
    /// `NativeTy::tag`). A heap cell (tag 11) holds a `*const Value` borrowed
    /// from the live frame, which we clone.
    ///
    /// # Safety
    /// A heap cell's `raw` must be a live `*const Value` (the JIT emits tag 11
    /// only for a register typed `Heap`, borrowed from the frame).
    unsafe fn rebuild_value(raw: i64, tag: u32) -> Value {
        match jit_int_kind(tag) {
            Some((signed, byte_width)) => {
                let value = if signed {
                    raw as i128
                } else {
                    (raw as u64) as i128
                };
                Value::Int(xur_runtime::IntValue::wrap(value, signed, byte_width))
            }
            None if tag == 8 => Value::Float(xur_runtime::FloatValue::F32(
                f64::from_bits(raw as u64) as f32,
            )),
            None if tag == 10 => Value::Bool(raw != 0),
            // SAFETY: the caller guarantees a live borrowed `*const Value`.
            None if tag == 11 => unsafe { (*(raw as usize as *const Value)).clone() },
            None => Value::float(f64::from_bits(raw as u64)), // tag 9
        }
    }

    /// Rebuilds the `n` argument `Value`s of a trampoline call.
    ///
    /// # Safety
    /// `args`/`kinds` must point at `n` valid cells, heap cells at live
    /// `*const Value`s (the JIT's lowering guarantees this).
    unsafe fn rebuild_args(args: *const i64, kinds: *const u32, n: u32) -> Vec<Value> {
        (0..n as usize)
            .map(|i| unsafe { rebuild_value(*args.add(i), *kinds.add(i)) })
            .collect()
    }

    /// Writes a trampoline call's successful result to `*result` per
    /// `result_kind`, or a type-mismatch error to `*out`; returns the `ok` flag.
    fn write_native_result(result: *mut i64, result_kind: u32, value: Value, out: *mut u8) -> u8 {
        let is_float = matches!(result_kind, 8 | 9);
        let is_bool = result_kind == 10;
        match value {
            Value::Int(iv) if !is_float && !is_bool => {
                // SAFETY: `result` is the caller's result slot; it narrows the
                // i64 bits to the result width.
                unsafe { *result = iv.to_i128() as i64 };
                1
            }
            Value::Float(fv) if is_float => {
                unsafe { *result = fv.as_f64().to_bits() as i64 };
                1
            }
            Value::Bool(b) if is_bool => {
                unsafe { *result = b as i64 };
                1
            }
            _ => {
                let expected = if is_float {
                    "a float"
                } else if is_bool {
                    "a bool"
                } else {
                    "an integer"
                };
                // SAFETY: `out` is the caller's result slot; it returns at once.
                unsafe {
                    (out as *mut RunResult<Value>).write(Err(RuntimeError::new(format!(
                        "jit call expected {expected} result"
                    ))));
                };
                0
            }
        }
    }

    /// A borrowed `*const Value` for frame register `reg`, for a heap receiver/
    /// arg the compiled code forwards opaquely. Valid while the frame lives (the
    /// whole compiled call); the compiled code only hands it to helpers.
    extern "C" fn reg_value_ptr(frame: *mut u8, reg: u32) -> *const Value {
        // SAFETY: as in `reg_i64`.
        let frame = unsafe { &*(frame as *const Frame) };
        &frame.regs[reg as usize]
    }

    /// Calls the Xur function `def` with `n` arguments, reusing the normal VM
    /// dispatch (so decorators, the depth guard, and JIT re-entry all apply).
    /// Each argument cell holds the value extended to 8 bytes (an int sign/
    /// zero-extended to i64, an f64 as its IEEE bits); `kinds[i]` is arg `i`'s
    /// native kind tag (see `NativeTy::tag`), so the right `Value` is rebuilt.
    /// `result_kind` is the kind the caller expects back. Returns 1 and writes
    /// the result's bits to `*result` on success; returns 0 and writes the error
    /// to `*out` (the caller then returns immediately).
    #[allow(clippy::too_many_arguments)]
    extern "C" fn call(
        interp: *mut u8,
        def: u32,
        args: *const i64,
        n: u32,
        kinds: *const u32,
        result: *mut i64,
        result_kind: u32,
        out: *mut u8,
    ) -> u8 {
        // SAFETY: `interp` is the live `*mut Interp` the VM passed for this
        // compiled call; it is not otherwise borrowed during the call.
        let interp = unsafe { &mut *(interp as *mut Interp) };
        // SAFETY: `args`/`kinds` point at `n` cells (see the JIT's `Call` lowering).
        let args = unsafe { rebuild_args(args, kinds, n) };
        let def = DefId::from_u32(def);
        // `maybe_decorated` + `call_value` reproduce a bytecode `Def` + `Call`
        // exactly (including decorators), so this matches the interpreter.
        let outcome = match interp.maybe_decorated(def) {
            Ok(callee) => interp.call_value(&callee, &args, Vec::new(), Span::default()),
            Err(e) => Err(e),
        };
        match outcome {
            Ok(value) => write_native_result(result, result_kind, value, out),
            // SAFETY: `out` is the caller's result slot; it returns at once.
            Err(e) => {
                unsafe { (out as *mut RunResult<Value>).write(Err(e)) };
                0
            }
        }
    }

    /// Dispatches `recv.<name>(args)` through the VM's method dispatch (the
    /// method name is its interned `Symbol` id, re-resolved O(1)). Arg cell 0 is
    /// the receiver; the rest are the method arguments.
    ///
    /// # Safety
    /// `args`/`kinds` point at `n` valid cells, any heap cell at a live
    /// `*const Value` (as the JIT's lowering guarantees).
    unsafe fn do_method_call(
        interp: &mut Interp,
        sym: u32,
        args: *const i64,
        kinds: *const u32,
        n: u32,
    ) -> RunResult<Value> {
        let method = xur_span::Symbol::from_u32(sym);
        let values = unsafe { rebuild_args(args, kinds, n) };
        if values.is_empty() {
            // Every method call has a receiver, so this is unreachable.
            return Err(RuntimeError::new("jit method call with no receiver"));
        }
        // A turbofish method isn't JIT-compiled (see `is_supported`), so no type
        // args reach this trampoline.
        interp.call_method_with_receiver(values, method, Vec::new(), Span::default())
    }

    /// Stores `value` into owned-heap spill slot `*slot`, dropping any live
    /// prior value there, and sets bit `bit` of `*mask`. All the kernel's
    /// `Value` construction/drop happens here and in [`drop_values`], never in
    /// the compiled code.
    ///
    /// # Safety
    /// `slot` points at a `Value`-sized, `Value`-aligned cell and `mask` at the
    /// function's live `u64`; if bit `bit` of `*mask` is set, `*slot` holds an
    /// initialised `Value`.
    unsafe fn jit_store_slot(slot: *mut u8, mask: *mut u64, bit: u32, value: Value) {
        let slot = slot as *mut Value;
        let bitmask = 1u64 << bit;
        let m = unsafe { *mask };
        if m & bitmask != 0 {
            unsafe { std::ptr::drop_in_place(slot) };
        }
        unsafe { std::ptr::write(slot, value) };
        unsafe { *mask = m | bitmask };
    }

    /// The method trampoline for a method the JIT doesn't inline, with a native
    /// result. Result and raise are handled exactly as [`call`].
    #[allow(clippy::too_many_arguments)]
    extern "C" fn method_call(
        interp: *mut u8,
        sym: u32,
        args: *const i64,
        kinds: *const u32,
        n: u32,
        result: *mut i64,
        result_kind: u32,
        out: *mut u8,
    ) -> u8 {
        // SAFETY: as in `call`.
        let interp = unsafe { &mut *(interp as *mut Interp) };
        match unsafe { do_method_call(interp, sym, args, kinds, n) } {
            Ok(value) => write_native_result(result, result_kind, value, out),
            Err(e) => {
                // SAFETY: `out` is the caller's result slot; it returns at once.
                unsafe { (out as *mut RunResult<Value>).write(Err(e)) };
                0
            }
        }
    }

    /// Like [`method_call`] but the result is an *owned* heap `Value`: on success
    /// it is moved into spill slot `*slot` (bit `bit` of `*mask` set), not a
    /// native cell. A raise propagates as usual and leaves the slot's bit clear,
    /// so the exit-path drop never touches it.
    #[allow(clippy::too_many_arguments)]
    extern "C" fn method_call_heap(
        interp: *mut u8,
        sym: u32,
        args: *const i64,
        kinds: *const u32,
        n: u32,
        slot: *mut u8,
        mask: *mut u64,
        bit: u32,
        out: *mut u8,
    ) -> u8 {
        // SAFETY: as in `call`.
        let interp = unsafe { &mut *(interp as *mut Interp) };
        match unsafe { do_method_call(interp, sym, args, kinds, n) } {
            Ok(value) => {
                // SAFETY: the JIT passes an owned slot + its mask (see `emit_method_heap`).
                unsafe { jit_store_slot(slot, mask, bit, value) };
                1
            }
            Err(e) => {
                // SAFETY: as in `call`.
                unsafe { (out as *mut RunResult<Value>).write(Err(e)) };
                0
            }
        }
    }

    /// Splits the marshalled cells into the callee (first) and its arguments,
    /// then dispatches via `Interp::call_value` (closure/fn/ctor/native). The
    /// JIT only compiles non-generic functions, so the call's type arguments are
    /// empty.
    unsafe fn do_dynamic_call(
        interp: &mut Interp,
        args: *const i64,
        kinds: *const u32,
        n: u32,
    ) -> RunResult<Value> {
        let values = unsafe { rebuild_args(args, kinds, n) };
        let Some((callee, call_args)) = values.split_first() else {
            // Every dynamic call marshals its callee first, so this is unreachable.
            return Err(RuntimeError::new("jit dynamic call with no callee"));
        };
        interp.call_value(&callee.clone(), call_args, Vec::new(), Span::default())
    }

    /// The trampoline for a dynamic call `callee(args)` with a native result.
    /// Result and raise are handled exactly as [`method_call`].
    extern "C" fn call_dynamic(
        interp: *mut u8,
        args: *const i64,
        kinds: *const u32,
        n: u32,
        result: *mut i64,
        result_kind: u32,
        out: *mut u8,
    ) -> u8 {
        // SAFETY: as in `method_call`.
        let interp = unsafe { &mut *(interp as *mut Interp) };
        match unsafe { do_dynamic_call(interp, args, kinds, n) } {
            Ok(value) => write_native_result(result, result_kind, value, out),
            Err(e) => {
                // SAFETY: `out` is the caller's result slot; it returns at once.
                unsafe { (out as *mut RunResult<Value>).write(Err(e)) };
                0
            }
        }
    }

    /// Like [`call_dynamic`] but the result is an owned heap value, moved into
    /// spill slot `*slot` (bit `bit` of `*mask` set), as [`method_call_heap`].
    #[allow(clippy::too_many_arguments)]
    extern "C" fn call_dynamic_heap(
        interp: *mut u8,
        args: *const i64,
        kinds: *const u32,
        n: u32,
        slot: *mut u8,
        mask: *mut u64,
        bit: u32,
        out: *mut u8,
    ) -> u8 {
        // SAFETY: as in `method_call_heap`.
        let interp = unsafe { &mut *(interp as *mut Interp) };
        match unsafe { do_dynamic_call(interp, args, kinds, n) } {
            Ok(value) => {
                // SAFETY: the JIT passes an owned slot + its mask (see `emit_call_heap`).
                unsafe { jit_store_slot(slot, mask, bit, value) };
                1
            }
            Err(e) => {
                // SAFETY: as in `method_call_heap`.
                unsafe { (out as *mut RunResult<Value>).write(Err(e)) };
                0
            }
        }
    }

    /// Starts iterating `*iterable` (a non-range `for` loop): builds a
    /// `Value::iterator` into spill slot `*slot`. Fallible — `iterate` raises on
    /// a non-iterable, exactly as the interpreter's `IterStart`.
    extern "C" fn iter_start(
        iterable: *const u8,
        slot: *mut u8,
        mask: *mut u64,
        bit: u32,
        out: *mut u8,
    ) -> u8 {
        // SAFETY: `iterable` is a live borrowed `*const Value`.
        let iterable = unsafe { &*(iterable as *const Value) };
        match super::iterate(iterable) {
            Ok(iter) => {
                // SAFETY: the JIT passes an owned slot + its mask.
                unsafe { jit_store_slot(slot, mask, bit, Value::iterator(iter)) };
                1
            }
            Err(e) => {
                // SAFETY: `out` is the caller's result slot; it returns at once.
                unsafe { (out as *mut RunResult<Value>).write(Err(e)) };
                0
            }
        }
    }

    /// Advances an iterator for a native-typed item. Returns 1 and writes the
    /// item's bits to `*result` if there is a next value, 0 when exhausted. The
    /// item's type matches `result_kind` by construction (the loop variable was
    /// inferred from its uses), so the conversion cannot fail.
    extern "C" fn iter_next(iter: *const u8, result: *mut i64, _result_kind: u32) -> u8 {
        // SAFETY: `iter` points at the iterator's owned slot (a `Value::Iterator`).
        let Value::Iterator(it) = (unsafe { &*(iter as *const Value) }) else {
            return 0; // unreachable: `Next` only drives iterators
        };
        match it.next() {
            Some(value) => {
                let bits = match value {
                    Value::Int(iv) => iv.to_i128() as i64,
                    Value::Float(fv) => fv.as_f64().to_bits() as i64,
                    Value::Bool(b) => b as i64,
                    // Unreachable: a heap item uses `iter_next_heap`.
                    _ => 0,
                };
                // SAFETY: `result` is the caller's native item cell.
                unsafe { *result = bits };
                1
            }
            None => 0,
        }
    }

    /// Like [`iter_next`] but the item is an owned heap value: on a next value it
    /// is stored into spill slot `*slot` (returning 1), else returns 0 leaving
    /// the slot untouched.
    extern "C" fn iter_next_heap(iter: *const u8, slot: *mut u8, mask: *mut u64, bit: u32) -> u8 {
        // SAFETY: `iter` points at the iterator's owned slot (a `Value::Iterator`).
        let Value::Iterator(it) = (unsafe { &*(iter as *const Value) }) else {
            return 0; // unreachable: `Next` only drives iterators
        };
        match it.next() {
            Some(value) => {
                // SAFETY: the JIT passes an owned slot + its mask.
                unsafe { jit_store_slot(slot, mask, bit, value) };
                1
            }
            None => 0,
        }
    }

    /// A binary operator on heap operands (string/list `+`, a heap comparison,
    /// …), dispatched to `Interp::binary` — which also produces the exact error
    /// for an unsupported combo. `op` is the operator's `BinOpKind` discriminant
    /// (`BinOpKind::from_repr`); `lhs`/`rhs` are borrowed `*const Value`. Result
    /// and raise are handled as in [`call`].
    #[allow(clippy::too_many_arguments)]
    extern "C" fn binary(
        interp: *mut u8,
        op: u32,
        lhs: *const u8,
        rhs: *const u8,
        result: *mut i64,
        result_kind: u32,
        out: *mut u8,
    ) -> u8 {
        // SAFETY: `interp` is the live `*mut Interp`; `binary` only needs `&self`.
        let interp = unsafe { &*(interp as *const Interp) };
        let op = xur_bytecode::BinOpKind::from_repr(op).expect("a valid binop tag from the JIT");
        // SAFETY: `lhs`/`rhs` are live borrowed `*const Value` (the JIT passes a
        // heap register's slot address or frame pointer).
        let (l, r) = unsafe { (&*(lhs as *const Value), &*(rhs as *const Value)) };
        match interp.binary(op, l, r) {
            Ok(value) => write_native_result(result, result_kind, value, out),
            Err(e) => {
                // SAFETY: `out` is the caller's result slot; it returns at once.
                unsafe { (out as *mut RunResult<Value>).write(Err(e)) };
                0
            }
        }
    }

    /// Like [`binary`] but for an *owned heap* result (string/list `+`
    /// concatenation): the result is stored into spill slot `*slot` (bit `bit` of
    /// `*mask` set), as in [`method_call_heap`]. A raise leaves the bit clear.
    #[allow(clippy::too_many_arguments)]
    extern "C" fn binary_heap(
        interp: *mut u8,
        op: u32,
        lhs: *const u8,
        rhs: *const u8,
        slot: *mut u8,
        mask: *mut u64,
        bit: u32,
        out: *mut u8,
    ) -> u8 {
        // SAFETY: as in `binary`.
        let interp = unsafe { &*(interp as *const Interp) };
        let op = xur_bytecode::BinOpKind::from_repr(op).expect("a valid binop tag from the JIT");
        let (l, r) = unsafe { (&*(lhs as *const Value), &*(rhs as *const Value)) };
        match interp.binary(op, l, r) {
            Ok(value) => {
                // SAFETY: the JIT passes an owned slot + its mask.
                unsafe { jit_store_slot(slot, mask, bit, value) };
                1
            }
            Err(e) => {
                // SAFETY: as in `binary`.
                unsafe { (out as *mut RunResult<Value>).write(Err(e)) };
                0
            }
        }
    }

    /// A field/tuple-element read `base.field`, dispatched to `Interp::field` —
    /// which produces the exact error for an unknown field. `sym` is the field
    /// name's interned `Symbol` id; `base` is a borrowed `*const Value`. Result
    /// and raise are handled as in [`binary`].
    extern "C" fn field(
        interp: *mut u8,
        sym: u32,
        base: *const u8,
        result: *mut i64,
        result_kind: u32,
        out: *mut u8,
    ) -> u8 {
        // SAFETY: `interp` is the live `*mut Interp`; `Interp::field` takes
        // `&mut self`, and `base` is a live borrowed `*const Value` into the
        // frame or spill area — disjoint from the interpreter's own state.
        let interp = unsafe { &mut *(interp as *mut Interp) };
        let base = unsafe { &*(base as *const Value) };
        match interp.field(base, xur_span::Symbol::from_u32(sym)) {
            Ok(value) => write_native_result(result, result_kind, value, out),
            Err(e) => {
                // SAFETY: `out` is the caller's result slot; it returns at once.
                unsafe { (out as *mut RunResult<Value>).write(Err(e)) };
                0
            }
        }
    }

    /// Like [`field`] but for an *owned heap* result (a string/struct field):
    /// the owned clone is stored into spill slot `*slot` (bit `bit` of `*mask`
    /// set), as in [`method_call_heap`]. A raise leaves the bit clear.
    #[allow(clippy::too_many_arguments)]
    extern "C" fn field_heap(
        interp: *mut u8,
        sym: u32,
        base: *const u8,
        slot: *mut u8,
        mask: *mut u64,
        bit: u32,
        out: *mut u8,
    ) -> u8 {
        // SAFETY: as in `field`.
        let interp = unsafe { &mut *(interp as *mut Interp) };
        let base = unsafe { &*(base as *const Value) };
        match interp.field(base, xur_span::Symbol::from_u32(sym)) {
            Ok(value) => {
                // SAFETY: the JIT passes an owned slot + its mask.
                unsafe { jit_store_slot(slot, mask, bit, value) };
                1
            }
            Err(e) => {
                // SAFETY: as in `field`.
                unsafe { (out as *mut RunResult<Value>).write(Err(e)) };
                0
            }
        }
    }

    /// An index read `base[index]`, dispatched to `ops::index` (which produces
    /// the exact out-of-range / wrong-key error). The two operands are passed as
    /// trampoline cells — `base` at cell 0, `index` at cell 1 — and rebuilt into
    /// `Value`s, so any index type works. Result and raise as in [`binary`].
    extern "C" fn index(
        args: *const i64,
        kinds: *const u32,
        n: u32,
        result: *mut i64,
        result_kind: u32,
        out: *mut u8,
    ) -> u8 {
        // SAFETY: `args`/`kinds` point at `n` (== 2) valid cells, a heap cell at
        // a live `*const Value`, as the JIT's marshalling guarantees.
        let vals = unsafe { rebuild_args(args, kinds, n) };
        match crate::ops::index(&vals[0], &vals[1]) {
            Ok(value) => write_native_result(result, result_kind, value, out),
            Err(e) => {
                // SAFETY: `out` is the caller's result slot; it returns at once.
                unsafe { (out as *mut RunResult<Value>).write(Err(e)) };
                0
            }
        }
    }

    /// Like [`index`] but for an *owned heap* result (a list/string element, a
    /// slice): the owned clone is stored into spill slot `*slot` (bit `bit` of
    /// `*mask` set), as in [`method_call_heap`]. A raise leaves the bit clear.
    extern "C" fn index_heap(
        args: *const i64,
        kinds: *const u32,
        n: u32,
        slot: *mut u8,
        mask: *mut u64,
        bit: u32,
        out: *mut u8,
    ) -> u8 {
        // SAFETY: as in `index`.
        let vals = unsafe { rebuild_args(args, kinds, n) };
        match crate::ops::index(&vals[0], &vals[1]) {
            Ok(value) => {
                // SAFETY: the JIT passes an owned slot + its mask.
                unsafe { jit_store_slot(slot, mask, bit, value) };
                1
            }
            Err(e) => {
                // SAFETY: as in `index`.
                unsafe { (out as *mut RunResult<Value>).write(Err(e)) };
                0
            }
        }
    }

    /// An index assignment `base[index] = value`, dispatched to `ops::set_index`
    /// (which produces the exact out-of-range / immutable-base error). The three
    /// operands are passed as trampoline cells — base, index, value — and the
    /// base mutates through its shared `Arc`, so there is no result; a raise is
    /// handled as in [`binary`].
    extern "C" fn set_index(args: *const i64, kinds: *const u32, n: u32, out: *mut u8) -> u8 {
        // SAFETY: `args`/`kinds` point at `n` (== 3) valid cells, a heap cell at
        // a live `*const Value`, as the JIT's marshalling guarantees.
        let vals = unsafe { rebuild_args(args, kinds, n) };
        match crate::ops::set_index(&vals[0], &vals[1], vals[2].clone()) {
            Ok(()) => 1,
            Err(e) => {
                // SAFETY: `out` is the caller's result slot; it returns at once.
                unsafe { (out as *mut RunResult<Value>).write(Err(e)) };
                0
            }
        }
    }

    /// Builds a collection literal — `coll` selects list (0), tuple (1) or map
    /// (2) — from `n` item cells into owned-heap spill slot `*slot` (bit `bit` of
    /// `*mask` set). A map's cells are interleaved keys and values; a bad map key
    /// raises as in [`binary`].
    #[allow(clippy::too_many_arguments)]
    extern "C" fn build_collection(
        coll: u32,
        args: *const i64,
        kinds: *const u32,
        n: u32,
        slot: *mut u8,
        mask: *mut u64,
        bit: u32,
        out: *mut u8,
    ) -> u8 {
        // SAFETY: `args`/`kinds` point at `n` valid cells, a heap cell at a live
        // `*const Value`, as the JIT's marshalling guarantees.
        let items = unsafe { rebuild_args(args, kinds, n) };
        let built = match coll {
            0 => Ok(Value::list(items)),
            1 => Ok(Value::tuple(items)),
            // A map: the cells are interleaved keys and values.
            _ => {
                let pairs: Vec<(Value, Value)> = items
                    .chunks(2)
                    .map(|chunk| (chunk[0].clone(), chunk[1].clone()))
                    .collect();
                Value::map(pairs)
            }
        };
        match built {
            Ok(value) => {
                // SAFETY: the JIT passes an owned slot + its mask.
                unsafe { jit_store_slot(slot, mask, bit, value) };
                1
            }
            Err(e) => {
                // SAFETY: `out` is the caller's result slot; it returns at once.
                unsafe { (out as *mut RunResult<Value>).write(Err(e)) };
                0
            }
        }
    }

    /// A field assignment `base.field = value`, via `Interp::set_field` — which
    /// returns the *updated* struct (leaving `base` untouched) and raises the
    /// exact no-such-field error. `base` is a borrowed `*const Value`; `value`
    /// is one trampoline cell. The updated struct is stored into spill slot
    /// `*slot` (bit `bit` of `*mask` set), which is base's own slot when
    /// dst == base — so the store drops the old struct, after `set_field` has
    /// already produced the independent new one.
    #[allow(clippy::too_many_arguments)]
    extern "C" fn set_field(
        interp: *mut u8,
        sym: u32,
        base: *const u8,
        val_args: *const i64,
        val_kinds: *const u32,
        slot: *mut u8,
        mask: *mut u64,
        bit: u32,
        out: *mut u8,
    ) -> u8 {
        // SAFETY: `interp` is the live `*mut Interp` (`set_field` takes `&self`);
        // `base` is a live borrowed `*const Value`; `val_args`/`val_kinds` point
        // at one valid cell, as the JIT's marshalling guarantees.
        let interp = unsafe { &*(interp as *const Interp) };
        let base = unsafe { &*(base as *const Value) };
        let value = unsafe { rebuild_args(val_args, val_kinds, 1) }
            .pop()
            .expect("one value cell");
        match interp.set_field(base, xur_span::Symbol::from_u32(sym), value) {
            Ok(updated) => {
                // SAFETY: the JIT passes an owned slot + its mask. `set_field`
                // has returned, so the `&base` borrow is over before any drop of
                // the (possibly same) slot.
                unsafe { jit_store_slot(slot, mask, bit, updated) };
                1
            }
            Err(e) => {
                // SAFETY: `out` is the caller's result slot; it returns at once.
                unsafe { (out as *mut RunResult<Value>).write(Err(e)) };
                0
            }
        }
    }

    /// Builds an owned `Value::str` from an interned `Symbol` id into owned-heap
    /// spill slot `*slot`, setting bit `bit` of `*mask`.
    extern "C" fn new_str(slot: *mut u8, mask: *mut u64, bit: u32, sym: u32) {
        let s = xur_span::Symbol::from_u32(sym).as_str();
        // SAFETY: the JIT passes an owned slot + its mask (see the `Const::Str` lowering).
        unsafe { jit_store_slot(slot, mask, bit, Value::str(s)) };
    }

    /// Builds an owned `Value::bytes` by copying `len` bytes from `*src` (a stack
    /// buffer the JIT filled with the literal's bytes) into owned-heap spill slot
    /// `*slot`, setting bit `bit` of `*mask`.
    extern "C" fn new_bytes(slot: *mut u8, mask: *mut u64, bit: u32, src: *const u8, len: u32) {
        // SAFETY: `src` points at `len` valid bytes (the JIT's stack buffer).
        let bytes = unsafe { std::slice::from_raw_parts(src, len as usize) }.to_vec();
        // SAFETY: the JIT passes an owned slot + its mask (see `Const::Bytes`).
        unsafe { jit_store_slot(slot, mask, bit, Value::bytes(bytes)) };
    }

    /// Builds an owned `Value::closure` for `closures[idx]` of the function
    /// `def` (its body is already cached — the JIT is running it), capturing the
    /// `n` marshalled values, into owned-heap spill slot `*slot`. The JIT only
    /// compiles non-generic functions, so the closure's type arguments are empty.
    #[allow(clippy::too_many_arguments)]
    extern "C" fn closure(
        interp: *mut u8,
        def: u32,
        idx: u32,
        cap_args: *const i64,
        cap_kinds: *const u32,
        n: u32,
        slot: *mut u8,
        mask: *mut u64,
        bit: u32,
    ) {
        // SAFETY: `interp` is the live `*mut Interp`; the capture cells are valid
        // as the JIT's marshalling guarantees.
        let interp = unsafe { &*(interp as *const Interp) };
        let function = interp
            .shared
            .code(DefId::from_u32(def))
            .expect("the running function's body is cached");
        let code = Arc::clone(&function.closures[idx as usize]);
        let captures = unsafe { rebuild_args(cap_args, cap_kinds, n) };
        let closure = Closure {
            code,
            captures: Mutex::new(captures),
            type_args: Vec::new(),
        };
        // SAFETY: the JIT passes an owned slot + its mask.
        unsafe { jit_store_slot(slot, mask, bit, Value::closure(closure)) };
    }

    /// Builds an owned `Value::range` (a slice bound) into owned-heap spill slot
    /// `*slot`. A bound is present when its `has_*` flag is non-zero; the bounds
    /// are already native i64, so this cannot fail.
    #[allow(clippy::too_many_arguments)]
    extern "C" fn build_range(
        start: i64,
        has_start: u32,
        end: i64,
        has_end: u32,
        inclusive: u32,
        slot: *mut u8,
        mask: *mut u64,
        bit: u32,
    ) {
        let range = xur_runtime::Range {
            start: (has_start != 0).then_some(start),
            end: (has_end != 0).then_some(end),
            inclusive: inclusive != 0,
        };
        // SAFETY: the JIT passes an owned slot + its mask.
        unsafe { jit_store_slot(slot, mask, bit, Value::range(range)) };
    }

    /// Clones the `Value` at `*src` into owned-heap spill slot `*slot` (bit `bit`
    /// of `*mask` set). Lowers a heap `Copy`, so each owned register holds an
    /// independent value.
    ///
    /// # Safety
    /// `src` points at a live `Value` (a frame register or another live slot);
    /// `slot`/`mask` as in [`jit_store_slot`].
    extern "C" fn clone_slot(slot: *mut u8, mask: *mut u64, bit: u32, src: *const u8) {
        let value = unsafe { (*(src as *const Value)).clone() };
        unsafe { jit_store_slot(slot, mask, bit, value) };
    }

    /// Drops every live owned-heap spill slot and clears the mask, on a
    /// function exit path (return or raise).
    ///
    /// # Safety
    /// `spill_base` is the function's spill area and `mask` its live `u64`; each
    /// set bit `i` means slot `i` (at `spill_base + i * size_of::<Value>()`)
    /// holds an initialised `Value`.
    extern "C" fn drop_values(spill_base: *mut u8, mask: *mut u64) {
        let m = unsafe { *mask };
        if m == 0 {
            return;
        }
        let size = std::mem::size_of::<Value>();
        for i in 0..64usize {
            if m & (1u64 << i) != 0 {
                let slot = unsafe { spill_base.add(i * size) } as *mut Value;
                unsafe { std::ptr::drop_in_place(slot) };
            }
        }
        unsafe { *mask = 0 };
    }

    /// Rounds `x` half away from zero, matching the `Float::round` builtin
    /// (Rust `f64::round`). Cranelift's `nearest` rounds half to even, so the
    /// JIT emits a call to this for `x.round()`.
    extern "C" fn fround(x: f64) -> f64 {
        x.round()
    }

    /// The float remainder `a % b`, matching the interpreter's `%` on floats
    /// (`% 0.0` is NaN, no raise). Cranelift has no native `frem`, so the JIT
    /// emits a call to this.
    extern "C" fn frem(a: f64, b: f64) -> f64 {
        a % b
    }

    /// Enters a compiled activation: bumps the recursion-depth counter, or (on
    /// overflow) writes the "nested too deep" error to `err_out` and returns 0
    /// without bumping (so no matching [`exit`] is owed). This is the sole depth
    /// guard for compiled code, including native-to-native recursion.
    extern "C" fn enter(interp: *mut u8, err_out: *mut u8) -> u8 {
        // SAFETY: the VM passes a live `*mut Interp`, not otherwise borrowed
        // during the compiled call.
        let interp = unsafe { &mut *(interp as *mut Interp) };
        if interp.depth >= super::MAX_DEPTH {
            // SAFETY: `err_out` is the result slot; the compiled code returns at
            // once after a 0, so it is written exactly once.
            unsafe {
                (err_out as *mut RunResult<Value>).write(Err(RuntimeError::new(format!(
                    "calls nested more than {} deep; is there infinite recursion?",
                    super::MAX_DEPTH
                ))));
            };
            0
        } else {
            interp.depth += 1;
            1
        }
    }

    /// Leaves a compiled activation: drops the recursion-depth counter. Called
    /// on every return path of an inner function that successfully [`enter`]ed.
    extern "C" fn exit(interp: *mut u8) {
        // SAFETY: as in `enter`.
        let interp = unsafe { &mut *(interp as *mut Interp) };
        interp.depth -= 1;
    }

    /// The runtime helpers available to compiled code, by name and address.
    pub(crate) fn symbols() -> Vec<(&'static str, *const u8)> {
        use xur_jit::Helper;
        // Each helper's name comes from its `Helper` variant (shared with the
        // JIT's import declarations); the body must match the variant's ABI.
        vec![
            (Helper::RegI64.name(), reg_i64 as *const u8),
            (Helper::RegF64.name(), reg_f64 as *const u8),
            (Helper::RegValuePtr.name(), reg_value_ptr as *const u8),
            (Helper::ReturnInt.name(), return_int as *const u8),
            (Helper::ReturnFloat.name(), return_float as *const u8),
            (Helper::ReturnF32.name(), return_f32 as *const u8),
            (Helper::ReturnBool.name(), return_bool as *const u8),
            (Helper::ReturnValue.name(), return_value as *const u8),
            (Helper::Raise.name(), raise as *const u8),
            (Helper::RaiseInt.name(), raise_int as *const u8),
            (Helper::RaiseCast.name(), raise_cast as *const u8),
            (Helper::Call.name(), call as *const u8),
            (Helper::MethodCall.name(), method_call as *const u8),
            (Helper::CallDynamic.name(), call_dynamic as *const u8),
            (
                Helper::CallDynamicHeap.name(),
                call_dynamic_heap as *const u8,
            ),
            (Helper::IterStart.name(), iter_start as *const u8),
            (Helper::IterNext.name(), iter_next as *const u8),
            (Helper::IterNextHeap.name(), iter_next_heap as *const u8),
            (Helper::MethodCallHeap.name(), method_call_heap as *const u8),
            (Helper::Binary.name(), binary as *const u8),
            (Helper::BinaryHeap.name(), binary_heap as *const u8),
            (Helper::Field.name(), field as *const u8),
            (Helper::FieldHeap.name(), field_heap as *const u8),
            (Helper::Index.name(), index as *const u8),
            (Helper::IndexHeap.name(), index_heap as *const u8),
            (Helper::SetIndex.name(), set_index as *const u8),
            (
                Helper::BuildCollection.name(),
                build_collection as *const u8,
            ),
            (Helper::SetField.name(), set_field as *const u8),
            (Helper::NewStr.name(), new_str as *const u8),
            (Helper::NewBytes.name(), new_bytes as *const u8),
            (Helper::Closure.name(), closure as *const u8),
            (Helper::BuildRange.name(), build_range as *const u8),
            (Helper::CloneSlot.name(), clone_slot as *const u8),
            (Helper::DropValues.name(), drop_values as *const u8),
            (Helper::Fround.name(), fround as *const u8),
            (Helper::Frem.name(), frem as *const u8),
            (Helper::Enter.name(), enter as *const u8),
            (Helper::Exit.name(), exit as *const u8),
        ]
    }
}
