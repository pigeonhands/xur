//! Stepping through a run from a script: `vm::options().on_step(f)` calls
//! `f` with a [`Frame`] before every instruction the run executes (into
//! calls too), with hao-vm's debug hook. The frame says where the run is
//! (method, call depth, instruction, opcode and operand) and what it holds
//! (arguments, locals, stack); `f` can change those, jump to another
//! instruction, or stop the run. Changes apply when `f` returns.

use std::cell::RefCell;
use std::sync::{Arc, Mutex};

use facet::Facet;
use hao::dotnet::il::instruction_offsets;
use hao_vm::{DebugAction, DebugHook};
use xur_runtime::XurFn;
use xur_runtime::registry::ModuleBuilder;

use super::{VmVal, VmValue, project_val, value_of};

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
    args: Vec<VmVal>,
    locals: Vec<VmVal>,
    stack: Vec<VmVal>,
    set_args: Vec<(usize, VmVal)>,
    set_locals: Vec<(usize, VmVal)>,
    set_stack: Vec<(usize, VmVal)>,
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
        let offsets = instruction_offsets(&frame.body.instructions);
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
            operand: super::super::body::operand_text(&insn.operand, &offsets),
            args: frame.emu.args().iter().cloned().map(project_val).collect(),
            locals: frame
                .emu
                .locals()
                .iter()
                .cloned()
                .map(project_val)
                .collect(),
            stack: frame.emu.stack.iter().cloned().map(project_val).collect(),
            ..FrameState::default()
        };
        let shared = Frame(Arc::new(Mutex::new(state)));
        if let Err(e) = self.on_step.call(shared.clone()) {
            *self.error.borrow_mut() = Some(e.to_string());
            return DebugAction::Stop;
        }
        let state = shared.0.lock().unwrap();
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

fn values(list: &[VmVal]) -> Vec<VmValue> {
    list.iter().cloned().map(VmValue).collect()
}

pub(super) fn register(vm: &mut ModuleBuilder<'_>) {
    vm.ty_named::<Frame>("Frame")
        // `Ns.Type::Method`.
        .method("method", |f: &Frame| f.0.lock().unwrap().method.clone())
        // How deep in calls: 0 for the method the run started with.
        .method("depth", |f: &Frame| f.0.lock().unwrap().depth)
        // The instruction's index in its body (what `jump` takes).
        .method("index", |f: &Frame| f.0.lock().unwrap().index)
        // Its IL byte offset (`IL_000a` is 10).
        .method("offset", |f: &Frame| f.0.lock().unwrap().offset)
        .method("opcode", |f: &Frame| f.0.lock().unwrap().opcode.clone())
        .method("operand", |f: &Frame| f.0.lock().unwrap().operand.clone())
        .method("args", |f: &Frame| values(&f.0.lock().unwrap().args))
        .method("locals", |f: &Frame| values(&f.0.lock().unwrap().locals))
        // Bottom first.
        .method("stack", |f: &Frame| values(&f.0.lock().unwrap().stack))
        .named_method(
            "set_arg",
            &["index", "value"],
            |f: &Frame, i: usize, v: VmValue| {
                f.0.lock().unwrap().set_args.push((i, v.0));
            },
        )
        .named_method(
            "set_local",
            &["index", "value"],
            |f: &Frame, i: usize, v: VmValue| {
                f.0.lock().unwrap().set_locals.push((i, v.0));
            },
        )
        .named_method(
            "set_stack",
            &["index", "value"],
            |f: &Frame, i: usize, v: VmValue| {
                f.0.lock().unwrap().set_stack.push((i, v.0));
            },
        )
        // Go to instruction `index` next (instead of running this one).
        .named_method("jump", &["index"], |f: &Frame, i: usize| {
            f.0.lock().unwrap().jump = Some(i);
        })
        // End the run (run_method_with gives "stopped by the debugger").
        .method("stop", |f: &Frame| {
            f.0.lock().unwrap().stop = true;
        });
}
