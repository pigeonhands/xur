//! The values some instructions build and the call a static call makes,
//! each written once: the interpreter runs these for the instruction, and
//! the helpers compiled code calls (see `jit_abi`) run the same ones, so the
//! two cannot come to differ.

use std::sync::{Arc, Mutex};

use xur_bytecode::Function;
use xur_resolve::DefId;
use xur_runtime::{Closure, Range, RunResult, TypeRef, Value};
use xur_span::Span;

use super::Interp;

/// The closure a `Closure` instruction of `function` builds: its body is
/// `function.closures[index]`, holding `captures`, with the type arguments
/// of the call that builds it.
pub(crate) fn closure_value(
    function: &Function,
    index: u32,
    captures: Vec<Value>,
    type_args: Vec<TypeRef>,
) -> Value {
    let code = Arc::clone(&function.closures[index as usize]);
    Value::closure(Closure {
        code,
        captures: Mutex::new(captures),
        type_args,
    })
}

/// The range a `Range` instruction builds from its bounds, each absent or
/// already an `i64`.
pub(crate) fn range_value(start: Option<i64>, end: Option<i64>, inclusive: bool) -> Value {
    Value::range(Range {
        start,
        end,
        inclusive,
    })
}

impl Interp<'_> {
    /// What a `CallStatic` of `def` does with its arguments as values: calls
    /// the function through its decorators, if it has any.
    pub(crate) fn call_static_values(
        &mut self,
        def: DefId,
        args: &[Value],
        type_args: Vec<TypeRef>,
        span: Span,
    ) -> RunResult<Value> {
        let callee = self.maybe_decorated(def)?;
        self.call_value(&callee, args, type_args, span)
    }
}
