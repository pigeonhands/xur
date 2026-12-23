//! Following a hooked method's stubs on a real CoreCLR: it ends at the
//! method's code, and never in the hook.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use hao_runtime::{Runtime, jit};
use xur_runtime::{FromValue, XurCallback};

use super::coreclr_tests::{entry, one_at_a_time, runtime, script};
use super::resolve;
use crate::stub::native_hook::applied;
use crate::stub::native_hook::test_scripts::{load, run_main_text};

fn body_of(runtime: &Runtime, method: &str) -> usize {
    // SAFETY: a method's entry point, which leads to its code.
    unsafe { resolve::body(entry(runtime, method)) }.unwrap()
}

fn call(runtime: &Runtime, method: &str, x: u64) -> i32 {
    // SAFETY: `method` is a static `int (int)` of the test assembly.
    unsafe { runtime.invoke(entry(runtime, method), &[x]) }.unwrap() as i32
}

#[test]
fn a_hooked_method_resolves_to_its_own_code_however_many_hooks_are_on_it() {
    let Some(_runtime) = runtime() else {
        eprintln!("skipping: .NET is not installed");
        return;
    };
    let _guard = one_at_a_time();
    let vm = load(&script(
        r#"
use std::stub::hooking;

fn main() -> str {
    ops("CallRehooked").call(1);
    let method = ops("Rehooked");
    let code = code_of("Rehooked");
    let hook = code.hook_as::<fn(coreclr::ManagedObject, i32) -> i32>(|seen, x| Some(100)).unwrap();
    assert::is_eq(ops("CallRehooked").call(1), 100);

    // The method again, from its entry and from the code itself.
    assert::is_eq(method.resolve_jit_body().unwrap().address(), code.address());
    assert::is_eq(code.resolve_jit_body().unwrap().address(), code.address());
    assert::is_eq(code.resolve_jit().unwrap().address(), code.address());
    assert::is_true(code_of("Rehooked").looks_jitted());

    // More hooks there, each over the one before.
    let is_the_code = |when: str| {
        assert::is_eq((when, method.resolve_jit_body().unwrap().address()), (when, code.address()));
        assert::is_eq((when, code.resolve_jit().unwrap().address()), (when, code.address()));
        assert::is_true(code.looks_jitted());
    };
    let second = code.hook_as::<fn(coreclr::ManagedObject, i32) -> i32>(|seen, x| if x == 1 { Some(200) } else { None }).unwrap();
    is_the_code("two hooks");
    let third = hooking::create(code.address(), |seen: i64, x: i32| -> Option<i32> { if x == 2 { Some(300) } else { None } }).unwrap();
    third.apply().unwrap();
    is_the_code("three hooks");
    assert::is_eq((ops("CallRehooked").call(1), ops("CallRehooked").call(2), ops("CallRehooked").call(3)), (200, 300, 100));

    // The ones beneath can't be removed, and are still there.
    assert::is_true(hook.remove().is_err());
    assert::is_true(second.remove().is_err());
    is_the_code("still three hooks");
    third.remove().unwrap();
    is_the_code("two hooks again");
    assert::is_true(hook.remove().is_err());
    assert::is_eq((ops("CallRehooked").call(1), ops("CallRehooked").call(2)), (200, 100));
    second.remove().unwrap();
    is_the_code("one hook again");
    assert::is_eq(ops("CallRehooked").call(1), 100);
    hook.remove().unwrap();
    is_the_code("no hook");
    assert::is_eq(ops("CallRehooked").call(1), 2);

    // What only watches stays for good; a hook over it comes and goes.
    let captured = code.capture_this().unwrap();
    let over = code.hook_as::<fn(coreclr::ManagedObject, i32) -> i32>(|seen, x| if x == 1 { Some(400) } else { None }).unwrap();
    is_the_code("a hook over capture_this");
    assert::is_eq(ops("CallRehooked").call(1), 400);
    assert::is_true(captured.get().is_null());
    assert::is_eq(ops("CallRehooked").call(2), 3);
    assert::is_false(captured.get().is_null());
    // Another over the hook, which then stays too.
    let watched = code.capture_this().unwrap();
    assert::is_eq(ops("CallRehooked").call(1), 400);
    assert::is_false(watched.get().is_null());
    assert::is_true(over.remove().is_err());
    is_the_code("capture_this over a hook");
    "done"
}
"#,
    ));
    assert_eq!(run_main_text(&vm), "done");
}

