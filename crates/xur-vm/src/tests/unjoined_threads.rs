//! What becomes of the error of a thread: `join` raises it, and one that
//! nothing can join any more is reported.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use xur_resolve::Program;
use xur_span::MemoryFileLoader;

use super::Output;
use crate::{Vm, VmOptions};

/// What `test::guard()` gives, once; `test::guard_is_held()` tells whether
/// the program still has it.
#[derive(facet::Facet, Clone)]
#[facet(opaque)]
// Held only to be dropped.
struct Guard(#[allow(dead_code)] Arc<()>);

/// A `Vm` over `src`, and what the program writes to standard error.
fn vm(src: &str) -> (Vm, Output) {
    let registry = xur_std::registry();
    {
        let mut module = registry.module("test");
        module.function("crash", || -> i64 { panic!("a native function crashed") });
        let watched = Arc::new(());
        let watch = Arc::downgrade(&watched);
        let watched = Mutex::new(Some(watched));
        module.ty_named::<Guard>("Guard");
        module.function("guard", move || -> Guard {
            Guard(watched.lock().unwrap().take().expect("one guard"))
        });
        module.function("guard_is_held", move || -> bool {
            watch.strong_count() > 0
        });
    }
    let registry = Arc::new(registry);
    let (program, diags) = Program::load(
        Path::new("main.xur"),
        Box::new(MemoryFileLoader::new([("main.xur", src)])),
        Box::new(Arc::clone(&registry)),
        Some(xur_std::PRELUDE),
    )
    .unwrap();
    assert!(diags.is_empty(), "{diags:?}");
    let stderr = Output::default();
    let options = VmOptions {
        stdout: Box::new(Output::default()),
        stderr: Box::new(stderr.clone()),
        ..VmOptions::default()
    };
    (
        Vm::with_options(program, registry, options).unwrap(),
        stderr,
    )
}

fn text(output: &Output) -> String {
    String::from_utf8(output.0.lock().unwrap().clone()).unwrap()
}

/// What has been written to `output` once there is something, or nothing if
/// there still isn't after a while.
fn text_in_time(output: &Output) -> String {
    let until = Instant::now() + Duration::from_secs(10);
    while text(output).is_empty() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(5));
    }
    text(output)
}

const DIVIDES_BY_ZERO: &str =
    "error in a thread nothing joined: attempt to divide by zero (at main.xur:";

