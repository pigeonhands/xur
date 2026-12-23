//! Per-opcode control of a run: `vm::machine()` (or `vm::sandbox()`) builds a
//! [`Machine`] whose `override_op(opcode, f)` replaces an opcode's semantics
//! with a script closure `f(Op) -> OpStep`, and whose `disable(opcode)` removes
//! an opcode (a method that needs it bails). Attach it with `Options.machine(m)`.
//!
//! The override closure hao-vm wants is `Fn(&Instruction, &mut Emulator,
//! &mut Ctx) -> Step + 'static`, so it can't borrow anything from the run. The
//! closure here captures only the `'static` script hook and a shared error cell,
//! and builds a scoped [`Op`] from the borrowed emulator *inside* each call (like
//! [`super::step`]'s `Frame`). `Op`'s stack is a working copy: `pop`/`push`
//! mutate it immediately (so a script reads what it popped), and it is written
//! back to the emulator after the hook returns — unless the hook returns
//! `op.default()`, which delegates to the built-in semantics with the real
//! emulator untouched.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use facet::Facet;
use hao::dotnet::il::{Instruction, OpCode, instruction_offsets};
use hao_vm::{Ctx, Emulator, Step, Vm, builtin_step};
use xur_runtime::registry::ModuleBuilder;
use xur_runtime::{Raise, XurFn};

use super::step::in_range;
use super::{VmValue, project, value_of};
use xur_runtime::lock;

/// A script callback that runs one opcode: `fn(Op) -> OpStep`.
pub(super) type OverrideFn = XurFn<fn(Op) -> OpStep>;

/// The opcode layer of a run, as `Options.machine` consumes it. Opcodes are the
/// reflected `dotnet::OpCode` enum (`OpCode::Add`, ...), so a bad opcode can't
/// be named at all.
#[derive(Clone, Default)]
pub(super) struct MachineSpec {
    preset: Preset,
    overrides: Vec<(OpCode, OverrideFn)>,
    /// Opcodes turned on over the preset. An opcode is in at most one of
    /// `enabled` and `disabled`: the later call wins.
    enabled: Vec<OpCode>,
    disabled: Vec<OpCode>,
}

/// The opcode set a machine starts from.
#[derive(Clone, Copy, Default)]
enum Preset {
    /// Every opcode, with its built-in semantics.
    #[default]
    Full,
    /// No opcode: an allow-list built up with `enable`.
    Empty,
    /// The opcodes that only compute on what the method was given.
    Sandbox,
}

/// A configurable opcode set for a run (`vm::machine()` / `vm::sandbox()`).
#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct Machine(Arc<Mutex<MachineSpec>>);

impl Machine {
    /// A thread-safe snapshot of the spec, for `Options.machine` to keep.
    pub(super) fn spec(&self) -> MachineSpec {
        lock(&self.0).clone()
    }
}

/// What an override sees of the instruction about to run, and the edits it makes.
/// `stack` is a working copy: `pop`/`push`/`peek` act on it, and it is written
/// back to the emulator when the hook returns a non-`default` step.
struct OpState {
    opcode: String,
    operand: String,
    depth: i64,
    pc: i64,
    args: Vec<VmValue>,
    locals: Vec<VmValue>,
    stack: Vec<VmValue>,
    /// How many instructions the body has.
    instructions: usize,
    set_args: Vec<(usize, VmValue)>,
    set_locals: Vec<(usize, VmValue)>,
}

/// The instruction an override is running, as its closure sees it.
#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct Op(Arc<Mutex<OpState>>);

#[derive(Clone)]
enum StepKind {
    Advance,
    Jump(usize),
    Return(VmValue),
    Bail,
    Default,
}

/// What an override decides: advance, jump, return, bail, or delegate to the
/// built-in semantics. Built with `op.advance()`/`jump()`/`ret()`/`bail()`/
/// `default()`.
#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct OpStep(StepKind);

