#![cfg(all(feature = "hao-runtime", target_arch = "x86_64"))]

//! Hooks on a CoreCLR method that .NET would compile again because it is
//! called often: a script's hook stays on the code its calls run. A process
//! has one runtime, so each case runs in a child process. Passes without
//! running anything where .NET is not installed.

use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use hao::{
    Module,
    dotnet::{
        entries::Method,
        il::{Emitter, OpCode},
        md::streams::tables_stream::MethodImplFlags,
        module::{ModuleKind, TargetRuntime},
        signature::{MethodSig, TypeSig},
    },
};
use hao_runtime::Runtime;
use xur_resolve::Program;
use xur_runtime::Value;
use xur_span::MemoryFileLoader;
use xur_vm::Vm;

const ASSEMBLY: &str = "Recompiled";
const CHILD: &str = "XUR_RECOMPILED_CHILD";

/// ```csharp
/// public static class Recompiled.Work {
///     [NoInlining] public static int Step(int x) => x / 7 * 7 + x % 7 + 1;
///     public static int Run(int calls) {
///         int x = 0;
///         while (x < calls) x = Step(x);
///         return x;
///     }
/// }
/// ```
fn assembly() -> Vec<u8> {
    let mut module = Module::new(
        ASSEMBLY,
        ModuleKind::Dll,
        TargetRuntime::NetCoreImplementation(9),
    );
    let ty = module.add_static_class(ASSEMBLY, "Work").unwrap();
    let int_to_int = || MethodSig::new_static(TypeSig::INT32, vec![TypeSig::INT32]);
    let step = ty.add_method(Method::public_static("Step", int_to_int()).with_body(
        Emitter::build(|e| {
            e.ldarg(0).ldc_i4(7).op(OpCode::Div);
            e.ldc_i4(7).op(OpCode::Mul);
            e.ldarg(0).ldc_i4(7).op(OpCode::Rem).op(OpCode::Add);
            e.ldc_i4(1).op(OpCode::Add).ret();
        }),
    ));
    step.get_mut().impl_flags |= MethodImplFlags::NoInlining;
    ty.add_method(
        Method::public_static("Run", int_to_int()).with_body(Emitter::build(|e| {
            let x = e.declare_local(TypeSig::INT32);
            let (top, end) = (e.label(), e.label());
            e.mark(top);
            e.ldloc(x).ldarg(0).branch(OpCode::Bge, end);
            e.ldloc(x).call(step.clone()).stloc(x);
            e.branch(OpCode::Br, top);
            e.mark(end);
            e.ldloc(x).ret();
        })),
    );
    module.write().unwrap()
}

/// What every case's script starts with. The runtime counts calls only once
/// nothing was compiled for 100 ms, and compiles again on a thread of its
/// own, so the calls come in rounds with a pause between them.
const COMMON: &str = r#"
use std::stub::coreclr;
use std::stub::hooking;
use std::cell;
use std::thread;

fn work(name: str) -> coreclr::MethodPtr {
    coreclr::attach().unwrap().method("Recompiled", "Recompiled.Work", name).unwrap()
}

fn step_code() -> coreclr::MethodPtr { work("Step").resolve_jit_body().unwrap() }

fn call_often() {
    let run = work("Run");
    for _ in 0..10 {
        if run.call(2000) != 2000 { std::panic("Step gave another result"); }
        thread::sleep(120);
    }
}
"#;

/// Runs `body`, a script's `main` returning what is `expected`, alone in a
/// child process named by `test`.
fn check(test: &str, body: &str, expected: &str) {
    if hao_runtime::find_dotnet_root().is_none() {
        eprintln!("skipping: .NET is not installed");
        return;
    }
    if std::env::var_os(CHILD).is_none() {
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test, "--nocapture"])
            .env(CHILD, "1")
            .env_remove("DOTNET_TieredCompilation")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{test} failed in its own process ({}):\n{}\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let runtime = Runtime::coreclr().unwrap();
    runtime.load_assembly_bytes(ASSEMBLY, &assembly()).unwrap();
    // What `coreclr::attach()` attaches to.
    assert!(hao_runtime::set_runtime(runtime).is_ok());

    let source = format!("{COMMON}\nfn main() -> str {{\n{body}\n}}\n");
    let registry = Arc::new({
        let registry = xur_std::registry();
        xur_stub::register_modules(&registry);
        registry
    });
    let loader = MemoryFileLoader::new([("main.xur", source.as_str())]);
    let (program, diagnostics) = Program::load(
        Path::new("main.xur"),
        Box::new(loader),
        Box::new(Arc::clone(&registry)),
        Some(xur_std::PRELUDE),
    )
    .unwrap();
    let messages: Vec<_> = diagnostics.iter().map(|d| d.message.as_str()).collect();
    assert!(diagnostics.is_empty(), "{messages:#?}");
    let vm = Vm::new(program, registry, Box::new(std::io::sink()));
    match vm.run_fn("main").expect("no main") {
        Ok(Value::Str(text)) => assert_eq!(&*text, expected),
        Ok(other) => panic!("{}", other.kind()),
        Err(error) => panic!("{}", error.message()),
    }
}

