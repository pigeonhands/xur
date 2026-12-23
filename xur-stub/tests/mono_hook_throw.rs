#![cfg(all(feature = "mono", target_arch = "x86_64", target_os = "linux"))]

//! A hooked Mono method whose original throws. Under a hook that resumes
//! the original (every hook of a method whose arguments and return are in
//! registers) the exception reaches the managed caller that catches it, as
//! it does with no hook. So it does under a hook whose callback runs the
//! original through its `Call`, which catches the exception and throws it
//! again. Under a hook that calls the original's address from inside its
//! detour the detour's native frames are between the two: Mono's unwinder
//! passes over the caller's handler with them, finds no other, and ends the
//! process with the exception unhandled.
//!
//! Each kind of hook runs in a process of its own (this test binary, run
//! again for the one test that hosts the runtime). Passes without running
//! anything where Mono is not installed.

use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Once, OnceLock};

use hao::{
    Module,
    dotnet::{
        entries::{
            Field, Method,
            well_known::{InvalidOperationExceptionMethod, StringMethod, SystemType},
        },
        il::{Emitter, Instruction, OpCode, Operand},
        md::streams::tables_stream::MethodImplFlags,
        module::{ModuleKind, TargetRuntime},
        signature::{FieldSig, MethodSig, TypeSig},
    },
};
use hao_runtime::{MonoOptions, Runtime};
use xur_resolve::Program;
use xur_runtime::Value;
use xur_span::MemoryFileLoader;
use xur_vm::Vm;

const ASSEMBLY: &str = "MonoHookThrow";
/// Names, for the process a kind of hook runs in, the kind.
const KIND_VARIABLE: &str = "XUR_MONO_HOOK_THROW_KIND";

/// ```csharp
/// public static class MonoHookThrow.Ops {
///     [NoInlining] public static int Throws(object o, int x) {
///         if (x == 13) throw new InvalidOperationException("boom");
///         return x + 1;
///     }
///     public static int CallThrows(int x) {
///         try { return Throws(string.Concat("seen", "-9"), x); } catch { return -1; }
///     }
///     // The last argument is on the stack.
///     [NoInlining] public static int ThrowsWide(int x, int b, int c, int d, int e, int f, int g) {
///         if (x == 13) throw new InvalidOperationException("boom");
///         return x + g;
///     }
///     public static int CallThrowsWide(int x) {
///         try { return ThrowsWide(x, 0, 0, 0, 0, 0, 1); } catch { return -1; }
///     }
///     public static int slot;
///     public static ref int Slot(int x) { slot = x; return ref slot; }
/// }
/// ```
fn assembly() -> Vec<u8> {
    let mut module = Module::new(ASSEMBLY, ModuleKind::Dll, TargetRuntime::NetFramework);
    let concat = module
        .import_well_known_method(StringMethod::Concat2)
        .unwrap();
    let invalid_operation = module
        .import_well_known_method(InvalidOperationExceptionMethod::NewMessage)
        .unwrap();
    let object = module.corlib_type(SystemType::Object).unwrap();
    let ty = module.add_static_class(ASSEMBLY, "Ops").unwrap();
    let add = |name: &str, returns: TypeSig, params: Vec<TypeSig>, body: &dyn Fn(&mut Emitter)| {
        ty.add_method(
            Method::public_static(name, MethodSig::new_static(returns, params))
                .with_body(Emitter::build(|e| body(e))),
        )
    };
    let throws = add(
        "Throws",
        TypeSig::INT32,
        vec![TypeSig::OBJECT, TypeSig::INT32],
        &|e| {
            let fine = e.label();
            e.ldarg(1).ldc_i4(13);
            e.branch(OpCode::Bne_Un, fine);
            e.ldstr("boom").newobj(invalid_operation.clone()).throw();
            e.mark(fine);
            // x == (x / 7) * 7 + x % 7
            e.ldarg(1)
                .ldc_i4(7)
                .op(OpCode::Div)
                .ldc_i4(7)
                .op(OpCode::Mul);
            e.ldarg(1).ldc_i4(7).op(OpCode::Rem).op(OpCode::Add);
            e.ldc_i4(1).op(OpCode::Add).ret();
        },
    );
    throws.get_mut().impl_flags |= MethodImplFlags::NoInlining;
    add("CallThrows", TypeSig::INT32, vec![TypeSig::INT32], &|e| {
        let result = e.declare_local(TypeSig::INT32);
        e.try_catch(
            object.clone(),
            |e| {
                e.ldstr("seen").ldstr("-9").call(concat.clone());
                e.ldarg(0).call(throws.clone()).stloc(result);
            },
            |e| {
                e.op(OpCode::Pop).ldc_i4(-1).stloc(result);
            },
        );
        e.ldloc(result).ret();
    });
    let slot = ty.add_field(Field::public_static("slot", FieldSig::new(TypeSig::INT32)));
    let to_int = TypeSig::ByRef(Box::new(TypeSig::INT32));
    add("Slot", to_int, vec![TypeSig::INT32], &|e| {
        e.ldarg(0).stsfld(slot.clone());
        e.emit(Instruction::new(
            OpCode::Ldsflda,
            Operand::Token(slot.clone().into()),
        ));
        e.ret();
    });
    let throws_wide = add(
        "ThrowsWide",
        TypeSig::INT32,
        vec![TypeSig::INT32; 7],
        &|e| {
            let fine = e.label();
            e.ldarg(0).ldc_i4(13);
            e.branch(OpCode::Bne_Un, fine);
            e.ldstr("boom").newobj(invalid_operation.clone()).throw();
            e.mark(fine);
            e.ldarg(0).ldarg(6).op(OpCode::Add).ret();
        },
    );
    throws_wide.get_mut().impl_flags |= MethodImplFlags::NoInlining;
    add(
        "CallThrowsWide",
        TypeSig::INT32,
        vec![TypeSig::INT32],
        &|e| {
            let result = e.declare_local(TypeSig::INT32);
            e.try_catch(
                object.clone(),
                |e| {
                    e.ldarg(0);
                    for _ in 0..5 {
                        e.ldc_i4(0);
                    }
                    e.ldc_i4(1).call(throws_wide.clone()).stloc(result);
                },
                |e| {
                    e.op(OpCode::Pop).ldc_i4(-1).stloc(result);
                },
            );
            e.ldloc(result).ret();
        },
    );
    module.write().unwrap()
}

