//! Tests for compiling hot code on the VM's own thread
//! ([`JitThread::Background`]): the program behaves as it does interpreted,
//! the compiling happens on that thread, and it stops with the VM.

use std::io::{self, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use xur_resolve::Program;
use xur_runtime::Value;
use xur_span::MemoryFileLoader;

use crate::{JitEvent, JitMode, JitOutcome, JitThread, Vm};

#[derive(Clone, Default)]
struct Output(Arc<Mutex<Vec<u8>>>);

impl Write for Output {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Output {
    fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
}

/// A compile the JIT reported: the function, and the thread that did it.
#[derive(Clone, Debug)]
struct Compile {
    function: String,
    thread: Option<String>,
}

type Compiles = Arc<Mutex<Vec<Compile>>>;

/// A VM for `src` that compiles hot code on `thread`, with what it prints
/// and the compiles it reports.
fn vm_compiling_on(src: &str, thread: JitThread) -> (Vm, Output, Compiles) {
    let registry = Arc::new(xur_std::registry());
    let loader = MemoryFileLoader::new([("main.xur", src)]);
    let (program, diags) = Program::load(
        Path::new("main.xur"),
        Box::new(loader),
        Box::new(Arc::clone(&registry)),
        Some(xur_std::PRELUDE),
    )
    .unwrap();
    assert!(diags.is_empty(), "{diags:?}");
    let output = Output::default();
    let vm = Vm::new(program, registry, Box::new(output.clone()));
    // Whatever `XUR_JIT` says where the tests run.
    vm.set_jit_mode(JitMode::Adaptive {
        call_threshold: JitMode::DEFAULT_CALL_THRESHOLD,
    });
    vm.set_jit_thread(thread);
    let compiles = Compiles::default();
    let seen = Arc::clone(&compiles);
    vm.set_jit_events(Box::new(move |event: &JitEvent| {
        if let JitOutcome::Compiled = event.outcome {
            seen.lock().unwrap().push(Compile {
                function: event.name.clone(),
                thread: std::thread::current().name().map(str::to_owned),
            });
        }
    }));
    (vm, output, compiles)
}

/// Waits for a compile of a function whose name ends with `function`.
fn wait_for_compile(compiles: &Compiles, function: &str) -> Compile {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let found = compiles
            .lock()
            .unwrap()
            .iter()
            .find(|compile| compile.function.ends_with(function))
            .cloned();
        if let Some(found) = found {
            return found;
        }
        assert!(
            Instant::now() < deadline,
            "`{function}` was never compiled: {:?}",
            compiles.lock().unwrap()
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

const HOT_FUNCTION: &str = r#"
    fn step(total: i64, i: i64) -> i64 { total + i * 2 }
    fn sum_to(n: i64) -> i64 {
        let total = 0;
        let i = 0;
        while i < n {
            total = step(total, i);
            i = i + 1;
        }
        total
    }
    fn main() { std::io::println("{}", sum_to(5000)); }
    fn again() { std::io::println("{}", sum_to(300)); }
"#;

#[test]
fn a_hot_function_is_compiled_on_the_jit_thread_and_runs_the_same() {
    let (vm, output, compiles) = vm_compiling_on(HOT_FUNCTION, JitThread::Background);
    vm.run_main().unwrap();
    // 2 * (0 + 1 + ... + 4999)
    assert_eq!(output.text(), "24995000\n");
    let compile = wait_for_compile(&compiles, "step");
    assert_eq!(compile.thread.as_deref(), Some("xur-jit"));
    // Calls made once the code is ready run it, with the same result.
    vm.run_fn("again").unwrap().unwrap();
    assert_eq!(output.text(), "24995000\n89700\n");
}

#[test]
fn the_calling_thread_compiles_unless_asked_otherwise() {
    let (vm, output, compiles) = vm_compiling_on(HOT_FUNCTION, JitThread::Calling);
    vm.run_main().unwrap();
    assert_eq!(output.text(), "24995000\n");
    // Compiled by the call that got it hot, so before `main` returned.
    let compiles = compiles.lock().unwrap();
    let compile = compiles
        .iter()
        .find(|compile| compile.function.ends_with("step"))
        .expect("`step` is compiled by its 100th call");
    assert_ne!(compile.thread.as_deref(), Some("xur-jit"));
}

#[test]
fn a_hot_closure_is_compiled_on_the_jit_thread_and_runs_the_same() {
    let src = r#"
        fn doubled_sum(n: i64) -> i64 {
            let double = |x: i64| x * 2;
            let total = 0;
            let i = 0;
            while i < n {
                total = total + double(i);
                i = i + 1;
            }
            total
        }
        fn main() { std::io::println("{}", doubled_sum(5000)); }
        fn again() { std::io::println("{}", doubled_sum(300)); }
    "#;
    let (vm, output, compiles) = vm_compiling_on(src, JitThread::Background);
    vm.run_main().unwrap();
    assert_eq!(output.text(), "24995000\n");
    // `doubled_sum` is called once, so the only hot code is the closure's.
    let deadline = Instant::now() + Duration::from_secs(30);
    while compiles.lock().unwrap().is_empty() {
        assert!(Instant::now() < deadline, "the closure was never compiled");
        std::thread::sleep(Duration::from_millis(5));
    }
    let compile = compiles.lock().unwrap()[0].clone();
    assert_eq!(compile.thread.as_deref(), Some("xur-jit"), "{compile:?}");
    vm.run_fn("again").unwrap().unwrap();
    assert_eq!(output.text(), "24995000\n89700\n");
}

#[test]
fn a_function_its_loop_makes_hot_is_compiled_on_the_jit_thread() {
    let src = r#"
        fn work(n: i64) -> i64 {
            let sum = 0;
            let i = 0;
            while i < n { sum = sum + i; i = i + 1; }
            sum
        }
        fn main() { std::io::println("{}", work(10000)); }
    "#;
    let (vm, output, compiles) = vm_compiling_on(src, JitThread::Background);
    vm.run_main().unwrap();
    // The next call asks for it.
    vm.run_main().unwrap();
    let compile = wait_for_compile(&compiles, "work");
    assert_eq!(compile.thread.as_deref(), Some("xur-jit"));
    vm.run_main().unwrap();
    assert_eq!(output.text(), "49995000\n".repeat(3));
}

#[test]
fn a_running_loop_changes_over_once_the_jit_thread_has_compiled_it() {
    // The loop only ends if it runs compiled at some point, or far too late.
    let src = r#"
        fn main() {
            let i = 0;
            let sum = 0;
            while i < 400000000 { sum = (sum + i) % 1000003; i = i + 1; }
            std::io::println("{} {}", i, sum);
        }
    "#;
    let (vm, output, compiles) = vm_compiling_on(src, JitThread::Background);
    let started = Instant::now();
    vm.run_main().unwrap();
    assert!(started.elapsed() < Duration::from_secs(60));
    let sum = (0..400_000_000u64).sum::<u64>() % 1_000_003;
    assert_eq!(output.text(), format!("400000000 {sum}\n"));
    let compiles = compiles.lock().unwrap();
    let [compile] = &compiles[..] else {
        panic!("only the loop is compiled: {compiles:?}");
    };
    assert_eq!(compile.function, "main::loop#0");
    assert_eq!(compile.thread.as_deref(), Some("xur-jit"));
}

#[test]
fn each_version_of_a_closure_is_compiled_on_the_jit_thread() {
    let src = r#"
        fn main() {
            let square = |x| x * x;
            let whole = 0;
            for i in 0..5000 { whole = whole + square(i); }
            std::thread::sleep(200);
            let halves = 0.0;
            for i in 0..5000 { halves = halves + square(0.5); }
            std::thread::sleep(200);
            std::io::println("{} {} {} {}", whole, halves, square(7 as i64), square(1.5));
        }
    "#;
    let (vm, output, compiles) = vm_compiling_on(src, JitThread::Background);
    vm.run_main().unwrap();
    assert_eq!(output.text(), "41654167500 1250 49 2.25\n");
    drop(vm);
    let compiles = compiles.lock().unwrap();
    let closures: Vec<_> = compiles
        .iter()
        .filter(|compile| compile.function.contains("closure"))
        .collect();
    assert_eq!(closures.len(), 2, "{compiles:?}");
    for compile in closures {
        assert_eq!(compile.thread.as_deref(), Some("xur-jit"), "{compiles:?}");
    }
}

#[test]
fn an_error_in_a_closure_s_loop_keeps_what_it_assigned() {
    let src = r#"
        fn make() {
            let calls = 0;
            let reached = 0;
            |stop: i64| {
                if stop == 0 { std::io::println("{} {}", calls, reached); return; }
                calls = calls + 1;
                let i = 0;
                while i < 20000 { reached = i; let ok = 1 / (stop - i); i = i + 1; }
            }
        }
        fn main() {}
    "#;
    for mode in [
        JitMode::Off,
        JitMode::Adaptive {
            call_threshold: JitMode::DEFAULT_CALL_THRESHOLD,
        },
    ] {
        let (vm, output, compiles) = vm_compiling_on(src, JitThread::Calling);
        vm.set_jit_mode(mode);
        let count = vm.run_fn("make").unwrap().unwrap();
        for _ in 0..2 {
            let error = vm.call_value(&count, &[Value::int(15000)]).unwrap_err();
            assert!(error.message().contains("zero"), "{error:?}");
            vm.call_value(&count, &[Value::int(0)]).unwrap();
        }
        assert_eq!(output.text(), "1 15000\n2 15000\n", "{mode:?}");
        let loops = compiles.lock().unwrap().len();
        assert_eq!(loops, usize::from(mode != JitMode::Off));
    }
}

#[test]
fn dropping_the_vm_stops_its_jit_thread() {
    // `main` returns with `step` queued or being compiled; dropping the VM
    // waits for that compile and ends the thread, so this returns.
    let (vm, output, _compiles) = vm_compiling_on(HOT_FUNCTION, JitThread::Background);
    vm.run_main().unwrap();
    drop(vm);
    assert_eq!(output.text(), "24995000\n");
}

#[test]
fn a_function_marked_always_is_compiled_by_its_first_call() {
    let src = r#"
        #[jit(always)]
        fn triple(n: i64) -> i64 { n * 3 }
        fn main() { std::io::println("{}", triple(14)); }
    "#;
    let (vm, output, compiles) = vm_compiling_on(src, JitThread::Background);
    vm.run_main().unwrap();
    assert_eq!(output.text(), "42\n");
    let compiles = compiles.lock().unwrap();
    let compile = compiles
        .iter()
        .find(|compile| compile.function.ends_with("triple"))
        .expect("`triple` is compiled before it first runs");
    assert_ne!(compile.thread.as_deref(), Some("xur-jit"));
}