/// Build the real hao-vm `Vm` from a spec. A script error from an override is
/// stashed in `error` and surfaces after the run.
pub(super) fn build(spec: &MachineSpec, error: Rc<RefCell<Option<String>>>) -> Vm {
    let mut vm = match spec.preset {
        Preset::Full => Vm::full(),
        Preset::Empty => Vm::empty(),
        Preset::Sandbox => Vm::sandbox(),
    };
    vm = vm.enable_all(spec.enabled.iter().copied());
    for op in &spec.disabled {
        vm = vm.disable(*op);
    }
    for (op, hook) in &spec.overrides {
        let hook = hook.clone();
        let error = Rc::clone(&error);
        vm = vm.override_op(*op, move |insn, emu, ctx| {
            run_override(&hook, &error, insn, emu, ctx)
        });
    }
    vm
}

/// One override call: project the instruction + emulator into an [`Op`], run the
/// script hook, then map its [`OpStep`] back (delegating to [`builtin_step`] for
/// `default`, otherwise writing the working copy back to the emulator).
fn run_override(
    hook: &OverrideFn,
    error: &Rc<RefCell<Option<String>>>,
    insn: &Instruction,
    emu: &mut Emulator,
    ctx: &mut Ctx,
) -> Step {
    if error.borrow().is_some() {
        return Step::Bail;
    }
    let offsets = instruction_offsets(ctx.code);
    let state = OpState {
        opcode: insn.opcode.name().to_owned(),
        operand: super::super::body::operand_text(insn, &offsets),
        depth: ctx.depth as i64,
        pc: ctx.pc as i64,
        args: emu.args().iter().cloned().map(project).collect(),
        locals: emu.locals().iter().cloned().map(project).collect(),
        stack: emu.stack.iter().cloned().map(project).collect(),
        instructions: ctx.code.len(),
        set_args: Vec::new(),
        set_locals: Vec::new(),
    };
    let op = Op(Arc::new(Mutex::new(state)));
    let outcome = match hook.call(op.clone()) {
        Ok(step) => step,
        Err(e) => {
            *error.borrow_mut() = Some(e.to_string());
            return Step::Bail;
        }
    };
    if let StepKind::Default = outcome.0 {
        // Decorator: ignore any working-copy edits, run the built-in on the real
        // emulator so semantics are exact.
        return builtin_step(insn, emu, ctx);
    }
    let st = lock(&op.0);
    emu.stack = st.stack.iter().map(value_of).collect();
    for (i, v) in &st.set_args {
        emu.set_arg(*i, value_of(v));
    }
    for (i, v) in &st.set_locals {
        emu.set_local(*i, value_of(v));
    }
    match &outcome.0 {
        StepKind::Advance => Step::Advance,
        // An `OpStep` can outlive the `Op` that checked it.
        StepKind::Jump(n) => match in_range("instruction", *n, ctx.code.len(), "the body has") {
            Ok(()) => Step::Jump(*n),
            Err(e) => {
                *error.borrow_mut() = Some(e.to_string());
                Step::Bail
            }
        },
        StepKind::Return(v) => Step::Return(value_of(v)),
        StepKind::Bail => Step::Bail,
        StepKind::Default => unreachable!("handled above"),
    }
}

fn values(list: &[VmValue]) -> Vec<VmValue> {
    list.to_vec()
}

