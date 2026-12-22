//! Scripting the BCL intrinsics: `vm::intrinsics()` builds a handler whose
//! hooks answer for the BCL members a run reaches (a BCL method has no IL in
//! the module, so hao-vm models it instead of running it). Attach it with
//! `Options.intrinsics(i)`:
//!
//! ```text
//! let ints = vm::intrinsics()
//!     .on_call(|call| match call.method() {
//!         WellKnownMethod::Environment(EnvironmentMethod::GetProcessorCount) =>
//!             call.value(vm::Value::I32(8)),
//!         _ => call.default(),
//!     });
//! vm::run_method_with(m, [], vm::options().intrinsics(ints))
//! ```
//!
//! - `on_call(f)` — every `call`/`callvirt` of a catalog method;
//!   `on_construct(f)` — every `newobj` of a catalog type; each `f` takes an
//!   [`Call`] (`vm::IntrinsicCall`).
//! - `on_static_field(f)` — every `ldsfld` of a catalog static field; `f` takes a
//!   [`Field`] (`vm::IntrinsicField`).
//!
//! A hook answers with an [`Answer`] (`vm::Intrinsic`) built from the handle:
//! `value(v)` (the call's result), `applied()` (handled, nothing pushed — a void
//! method), `unhandled()` (treat it as an unmodeled call), `unevaluable()`
//! (abandon the run), or `default()`, which hands the member to hao-vm's own
//! handler exactly as if no hook were installed. A hook that wants to *see* what
//! the default does — to log it, or rewrite its result — calls `run_default()`,
//! which runs the default on the real stack right away and returns its answer to
//! inspect (`answer.value()`) and return as-is or replace. A hook not set passes
//! every member to the default. The default keeps the run's other options (files,
//! resources, `processor_count`).
//!
//! The stack hao-vm gives a handler (`IntrinsicCall`) is interpreter-local and
//! borrowed for the one call, while a script handle must be `'static + Send`.
//! So the handle carries an owned projection (the method and its arguments),
//! and the live call is lent to `run_default` through a thread-local slot that
//! exists only while the hook runs — see [`Live`].

use std::cell::RefCell;
use std::sync::{Arc, Mutex};

use facet::Facet;
use hao::prelude::well_known::{WellKnownField, WellKnownMethod, WellKnownNamespace};
use hao_vm::{DefaultIntrinsics, Intrinsic, IntrinsicCall, Intrinsics, Value};
use xur_runtime::registry::ModuleBuilder;
use xur_runtime::{Raise, RunResult, RuntimeError, XurFn};

use super::super::DotnetTypeSig;
use super::{VmValue, project, value_of};
use xur_runtime::lock;

/// A script hook for a call or `newobj`: `fn(IntrinsicCall) -> Intrinsic`.
pub(super) type CallFn = XurFn<fn(Call) -> Answer>;
/// A script hook for a static-field read: `fn(IntrinsicField) -> Intrinsic`.
pub(super) type FieldFn = XurFn<fn(Field) -> Answer>;

/// The hooks of a handler, as `Options.intrinsics` keeps them.
#[derive(Clone, Default)]
pub(super) struct HandlerSpec {
    on_call: Option<CallFn>,
    on_construct: Option<CallFn>,
    on_static_field: Option<FieldFn>,
}

/// An intrinsics handler under construction (`vm::intrinsics()`).
#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct Handler(Arc<Mutex<HandlerSpec>>);

impl Handler {
    /// A snapshot of the hooks, for `Options.intrinsics` to keep.
    pub(super) fn spec(&self) -> HandlerSpec {
        lock(&self.0).clone()
    }
}

/// What a hook sees of a call: the method and its arguments, projected.
struct CallState {
    /// Which live call this is, for `run_default` to find (see [`Live`]).
    id: u64,
    method: WellKnownMethod,
    construct: bool,
    args: Vec<VmValue>,
    type_args: Vec<Option<DotnetTypeSig>>,
    method_type_args: Vec<Option<DotnetTypeSig>>,
}

/// A catalog call or `newobj` a hook is asked about (`vm::IntrinsicCall`).
#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct Call(Arc<CallState>);

