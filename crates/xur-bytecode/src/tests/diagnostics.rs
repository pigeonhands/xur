//! What lowering reports as wrong with the code it lowers.

use std::path::Path;

use xur_resolve::Program;
use xur_span::MemoryFileLoader;

use crate::{InstKind, ItemIndex, lower_program};

/// The messages lowering every function of `src` reports, and whether the
/// lowered code raises each of them when run.
fn messages(src: &str) -> Vec<String> {
    let loader = MemoryFileLoader::new([("main.xur", src)]);
    let (program, _) = Program::load(
        Path::new("main.xur"),
        Box::new(loader),
        Box::new(xur_std::registry()),
        Some(xur_std::PRELUDE),
    )
    .unwrap();
    let items = ItemIndex::new(&program);
    let lowered = lower_program(&program, &items);
    let mut raised = Vec::new();
    let mut pending: Vec<_> = lowered.functions.iter().map(|(_, f)| f).collect();
    while let Some(function) = pending.pop() {
        pending.extend(function.closures.iter().map(|closure| &**closure));
        for block in &function.blocks {
            for inst in &block.insts {
                if let InstKind::Error { message } = &inst.kind {
                    raised.push(message.clone());
                }
            }
        }
    }
    let messages: Vec<String> = lowered.diags.into_iter().map(|diag| diag.message).collect();
    for message in &messages {
        assert!(raised.contains(message), "`{message}` is not raised");
    }
    messages
}

#[test]
fn a_program_without_mistakes_has_no_diagnostics() {
    let src = "
        struct P { a: i64, b: i64 }
        fn main() { let p = P { a: 1, b: 2 }; loop { break; } }";
    assert_eq!(messages(src), [] as [&str; 0]);
}

#[test]
fn mistakes_in_code_that_never_runs_are_reported() {
    let src = "
        struct P { a: i64, b: i64 }
        fn unused() { let p = P { a: 1 }; break; }
        fn main() {}";
    assert_eq!(
        messages(src),
        ["missing field(s) `b`", "`break` outside of a loop"]
    );
}

#[test]
fn a_mistake_in_a_closure_is_reported_with_its_function() {
    let src = "fn main() { let f = || { let g = || { continue; }; }; }";
    assert_eq!(messages(src), ["`continue` outside of a loop"]);
}

#[test]
fn a_name_the_resolver_reported_is_not_reported_again() {
    let src = "fn main() { let x = missing; let y = Missing { a: 1 }; }";
    assert_eq!(messages(src), [] as [&str; 0]);
}
