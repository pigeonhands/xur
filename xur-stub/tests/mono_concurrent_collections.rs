#![cfg(all(feature = "mono", target_arch = "x86_64"))]

//! A script's calls into a real Mono while another thread collects without
//! a pause. The script's thread is one Mono does not wait for between calls,
//! so an object's address is good only inside a stretch the collector knows
//! of; one used outside it names memory the object has left.
//!
//! What goes wrong otherwise is a crash as often as a wrong value, so each
//! case runs in a process of its own. Every test passes without running
//! anything where Mono is not installed.

use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use hao::{
    Module,
    dotnet::{
        entries::{
            Method,
            well_known::{GcMethod, StringMethod, SystemType},
        },
        il::{Emitter, OpCode},
        module::{ModuleKind, TargetRuntime},
        signature::{MethodSig, TypeSig},
    },
};
use hao_runtime::{MonoOptions, Runtime};
use xur_resolve::Program;
use xur_runtime::Value;
use xur_span::MemoryFileLoader;
use xur_vm::Vm;

const ASSEMBLY: &str = "MonoCollected";
const TYPE: &str = "MonoCollected.Ops";
const CASE_VARIABLE: &str = "XUR_CONCURRENT_COLLECTIONS_CASE";

/// How long each case runs.
const DURATION: Duration = Duration::from_secs(5);

/// Each case: its name and the body of `fn round(index: i64) -> bool`, one
/// round of calls, which gives whether every result was right.
const CASES: &[(&str, &str)] = &[
    (
        // An object argument, text arguments and a string returned.
        "text",
        r#"
        let joined = ops("Join").call_string("left", fmt::format("-{}", index));
        joined == fmt::format("left-{}", index)"#,
    ),
    (
        // An object returned, and passed on.
        "object",
        r#"
        let made = ops("Boxed").call_ptr(index);
        ops("Unboxed").call(made) == index"#,
    ),
    (
        // The same through the method's address alone.
        "direct",
        r#"
        let made = ops("Boxed").direct().call_ptr(index);
        ops("Unboxed").direct().call(made) == index"#,
    ),
    (
        // Methods looked up on the object, one returning a new object and one
        // taking an object.
        "invoke",
        r#"
        let made = ops("Join").call_ptr("left", fmt::format("-{}", index));
        let end = made.invoke("Substring", 5).unwrap();
        let same = mono::attach().unwrap().string(fmt::format("{}", index));
        end.read_string().unwrap() == fmt::format("{}", index)
            && end.invoke("Equals", same).unwrap().read_u8(16).unwrap() == 1"#,
    ),
    (
        // A `ref` argument, which is the address the script passes.
        "ref_argument",
        r#"
        let page = std::mem::alloc_page(4096);
        std::mem::write_bytes(page, std::bytes::from_list([7, 0, 0, 0]));
        ops("Raise").call(page.to_int());
        let raised = std::mem::read_bytes(page, 4).read_i32_le(0);
        std::mem::free_page(page, 4096).unwrap();
        raised == 8"#,
    ),
    (
        // A string made to keep.
        "kept_text",
        r#"
        let kept = mono::attach().unwrap().string(fmt::format("kept {}", index));
        kept.read_string().unwrap() == fmt::format("kept {}", index)"#,
    ),
];

/// ```csharp
/// public static class MonoCollected.Ops {
///     public static string Join(string a, string b) => string.Concat(a, b);
///     public static object Boxed(int x) => x;
///     public static int Unboxed(object o) => (int)o;
///     public static void Raise(ref int number) => number++;
///     public static void Collect(int count) {
///         while (count-- > 0) { _ = new byte[1024]; GC.Collect(); }
///     }
/// }
/// ```
fn assembly() -> Vec<u8> {
    let mut module = Module::new(ASSEMBLY, ModuleKind::Dll, TargetRuntime::NetFramework);
    let concat = module
        .import_well_known_method(StringMethod::Concat2)
        .unwrap();
    let collect = module.import_well_known_method(GcMethod::Collect).unwrap();
    let byte = module.corlib_type(SystemType::Byte).unwrap();
    let int32 = module.corlib_type(SystemType::Int32).unwrap();
    let ty = module.add_static_class(ASSEMBLY, "Ops").unwrap();
    let add = |name: &str, returns: TypeSig, params: Vec<TypeSig>, body: &dyn Fn(&mut Emitter)| {
        ty.add_method(
            Method::public_static(name, MethodSig::new_static(returns, params))
                .with_body(Emitter::build(|e| body(e))),
        );
    };
    add(
        "Join",
        TypeSig::STRING,
        vec![TypeSig::STRING, TypeSig::STRING],
        &|e| {
            e.ldarg(0).ldarg(1).call(concat.clone()).ret();
        },
    );
    add("Boxed", TypeSig::OBJECT, vec![TypeSig::INT32], &|e| {
        e.ldarg(0).box_(int32.clone()).ret();
    });
    add("Unboxed", TypeSig::INT32, vec![TypeSig::OBJECT], &|e| {
        e.ldarg(0).unbox_any(int32.clone()).ret();
    });
    let by_ref = TypeSig::ByRef(Box::new(TypeSig::INT32));
    add("Raise", TypeSig::VOID, vec![by_ref], &|e| {
        e.ldarg(0).ldarg(0).op(OpCode::Ldind_I4).ldc_i4(1);
        e.op(OpCode::Add).op(OpCode::Stind_I4).ret();
    });
    add("Collect", TypeSig::VOID, vec![TypeSig::INT32], &|e| {
        let (top, end) = (e.label(), e.label());
        e.mark(top);
        e.ldarg(0).ldc_i4(0).branch(OpCode::Ble, end);
        e.new_array(byte.clone(), 1024).pop();
        e.call(collect.clone());
        e.ldarg(0).ldc_i4(1).op(OpCode::Sub).starg(0);
        e.branch(OpCode::Br, top);
        e.mark(end);
        e.ret();
    });
    module.write().unwrap()
}