/// The other cases would pass if the method were not compiled again.
#[test]
fn a_busy_method_with_no_hook_is_compiled_again() {
    check(
        "a_busy_method_with_no_hook_is_compiled_again",
        r#"
    work("Run").call(1);
    let before = step_code().address();
    call_often();
    if step_code().address() == before { "the same code" } else { "new code" }
"#,
        "new code",
    );
}

#[test]
fn a_methods_hook_sees_every_call() {
    check(
        "a_methods_hook_sees_every_call",
        r#"
    work("Run").call(1);
    let hits = cell::new(0);
    step_code().hook(|x: i32| { hits.set(hits.get() + 1); None });
    call_often();
    std::fmt::format("{}", hits.get())
"#,
        "20000",
    );
}

/// The calls come between making the hook and applying it.
#[test]
fn a_hook_made_at_an_address_sees_every_call() {
    check(
        "a_hook_made_at_an_address_sees_every_call",
        r#"
    work("Run").call(1);
    let hits = cell::new(0);
    let hook = hooking::create_as::<fn(i32) -> i32>(step_code().address(), |x| {
        hits.set(hits.get() + 1);
        None
    }).unwrap();
    call_often();
    hook.apply().unwrap();
    call_often();
    std::fmt::format("{}", hits.get())
"#,
        "20000",
    );
}

/// The code was replaced between looking it up and hooking it.
#[test]
fn a_method_looked_up_before_it_was_compiled_again_is_hooked_where_it_is_now() {
    check(
        "a_method_looked_up_before_it_was_compiled_again_is_hooked_where_it_is_now",
        r#"
    work("Run").call(1);
    let old = step_code();
    call_often();
    let now = step_code().address();
    let hits = cell::new(0);
    let hook = old.hook(|x: i32| { hits.set(hits.get() + 1); None });
    call_often();
    std::fmt::format("{} {} {}", old.address() != now, hook.target().unwrap() == now, hits.get())
"#,
        "true true 20000",
    );
}

/// Each hook keeps the code by itself, whichever goes first.
#[test]
fn a_hook_left_when_another_is_removed_sees_every_call() {
    check(
        "a_hook_left_when_another_is_removed_sees_every_call",
        r#"
    work("Run").call(1);
    let beneath = cell::new(0);
    let above = cell::new(0);
    let before = step_code().address();
    step_code().hook(|x: i32| { beneath.set(beneath.get() + 1); None });
    let second = step_code().hook(|x: i32| { above.set(above.get() + 1); None });
    second.remove().unwrap();
    call_often();
    std::fmt::format("{} {} {}", beneath.get(), above.get(), step_code().address() == before)
"#,
        "20000 0 true",
    );
}

/// With the last hook gone the method is compiled again as ever, and a hook
/// put back on code no call runs any more would do nothing.
#[test]
fn a_removed_hook_is_not_put_back_on_code_that_was_replaced() {
    check(
        "a_removed_hook_is_not_put_back_on_code_that_was_replaced",
        r#"
    work("Run").call(1);
    let hook = step_code().hook(|x: i32| None);
    hook.remove().unwrap();
    hook.apply().unwrap();
    let above = step_code().hook(|x: i32| None);
    above.remove().unwrap();
    hook.remove().unwrap();
    call_often();
    match hook.apply() {
        Ok(_) => "applied",
        Err(hooking::HookError::ApplyFailed(why)) => why,
        Err(other) => "another error",
    }
"#,
        "the method was compiled again while the hook was off it: make a new hook",
    );
}
