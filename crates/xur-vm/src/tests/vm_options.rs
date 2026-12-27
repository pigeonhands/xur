//! Setting a `Vm` up with `VmOptions`, stopping it from outside, and
//! calling into it from the host.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use xur_resolve::Program;
use xur_runtime::{RuntimeErrorKind, Value};
use xur_span::MemoryFileLoader;

use super::Output;
use crate::{Vm, VmError, VmOptions};

/// A `Vm` over `files` (the first is the root) with `options`, printing to
/// the returned buffer.
fn vm_with(files: &[(&str, &str)], mut options: VmOptions) -> (Vm, Output) {
    let registry = Arc::new(xur_std::registry());
    let loader = MemoryFileLoader::new(files.iter().copied());
    let (program, diags) = Program::load(
        Path::new(files[0].0),
        Box::new(loader),
        Box::new(Arc::clone(&registry)),
        Some(xur_std::PRELUDE),
    )
    .unwrap();
    assert!(diags.is_empty(), "{diags:?}");
    let output = Output::default();
    options.stdout = Box::new(output.clone());
    let vm = Vm::with_options(program, registry, options).unwrap();
    (vm, output)
}

fn vm(src: &str) -> Vm {
    vm_with(&[("main.xur", src)], VmOptions::default()).0
}

#[test]
fn a_program_without_the_prelude_is_refused() {
    let registry = Arc::new(xur_std::registry());
    let loader = MemoryFileLoader::new([("main.xur", "fn main() {}")]);
    let (program, _) = Program::load(
        Path::new("main.xur"),
        Box::new(loader),
        Box::new(Arc::clone(&registry)),
        None,
    )
    .unwrap();
    let error = Vm::with_options(program, registry, VmOptions::default())
        .err()
        .expect("a program without `Option` and `Result` cannot run");
    assert_eq!(error, VmError::MissingLangItems);
    assert!(error.to_string().contains("prelude"));
}

#[test]
fn the_call_depth_limit_is_an_option() {
    let options = VmOptions {
        max_call_depth: 40,
        ..VmOptions::default()
    };
    let src = "
        fn down(n: i64) -> i64 { if n == 0 { 0 } else { 1 + down(n - 1) } }
        fn shallow() -> i64 { down(30) }
        fn deep() -> i64 { down(60) }";
    let (vm, _) = vm_with(&[("main.xur", src)], options);
    assert!(matches!(vm.run_fn("shallow"), Some(Ok(Value::Int(_)))));
    let error = vm.run_fn("deep").unwrap().unwrap_err();
    assert_eq!(error.kind(), RuntimeErrorKind::DepthExceeded);
    assert!(error.message().contains("more than 40 deep"), "{error:?}");
}

#[test]
fn an_interrupt_stops_a_loop_and_can_be_cleared() {
    let src = "
        fn spin() { let n = 0; while true { n = n + 1; } }
        fn answer() -> i64 { 42 }";
    let vm = vm(src);
    let handle = vm.interrupt_handle();
    std::thread::scope(|scope| {
        let stopper = handle.clone();
        scope.spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            stopper.interrupt();
        });
        let error = vm.run_fn("spin").unwrap().unwrap_err();
        assert_eq!(error.kind(), RuntimeErrorKind::Interrupted);
        assert!(error.span().is_some());
    });
    // The request stays in force until it is cleared.
    assert!(handle.is_interrupted());
    let error = vm.run_fn("answer").unwrap().unwrap_err();
    assert_eq!(error.kind(), RuntimeErrorKind::Interrupted);
    handle.clear();
    assert!(matches!(vm.run_fn("answer"), Some(Ok(Value::Int(_)))));
}