#[test]
fn an_error_after_the_handle_is_gone_is_reported_with_its_position() {
    // The thread fails only once `main` has returned.
    let (vm, stderr) = vm("
fn start(receiver: _) {
    std::thread::spawn(|| { receiver.recv(); 1 / 0 });
}
fn main() -> _ {
    let (sender, receiver) = std::sync::channel();
    start(receiver);
    || sender.send(1).unwrap()
}");
    let release = vm.run_main().unwrap();
    assert_eq!(text(&stderr), "");
    vm.call_value(&release, &[]).unwrap();
    assert_eq!(text_in_time(&stderr), format!("{DIVIDES_BY_ZERO}3:46)\n"));
}

#[test]
fn an_error_before_the_handle_is_gone_is_reported_when_it_goes() {
    let (vm, stderr) = vm("
fn fail_and_wait() -> _ {
    let (sender, receiver) = std::sync::channel();
    let handle = std::thread::spawn(|| { sender.send(1).unwrap(); 1 / 0 });
    receiver.recv();
    std::thread::sleep(200);
    handle
}
fn main() -> _ { fail_and_wait() }");
    let handle = vm.run_main().unwrap();
    // It can still be joined.
    assert_eq!(text(&stderr), "");
    drop(handle);
    assert_eq!(text(&stderr), format!("{DIVIDES_BY_ZERO}4:67)\n"));
}

#[test]
fn a_thread_started_by_a_statement_can_not_be_joined_while_its_function_runs_on() {
    let (vm, stderr) = vm("
fn main() {
    std::thread::spawn(|| 1 / 0);
    let unused = std::thread::spawn(|| 1 / 0);
    while true { std::thread::sleep(5); }
}");
    std::thread::scope(|scope| {
        let interrupt = vm.interrupt_handle();
        scope.spawn(|| vm.run_main());
        let until = Instant::now() + Duration::from_secs(10);
        while text(&stderr).lines().count() < 2 && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
        let reported = text(&stderr);
        interrupt.interrupt();
        assert_eq!(reported.lines().count(), 2, "{reported:?}");
    });
}

#[test]
fn an_error_that_join_raises_is_not_reported() {
    let (vm, stderr) = vm("fn main() { std::thread::spawn(|| 1 / 0).join(); }");
    let error = vm.run_main().unwrap_err();
    assert_eq!(error.message(), "attempt to divide by zero");
    drop(vm);
    assert_eq!(text(&stderr), "");
}

#[test]
fn every_error_is_either_raised_or_reported_whoever_is_first() {
    const THREADS: usize = 200;
    let (vm, stderr) = vm("
fn drop_it() { std::thread::spawn(|| 1 / 0); }
fn join_it() { std::thread::spawn(|| 1 / 0).join(); }");
    for _ in 0..THREADS {
        vm.run_fn("drop_it").unwrap().unwrap();
        vm.run_fn("join_it").unwrap().unwrap_err();
    }
    let reported = || text(&stderr).lines().count();
    let until = Instant::now() + Duration::from_secs(10);
    while reported() < THREADS && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(5));
    }
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(reported(), THREADS);
}

#[test]
fn a_thread_that_ends_well_or_is_stopped_is_not_reported() {
    let (vm, stderr) = vm("
fn main() {
    std::thread::spawn(|| 1);
    std::thread::spawn(|| { while true {} });
}");
    let interrupt = vm.interrupt_handle();
    vm.run_main().unwrap();
    interrupt.interrupt();
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(text(&stderr), "");
}

#[test]
fn a_panic_is_reported_with_its_message_and_joins_as_an_error() {
    let (vm, stderr) = vm("
fn dropped() { std::thread::spawn(|| test::crash()); }
fn joined() { std::thread::spawn(|| test::crash()).join(); }");
    let error = vm.run_fn("joined").unwrap().unwrap_err();
    assert_eq!(error.message(), "the thread panicked");
    assert_eq!(text(&stderr), "");
    vm.run_fn("dropped").unwrap().unwrap();
    assert_eq!(
        text_in_time(&stderr),
        "error in a thread nothing joined: the thread panicked: a native function crashed\n"
    );
}

#[test]
fn only_the_handle_of_a_thread_is_let_go_of_early() {
    // `kept` is never read, and the call that gives it started a thread; it
    // is still held until `main` returns.
    let (vm, _stderr) = vm("
fn start() -> _ {
    let guard = test::guard();
    std::thread::spawn(|| 1);
    guard
}
fn main() -> bool {
    let starter = start;
    let kept = starter();
    test::guard_is_held()
}");
    let held = vm.run_main().unwrap();
    assert!(matches!(held, crate::Value::Bool(true)), "{held:?}");
}

#[test]
fn an_err_the_function_returns_is_reported_if_nothing_joins_it() {
    let (vm, stderr) = vm("
fn fails() -> Result<i32, str> { Err(\"no such file\") }
fn joined() -> bool {
    let result = std::thread::spawn(|| fails()).join();
    result.is_err()
}
fn ignored() { std::thread::spawn(|| { fails(); }); }
fn fine() { std::thread::spawn(|| Ok(1)); }
fn dropped() {
    std::thread::spawn(|| -> Result<i32, str> {
        let n = fails()?;
        Ok(n)
    });
}");
    let joined = vm.run_fn("joined").unwrap().unwrap();
    assert!(matches!(joined, crate::Value::Bool(true)), "{joined:?}");
    vm.run_fn("ignored").unwrap().unwrap();
    vm.run_fn("fine").unwrap().unwrap();
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(text(&stderr), "");
    vm.run_fn("dropped").unwrap().unwrap();
    assert_eq!(
        text_in_time(&stderr),
        "error in a thread nothing joined: no such file\n  \
         propagated with `?` at main.xur:11:17\n"
    );
}