/// Compiles `body` as `round` and a `main` that runs it a few times and gives
/// how many of them went wrong.
fn load(body: &str) -> Vm {
    let registry = Arc::new({
        let registry = xur_std::registry();
        xur_stub::register_modules(&registry);
        registry
    });
    let source = format!(
        r#"
use std::fmt;
use std::stub::mono;

fn ops(name: str) -> mono::MethodPtr {{
    mono::attach().unwrap().method("{ASSEMBLY}", "{TYPE}", name).unwrap()
}}

fn round(index: i64) -> bool {{ {body} }}

fn main() -> i64 {{
    let wrong = 0;
    for index in 1000..1050 {{
        if !round(index) {{ wrong = wrong + 1; }}
    }}
    wrong
}}
"#
    );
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
    Vm::new(program, registry, Box::new(std::io::sink()))
}

/// Runs the case the variable names, in the process started for it.
#[test]
fn one_case_in_this_process() {
    let Ok(name) = std::env::var(CASE_VARIABLE) else {
        return;
    };
    let (_, body) = CASES
        .iter()
        .find(|(case, _)| *case == name)
        .expect("a case of this file");
    let runtime = match Runtime::mono(&MonoOptions::default()) {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("skipping: {error}");
            return;
        }
    };
    runtime.load_assembly_bytes(ASSEMBLY, &assembly()).unwrap();
    let vm = load(body);
    let collect = runtime.method_pointer(ASSEMBLY, TYPE, "Collect").unwrap() as usize;
    let done = AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            while !done.load(Ordering::Relaxed) {
                // SAFETY: a static method taking one int.
                unsafe { runtime.try_call_integers(collect, &[16]) }.unwrap();
            }
        });
        let started = Instant::now();
        let mut outcome = Ok(Value::int(0));
        while started.elapsed() < DURATION
            && matches!(&outcome, Ok(wrong) if *wrong == Value::int(0))
        {
            outcome = vm.run_fn("main").expect("no main");
        }
        done.store(true, Ordering::Relaxed);
        match outcome {
            Ok(wrong) => assert_eq!(wrong, Value::int(0), "wrong rounds"),
            Err(error) => panic!("{}", error.message()),
        }
    });
}

/// Writes the assembly beside this binary, where the stub reads a method's
/// metadata from: a method that has it is invoked by name.
fn write_the_assembly() {
    let directory = std::env::current_exe().unwrap();
    let directory = directory.parent().unwrap();
    let unfinished = directory.join(format!("{ASSEMBLY}.{}.part", std::process::id()));
    std::fs::write(&unfinished, assembly()).unwrap();
    std::fs::rename(&unfinished, directory.join(format!("{ASSEMBLY}.dll"))).unwrap();
}

#[test]
fn a_script_calls_mono_while_another_thread_collects() {
    write_the_assembly();
    let mut failures = Vec::new();
    for (name, _) in CASES {
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "one_case_in_this_process", "--nocapture"])
            .env(CASE_VARIABLE, name)
            .output()
            .unwrap();
        if !output.status.success() {
            let errors = String::from_utf8_lossy(&output.stderr);
            let end: Vec<&str> = errors.lines().rev().take(12).collect();
            let end: Vec<&str> = end.into_iter().rev().collect();
            failures.push(format!("{name}: {}\n{}", output.status, end.join("\n")));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}