/// Compiles `source` against the standard library and the stub's modules.
fn load(source: &str) -> Vm {
    let registry = Arc::new({
        let registry = xur_std::registry();
        xur_stub::register_modules(&registry);
        registry
    });
    let loader = MemoryFileLoader::new([("main.xur", source)]);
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

/// One kind of hook on the method that throws.
struct Kind {
    name: &'static str,
    /// Whether the method hooked is `ThrowsWide`, whose last argument is on
    /// the stack, and not `Throws`.
    stack_arguments: bool,
    /// The statements that hook `code`, the method's compiled code.
    hook: &'static str,
    /// Whether the hook resumes the original, leaving none of its frames
    /// under it.
    resumes_the_original: bool,
}

const fn resuming(name: &'static str, hook: &'static str) -> Kind {
    Kind {
        name,
        stack_arguments: false,
        hook,
        resumes_the_original: true,
    }
}

const KINDS: &[Kind] = &[
    resuming("no_hook", ""),
    // A method found by name is hooked with its signature from metadata.
    resuming(
        "method_pass_through",
        "code.hook(|o: mono::Object, x: i32| None);",
    ),
    resuming(
        "method_callback_raises",
        "let nothing: [i64] = []; \
         code.hook(|o: mono::Object, x: i32| { nothing[3]; None });",
    ),
    resuming(
        "method_rewrite_arguments",
        "code.hook_args(|o: mono::Object, x: i32| (o, x));",
    ),
    resuming(
        "declared_pass_through",
        "code.hook_as::<fn(mono::Object, i32) -> i32>(|o, x| None).unwrap();",
    ),
    resuming(
        "declared_callback_raises",
        "let nothing: [i64] = []; \
         code.hook_as::<fn(mono::Object, i32) -> i32>(|o, x| { nothing[3]; None })\
         .unwrap();",
    ),
    resuming(
        "declared_rewrite_arguments",
        "code.hook_args_as::<fn(mono::Object, i32) -> i32>(|o, x| (o, x)).unwrap();",
    ),
    resuming(
        "create_pass_through",
        "hooking::create(code.address(), |o: i64, x: i64| None).unwrap().apply().unwrap();",
    ),
    resuming(
        "create_callback_raises",
        "let nothing: [i64] = []; \
         hooking::create(code.address(), |o: i64, x: i64| { nothing[3]; None })\
         .unwrap().apply().unwrap();",
    ),
    resuming(
        "create_as_pass_through",
        "hooking::create_as::<fn(mono::Object, i32) -> i32>(code.address(), |o, x| None)\
         .unwrap().apply().unwrap();",
    ),
    // A method hook's handle takes the hook off the method, and puts it
    // back: while it is off, calls give what the method gives.
    resuming(
        "method_hook_removed",
        "let hook = code.hook(|o: mono::Object, x: i32| Some(1000)); \
         if ops(\"CallThrows\").call(5) != 1000 { std::panic(\"the hook was not applied\"); } \
         hook.remove().unwrap();",
    ),
    resuming(
        "declared_hook_removed_and_applied_again",
        "let hook = code.hook_as::<fn(mono::Object, i32) -> i32>(|o, x| Some(1000)).unwrap(); \
         hook.remove().unwrap(); \
         if ops(\"CallThrows\").call(5) != 6 { std::panic(\"the hook was not removed\"); } \
         hook.apply().unwrap(); \
         if ops(\"CallThrows\").call(5) != 1000 { std::panic(\"the hook was not applied again\"); } \
         hook.remove().unwrap();",
    ),
    // A callback that takes the call. It lets the method run, with its
    // arguments or ones it replaced, as any hook does; and the original it
    // runs itself is called through the runtime, which catches: the
    // callback fails, and the caller catches what the original threw.
    resuming(
        "call_object_pass_through",
        "code.hook_as::<fn(mono::Object, i32) -> i32>(|call: hooking::Call| None).unwrap();",
    ),
    resuming(
        "call_object_replaces_an_argument",
        "code.hook_as::<fn(mono::Object, i32) -> i32>(|call: hooking::Call| { \
             call.set_arg(1, call.arg(1)); None }).unwrap();",
    ),
    resuming(
        "call_object_calls_the_original",
        "code.hook_as::<fn(mono::Object, i32) -> i32>(|call: hooking::Call| { \
             let returned = call.original_unchanged(); \
             Some(returned) }).unwrap();",
    ),
    resuming(
        "method_call_object_calls_the_original",
        "code.hook(|call: hooking::Call| Some(call.original(call.arg(0), call.arg(1))));",
    ),
    Kind {
        name: "call_object_calls_the_original_with_stack_arguments",
        stack_arguments: true,
        hook: "code.hook_as::<fn(i32, i32, i32, i32, i32, i32, i32) -> i32>(\
             |call: hooking::Call| Some(call.original_unchanged())).unwrap();",
        resumes_the_original: true,
    },
    Kind {
        name: "create_calls_the_original",
        stack_arguments: false,
        hook: "let original = cell::new(None); \
         let hook = hooking::create(code.address(), |o: i64, x: i32| -> Option<i32> { \
             match original.get() { Some(run) => Some(run.call(o, x)), None => None } \
         }).unwrap(); \
         original.set(Some(hook.original_fn::<fn(i64, i32) -> i32>())); \
         hook.apply().unwrap();",
        resumes_the_original: false,
    },
    Kind {
        name: "declared_stack_arguments",
        stack_arguments: true,
        hook: "code.hook_as::<fn(i32, i32, i32, i32, i32, i32, i32) -> i32>(\
             |x, b, c, d, e, f, g| None).unwrap();",
        resumes_the_original: true,
    },
    Kind {
        name: "declared_stack_arguments_rewritten",
        stack_arguments: true,
        hook: "code.hook_args_as::<fn(i32, i32, i32, i32, i32, i32, i32) -> i32>(\
             |x, b, c, d, e, f, g| (x, b, c, d, e, f, g)).unwrap();",
        resumes_the_original: true,
    },
    Kind {
        name: "method_stack_arguments",
        stack_arguments: true,
        hook: "code.hook(|x: i32, b: i32, c: i32, d: i32, e: i32, f: i32, g: i32| None);",
        resumes_the_original: true,
    },
    // No return type is declared: the hook never calls the original.
    Kind {
        name: "create_stack_arguments",
        stack_arguments: true,
        hook: "hooking::create(code.address(), \
             |x: i32, b: i32, c: i32, d: i32, e: i32, f: i32, g: i32| None)\
             .unwrap().apply().unwrap();",
        resumes_the_original: true,
    },
];

fn script(kind: &Kind) -> String {
    let hook = kind.hook;
    let (method, caller) = if kind.stack_arguments {
        ("ThrowsWide", "CallThrowsWide")
    } else {
        ("Throws", "CallThrows")
    };
    format!(
        r#"
use std::stub::mono;
use std::stub::hooking;
use std::cell;

fn ops(name: str) -> mono::MethodPtr {{
    mono::attach().unwrap().method("MonoHookThrow", "MonoHookThrow.Ops", name).unwrap()
}}

// Compiles the method by a first call, and hooks its code.
fn install() -> i64 {{
    let first = ops("{caller}").call(1);
    let code = ops("{method}");
    {hook}
    first
}}

fn returning() -> i64 {{ ops("{caller}").call(41) }}
fn throwing() -> i64 {{ ops("{caller}").call(13) }}
"#
    )
}

fn integer(value: &Value) -> i64 {
    match value {
        Value::Int(value) => value.to_i64().unwrap(),
        other => panic!("{}", other.kind()),
    }
}

/// Keeps a process that is expected to die from leaving a core file: a
/// limit of one byte also stops a core being piped to a collector.
fn leave_no_core_file() {
    let one_byte = libc::rlimit {
        rlim_cur: 1,
        rlim_max: 1,
    };
    // SAFETY: `setrlimit` reads the limit it is given and nothing else.
    unsafe { libc::setrlimit(libc::RLIMIT_CORE, &one_byte) };
}

/// Says, in the output of the process a kind runs in, that the hooked method
/// returned through the hook before it was made to throw.
const RETURNED: &str = "returned through the hook";

/// Hosts the runtime and runs one kind of hook: only in a process started
/// for it by `outcome_of`.
#[test]
fn one_kind_in_this_process() {
    let Ok(kind) = std::env::var(KIND_VARIABLE) else {
        return;
    };
    let kind = KINDS.iter().find(|known| known.name == kind).unwrap();
    leave_no_core_file();
    let runtime = Runtime::mono(&MonoOptions::default()).unwrap();
    runtime.load_assembly_bytes(ASSEMBLY, &assembly()).unwrap();
    assert!(hao_runtime::set_runtime(runtime).is_ok());
    let vm = load(&script(kind));
    let run = |function: &str| vm.run_fn(function).expect("no such function");
    match run("install") {
        Ok(first) => assert_eq!(integer(&first), 2),
        Err(error) => panic!("install: {}", error.message()),
    }
    match run("returning") {
        Ok(returned) => assert_eq!(integer(&returned), 42),
        Err(error) => panic!("returning: {}", error.message()),
    }
    println!("{RETURNED}");
    for _ in 0..3 {
        // The caller caught it.
        match run("throwing") {
            Ok(returned) => assert_eq!(integer(&returned), -1),
            Err(error) => panic!("throwing: {}", error.message()),
        }
        match run("returning") {
            Ok(returned) => assert_eq!(integer(&returned), 42),
            Err(error) => panic!("returning after a throw: {}", error.message()),
        }
    }
    println!("survived {}", kind.name);
}

/// Puts the assembly beside this test binary, where a hook on a method found
/// by name reads the method's signature.
fn write_the_assembly_beside_the_test() {
    static WRITTEN: Once = Once::new();
    WRITTEN.call_once(|| {
        let directory = std::env::current_exe().unwrap();
        let directory = directory.parent().unwrap();
        // Renamed into place, so a process that reads it reads all of it.
        let unfinished = directory.join(format!("{ASSEMBLY}.{}.tmp", std::process::id()));
        std::fs::write(&unfinished, assembly()).unwrap();
        std::fs::rename(&unfinished, directory.join(format!("{ASSEMBLY}.dll"))).unwrap();
    });
}

/// Runs `kind` in a process of its own. Gives what the process printed if it
/// got through every throw, and how it ended otherwise.
fn outcome_of(kind: &Kind) -> Result<String, String> {
    outcome_in_a_process("one_kind_in_this_process", KIND_VARIABLE, kind.name)
}

/// Runs the test `test` of this binary in a process of its own, with
/// `variable` set to `name`. Gives what the process printed if it printed
/// `survived <name>`, and how it ended otherwise.
fn outcome_in_a_process(test: &str, variable: &str, name: &str) -> Result<String, String> {
    write_the_assembly_beside_the_test();
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test, "--nocapture"])
        .args(["--test-threads", "1"])
        .env(variable, name)
        // Mono writes a crash report into the directory it dies in, and
        // runs a debugger over itself for a backtrace.
        .env("MONO_CRASH_NOFILE", "1")
        .env("MONO_DEBUG", "no-gdb-backtrace")
        .current_dir(std::env::temp_dir())
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    if output.status.success() && stdout.contains(&format!("survived {name}")) {
        return Ok(stdout);
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let tail: Vec<&str> = stderr.lines().rev().take(12).collect();
    let tail: Vec<&str> = tail.into_iter().rev().collect();
    Err(format!(
        "{name}: {}\n{stdout}\n{}",
        output.status,
        tail.join("\n")
    ))
}

