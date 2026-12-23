//! Tests of how a group is collected: each function analysed once, and a
//! function an earlier group built called where it is.

use std::collections::HashMap;
use std::sync::Arc;

use strum::IntoEnumIterator;
use xur_bytecode::{BinOpKind, Block, Function, Inst, InstKind, IntKind, PrimTy, Reg, Terminator};
use xur_resolve::DefId;

use crate::analysis::session::ANALYSES_RUN;
use crate::{FnSource, Helper, Jit, JitOptions, RtType, ValueLayout};

struct TestFns(HashMap<u32, Arc<Function>>);

impl FnSource for TestFns {
    fn get(&self, def: u32) -> Option<Arc<Function>> {
        self.0.get(&def).cloned()
    }
}

/// `fn(n: i64) { callee0(n) + callee1(n) + … }`, or `fn(n: i64) { n + n }`
/// with no callees; written with `-> i64` only if `declares_return`.
fn summing(callees: &[u32], declares_return: bool) -> Arc<Function> {
    let span = xur_span::Span::default();
    let i64_type = RtType::Prim(PrimTy::Int(IntKind::I64));
    let mut insts = Vec::new();
    // Register 0 is the parameter, 1 the running sum, 2 each call's result.
    insts.push(InstKind::Binary {
        dst: Reg(1),
        op: BinOpKind::Add,
        lhs: Reg(0),
        rhs: Reg(0),
    });
    for &callee in callees {
        insts.push(InstKind::CallStatic {
            dst: Reg(2),
            def: DefId::from_u32(callee),
            args: vec![Reg(0)],
            type_args: Vec::new(),
        });
        insts.push(InstKind::Binary {
            dst: Reg(1),
            op: BinOpKind::Add,
            lhs: Reg(1),
            rhs: Reg(2),
        });
    }
    Arc::new(Function {
        name: "summing".to_owned(),
        module: xur_resolve::ModuleIdx(0),
        captures: 0,
        params: 1,
        registers: 3,
        impl_type_param_count: 0,
        type_params: Vec::new(),
        type_param_required: Vec::new(),
        param_type_params: vec![None],
        param_names: vec![None],
        param_types: vec![Some(i64_type.clone())],
        capture_types: Vec::new(),
        assigns_captures: false,
        ret_type: declares_return.then_some(i64_type),
        decorators: Vec::new(),
        blocks: vec![Block {
            insts: insts.into_iter().map(|kind| Inst { kind, span }).collect(),
            term: Terminator::Return(Reg(1)),
            term_span: span,
        }],
        closures: Vec::new(),
        span,
    })
}

/// Stands in for every helper: no test here runs compiled code.
extern "C" fn helper_not_called() {
    std::process::abort();
}

fn jit() -> Jit {
    jit_with(JitOptions::default())
}

fn jit_with(options: JitOptions) -> Jit {
    let symbols: Vec<(&str, *const u8)> = Helper::iter()
        .map(|helper| (helper.name(), helper_not_called as *const u8))
        .collect();
    let layout = ValueLayout {
        value_size: 16,
        value_align: 8,
        result_size: 24,
        result_align: 8,
    };
    Jit::with_options(&symbols, layout, options).expect("the host is supported by Cranelift")
}

/// `layers` pairs of functions written without `-> T`, each calling both of
/// the next pair, under an entry (def 0) calling the first pair: every
/// function below the first pair is reached along two paths per layer above.
fn diamonds(layers: u32) -> TestFns {
    let mut functions = HashMap::new();
    functions.insert(0, summing(&[1, 2], false));
    for layer in 0..layers {
        let (left, right) = (1 + 2 * layer, 2 + 2 * layer);
        let below: &[u32] = if layer + 1 < layers {
            &[left + 2, right + 2]
        } else {
            &[]
        };
        functions.insert(left, summing(below, false));
        functions.insert(right, summing(below, false));
    }
    TestFns(functions)
}

fn analyses_run_by(run: impl FnOnce()) -> usize {
    let before = ANALYSES_RUN.with(std::cell::Cell::get);
    run();
    ANALYSES_RUN.with(std::cell::Cell::get) - before
}

#[test]
fn each_function_of_a_diamond_call_graph_is_analysed_once() {
    for layers in [4, 8, 12] {
        let source = diamonds(layers);
        let functions = source.0.len();
        let mut jit = jit();
        let mut compiled = 0;
        let analyses = analyses_run_by(|| {
            compiled = jit.compile_group(0, &source).expect("compiles").len();
        });
        assert_eq!(compiled, functions);
        assert_eq!(analyses, functions, "{layers} layers");
    }
}

#[test]
fn explaining_a_diamond_call_graph_analyses_each_function_once() {
    let source = diamonds(12);
    let jit = jit();
    let analyses = analyses_run_by(|| {
        assert_eq!(jit.explain(0, &source).len(), source.0.len());
    });
    assert_eq!(analyses, source.0.len());
}

#[test]
fn a_function_an_earlier_group_built_is_not_built_again() {
    let shared = summing(&[], true);
    let source = TestFns(HashMap::from([
        (0, summing(&[2], true)),
        (1, summing(&[2, 0], true)),
        (2, Arc::clone(&shared)),
    ]));
    let mut jit = jit();
    let mut first: Vec<u32> = jit
        .compile_group(0, &source)
        .expect("compiles")
        .into_iter()
        .map(|(def, _)| def)
        .collect();
    first.sort_unstable();
    assert_eq!(first, [0, 2]);
    // The second entry calls both functions of the first group: only it is
    // built, and neither of them is analysed again.
    let analyses = analyses_run_by(|| {
        let second: Vec<u32> = jit
            .compile_group(1, &source)
            .expect("compiles")
            .into_iter()
            .map(|(def, _)| def)
            .collect();
        assert_eq!(second, [1]);
    });
    assert_eq!(analyses, 1);
}

#[test]
fn a_function_whose_body_changed_is_built_again() {
    let mut jit = jit();
    let before = TestFns(HashMap::from([
        (0, summing(&[1], true)),
        (1, summing(&[], true)),
    ]));
    assert_eq!(jit.compile_group(0, &before).expect("compiles").len(), 2);
    // Def 1 is another function now: the code built for the old one is not
    // what a call to it should run.
    let after = TestFns(HashMap::from([
        (2, summing(&[1], true)),
        (1, summing(&[], true)),
    ]));
    assert_eq!(jit.compile_group(2, &after).expect("compiles").len(), 2);
}

#[test]
fn the_group_size_limit_counts_the_functions_built() {
    let source = diamonds(4);
    let mut jit = jit_with(JitOptions {
        max_group_size: 3,
        ..JitOptions::default()
    });
    assert_eq!(jit.compile_group(0, &source).expect("compiles").len(), 3);
}

#[test]
fn a_compiler_s_memory_is_counted_until_it_is_freed() {
    let mut jit = jit();
    let memory = jit.memory_use();
    assert_eq!(memory.bytes(), 0, "nothing compiled yet");
    let source = diamonds(2);
    jit.compile_group(0, &source).expect("compiles");
    assert!(memory.bytes() > 0);
    // SAFETY: no compiled function was entered, and none is afterwards.
    unsafe { jit.free() };
    assert_eq!(memory.bytes(), 0);
}
