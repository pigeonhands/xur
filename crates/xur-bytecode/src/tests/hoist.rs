//! Loading a loop's constants once, before it.

use super::lower_fn;
use crate::ir::{Block, BlockId, Constant, Function, Inst, InstKind, Reg, Terminator};
use crate::{BinOpKind, fold_copies, hoist_constants};
use xur_span::Span;

/// The function `f` of `source` as the VM runs it.
fn optimised(source: &str) -> Function {
    let mut function = lower_fn(source, "f");
    fold_copies(&mut function);
    hoist_constants(&mut function);
    function
}

/// The constants block `index` of `function` loads.
fn constants(function: &Function, index: usize) -> Vec<Constant> {
    let insts = &function.blocks[index].insts;
    insts
        .iter()
        .filter_map(|inst| match &inst.kind {
            InstKind::Const { value, .. } => Some(value.clone()),
            _ => None,
        })
        .collect()
}

/// The constants every block but the entry loads, without the `()` that code
/// after a loop may give.
fn later_constants(function: &Function) -> Vec<Constant> {
    (1..function.blocks.len())
        .flat_map(|index| constants(function, index))
        .filter(|constant| *constant != Constant::Unit)
        .collect()
}

#[test]
fn the_numbers_a_loop_uses_are_loaded_before_it() {
    let function = optimised(
        "fn f(x: f64) -> i64 { let i = 0; while i < 7 { x = x * 0.5; i = i + 3; } return i; }",
    );
    let entry = constants(&function, 0);
    for number in [Constant::Int(7), Constant::Float(0.5), Constant::Int(3)] {
        assert!(entry.contains(&number), "{number:?} of {entry:?}");
    }
    assert_eq!(later_constants(&function), []);
}

#[test]
fn a_nested_loop_s_numbers_leave_both_loops() {
    let function = optimised(
        "fn f(n: i64) -> i64 {
            let sum = 0;
            for i in 0..n { for j in 0..9 { sum = sum + j * 5; } }
            return sum;
        }",
    );
    assert_eq!(later_constants(&function), []);
}

#[test]
fn a_number_outside_any_loop_stays_where_it_is() {
    let function = optimised("fn f(n: i64) -> i64 { if n < 2 { n + 40 } else { n + 50 } }");
    let later = later_constants(&function);
    assert_eq!(later, [Constant::Int(40), Constant::Int(50)]);
}

#[test]
fn a_string_in_a_loop_stays_there() {
    let function =
        optimised("fn f(n: i64) { while n > 0 { n = n - 1; std::io::println(\"a\"); } }");
    assert_eq!(later_constants(&function), [Constant::Str("a".into())]);
}

#[test]
fn a_variable_set_to_a_number_each_round_is_set_each_round() {
    let function = optimised(
        "fn f(n: i64) -> i64 {
            let sum = 0;
            while n > 0 { let step = 1; while step < 4 { step = step + 1; } n = n - step; }
            return sum;
        }",
    );
    // `step` is written in the inner loop as well.
    assert_eq!(later_constants(&function), [Constant::Int(1)]);
}

#[test]
fn a_closure_s_loops_are_its_own() {
    let function =
        optimised("fn f() -> _ { return |n: i64| { while n > 6 { n = n - 2; } return n; }; }");
    let closure = &function.closures[0];
    assert_eq!(later_constants(closure), []);
    assert_eq!(constants(closure, 0), [Constant::Int(6), Constant::Int(2)]);
}

/// A loop of three blocks after the entry: `header` branches on `r0 < r0` to a
/// block running `then` or straight to the end of the round, which copies `r1`.
fn loop_setting_r1_in_a_branch(then: Vec<InstKind>) -> Function {
    let mut function = lower_fn("fn f(n: i64) {}", "f");
    let block = |kinds: Vec<InstKind>, term| Block {
        insts: kinds
            .into_iter()
            .map(|kind| Inst {
                kind,
                span: Span::default(),
            })
            .collect(),
        term,
        term_span: Span::default(),
    };
    function.registers = 3;
    function.blocks = vec![
        block(vec![], Terminator::Goto(BlockId(1))),
        block(
            vec![],
            Terminator::BranchCmp {
                lhs: Reg(0),
                op: BinOpKind::Lt,
                rhs: Reg(0),
                then: BlockId(2),
                otherwise: BlockId(3),
            },
        ),
        block(then, Terminator::Goto(BlockId(3))),
        block(
            vec![InstKind::Copy {
                dst: Reg(2),
                src: Reg(1),
            }],
            Terminator::Goto(BlockId(1)),
        ),
    ];
    function
}

#[test]
fn a_register_read_where_it_may_not_be_loaded_yet_stays() {
    // Skipping the branch reads `r1` as `()`, which hoisting would change.
    let mut function = loop_setting_r1_in_a_branch(vec![InstKind::Const {
        dst: Reg(1),
        value: Constant::Int(5),
    }]);
    hoist_constants(&mut function);
    assert_eq!(constants(&function, 0), []);
    assert_eq!(constants(&function, 2), [Constant::Int(5)]);
}
