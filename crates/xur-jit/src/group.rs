//! What the members of a compile group agree on.
//!
//! Each member is analysed on its own: a caller types a call's result and
//! arguments from the callee's declared signature, or from an analysis of the
//! callee made while the caller's own was still open (so a function that
//! calls back into the caller was typed without it). The callee's compiled
//! body is built from its own, complete analysis, which can say something
//! else: a generic function returning a number, where the caller holds a
//! whole value; a number passed for a type parameter, which the callee holds
//! as a whole value; two functions without `-> T` calling each other.
//!
//! A direct call passes its arguments and result in machine registers, as
//! the callee's analysis types them, so it is only made where both sides
//! hold every one of them the same way, and where a call has nothing to do
//! but run the callee's body. Every other call goes through the VM, which
//! passes whole values, checks them, and does what a call does before the
//! body runs. A caller that holds a result as a different native type than
//! the callee returns can't be compiled at all: no way of calling would hand
//! it the value it expects.
//!
//! A function is built once. One a later group reaches again joins that group
//! as it was built ([`Member::built`]): the group's other members call its
//! code, on the same terms as a member built with them.

use std::collections::HashSet;
use std::sync::Arc;

use cranelift_module::FuncId;
use xur_bytecode::{Function, InstKind};

use crate::analysis::{Analysis, NativeTy};
use crate::param_checks::{ArgCheck, CallArgs};
use crate::reject::Reject;

/// A function being compiled with the others of its group.
pub(crate) struct Member {
    /// The function's `DefId` index, or the id a closure body compiles under.
    pub(crate) def: u32,
    /// Its body as the [`FnSource`](crate::FnSource) gave it.
    pub(crate) body: Arc<Function>,
    /// Its body, as analysed.
    pub(crate) function: Arc<Function>,
    pub(crate) analysis: Arc<Analysis>,
    /// The `(block, instruction)` of each call made straight to another
    /// member's compiled body. Filled by [`settle`].
    pub(crate) direct_calls: HashSet<(usize, usize)>,
    /// The compiled body of a member an earlier group built: this group
    /// calls it where it is, and builds nothing for it.
    pub(crate) built: Option<FuncId>,
}

/// A function an earlier group compiled, kept so a later group that calls it
/// reuses its code and its analysis.
pub(crate) struct BuiltMember {
    /// Its body as the [`FnSource`](crate::FnSource) gave it, which a later
    /// group's must be for the code to be that function's.
    pub(crate) body: Arc<Function>,
    pub(crate) function: Arc<Function>,
    pub(crate) analysis: Arc<Analysis>,
    pub(crate) inner: FuncId,
}

impl BuiltMember {
    /// This function as a member of a later group, under `def`.
    pub(crate) fn as_member(&self, def: u32) -> Member {
        Member {
            def,
            body: Arc::clone(&self.body),
            function: Arc::clone(&self.function),
            analysis: Arc::clone(&self.analysis),
            direct_calls: HashSet::new(),
            built: Some(self.inner),
        }
    }
}

/// How a call from one member to another can be made.
enum CallShape {
    /// Straight to the callee's compiled body.
    Direct,
    /// Through the VM.
    ThroughVm,
    /// Not at all: the caller holds the result as a native type the callee
    /// doesn't return.
    Mismatched,
}

/// Decides how each call between members is made, dropping from `members`
/// those that can't be compiled beside the others. `entry` is the function
/// the group is compiled for.
///
/// # Errors
///
/// The [`Reject`] for `entry`, if it is one of those.
pub(crate) fn settle(
    entry: u32,
    members: &mut Vec<Member>,
    name_of: &dyn Fn(u32) -> String,
) -> Result<(), Reject> {
    loop {
        let mut direct: Vec<HashSet<(usize, usize)>> = Vec::with_capacity(members.len());
        let mut dropped: Option<(usize, u32)> = None;
        'members: for (index, caller) in members.iter().enumerate() {
            let mut sites = HashSet::new();
            // A member built by an earlier group makes its calls as that
            // group settled them.
            if caller.built.is_some() {
                direct.push(sites);
                continue;
            }
            for (block_index, block) in caller.function.blocks.iter().enumerate() {
                for (inst_index, inst) in block.insts.iter().enumerate() {
                    let InstKind::CallStatic { dst, def, args, .. } = &inst.kind else {
                        continue;
                    };
                    let Some(callee) = members.iter().find(|member| member.def == def.as_u32())
                    else {
                        continue;
                    };
                    match call_shape(
                        caller,
                        callee,
                        (block_index, inst_index),
                        dst.0 as usize,
                        args,
                    ) {
                        CallShape::Direct => {
                            sites.insert((block_index, inst_index));
                        }
                        CallShape::ThroughVm => {}
                        CallShape::Mismatched => {
                            dropped = Some((index, callee.def));
                            break 'members;
                        }
                    }
                }
            }
            direct.push(sites);
        }
        match dropped {
            Some((index, callee)) => {
                if members[index].def == entry {
                    return Err(Reject::CallResultMismatch {
                        callee: name_of(callee),
                    });
                }
                // The others now call it through the VM, which may change
                // what they can do: start over without it.
                members.remove(index);
            }
            None => {
                for (member, sites) in members.iter_mut().zip(direct) {
                    member.direct_calls = sites;
                }
                return Ok(());
            }
        }
    }
}

/// How `caller`'s call of `callee` at `site`, with the result in register
/// `dst` and the arguments in `args`, can be made.
fn call_shape(
    caller: &Member,
    callee: &Member,
    site: (usize, usize),
    dst: usize,
    args: &[xur_bytecode::Reg],
) -> CallShape {
    let held = caller.analysis.types[dst];
    let returned = callee.analysis.ret;
    let result_agrees = held == returned
        && (held != NativeTy::I64
            || caller.analysis.untyped_ints.contains(&dst) == callee.analysis.returns_untyped);
    if !result_agrees && !held.is_heap() {
        return CallShape::Mismatched;
    }
    // A whole value holds whatever the callee returns, but only the VM hands
    // one back for a callee returning a native value.
    if !result_agrees {
        return CallShape::ThroughVm;
    }
    // What a call does besides running the body is the VM's to do: applying
    // decorators, checking a generic function's arguments against each other,
    // making the callee's module the current one.
    let only_runs_the_body = callee.function.decorators.is_empty()
        && callee.function.type_params.is_empty()
        && callee.function.module == caller.function.module
        && callee.function.captures == 0
        && callee.analysis.assigned_captures.is_empty();
    // An untyped integer is passed at the parameter's type, once checked.
    let converted = |index: usize| {
        matches!(
            caller.analysis.param_checks.calls.get(&site),
            Some(CallArgs::Direct(checks)) if checks.iter().any(|check| matches!(
                check, ArgCheck::UntypedInt { index: checked, .. } if *checked == index
            ))
        )
    };
    let arguments_agree = args.len() == callee.analysis.params.len()
        && args
            .iter()
            .zip(&callee.analysis.params)
            .enumerate()
            .all(|(index, (arg, param))| {
                caller.analysis.types[arg.0 as usize] == *param || converted(index)
            });
    if only_runs_the_body && arguments_agree {
        CallShape::Direct
    } else {
        CallShape::ThroughVm
    }
}