#[test]
fn an_interrupt_stops_recursion_without_loops() {
    let options = VmOptions {
        max_call_depth: usize::MAX,
        ..VmOptions::default()
    };
    let src = "
        fn ping(n: i64) -> i64 { if n == 0 { 0 } else { pong(n - 1) } }
        fn pong(n: i64) -> i64 { if n == 0 { 0 } else { ping(n - 1) } }
        fn run() -> i64 { ping(10) }";
    let (vm, _) = vm_with(&[("main.xur", src)], options);
    vm.interrupt_handle().interrupt();
    let error = vm.run_fn("run").unwrap().unwrap_err();
    assert_eq!(error.kind(), RuntimeErrorKind::Interrupted);
}

#[cfg(feature = "jit")]
const ADAPTIVE: crate::JitMode = crate::JitMode::Adaptive {
    call_threshold: crate::JitMode::DEFAULT_CALL_THRESHOLD,
};

/// A loop that goes on in compiled code is no deeper for it: what it calls
/// reaches the limit exactly when it would have.
#[cfg(feature = "jit")]
#[test]
fn a_loop_that_went_on_compiled_calls_as_deep_as_before() {
    let deepest = |mode: crate::JitMode| -> (i64, bool) {
        let src = "
            fn leaf(n: i64) -> i64 { std::any::type_of(n); n + 1 }
            fn down(more: i64) -> i64 {
                if more > 0 { return down(more - 1); }
                let i = 0;
                while i < 20000 { i = leaf(i); }
                i
            }";
        let mut looped_compiled = false;
        for more in 30.. {
            let options = VmOptions {
                max_call_depth: 40,
                ..VmOptions::default()
            };
            let src = format!("{src} fn run() -> i64 {{ down({more}) }}");
            let (vm, _) = vm_with(&[("main.xur", &src)], options);
            vm.set_jit_mode(mode);
            let compiled = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let seen = std::sync::Arc::clone(&compiled);
            vm.set_jit_events(Box::new(move |event: &crate::JitEvent| {
                if event.name == "down::loop#0" {
                    seen.store(true, std::sync::atomic::Ordering::Relaxed);
                }
            }));
            if let Err(error) = vm.run_fn("run").unwrap() {
                assert_eq!(error.kind(), RuntimeErrorKind::DepthExceeded);
                return (more, looped_compiled);
            }
            looped_compiled = compiled.load(std::sync::atomic::Ordering::Relaxed);
        }
        unreachable!("the depth is limited")
    };
    let (interpreted, _) = deepest(crate::JitMode::Off);
    assert_eq!(deepest(ADAPTIVE), (interpreted, true));
}

#[cfg(feature = "jit")]
#[test]
fn an_interrupt_stops_a_loop_that_went_on_compiled() {
    let vm = vm("fn spin() { let n = 0; while true { n = n + 1; } }");
    vm.set_jit_mode(ADAPTIVE);
    let handle = vm.interrupt_handle();
    // Stopped once the loop is compiled, which is when it changes over.
    vm.set_jit_events(Box::new(move |event: &crate::JitEvent| {
        assert_eq!(event.name, "spin::loop#0");
        assert!(matches!(event.outcome, crate::JitOutcome::Compiled));
        let stopper = handle.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            stopper.interrupt();
        });
    }));
    let error = vm.run_fn("spin").unwrap().unwrap_err();
    assert_eq!(error.kind(), RuntimeErrorKind::Interrupted);
    assert!(error.span().is_some());
}

