//! Making a function of a loop.

use super::lower_fn;
use crate::ir::{BlockId, Constant, Function, InstKind, Reg, Terminator};
use crate::{ExtractedLoop, LoopInput, extract_loops, fold_copies, hoist_constants};

/// The function `f` of `source` as the VM runs it.
fn optimised(source: &str) -> Function {
    let mut function = lower_fn(source, "f");
    fold_copies(&mut function);
    hoist_constants(&mut function);
    function
}

/// The first block of each loop.
fn loop_starts(function: &Function) -> Vec<BlockId> {
    let starts = (0..function.blocks.len() as u32).map(BlockId);
    let mut seen = Vec::new();
    starts
        .filter(|&block| {
            let loops = extract_loops(function, block);
            let names = loops.into_iter().map(|found| found.function.name.clone());
            let new: Vec<_> = names.filter(|name| !seen.contains(name)).collect();
            seen.extend(new.iter().cloned());
            !new.is_empty()
        })
        .collect()
}

/// The loops around the start of the innermost loop of `source`'s `f`.
fn extracted(source: &str) -> (Function, Vec<ExtractedLoop>) {
    let function = optimised(source);
    let start = *loop_starts(&function).last().expect("a loop");
    let loops = extract_loops(&function, start);
    for extracted in &loops {
        assert_well_formed(extracted);
    }
    (function, loops)
}

/// Every register and block the loop names is one it has, each exit has its
/// block, and nothing is read that isn't a capture or written first.
fn assert_well_formed(extracted: &ExtractedLoop) {
    let function = &extracted.function;
    assert_eq!(function.captures as usize, extracted.inputs.len());
    assert_eq!(function.capture_types.len(), extracted.inputs.len());
    for block in &function.blocks {
        let in_insts = block.insts.iter().flat_map(|inst| {
            let mut regs = inst.kind.operands();
            regs.extend(inst.kind.defined());
            regs
        });
        let mut named: Vec<Reg> = in_insts.collect();
        named.extend(block.term.operands());
        named.extend(block.term.defined());
        assert!(named.iter().all(|reg| reg.0 < function.registers));
        let targets = block.term.successors();
        assert!(targets.iter().all(|&target| target < function.blocks.len()));
    }
    let returned = |block: &crate::Block| match (&block.insts[..], &block.term) {
        ([number, _, _], Terminator::Return(_)) => match number.kind {
            InstKind::Const {
                value: Constant::Int(number),
                ..
            } => Some(number),
            _ => None,
        },
        _ => None,
    };
    let last = &function.blocks[function.blocks.len() - extracted.exits.len()..];
    let numbers: Vec<_> = last.iter().map(returned).collect();
    let expected: Vec<_> = (0..extracted.exits.len() as i64).map(Some).collect();
    assert_eq!(numbers, expected);
    let live = &crate::liveness::live_in(function)[0];
    let unset = (function.captures..function.registers).find(|&reg| live.contains(Reg(reg)));
    assert_eq!(unset, None, "read before it is written");
}

#[test]
fn what_a_loop_returns_says_its_exit_and_its_rounds() {
    let (_, loops) = extracted(
        "fn f(n: i64) -> i64 {
            let i = 0;
            while i < n { if i == 7 { return i; } i = i + 1; }
            i
        }",
    );
    let exits = &loops[0].exits;
    assert!(exits.len() > 1, "{exits:?}");
    for rounds in [0, 1, 1000] {
        for (number, &exit) in exits.iter().enumerate() {
            let returned = rounds * exits.len() as u64 + number as u64;
            assert_eq!(loops[0].left_by(returned as i64), (exit, rounds));
        }
    }
}

#[test]
fn a_loop_takes_the_variables_it_uses_and_loads_its_numbers_itself() {
    let (_, loops) = extracted(
        "fn f(n: i64, unused: str) -> i64 {
            let i = 0;
            while i < n { i = i + 3; }
            unused.len() + i
        }",
    );
    let [only] = &loops[..] else {
        panic!("one loop: {loops:?}");
    };
    // `n` and `i`: `unused` is read after the loop, but not by it.
    assert_eq!(only.inputs.len(), 2);
    assert!(only.inputs.contains(&LoopInput::Register(Reg(0))));
    assert!(!only.inputs.contains(&LoopInput::Register(Reg(1))));
    assert_eq!(only.exits.len(), 1);
    let entry = &only.function.blocks[0].insts;
    assert!(entry.iter().any(|inst| matches!(
        inst.kind,
        InstKind::Const {
            value: Constant::Int(3),
            ..
        }
    )));
    assert_eq!(only.function.name, "f::loop#0");
}

#[test]
fn a_nested_loop_comes_with_the_loops_around_it_outermost_first() {
    let (_, loops) = extracted(
        "fn f(n: i64) -> i64 {
            let sum = 0;
            let i = 0;
            while i < n { let j = 0; while j < i { sum = sum + j; j = j + 1; } i = i + 1; }
            sum
        }",
    );
    let names: Vec<_> = loops.iter().map(|l| l.function.name.as_str()).collect();
    assert_eq!(names, ["f::loop#0", "f::loop#1"]);
    assert!(loops[0].function.blocks.len() > loops[1].function.blocks.len());
}