/// Names, for the process a script's own call of the throwing method runs
/// in, what calls it: `invoked` the method by its names, `direct` its
/// address, and `ref` a method that returns a `ref`.
const CALL_VARIABLE: &str = "XUR_MONO_THROWING_CALL";

/// Hosts the runtime and has a script call the method that throws itself,
/// with no hook and no managed caller to catch: only in a process started
/// for it.
#[test]
fn one_call_in_this_process() {
    let Ok(route) = std::env::var(CALL_VARIABLE) else {
        return;
    };
    leave_no_core_file();
    let runtime = Runtime::mono(&MonoOptions::default()).unwrap();
    runtime.load_assembly_bytes(ASSEMBLY, &assembly()).unwrap();
    assert!(hao_runtime::set_runtime(runtime).is_ok());
    let throws = match route.as_str() {
        "invoked" => r#"ops("Throws")"#,
        "direct" => r#"ops("Throws").direct()"#,
        other => panic!("{other}"),
    };
    let vm = load(&format!(
        r#"
use std::stub::mono;

fn ops(name: str) -> mono::MethodPtr {{
    mono::attach().unwrap().method("MonoHookThrow", "MonoHookThrow.Ops", name).unwrap()
}}

fn returning() -> i64 {{ {throws}.call("text", 41) + ops("ThrowsWide").call(1, 0, 0, 0, 0, 0, -7) }}
fn throwing() -> i64 {{ {throws}.call((), 13) }}
// The exception as a value: its type and message, and a result in `Ok`.
fn tried() -> str {{
    let returned = {throws}.try_call("text", 41).unwrap();
    match {throws}.try_call((), 13) {{
        Err(mono::Error::Managed {{ type_name, message }}) =>
            std::fmt::format("{{}} {{}}: {{}}", returned, type_name, message),
        Err(other) => std::fmt::format("another error: {{}}", other),
        Ok(_) => "no error",
    }}
}}
"#
    ));
    let run = |function: &str| vm.run_fn(function).expect("no such function");
    let returns = || match run("returning") {
        Ok(returned) => assert_eq!(integer(&returned), 42 - 6),
        Err(error) => panic!("returning: {}", error.message()),
    };
    returns();
    println!("{RETURNED}");
    for _ in 0..3 {
        let error = run("throwing").expect_err("the method threw");
        assert_eq!(
            error.message(),
            "managed exception System.InvalidOperationException: boom"
        );
        returns();
    }
    match run("tried") {
        Ok(Value::Str(said)) => assert_eq!(
            said.to_string(),
            "42 System.InvalidOperationException: boom"
        ),
        Ok(other) => panic!("tried: {}", other.kind()),
        Err(error) => panic!("tried: {}", error.message()),
    }
    returns();
    println!("survived {route}");
}