/// What a hook sees of a static-field read.
struct FieldState {
    id: u64,
    field: WellKnownField,
}

/// A catalog static-field read a hook is asked about (`vm::IntrinsicField`).
#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct Field(Arc<FieldState>);

#[derive(Clone)]
enum AnswerKind {
    Value(VmValue),
    Applied,
    Unhandled,
    Unevaluable,
    Default,
    /// What `run_default` got for live call `id`; the real (interpreter-local)
    /// answer stays in that call's [`Live`] slot, `value` is its projection.
    Ran {
        id: u64,
        value: Option<VmValue>,
    },
}

/// A hook's answer (`vm::Intrinsic`), built from the call or field handle.
#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct Answer(AnswerKind);

/// A hook's view of the live call while it runs: what `run_default` needs to
/// reach the real stack, and the default's answer once it has run.
struct Live {
    id: u64,
    /// The live call, lifetime-erased; null for a static-field read.
    call: *mut IntrinsicCall<'static>,
    method: Option<WellKnownMethod>,
    construct: bool,
    field: Option<WellKnownField>,
    default: *const DefaultIntrinsics<'static>,
    /// The stack as the hook found it, to undo a `run_default` the hook then
    /// overrides with its own answer.
    snapshot: Option<Vec<Value>>,
    /// Set while `run_default` is inside the default handler, which then
    /// holds the call exclusively.
    running: bool,
    /// The default's real answer, once `run_default` ran.
    ran: Option<Intrinsic>,
    /// What that answer gives the call, projected for the script.
    ran_value: Option<VmValue>,
}

thread_local! {
    /// The calls whose hooks are running on this thread, innermost last (a
    /// default that runs IL can reach another hooked member).
    static LIVE: RefCell<Vec<Live>> = const { RefCell::new(Vec::new()) };
    static NEXT_ID: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

fn next_id() -> u64 {
    NEXT_ID.with(|n| {
        let id = n.get();
        n.set(id + 1);
        id
    })
}

/// Pops `id`'s [`Live`] slot when the hook returns, even by unwinding.
struct LiveGuard;

impl Drop for LiveGuard {
    fn drop(&mut self) {
        LIVE.with(|l| l.borrow_mut().pop());
    }
}

/// Runs the default handler for live call `id`, keeping its real answer in the
/// slot and returning its projection to the script.
fn run_default(id: u64) -> RunResult<Answer> {
    let outside = || RuntimeError::new("run_default: called outside the hook it belongs to");
    // What the default needs, copied out so the slot isn't borrowed while it
    // runs; `None` when it already ran for this call.
    let todo = LIVE.with(|live| {
        let mut live = live.borrow_mut();
        let slot = live.iter_mut().rev().find(|l| l.id == id)?;
        if slot.running {
            return Some(Err(RuntimeError::new(
                "run_default: the default for this call is still running",
            )));
        }
        let todo = slot.ran.is_none().then_some((
            slot.call,
            slot.default,
            slot.method,
            slot.construct,
            slot.field,
        ));
        slot.running = todo.is_some();
        Some(Ok(todo))
    });
    let Some(todo) = todo else {
        return Err(outside());
    };
    let todo = todo?;
    if let Some((call, default, method, construct, field)) = todo {
        // SAFETY: the slot exists only while the hook for this call runs, on
        // this thread (`hooked_call`/`static_field` push it before calling the
        // script and `LiveGuard` pops it when the hook returns), and the
        // `IntrinsicCall` and `DefaultIntrinsics` it points to outlive that
        // hook. `hooked_call` doesn't touch its `IntrinsicCall` while the
        // script runs, and `running` turns away a second `run_default` for
        // the same call made from code the default itself runs, so this is
        // the only access.
        let default = unsafe { &*default };
        let (snapshot, answer, value) = match (method, field) {
            (Some(method), _) => {
                let call = unsafe { &mut *call };
                let snapshot = call.emu.stack.clone();
                let answer = if construct {
                    default.construct(method, call)
                } else {
                    default.call(method, call)
                };
                // A handler that pushes its own result answers `Applied`; the
                // result is then what it left on top of the stack.
                let returns = construct || call.signature().is_some_and(|s| !s.ret.is_void());
                let value = match &answer {
                    Intrinsic::Value(v) => Some(project(v.clone())),
                    Intrinsic::Applied if returns => call.emu.stack.last().cloned().map(project),
                    _ => None,
                };
                (Some(snapshot), answer, value)
            }
            (None, Some(field)) => {
                let answer = default.static_field(field);
                let value = match &answer {
                    Intrinsic::Value(v) => Some(project(v.clone())),
                    _ => None,
                };
                (None, answer, value)
            }
            (None, None) => return Err(outside()),
        };
        LIVE.with(|live| {
            if let Some(slot) = live.borrow_mut().iter_mut().rev().find(|l| l.id == id) {
                slot.running = false;
                slot.snapshot = snapshot;
                slot.ran = Some(answer);
                slot.ran_value = value;
            }
        });
    }
    let value = LIVE.with(|live| {
        let live = live.borrow();
        live.iter().rev().find(|l| l.id == id)?.ran_value.clone()
    });
    Ok(Answer(AnswerKind::Ran { id, value }))
}

/// hao-vm's intrinsics handler, asking the script's hooks and passing anything
/// they leave (or that has no hook) to `default`. A hook's error is kept and
/// reported when the run ends; the run is abandoned from that call on.
pub(super) struct ScriptIntrinsics<'a> {
    pub(super) spec: &'a HandlerSpec,
    pub(super) default: &'a DefaultIntrinsics<'a>,
    pub(super) error: RefCell<Option<String>>,
}