#[test]
fn a_method_compiled_again_after_its_hook_is_gone_resolves_to_its_new_code() {
    let Some(runtime) = runtime() else {
        eprintln!("skipping: .NET is not installed");
        return;
    };
    let _guard = one_at_a_time();
    assert_eq!(call(runtime, "CallHookedWhileCold", 1), 2);
    let first = body_of(runtime, "HookedWhileCold");
    let vm = load(&script(
        r#"
use std::stub::hooking;

fn hook() -> hooking::Hook {
    code_of("HookedWhileCold").hook_as::<fn(coreclr::ManagedObject, i32) -> i32>(|seen, x| None).unwrap()
}

fn main() -> fn() -> str {
    let hook = hook();
    || { hook.remove().unwrap(); "removed" }
}
"#,
    ));
    let remove = vm.run_fn("main").expect("no main").unwrap();
    let remove = XurCallback::from_value(&vm.shared_handle(), &remove).unwrap();
    assert!(applied::is_hooked(first));
    assert_eq!(body_of(runtime, "HookedWhileCold"), first);
    assert!(remove.call(&[]).is_ok());

    // A method called often enough is compiled again, optimized, a moment
    // after the runtime stops compiling others.
    let give_up = Instant::now() + Duration::from_secs(20);
    let second = loop {
        for x in 0..40 {
            assert_eq!(call(runtime, "CallHookedWhileCold", x), x as i32 + 1);
        }
        let code = body_of(runtime, "HookedWhileCold");
        if code != first {
            break code;
        }
        assert!(
            Instant::now() < give_up,
            "the runtime never compiled the method again"
        );
        std::thread::sleep(Duration::from_millis(100));
    };
    assert!(!applied::is_hooked(second));
    // SAFETY: the method's code, which is readable.
    assert_eq!(unsafe { jit::stub_target(second) }, None);
}

/// Collects what is logged.
#[derive(Clone, Default)]
struct Logged(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Logged {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn a_hook_that_cannot_be_installed_is_logged_with_its_method() {
    let Some(runtime) = runtime() else {
        eprintln!("skipping: .NET is not installed");
        return;
    };
    let _guard = one_at_a_time();
    assert_eq!(call(runtime, "CallHookedWrongly", 1), 2);
    let vm = load(&script(
        r#"
fn main() -> str {
    code_of("HookedWrongly").hook(|seen: str, x| None);
    "hooked"
}
"#,
    ));
    // With one subscriber in the process, an event's first use asks only its
    // own thread's: another test's thread, with none, would turn the event off
    // for this one. With two, both are asked.
    let _second = tracing::Dispatch::new(tracing_subscriber::registry());
    let logged = Logged::default();
    let writer = logged.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .finish();
    let raised = tracing::subscriber::with_default(subscriber, || vm.run_fn("main").unwrap());
    let raised = raised.expect_err("the hook raises");
    assert!(
        raised.message().contains("parameter 0"),
        "{}",
        raised.message()
    );
    let logged = String::from_utf8(logged.0.lock().unwrap().clone()).unwrap();
    assert!(logged.contains("no hook on `"), "{logged}");
    assert!(logged.contains("HookedWrongly"), "{logged}");
    assert!(logged.contains("parameter 0"), "{logged}");
}

/// The slot the `jmp [rip + offset]` at a method's entry goes through.
fn entry_slot(entry: usize) -> usize {
    // SAFETY: the entry point is a stub of at least six bytes.
    let stub = unsafe { std::ptr::read_unaligned(entry as *const [u8; 6]) };
    assert_eq!(stub[..2], [0xff, 0x25], "the entry is not an indirect jump");
    let offset = i32::from_le_bytes(stub[2..].try_into().unwrap());
    (entry + 6).wrapping_add_signed(offset as isize)
}

extern "C" fn stands_in(_object: usize, _x: i32) -> i32 {
    777
}

#[test]
fn a_hook_on_the_slot_a_methods_entry_goes_through_is_seen_past() {
    let Some(runtime) = runtime() else {
        eprintln!("skipping: .NET is not installed");
        return;
    };
    let _guard = one_at_a_time();
    assert_eq!(call(runtime, "CallSlotted", 1), 2);
    let code = body_of(runtime, "Slotted");
    let slot = entry_slot(entry(runtime, "Slotted"));
    let detour = stands_in as *const () as usize;
    let vm = load(&script(&format!(
        r#"
use std::stub::hooking;

fn main() -> str {{
    let entry = ops("Slotted");
    let hook = hooking::pointer_slot({slot}, {detour}).unwrap();
    hook.apply().unwrap();
    assert::is_eq(entry.call(0, 1), 777);
    assert::is_eq(entry.resolve_jit_body().unwrap().address(), {code});
    hook.remove().unwrap();
    assert::is_eq(entry.call(0, 1), 2);
    assert::is_eq(entry.resolve_jit_body().unwrap().address(), {code});
    "done"
}}
"#
    )));
    assert_eq!(run_main_text(&vm), "done");
}
