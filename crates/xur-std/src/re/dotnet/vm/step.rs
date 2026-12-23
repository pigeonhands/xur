//! Stepping through a run from a script: `vm::options().on_step(f)` calls
//! `f` with a [`Frame`] before every instruction the run executes (into
//! calls too), with hao-vm's debug hook. The frame says where the run is
//! (method, call depth, instruction, opcode and operand) and what it holds
//! (arguments, locals, stack); `f` can change those, jump to another
//! instruction, or stop the run. Changes apply when `f` returns.

use std::cell::RefCell;
use std::sync::{Arc, Mutex};

use facet::Facet;
use hao::dotnet::il::InstructionFormat;
use hao_vm::{DebugAction, DebugHook};
use xur_runtime::registry::ModuleBuilder;
use xur_runtime::{Raise, RunResult, RuntimeError, XurFn};

use super::{VmValue, project, value_of};
use xur_runtime::lock;

/// A script callback that sees each instruction: `fn(frame)`.
pub(super) type StepFn = XurFn<fn(Frame)>;

/// What the callback sees of the frame, and the changes it asks for.
#[derive(Default)]
struct FrameState {
    method: String,
    depth: i64,
    index: i64,
    offset: i64,
    opcode: String,
    operand: String,
    args: Vec<VmValue>,
    locals: Vec<VmValue>,
    stack: Vec<VmValue>,
    /// How many instructions the body has.
    instructions: usize,
    set_args: Vec<(usize, VmValue)>,
    set_locals: Vec<(usize, VmValue)>,
    set_stack: Vec<(usize, VmValue)>,
    jump: Option<usize>,
    stop: bool,
}

/// The frame an instruction is about to run in, as `on_step` sees it.
#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct Frame(Arc<Mutex<FrameState>>);

/// hao-vm's debug hook, calling the script's `on_step`; its error (if
/// any) stops the run and is reported when it ends.
pub(super) struct Stepper<'a> {
    pub(super) on_step: &'a StepFn,
    pub(super) error: RefCell<Option<String>>,
}

impl DebugHook for Stepper<'_> {
    fn step(&self, frame: &mut hao_vm::Frame<'_>) -> DebugAction {
        if self.error.borrow().is_some() {
            return DebugAction::Stop;
        }
        let offsets = super::super::types::written_offsets(&frame.body);
        let insn = &frame.body.instructions[frame.pc];
        let state = FrameState {
            method: frame.method.map_or_else(String::new, |m| {
                let m = m.get();
                match m.declaring_type.upgrade() {
                    Some(ty) => format!("{}::{}", ty.get().full_name(), m.name),
                    None => m.name.clone(),
                }
            }),
            depth: frame.depth as i64,
            index: frame.pc as i64,
            offset: i64::from(offsets.get(frame.pc).copied().unwrap_or(0)),
            opcode: insn.opcode.to_string(),
            operand: frame
                .body
                .format_operand(frame.pc, &InstructionFormat::default())
                .unwrap_or_default(),
            args: frame.emu.args().iter().cloned().map(project).collect(),
            locals: frame.emu.locals().iter().cloned().map(project).collect(),
            stack: frame.emu.stack.iter().cloned().map(project).collect(),
            instructions: frame.body.instructions.len(),
            ..FrameState::default()
        };
        let shared = Frame(Arc::new(Mutex::new(state)));
        if let Err(e) = self.on_step.call(shared.clone()) {
            *self.error.borrow_mut() = Some(e.to_string());
            return DebugAction::Stop;
        }
        let state = lock(&shared.0);
        for (i, v) in &state.set_args {
            frame.emu.set_arg(*i, value_of(v));
        }
        for (i, v) in &state.set_locals {
            frame.emu.set_local(*i, value_of(v));
        }
        for (i, v) in &state.set_stack {
            if let Some(slot) = frame.emu.stack.get_mut(*i) {
                *slot = value_of(v);
            }
        }
        if state.stop {
            DebugAction::Stop
        } else if let Some(to) = state.jump.filter(|&to| to < frame.body.instructions.len()) {
            DebugAction::Jump(to)
        } else {
            DebugAction::Continue
        }
    }
}

/// An error unless `index` is one of the `count` things of this `kind` (an
/// argument, a local, ...): a change to a slot that isn't there would
/// otherwise be dropped without a word.
pub(super) fn in_range(kind: &str, index: usize, count: usize, has: &str) -> RunResult<()> {
    if index < count {
        Ok(())
    } else {
        Err(RuntimeError::new(format!(
            "no {kind} {index}: {has} {count}"
        )))
    }
}

fn values(list: &[VmValue]) -> Vec<VmValue> {
    list.to_vec()
}

pub(super) fn register(vm: &mut ModuleBuilder<'_>) {
    vm.ty_named::<Frame>("Frame")
        // `Ns.Type::Method`.
        .method("method", |f: &Frame| lock(&f.0).method.clone())
        // How deep in calls: 0 for the method the run started with.
        .method("depth", |f: &Frame| lock(&f.0).depth)
        // The instruction's index in its body (what `jump` takes).
        .method("index", |f: &Frame| lock(&f.0).index)
        // Its IL byte offset (`IL_000a` is 10).
        .method("offset", |f: &Frame| lock(&f.0).offset)
        .method("opcode", |f: &Frame| lock(&f.0).opcode.clone())
        .method("operand", |f: &Frame| lock(&f.0).operand.clone())
        .method("args", |f: &Frame| values(&lock(&f.0).args))
        .method("locals", |f: &Frame| values(&lock(&f.0).locals))
        // Bottom first.
        .method("stack", |f: &Frame| values(&lock(&f.0).stack))
        .named_method(
            "set_arg",
            &["index", "value"],
            |f: &Frame, i: usize, v: VmValue| -> Raise<()> {
                let mut state = lock(&f.0);
                Raise(
                    in_range("argument", i, state.args.len(), "the frame has")
                        .map(|()| state.set_args.push((i, v))),
                )
            },
        )
        .named_method(
            "set_local",
            &["index", "value"],
            |f: &Frame, i: usize, v: VmValue| -> Raise<()> {
                let mut state = lock(&f.0);
                Raise(
                    in_range("local", i, state.locals.len(), "the frame has")
                        .map(|()| state.set_locals.push((i, v))),
                )
            },
        )
        .named_method(
            "set_stack",
            &["index", "value"],
            |f: &Frame, i: usize, v: VmValue| -> Raise<()> {
                let mut state = lock(&f.0);
                Raise(
                    in_range("stack slot", i, state.stack.len(), "the stack holds")
                        .map(|()| state.set_stack.push((i, v))),
                )
            },
        )
        // Go to instruction `index` next (instead of running this one).
        .named_method("jump", &["index"], |f: &Frame, i: usize| -> Raise<()> {
            let mut state = lock(&f.0);
            Raise(
                in_range("instruction", i, state.instructions, "the body has")
                    .map(|()| state.jump = Some(i)),
            )
        })
        // End the run (run_method_with gives "stopped by the debugger").
        .method("stop", |f: &Frame| {
            lock(&f.0).stop = true;
        });
}
