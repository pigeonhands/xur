//! Where compiled code checks parameter types.
//!
//! A typed parameter's body starts with `check rN: T`. When interpreted, that
//! check can change the value: an integer is range-checked and retyped to the
//! parameter's width, an untyped record becomes the struct. Compiled code runs
//! these checks where a value *enters* it, not in the callee's body:
//!
//! - The wrapper (every entry from the interpreter, and every trampoline call)
//!   runs the interpreter's own check on each parameter, in place in the frame.
//! - A direct call from compiled code checks the arguments it passes: a native
//!   scalar is already of the parameter's type; a heap value of a type that
//!   never coerces (a string, list, …) is checked as it is passed; one that may
//!   need coercing (a struct, enum or `record`) goes through the callee's
//!   wrapper instead, which can store the coerced value. An argument whose
//!   declared type in the caller is the parameter's type (a parameter passed
//!   on, a field of that type, a call's declared result) needs no check at all:
//!   that type was enforced where the value came from.
//!
//! So the callee's body skips its entry checks ([`ParamChecks::entry_count`]).

use std::collections::HashMap;

use xur_bytecode::{Function, InstKind, RtType};
use xur_span::Span;

use crate::FnSource;
use crate::analysis::{NativeTy, checks_heap_type, native_ty};

/// How a direct call passes its arguments.
pub(crate) enum CallArgs {
    /// Call the callee's compiled body directly, first checking each listed
    /// `(argument register, pinned type, span of the callee's own check)`.
    Direct(Vec<(u32, usize, Span)>),
    /// Call through the callee's wrapper, which checks (and may coerce) every
    /// parameter: some argument may need a coercion.
    ViaWrapper,
}

/// The parameter checks a function's compiled code runs. Types are indices
/// into [`ParamChecks::pinned`], which the compiler keeps alive for the code.
#[derive(Default)]
pub(crate) struct ParamChecks {
    /// Each typed parameter's `(register, pinned type, span of its check)`,
    /// checked by the wrapper.
    pub(crate) entry: Vec<(u32, usize, Span)>,
    /// How many leading instructions of the entry block are those checks, which
    /// the body skips.
    pub(crate) entry_count: usize,
    /// For each `CallStatic`, by `(block, instruction)`, how it passes its
    /// arguments.
    pub(crate) calls: HashMap<(usize, usize), CallArgs>,
    /// The types the checks name.
    pub(crate) pinned: Vec<RtType>,
}

impl ParamChecks {
    fn pin(&mut self, ty: &RtType) -> usize {
        self.pinned.push(ty.clone());
        self.pinned.len() - 1
    }
}

/// The leading `check rN: T` instructions of `function`'s entry block that
/// check a parameter, as `(register, type, span of the check)`.
pub(crate) fn entry_checks(function: &Function) -> Vec<(u32, &RtType, Span)> {
    let Some(entry) = function.blocks.first() else {
        return Vec::new();
    };
    entry
        .insts
        .iter()
        .map_while(|inst| match &inst.kind {
            InstKind::CheckType {
                value,
                ty,
                coerce: false,
            } if (value.0 as usize) < crate::analysis::inputs(function) => {
                Some((value.0, ty, inst.span))
            }
            _ => None,
        })
        .collect()
}

/// Plans `function`'s parameter checks, given its registers' native types.
pub(crate) fn plan(
    function: &Function,
    source: &dyn FnSource,
    types: &[NativeTy],
    captures: &[Option<RtType>],
) -> ParamChecks {
    let mut checks = ParamChecks::default();
    let entry = entry_checks(function);
    checks.entry_count = entry.len();
    let declared = crate::static_types::declared_types(function, source, captures);
    for (reg, ty, span) in entry {
        let pinned = checks.pin(ty);
        checks.entry.push((reg, pinned, span));
    }
    for (block_index, block) in function.blocks.iter().enumerate() {
        for (inst_index, inst) in block.insts.iter().enumerate() {
            let InstKind::CallStatic { def, args, .. } = &inst.kind else {
                continue;
            };
            let Some(callee) = source.get(def.as_u32()) else {
                continue;
            };
            let call = call_args(&callee, args, types, &declared, &mut checks);
            checks.calls.insert((block_index, inst_index), call);
        }
    }
    checks
}

/// How a direct call to `callee` with `args` checks them.
fn call_args(
    callee: &Function,
    args: &[xur_bytecode::Reg],
    types: &[NativeTy],
    declared: &[Option<RtType>],
    checks: &mut ParamChecks,
) -> CallArgs {
    let mut arg_checks = Vec::new();
    for (param, ty, span) in entry_checks(callee) {
        let Some(arg) = args.get(param as usize) else {
            continue;
        };
        if declared[arg.0 as usize].as_ref() == Some(ty) {
            // Proven: the caller's value already has the parameter's type.
            continue;
        }
        let held = types[arg.0 as usize];
        if !held.is_heap() {
            // A native scalar: inference gave the argument the parameter's own
            // native type, and a native value is always in its type's range.
            continue;
        }
        if native_ty(ty) != Some(NativeTy::Heap) || !checks_heap_type(ty) {
            // A struct/enum/record parameter, which may need a coercion, or a
            // scalar parameter given a heap value: let the wrapper handle it.
            return CallArgs::ViaWrapper;
        }
        let pinned = checks.pin(ty);
        arg_checks.push((arg.0, pinned, span));
    }
    CallArgs::Direct(arg_checks)
}
