//! Pushes of a number or bool onto a list, which compiled code makes by a
//! helper that does only that ([`Helper::PushItem`](crate::Helper::PushItem)).
//!
//! What a method does depends on its receiver, whose type isn't always known
//! here. So the VM says which method name is a list's own `push`
//! ([`FnSource::is_list_push`]), and the helper checks that it still is and
//! that the receiver is a list. The method call is compiled too, and made when
//! the helper answers no.

use std::collections::{HashMap, HashSet};

use xur_bytecode::{Function, InstKind, Reg};
use xur_span::Symbol;

use crate::FnSource;
use crate::analysis::NativeTy;

/// A `list.push(item)` the helper is tried for.
pub(crate) struct ListPush {
    pub(crate) list: Reg,
    pub(crate) method: Symbol,
    pub(crate) item: Reg,
    /// The register to give the `()` it returns, if anything reads it.
    pub(crate) result: Option<Reg>,
}

/// The pushes of `function`, by block and instruction.
pub(crate) fn plan(
    function: &Function,
    source: &dyn FnSource,
    types: &[NativeTy],
) -> HashMap<(usize, usize), ListPush> {
    let mut read: HashSet<Reg> = HashSet::new();
    for block in &function.blocks {
        read.extend(block.insts.iter().flat_map(|inst| inst.kind.operands()));
        read.extend(block.term.operands());
    }
    let ty = |reg: Reg| types[reg.0 as usize];
    let mut pushes = HashMap::new();
    for (block_index, block) in function.blocks.iter().enumerate() {
        for (index, inst) in block.insts.iter().enumerate() {
            let InstKind::MethodCall {
                dst,
                receiver,
                method,
                args,
                ..
            } = &inst.kind
            else {
                continue;
            };
            let [item] = args[..] else { continue };
            let is_number = !ty(item).is_heap() && ty(item) != NativeTy::Unit;
            let holds_unit = ty(*dst).is_heap() || ty(*dst) == NativeTy::Unit;
            if ty(*receiver).is_heap() && is_number && holds_unit && source.is_list_push(*method) {
                let push = ListPush {
                    list: *receiver,
                    method: *method,
                    item,
                    result: read.contains(dst).then_some(*dst),
                };
                pushes.insert((block_index, index), push);
            }
        }
    }
    pushes
}