impl ScriptIntrinsics<'_> {
    fn hooked_call(
        &self,
        hook: &CallFn,
        method: WellKnownMethod,
        construct: bool,
        call: &mut IntrinsicCall<'_>,
    ) -> Intrinsic {
        if self.error.borrow().is_some() {
            return Intrinsic::Unevaluable;
        }
        let id = next_id();
        let state = CallState {
            id,
            method,
            construct,
            args: peek_args(call).into_iter().map(project).collect(),
            type_args: type_args(|i| call.type_arg(i)),
            method_type_args: type_args(|i| call.method_type_arg(i)),
        };
        LIVE.with(|l| {
            l.borrow_mut().push(Live {
                id,
                // Lifetime-erased for the slot; see `run_default`.
                call: (call as *mut IntrinsicCall<'_>).cast(),
                method: Some(method),
                construct,
                field: None,
                default: (self.default as *const DefaultIntrinsics<'_>).cast(),
                snapshot: None,
                running: false,
                ran: None,
                ran_value: None,
            })
        });
        let guard = LiveGuard;
        let answer = hook.call(Call(Arc::new(state)));
        // Take what `run_default` left in this call's slot before it's popped.
        let (snapshot, ran) = LIVE.with(|l| {
            let mut l = l.borrow_mut();
            let slot = l.last_mut().expect("this call's slot");
            (slot.snapshot.take(), slot.ran.take())
        });
        drop(guard);
        let answer = match answer {
            Ok(answer) => answer.0,
            Err(e) => {
                *self.error.borrow_mut() = Some(e.to_string());
                return Intrinsic::Unevaluable;
            }
        };
        // The default's own answer: return it with the stack it left.
        if let AnswerKind::Ran { id: ran_id, .. } = answer
            && ran_id == id
            && let Some(ran) = ran
        {
            return ran;
        }
        if let AnswerKind::Default = answer {
            if let Some(ran) = ran {
                return ran;
            }
            return if construct {
                self.default.construct(method, call)
            } else {
                self.default.call(method, call)
            };
        }
        // The hook's own answer: undo a default it ran, then apply this one.
        if let Some(snapshot) = snapshot {
            call.emu.stack = snapshot;
        }
        match answer {
            AnswerKind::Value(v) => {
                call.pop_args();
                Intrinsic::Value(value_of(&v))
            }
            AnswerKind::Applied => {
                call.pop_args();
                Intrinsic::Applied
            }
            AnswerKind::Unhandled => Intrinsic::Unhandled,
            // A `Ran` from another call (a handle kept from an outer hook) is
            // no answer for this one.
            AnswerKind::Unevaluable | AnswerKind::Ran { .. } => Intrinsic::Unevaluable,
            AnswerKind::Default => unreachable!("handled above"),
        }
    }
}

impl Intrinsics for ScriptIntrinsics<'_> {
    fn call(&self, method: WellKnownMethod, call: &mut IntrinsicCall<'_>) -> Intrinsic {
        match &self.spec.on_call {
            Some(hook) => self.hooked_call(hook, method, false, call),
            None => self.default.call(method, call),
        }
    }

    fn construct(&self, method: WellKnownMethod, call: &mut IntrinsicCall<'_>) -> Intrinsic {
        match &self.spec.on_construct {
            Some(hook) => self.hooked_call(hook, method, true, call),
            None => self.default.construct(method, call),
        }
    }

    fn static_field(&self, field: WellKnownField) -> Intrinsic {
        let Some(hook) = &self.spec.on_static_field else {
            return self.default.static_field(field);
        };
        if self.error.borrow().is_some() {
            return Intrinsic::Unevaluable;
        }
        let id = next_id();
        LIVE.with(|l| {
            l.borrow_mut().push(Live {
                id,
                call: std::ptr::null_mut(),
                method: None,
                construct: false,
                field: Some(field),
                default: (self.default as *const DefaultIntrinsics<'_>).cast(),
                snapshot: None,
                running: false,
                ran: None,
                ran_value: None,
            })
        });
        let guard = LiveGuard;
        let answer = hook.call(Field(Arc::new(FieldState { id, field })));
        let ran = LIVE.with(|l| l.borrow_mut().last_mut().and_then(|s| s.ran.take()));
        drop(guard);
        match answer {
            Ok(Answer(AnswerKind::Value(v))) => Intrinsic::Value(value_of(&v)),
            Ok(Answer(AnswerKind::Ran { id: ran_id, .. })) if ran_id == id => {
                ran.unwrap_or(Intrinsic::Unhandled)
            }
            Ok(Answer(AnswerKind::Default)) => {
                ran.unwrap_or_else(|| self.default.static_field(field))
            }
            Ok(Answer(AnswerKind::Unhandled | AnswerKind::Applied)) => Intrinsic::Unhandled,
            Ok(Answer(AnswerKind::Unevaluable | AnswerKind::Ran { .. })) => Intrinsic::Unevaluable,
            Err(e) => {
                *self.error.borrow_mut() = Some(e.to_string());
                Intrinsic::Unevaluable
            }
        }
    }
}

/// The call's arguments, receiver first, without popping them.
fn peek_args(call: &IntrinsicCall<'_>) -> Vec<Value> {
    let Some(sig) = call.signature() else {
        return Vec::new();
    };
    let receiver = sig.has_this() && !call.token.is_ctor();
    let count = sig.params.len() + usize::from(receiver);
    let stack = &call.emu.stack;
    stack[stack.len().saturating_sub(count)..].to_vec()
}

/// The type arguments `arg(0)`, `arg(1)`, … gives, up to the first missing one.
fn type_args(
    arg: impl Fn(usize) -> Option<hao::dotnet::signature::TypeSig>,
) -> Vec<Option<DotnetTypeSig>> {
    (0..)
        .map_while(|i| arg(i).map(|t| Some(DotnetTypeSig(t))))
        .collect()
}

/// `Namespace.Type::Method`.
fn method_name(method: WellKnownMethod) -> String {
    let (namespace, name) = method.declaring().full_name();
    format!("{namespace}.{name}::{}", method.method_name())
}

pub(super) fn register(vm: &mut ModuleBuilder<'_>) {
    vm.function("intrinsics", || {
        Handler(Arc::new(Mutex::new(HandlerSpec::default())))
    });

    vm.ty_named::<Handler>("Intrinsics")
        // Answer every `call`/`callvirt` of a catalog method with `f(call)`.
        .named_method("on_call", &["f"], |h: &Handler, f: CallFn| -> Handler {
            lock(&h.0).on_call = Some(f);
            h.clone()
        })
        // Answer every `newobj` of a catalog type with `f(call)`.
        .named_method(
            "on_construct",
            &["f"],
            |h: &Handler, f: CallFn| -> Handler {
                lock(&h.0).on_construct = Some(f);
                h.clone()
            },
        )
        // Answer every `ldsfld` of a catalog static field with `f(field)`.
        .named_method(
            "on_static_field",
            &["f"],
            |h: &Handler, f: FieldFn| -> Handler {
                lock(&h.0).on_static_field = Some(f);
                h.clone()
            },
        );

    vm.ty_named::<Call>("IntrinsicCall")
        // The catalog method, e.g. `WellKnownMethod::String(StringMethod::Concat2)`.
        .method("method", |c: &Call| c.0.method)
        // `Namespace.Type::Method`, e.g. `System.String::Concat`.
        .method("name", |c: &Call| method_name(c.0.method))
        // The declaring type's namespace, e.g. `WellKnownNamespace::System`.
        .method("namespace", |c: &Call| -> WellKnownNamespace {
            c.0.method.namespace()
        })
        // Whether this is a `newobj` (from `on_construct`) rather than a call.
        .method("is_construct", |c: &Call| c.0.construct)
        // The arguments, receiver first (none for a `newobj`), as the stack holds
        // them; reading them doesn't consume them.
        .method("args", |c: &Call| c.0.args.clone())
        // The `i`th type argument of the generic type the method is declared on
        // (`TValue` of `Dictionary<string, int>` is 1).
        .named_method("type_arg", &["i"], |c: &Call, i: usize| {
            c.0.type_args.get(i).cloned().flatten()
        })
        // The `i`th type argument of a generic method (`T` of `Array.Empty<int>`).
        .named_method("method_type_arg", &["i"], |c: &Call, i: usize| {
            c.0.method_type_args.get(i).cloned().flatten()
        })
        // Handled: the call's arguments are consumed and it returns `value`.
        .named_method("value", &["value"], |_c: &Call, v: VmValue| {
            Answer(AnswerKind::Value(v))
        })
        // Handled with nothing pushed: a void method (arguments consumed).
        .method("applied", |_c: &Call| Answer(AnswerKind::Applied))
        // Not handled: the call goes the unmodeled way (an unknown result).
        .method("unhandled", |_c: &Call| Answer(AnswerKind::Unhandled))
        // Handled, but the result can't be known: the run is abandoned.
        .method("unevaluable", |_c: &Call| Answer(AnswerKind::Unevaluable))
        // Pass the call to the built-in handler, as if no hook were installed.
        .method("default", |_c: &Call| Answer(AnswerKind::Default))
        // Run the built-in handler now and return its answer, to inspect
        // (`answer.value()`) and return as-is, or replace with another answer.
        .method("run_default", |c: &Call| Raise(run_default(c.0.id)));

    vm.ty_named::<Field>("IntrinsicField")
        // The catalog field, e.g. `WellKnownField::String(StringField::Empty)`.
        .method("field", |f: &Field| f.0.field)
        // `Namespace.Type::Field`, e.g. `System.String::Empty`.
        .method("name", |f: &Field| {
            let (namespace, name) = f.0.field.declaring().full_name();
            format!("{namespace}.{name}::{}", f.0.field.field_name())
        })
        // The field reads as `value`.
        .named_method("value", &["value"], |_f: &Field, v: VmValue| {
            Answer(AnswerKind::Value(v))
        })
        // Not handled: the field reads as unknown.
        .method("unhandled", |_f: &Field| Answer(AnswerKind::Unhandled))
        // The value can't be known: the run is abandoned.
        .method("unevaluable", |_f: &Field| Answer(AnswerKind::Unevaluable))
        // Read it with the built-in handler, as if no hook were installed.
        .method("default", |_f: &Field| Answer(AnswerKind::Default))
        // Read it with the built-in handler now and return its answer.
        .method("run_default", |f: &Field| Raise(run_default(f.0.id)));

    vm.ty_named::<Answer>("Intrinsic")
        // The value this answer gives the call, if it gives one.
        .method("value", |a: &Answer| -> Option<VmValue> {
            match &a.0 {
                AnswerKind::Value(v) => Some(v.clone()),
                AnswerKind::Ran { value, .. } => value.clone(),
                _ => None,
            }
        });
}