/// A method that returns a `ref`, called by name, gives the value the `ref`
/// leads to, in the value's own width and sign: only in a process started
/// for it.
#[test]
fn one_call_returning_a_ref_in_this_process() {
    if std::env::var(CALL_VARIABLE).as_deref() != Ok("ref") {
        return;
    }
    let runtime = Runtime::mono(&MonoOptions::default()).unwrap();
    runtime.load_assembly_bytes(ASSEMBLY, &assembly()).unwrap();
    assert!(hao_runtime::set_runtime(runtime).is_ok());
    let vm = load(
        r#"
use std::stub::mono;

fn ops(name: str) -> mono::MethodPtr {
    mono::attach().unwrap().method("MonoHookThrow", "MonoHookThrow.Ops", name).unwrap()
}

fn main() -> str {
    std::fmt::format(
        "{} {} {}",
        ops("Slot").call(42),
        ops("Slot").call(-5),
        ops("Slot").try_call_ptr(1).is_err(),
    )
}
"#,
    );
    match vm.run_fn("main").expect("no main") {
        Ok(Value::Str(said)) => assert_eq!(said.to_string(), "42 -5 true"),
        Ok(other) => panic!("{}", other.kind()),
        Err(error) => panic!("{}", error.message()),
    }
    println!("survived ref");
}