pub(super) fn register(vm: &mut ModuleBuilder<'_>) {
    vm.function("machine", || {
        Machine(Arc::new(Mutex::new(MachineSpec::default())))
    })
    .function("sandbox", || {
        Machine(Arc::new(Mutex::new(MachineSpec {
            preset: Preset::Sandbox,
            ..MachineSpec::default()
        })))
    })
    // A machine with no opcode available: an allow-list, built up with
    // `enable`.
    .function("machine_empty", || {
        Machine(Arc::new(Mutex::new(MachineSpec {
            preset: Preset::Empty,
            ..MachineSpec::default()
        })))
    });

    vm.ty_named::<Machine>("Machine")
        // Replace an opcode (e.g. `dotnet::OpCode::Add`) with `f(op)`, which
        // returns an `OpStep` (`op.advance()` / `op.default()` / ...).
        .named_method(
            "override_op",
            &["opcode", "f"],
            |m: &Machine, opcode: OpCode, f: OverrideFn| -> Machine {
                lock(&m.0).overrides.push((opcode, f));
                m.clone()
            },
        )
        // Remove an opcode: a method that uses it bails (a sandbox tool).
        .named_method(
            "disable",
            &["opcode"],
            |m: &Machine, opcode: OpCode| -> Machine {
                let mut spec = lock(&m.0);
                spec.enabled.retain(|enabled| *enabled != opcode);
                spec.disabled.push(opcode);
                drop(spec);
                m.clone()
            },
        )
        // Turn an opcode on, with its built-in semantics (over
        // `vm::machine_empty()` or `vm::sandbox()`, or after a `disable`).
        .named_method(
            "enable",
            &["opcode"],
            |m: &Machine, opcode: OpCode| -> Machine {
                let mut spec = lock(&m.0);
                spec.disabled.retain(|disabled| *disabled != opcode);
                spec.enabled.push(opcode);
                drop(spec);
                m.clone()
            },
        )
        // The opcodes this machine refuses, in encoding order.
        .method("disabled", |m: &Machine| -> Vec<OpCode> {
            build(&m.spec(), Rc::new(RefCell::new(None)))
                .disabled()
                .collect()
        })
        // Whether this machine can run `body` without reaching a disabled
        // opcode: a pre-flight that refuses untrusted input up front.
        .named_method(
            "can_run",
            &["body"],
            |m: &Machine, body: crate::re::dotnet::DotnetMethodBody| -> bool {
                build(&m.spec(), Rc::new(RefCell::new(None)))
                    .can_run(&body.0)
                    .is_ok()
            },
        )
        // The first opcode of `body` this machine refuses, or `none` when it
        // can run the whole body.
        .named_method(
            "refused_opcode",
            &["body"],
            |m: &Machine, body: crate::re::dotnet::DotnetMethodBody| -> Option<OpCode> {
                build(&m.spec(), Rc::new(RefCell::new(None)))
                    .can_run(&body.0)
                    .err()
            },
        );

    vm.ty_named::<Op>("Op")
        .method("opcode", |o: &Op| lock(&o.0).opcode.clone())
        .method("operand", |o: &Op| lock(&o.0).operand.clone())
        // How deep in calls (0 for the method the run started with).
        .method("depth", |o: &Op| lock(&o.0).depth)
        // This instruction's index in its body.
        .method("pc", |o: &Op| lock(&o.0).pc)
        .method("args", |o: &Op| values(&lock(&o.0).args))
        .method("locals", |o: &Op| values(&lock(&o.0).locals))
        // The evaluation stack (bottom first), as this override has left it.
        .method("stack", |o: &Op| values(&lock(&o.0).stack))
        // Pop the top of the stack (`unknown` if empty).
        .method("pop", |o: &Op| -> VmValue {
            lock(&o.0).stack.pop().unwrap_or(VmValue::Unknown)
        })
        // The top of the stack without removing it (`unknown` if empty).
        .method("peek", |o: &Op| -> VmValue {
            lock(&o.0).stack.last().cloned().unwrap_or(VmValue::Unknown)
        })
        .named_method("push", &["value"], |o: &Op, v: VmValue| {
            lock(&o.0).stack.push(v);
        })
        .named_method(
            "set_arg",
            &["index", "value"],
            |o: &Op, i: usize, v: VmValue| -> Raise<()> {
                let mut state = lock(&o.0);
                Raise(
                    in_range("argument", i, state.args.len(), "the frame has")
                        .map(|()| state.set_args.push((i, v))),
                )
            },
        )
        .named_method(
            "set_local",
            &["index", "value"],
            |o: &Op, i: usize, v: VmValue| -> Raise<()> {
                let mut state = lock(&o.0);
                Raise(
                    in_range("local", i, state.locals.len(), "the frame has")
                        .map(|()| state.set_locals.push((i, v))),
                )
            },
        )
        // Fall through to the next instruction.
        .method("advance", |_o: &Op| OpStep(StepKind::Advance))
        // Jump to an absolute instruction index.
        .named_method("jump", &["index"], |o: &Op, i: usize| -> Raise<OpStep> {
            Raise(
                in_range("instruction", i, lock(&o.0).instructions, "the body has")
                    .map(|()| OpStep(StepKind::Jump(i))),
            )
        })
        // Return `value` from the method.
        .named_method("ret", &["value"], |_o: &Op, v: VmValue| {
            OpStep(StepKind::Return(v))
        })
        // Abandon the run.
        .method("bail", |_o: &Op| OpStep(StepKind::Bail))
        // Run the built-in semantics for this opcode (any stack edits ignored).
        .method("default", |_o: &Op| OpStep(StepKind::Default));

    vm.ty_named::<OpStep>("OpStep");
}