#[test]
fn a_loop_not_around_the_block_is_left_out() {
    let function = optimised(
        "fn f(n: i64) { let i = 0; while i < n { i = i + 1; } while i > 0 { i = i - 1; } }",
    );
    let starts = loop_starts(&function);
    assert_eq!(starts.len(), 2);
    assert_eq!(extract_loops(&function, starts[0]).len(), 1);
    assert_eq!(extract_loops(&function, BlockId(0)).len(), 0);
}

#[test]
fn a_break_and_a_return_are_exits() {
    let (function, loops) = extracted(
        "fn f(n: i64) -> i64 {
            let i = 0;
            while i < 100 {
                i = i + 1;
                if i == n { break; }
                if i == 50 { return n; }
            }
            i * 2
        }",
    );
    let exits = &loops[0].exits;
    assert!(exits.len() >= 2, "{exits:?}");
    // The `return` runs in the function itself.
    let returns = exits
        .iter()
        .filter(|exit| matches!(function.blocks[exit.0 as usize].term, Terminator::Return(_)));
    assert!(returns.count() >= 1);
}

#[test]
fn a_variable_only_set_in_the_loop_and_read_after_it_is_given_back() {
    let function = optimised(
        "fn f(n: i64) -> i64 {
            let last;
            loop { last = n * 2; n = n - 1; if n < 0 { break; } }
            last
        }",
    );
    let start = loop_starts(&function)[0];
    let [only] = &extract_loops(&function, start)[..] else {
        panic!("one loop");
    };
    assert_well_formed(only);
    assert_eq!(only.inputs.len(), 2, "`n` and `last`: {:?}", only.inputs);
}

#[test]
fn a_number_set_in_one_branch_is_passed_in() {
    // `step` may hold `()`: loading 5 in the new entry block would say
    // otherwise.
    let (_, loops) = extracted(
        "fn f(n: i64) {
            let step;
            if n > 7 { step = 5; }
            while n > 0 { n = n - step; }
        }",
    );
    assert_eq!(loops[0].inputs.len(), 2, "{:?}", loops[0].inputs);
}

#[test]
fn a_range_loop_goes_on_from_where_it_is() {
    for (range, last) in [("0..n", false), ("0..=n", true)] {
        let (_, loops) = extracted(&format!(
            "fn f(n: i64) -> i64 {{ let sum = 0; for i in {range} {{ sum = sum + i; }} sum }}"
        ));
        let inputs = &loops[0].inputs;
        let next = inputs.iter().find_map(|input| match input {
            LoopInput::RangeNext(iter) => Some(*iter),
            _ => None,
        });
        let next = next.expect("the range's place");
        let end = if last {
            LoopInput::RangeLast(next)
        } else {
            LoopInput::RangeEnd(next)
        };
        assert!(inputs.contains(&end), "{inputs:?}");
        assert!(!inputs.contains(&LoopInput::Register(next)));
        let entry = &loops[0].function.blocks[0].insts;
        assert!(entry.iter().any(|inst| {
            matches!(inst.kind, InstKind::Range { inclusive, .. } if inclusive == last)
        }));
    }
}

#[test]
fn a_loop_over_a_list_is_given_its_iterator() {
    let (_, loops) =
        extracted("fn f(xs: [i64]) -> i64 { let sum = 0; for x in xs { sum = sum + x; } sum }");
    let all_registers = loops[0]
        .inputs
        .iter()
        .all(|input| matches!(input, LoopInput::Register(_)));
    assert!(all_registers, "{:?}", loops[0].inputs);
}

#[test]
fn a_closure_s_captures_that_change_are_given_back() {
    let function = optimised(
        "fn f(n: i64) {
            let count = 0;
            let step = 2;
            let tally = |k: i64| { while k > 0 { count = count + 1; k = k - step; } };
            tally(n);
        }",
    );
    let body = &function.closures[0];
    let loops = extract_loops(body, loop_starts(body)[0]);
    assert_well_formed(&loops[0]);
    // `count`, `step` and `k`.
    assert_eq!(loops[0].inputs.len(), 3, "{:?}", loops[0].inputs);
}

#[test]
fn a_range_kept_in_a_variable_is_given_as_it_is() {
    let (_, loops) = extracted(
        "fn f(n: i64) -> i64 {
            let r = 0..3;
            let sum = 0;
            while n > 0 { for i in r { sum = sum + i; } n = n - 1; }
            sum
        }",
    );
    for extracted in &loops {
        let inputs = &extracted.inputs;
        let all_registers = inputs.iter().all(|i| matches!(i, LoopInput::Register(_)));
        assert!(all_registers, "{inputs:?}");
    }
}