#[test]
fn a_method_returning_a_ref_gives_a_script_the_value_behind_it() {
    if !mono_is_installed() {
        return;
    }
    let test = "one_call_returning_a_ref_in_this_process";
    if let Err(ending) = outcome_in_a_process(test, CALL_VARIABLE, "ref") {
        panic!("{ending}");
    }
}

/// What a method throws that a script calls by its names is an error in the
/// script, and the runtime carries on.
#[test]
fn an_exception_of_a_method_a_script_calls_is_an_error_in_the_script() {
    if !mono_is_installed() {
        return;
    }
    if let Err(ending) = outcome_in_a_process("one_call_in_this_process", CALL_VARIABLE, "invoked")
    {
        panic!("{ending}");
    }
}

/// So does the exception of a method called by its address alone.
#[test]
fn an_exception_of_a_method_called_directly_is_an_error_in_the_script() {
    if !mono_is_installed() {
        return;
    }
    if let Err(ending) = outcome_in_a_process("one_call_in_this_process", CALL_VARIABLE, "direct") {
        panic!("{ending}");
    }
}

fn mono_is_installed() -> bool {
    static INSTALLED: OnceLock<bool> = OnceLock::new();
    *INSTALLED.get_or_init(|| match Runtime::mono(&MonoOptions::default()) {
        Ok(_) => true,
        Err(error) => {
            eprintln!("skipping: {error}");
            false
        }
    })
}

#[test]
fn an_exception_of_the_original_crosses_a_hook_that_resumes_it() {
    if !mono_is_installed() {
        return;
    }
    let failures: Vec<String> = KINDS
        .iter()
        .filter(|kind| kind.resumes_the_original)
        .filter_map(|kind| outcome_of(kind).err())
        .collect();
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

/// The limit of a hook that calls the original from native code: the hook
/// works until the original throws, and then the process dies.
#[test]
fn an_exception_of_the_original_ends_the_process_under_a_hook_that_calls_it() {
    if !mono_is_installed() {
        return;
    }
    for kind in KINDS.iter().filter(|kind| !kind.resumes_the_original) {
        let ending = outcome_of(kind).expect_err(kind.name);
        assert!(ending.contains(RETURNED), "{ending}");
        assert!(ending.contains("InvalidOperationException"), "{ending}");
    }
}
