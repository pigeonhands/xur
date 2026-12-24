//! Turns a method call on a struct or enum the program declares into a direct
//! call of the method.
//!
//! `receiver.method(args)` dispatches on the receiver at runtime, through the
//! VM. When the receiver's declared type is a struct or enum written in xur
//! (see `static_types`), the VM's lookup is already decided: the `impl`
//! function `method` of that type, called with the receiver first. Rewriting
//! the call to that function lets it compile like any other static call, so a
//! compiled method is called natively instead of through a trampoline.
//!
//! A type's own methods win over everything else in the VM's lookup, so a
//! method the type has is exactly what the VM would call. A method it doesn't
//! have (a builtin one) stays a dynamic call, and so does a generic one
//! (`Option::unwrap`): a direct call returns its `T` as a whole value, while
//! the dynamic call's result is typed by its use.

use std::sync::Arc;

use xur_bytecode::{Function, InstKind, RtType};
use xur_resolve::DefId;

use crate::FnSource;

/// `function` ready to analyse and compile: its unreachable blocks emptied
/// (see `prune`), its assigned results split (see `assignments`), each number a check converts in a register of its own (see
/// `conversions`) and its method calls on declared structs and enums made
/// direct calls. A closure body's captures have the types in
/// `capture_types`.
pub(crate) fn prepare(
    function: Arc<Function>,
    source: &dyn FnSource,
    capture_types: &[Option<RtType>],
) -> Arc<Function> {
    let function = crate::prune::prune_unreachable(function);
    let function = crate::assignments::split_assigned_results(function);
    let function = crate::conversions::separate_conversions(function);
    let declared = crate::static_types::declared_types(&function, source, capture_types);
    // The method the VM would call, if it takes the receiver and `arg_count`
    // arguments (a call with the wrong number stays dynamic, to raise there).
    let method_of = |receiver: xur_bytecode::Reg, method, arg_count: usize| {
        let Some(RtType::Adt { def, .. }) = &declared[receiver.0 as usize] else {
            return None;
        };
        let method = source.method(def.as_u32(), method)?;
        let signature = source.signature(method)?;
        (signature.param_types.len() == arg_count + 1 && signature.type_params.is_empty())
            .then_some(method)
    };
    let devirtualizable = function
        .blocks
        .iter()
        .flat_map(|block| &block.insts)
        .any(|inst| {
            matches!(&inst.kind, InstKind::MethodCall { receiver, method, args, type_args, .. }
            if type_args.is_empty() && method_of(*receiver, *method, args.len()).is_some())
        });
    if !devirtualizable {
        return function;
    }
    let mut direct = (*function).clone();
    for inst in direct.blocks.iter_mut().flat_map(|block| &mut block.insts) {
        if let InstKind::MethodCall {
            dst,
            receiver,
            method,
            args,
            type_args,
        } = &inst.kind
            && type_args.is_empty()
            && let Some(def) = method_of(*receiver, *method, args.len())
        {
            inst.kind = InstKind::CallStatic {
                dst: *dst,
                def: DefId::from_u32(def),
                args: std::iter::once(*receiver)
                    .chain(args.iter().copied())
                    .collect(),
                type_args: Vec::new(),
            };
        }
    }
    Arc::new(direct)
}