#[cfg(feature = "jit")]
#[test]
fn an_interrupt_stops_a_compiled_loop() {
    for body in [
        "let n = 0; while true { n = n + 1; }",
        "let n = 0; loop { for i in 0..1000 { n = n + i; } }",
        "let n = 0; loop { for x in xs { n = n + x; } }",
    ] {
        let src = format!(
            "#[jit(always)]
            fn spin(xs: [i64]) {{ {body} }}
            fn run() {{ spin([1, 2, 3]) }}"
        );
        let vm = vm(&src);
        let compiled = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let seen = std::sync::Arc::clone(&compiled);
        vm.set_jit_events(Box::new(move |event: &crate::JitEvent| {
            if event.name == "spin" && matches!(event.outcome, crate::JitOutcome::Compiled) {
                seen.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        }));
        let handle = vm.interrupt_handle();
        std::thread::scope(|scope| {
            scope.spawn(move || {
                std::thread::sleep(Duration::from_millis(50));
                handle.interrupt();
            });
            let error = vm.run_fn("run").unwrap().unwrap_err();
            assert_eq!(error.kind(), RuntimeErrorKind::Interrupted, "{body}");
            assert!(error.span().is_some(), "{body}");
        });
        assert!(
            compiled.load(std::sync::atomic::Ordering::Relaxed),
            "`spin` should compile: {body}"
        );
    }
}

#[cfg(feature = "jit")]
#[test]
fn an_interrupt_stops_compiled_recursion_without_loops() {
    let src = "
        #[jit(always)]
        fn ping(n: i64) -> i64 { if n == 0 { 0 } else { pong(n - 1) } }
        #[jit(always)]
        fn pong(n: i64) -> i64 { if n == 0 { 0 } else { ping(n - 1) } }
        #[jit(always)]
        fn run() -> i64 { ping(10) }";
    let vm = vm(src);
    vm.interrupt_handle().interrupt();
    let error = vm.run_fn("run").unwrap().unwrap_err();
    assert_eq!(error.kind(), RuntimeErrorKind::Interrupted);
}

#[cfg(feature = "jit")]
#[test]
fn compiled_calls_count_themselves_in_and_out() {
    // Each compiled call counts itself into the call depth and out again,
    // on a return and on an error alike: were one left counted, the limit
    // of 40 would be met long before the last of these calls.
    let options = VmOptions {
        max_call_depth: 40,
        ..VmOptions::default()
    };
    let src = "
        #[jit(always)]
        fn down(n: i64) -> i64 { if n == 0 { 0 } else { 1 + down(n - 1) } }
        #[jit(always)]
        fn fails(n: i64) -> i64 { if n == 0 { 1 / n } else { fails(n - 1) } }
        fn shallow() -> i64 { down(30) }
        fn failing() -> i64 { fails(30) }
        fn deep() -> i64 { down(60) }";
    let (vm, _) = vm_with(&[("main.xur", src)], options);
    for _ in 0..50 {
        assert!(matches!(vm.run_fn("shallow"), Some(Ok(Value::Int(_)))));
        let error = vm.run_fn("failing").unwrap().unwrap_err();
        assert_eq!(error.kind(), RuntimeErrorKind::Arithmetic);
    }
    let error = vm.run_fn("deep").unwrap().unwrap_err();
    assert_eq!(error.kind(), RuntimeErrorKind::DepthExceeded);
    assert!(error.message().contains("more than 40 deep"), "{error:?}");
    // The calls the limit stopped were counted out too.
    assert!(matches!(vm.run_fn("shallow"), Some(Ok(Value::Int(_)))));
}

#[cfg(feature = "jit")]
#[test]
fn an_interrupt_stops_a_compiled_call_until_it_is_cleared() {
    let src = "
        #[jit(always)]
        fn answer() -> i64 { 42 }";
    let vm = vm(src);
    let handle = vm.interrupt_handle();
    assert!(matches!(vm.run_fn("answer"), Some(Ok(Value::Int(_)))));
    handle.interrupt();
    let error = vm.run_fn("answer").unwrap().unwrap_err();
    assert_eq!(error.kind(), RuntimeErrorKind::Interrupted);
    handle.clear();
    assert!(matches!(vm.run_fn("answer"), Some(Ok(Value::Int(_)))));
}

#[test]
fn an_instruction_budget_stops_the_program() {
    let options = VmOptions {
        instruction_budget: Some(10_000),
        ..VmOptions::default()
    };
    let src = "
        fn short() -> i64 { let n = 0; for i in 0..10 { n = n + i; } n }
        fn spin() { let n = 0; while true { n = n + 1; } }";
    let (vm, _) = vm_with(&[("main.xur", src)], options);
    assert!(matches!(vm.run_fn("short"), Some(Ok(Value::Int(_)))));
    let error = vm.run_fn("spin").unwrap().unwrap_err();
    assert_eq!(error.kind(), RuntimeErrorKind::Interrupted);
    assert!(error.message().contains("instruction budget"), "{error:?}");
    // The budget is the program's, not one call's: nothing more runs.
    let error = vm.run_fn("short").unwrap().unwrap_err();
    assert_eq!(error.kind(), RuntimeErrorKind::Interrupted);
}

#[test]
fn output_streams_and_tracing_come_from_the_options() {
    let errors = Output::default();
    let options = VmOptions {
        stderr: Box::new(errors.clone()),
        tracing: false,
        ..VmOptions::default()
    };
    let src = r#"
        fn fail() -> Result<i64, str> { Err("no") }
        fn main() -> Result<i64, str> {
            std::io::println("out");
            std::io::eprintln("err");
            let n = fail()?;
            Ok(n)
        }"#;
    let (vm, output) = vm_with(&[("main.xur", src)], options);
    let error = vm.run_main().unwrap_err();
    vm.flush_stdout();
    assert_eq!(output.0.lock().unwrap().as_slice(), b"out\n");
    assert_eq!(errors.0.lock().unwrap().as_slice(), b"err\n");
    assert!(error.notes().is_empty(), "{:?}", error.notes());
}

#[test]
fn a_function_value_is_called_from_the_host() {
    let src = "
        fn adder(n: i64) -> fn(i64) -> i64 { |x| x + n }
        fn double(x: i64) -> i64 { x * 2 }
        fn pick() -> fn(i64) -> i64 { double }";
    let vm = vm(src);
    let add_two = vm.call_fn("adder", vec![Value::int(2)]).unwrap().unwrap();
    let five = vm.call_value(&add_two, &[Value::int(3)]).unwrap();
    assert_eq!(vm.display(&five), "5");
    let double = vm.run_fn("pick").unwrap().unwrap();
    let eight = vm.call_value(&double, &[Value::int(4)]).unwrap();
    assert_eq!(vm.display(&eight), "8");
    let error = vm.call_value(&five, &[]).unwrap_err();
    assert_eq!(error.kind(), RuntimeErrorKind::Type);
}

#[test]
fn the_program_is_read_in_a_scope() {
    let vm = vm("fn main() {}");
    let modules = vm.with_program(|program| program.krate.modules.len());
    assert_eq!(modules, vm.program().krate.modules.len());
}

#[test]
fn a_repl_entry_is_not_remembered() {
    let vm = super::repl_vm();
    let (module, diags) = vm.ingest("<repl:1>", "const __repl1 = { [1, 2, 3] };");
    assert!(diags.is_empty(), "{diags:?}");
    let entry = vm.module_value(module, "__repl1").unwrap();
    let first = vm.eval_entry(entry).unwrap();
    let second = vm.eval_entry(entry).unwrap();
    // Each evaluation builds its own list, and none is kept by the `Vm`.
    let (Value::List(first), Value::List(second)) = (&first, &second) else {
        panic!("expected two lists");
    };
    assert!(!Arc::ptr_eq(first, second));
    assert_eq!(Arc::strong_count(first), 1);
    // A binding is remembered, for the lines that name it later.
    let (module, diags) = vm.ingest("<repl:2>", "const kept = [1];");
    assert!(diags.is_empty(), "{diags:?}");
    let kept = vm.module_value(module, "kept").unwrap();
    let (Value::List(a), Value::List(b)) = (vm.eval_def(kept).unwrap(), vm.eval_def(kept).unwrap())
    else {
        panic!("expected two lists");
    };
    assert!(Arc::ptr_eq(&a, &b));
}
