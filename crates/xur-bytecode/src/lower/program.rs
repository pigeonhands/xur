//! Lowering every function and constant of a program at once.

use xur_errors::Diag;
use xur_resolve::{DefId, ItemIndex, ItemRef, Program};

use crate::ir::Function;

/// Every function and constant of a program as bytecode, with what lowering
/// found wrong with them.
#[derive(Debug, Default)]
pub struct LoweredProgram {
    /// The code of each function and constant, in source order.
    pub functions: Vec<(DefId, Function)>,
    /// The mistakes found, in source order. Code with a mistake still
    /// lowers: it raises the message as an error if it is run.
    pub diags: Vec<Diag>,
}

/// Lowers every function and constant of `program`.
///
/// A VM lowers each on first use with [`lower`](crate::lower), so a mistake
/// in code that never runs goes unseen; this finds them all up front, for a
/// checker or an editor.
pub fn lower_program(program: &Program, items: &ItemIndex) -> LoweredProgram {
    let mut defs: Vec<_> = items
        .iter()
        .filter_map(|(def, item)| match item {
            ItemRef::Fn { item, .. } => Some((item.body.span.start, def)),
            ItemRef::Const { item, .. } => Some((item.expr.span.start, def)),
            ItemRef::Ctor { .. } | ItemRef::Enum { .. } => None,
        })
        .collect();
    defs.sort_unstable();
    let mut lowered = LoweredProgram::default();
    for (_, def) in defs {
        if let Some((function, diags)) = super::lower(program, items, def) {
            lowered.functions.push((def, function));
            lowered.diags.extend(diags);
        }
    }
    lowered
}
