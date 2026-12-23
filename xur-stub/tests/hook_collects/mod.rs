//! A collection made by a hook's callback: an object only the hooked method's
//! caller holds, in a local, is still there afterwards, and so are the
//! method's own arguments. A process has one runtime and a broken reference
//! can end it, so each case runs in a child process, 20 times over.

use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use hao::{
    Module,
    dotnet::{
        entries::{
            Field, Method, TypeDef, TypeDefOrRef,
            well_known::{StringMethod, SystemType},
        },
        il::{Emitter, OpCode},
        md::streams::tables_stream::{FieldFlags, MethodImplFlags, TypeAttributes},
        module::{ModuleKind, TargetRuntime},
        signature::{FieldSig, MethodSig, TypeSig},
    },
};
use hao_runtime::Runtime;
use xur_resolve::Program;
use xur_runtime::Value;
use xur_span::MemoryFileLoader;
use xur_vm::Vm;

const ASSEMBLY: &str = "Collects";
/// Names, for the process a case runs in, the case.
const CASE_VARIABLE: &str = "XUR_COLLECTS_CASE";

/// What the cases need to know of a runtime.
pub struct Frontend {
    /// The script module, below `std::stub`.
    pub module: &'static str,
    /// The script type of a managed object.
    pub object: &'static str,
    /// What gives a method's code from its `MethodPtr`.
    pub code: &'static str,
    pub target: TargetRuntime,
    /// The test that runs one case, alone in its process.
    pub test: &'static str,
    pub start: fn() -> Runtime,
    /// Whether its collector moves an object that a managed frame holds.
    /// (Mono's leaves in place whatever an address on a stack could mean.)
    pub moves: bool,
}

/// ```csharp
/// public static class Collects.Work {
///     public static void Garbage(int count) { while (count-- > 0) _ = new byte[1024]; }
///     public static void Compact() => GC.Collect(2, GCCollectionMode.Forced, true, true);
///     // Moves or frees every young object, and writes over where they were.
///     public static void Shake() { Garbage(512); Compact(); Garbage(512); }
///
///     [NoInlining] public static int Hooked(string s, int x) => (s == "seen-9" ? 10 : 0) + x;
///     [NoInlining] public static int Shaking(string s, int x) { Shake(); return Hooked(s, x); }
///
///     // 1000 if the string is still there, 100 if it moved, and the result.
///     public static int CallHooked(int x) {
///         Garbage(512);                                // dead: what is made next moves down
///         string kept = string.Concat("kept", "-1");   // held by this frame only
///         nint before = *(nint*)&kept;
///         int result = Hooked(string.Concat("seen", "-9"), x);
///         if (*(nint*)&kept != before) result += 100;
///         return kept == "kept-1" ? result + 1000 : result;
///     }
///     public static int CallShaking(int x);            // the same, calling Shaking
///
///     public struct Named { public string Name; public long Number; }
///     [NoInlining] public static int Described(Named n, int x) => (n.Name == "seen-9" ? 10 : 0) + x;
///     [NoInlining] public static string Name(string s) => s;
///     public static int CallDescribed(int x);          // calls Described(new Named { … }, x)
///     public static int CallName(int x);               // 10 + x if Name(…) gives "made-5"
/// }
/// ```
fn assembly(target: TargetRuntime) -> Vec<u8> {
    let mut module = Module::new(ASSEMBLY, ModuleKind::Dll, target);
    let concat = module
        .import_well_known_method(StringMethod::Concat2)
        .unwrap();
    let equals = module
        .import_well_known_method(StringMethod::OpEquality)
        .unwrap();
    let byte = module.corlib_type(SystemType::Byte).unwrap();
    let collection_mode = module.corlib_type(SystemType::GCCollectionMode).unwrap();
    let collect = module
        .import_corlib_method(
            SystemType::GC,
            "Collect",
            MethodSig::new_static(
                TypeSig::VOID,
                vec![
                    TypeSig::INT32,
                    TypeSig::ValueType(collection_mode),
                    TypeSig::BOOL,
                    TypeSig::BOOL,
                ],
            ),
        )
        .unwrap();
    let value_type = module.corlib_type(SystemType::ValueType).unwrap();
    let named = module.add_type(TypeDef::new(
        TypeAttributes::Public | TypeAttributes::Sealed | TypeAttributes::SequentialLayout,
        ASSEMBLY,
        "Named",
        Some(value_type),
    ));
    let name_field = named.add_field(Field::new(
        FieldFlags::Public,
        "Name",
        FieldSig::new(TypeSig::STRING),
    ));
    named.add_field(Field::new(
        FieldFlags::Public,
        "Number",
        FieldSig::new(TypeSig::INT64),
    ));
    let named = TypeSig::ValueType(TypeDefOrRef::TypeDef(named));
    let ty = module.add_static_class(ASSEMBLY, "Work").unwrap();
    let add = |name: &str, returns: TypeSig, params: Vec<TypeSig>, body: &dyn Fn(&mut Emitter)| {
        let method = ty.add_method(
            Method::public_static(name, MethodSig::new_static(returns, params))
                .with_body(Emitter::build(|e| body(e))),
        );
        method.get_mut().impl_flags |= MethodImplFlags::NoInlining;
        method
    };
    let garbage = add("Garbage", TypeSig::VOID, vec![TypeSig::INT32], &|e| {
        let (top, end) = (e.label(), e.label());
        e.mark(top);
        e.ldarg(0).ldc_i4(0).branch(OpCode::Ble, end);
        e.new_array(byte.clone(), 1024).pop();
        e.ldarg(0).ldc_i4(1).op(OpCode::Sub).starg(0);
        e.branch(OpCode::Br, top);
        e.mark(end);
        e.ret();
    });
    let compact = add("Compact", TypeSig::VOID, vec![], &|e| {
        // generation 2, GCCollectionMode.Forced, blocking, compacting
        e.ldc_i4(2).ldc_i4(1).ldc_i4(1).ldc_i4(1);
        e.call(collect.clone()).ret();
    });
    let shake = add("Shake", TypeSig::VOID, vec![], &|e| {
        e.ldc_i4(512).call(garbage.clone());
        e.call(compact.clone());
        e.ldc_i4(512).call(garbage.clone()).ret();
    });
    let string_and_int = || vec![TypeSig::STRING, TypeSig::INT32];
    let hooked = add("Hooked", TypeSig::INT32, string_and_int(), &|e| {
        e.ldarg(0).ldstr("seen-9").call(equals.clone());
        e.ldc_i4(10).op(OpCode::Mul);
        e.ldarg(1).op(OpCode::Add).ret();
    });
    let shaking = add("Shaking", TypeSig::INT32, string_and_int(), &|e| {
        e.call(shake.clone());
        e.ldarg(0).ldarg(1).call(hooked.clone()).ret();
    });
    for (name, callee) in [("CallHooked", hooked), ("CallShaking", shaking)] {
        add(name, TypeSig::INT32, vec![TypeSig::INT32], &|e| {
            let kept = e.declare_local(TypeSig::STRING);
            let before = e.declare_local(TypeSig::INT64);
            e.ldc_i4(512).call(garbage.clone());
            e.ldstr("kept").ldstr("-1").call(concat.clone()).stloc(kept);
            e.ldloca(kept)
                .op(OpCode::Conv_U)
                .op(OpCode::Ldind_I8)
                .stloc(before);
            e.ldstr("seen").ldstr("-9").call(concat.clone());
            e.ldarg(0).call(callee.clone());
            // 100 if the address changed.
            e.ldloca(kept)
                .op(OpCode::Conv_U)
                .op(OpCode::Ldind_I8)
                .ldloc(before);
            e.op(OpCode::Ceq).ldc_i4(0).op(OpCode::Ceq);
            e.ldc_i4(100).op(OpCode::Mul).op(OpCode::Add);
            e.ldloc(kept).ldstr("kept-1").call(equals.clone());
            e.ldc_i4(1000).op(OpCode::Mul).op(OpCode::Add).ret();
        });
    }
    let described = add(
        "Described",
        TypeSig::INT32,
        vec![named.clone(), TypeSig::INT32],
        &|e| {
            e.ldarga(0).ldfld(name_field.clone());
            e.ldstr("seen-9").call(equals.clone());
            e.ldc_i4(10).op(OpCode::Mul);
            e.ldarg(1).op(OpCode::Add).ret();
        },
    );
    let name = add("Name", TypeSig::STRING, vec![TypeSig::STRING], &|e| {
        let copy = e.declare_local(TypeSig::STRING);
        e.ldarg(0).stloc(copy).ldloc(copy).ret();
    });
    for (caller, takes_struct) in [("CallDescribed", true), ("CallName", false)] {
        add(caller, TypeSig::INT32, vec![TypeSig::INT32], &|e| {
            let kept = e.declare_local(TypeSig::STRING);
            let before = e.declare_local(TypeSig::INT64);
            let value = e.declare_local(named.clone());
            e.ldc_i4(512).call(garbage.clone());
            e.ldstr("kept").ldstr("-1").call(concat.clone()).stloc(kept);
            e.ldloca(kept)
                .op(OpCode::Conv_U)
                .op(OpCode::Ldind_I8)
                .stloc(before);
            if takes_struct {
                e.ldloca(value).ldstr("seen").ldstr("-9");
                e.call(concat.clone()).stfld(name_field.clone());
                e.ldloc(value).ldarg(0).call(described.clone());
            } else {
                e.ldstr("seen").ldstr("-9").call(concat.clone());
                e.call(name.clone()).ldstr("made-5").call(equals.clone());
                e.ldc_i4(10).op(OpCode::Mul);
                e.ldarg(0).op(OpCode::Add);
            }
            e.ldloca(kept)
                .op(OpCode::Conv_U)
                .op(OpCode::Ldind_I8)
                .ldloc(before);
            e.op(OpCode::Ceq).ldc_i4(0).op(OpCode::Ceq);
            e.ldc_i4(100).op(OpCode::Mul).op(OpCode::Add);
            e.ldloc(kept).ldstr("kept-1").call(equals.clone());
            e.ldc_i4(1000).op(OpCode::Mul).op(OpCode::Add).ret();
        });
    }
    module.write().unwrap()
}

const COMMON: &str = r#"
use std::stub::MODULE;
use std::stub::hooking;
use std::cell;

fn work(name: str) -> MODULE::MethodPtr {
    MODULE::attach().unwrap().method("Collects", "Collects.Work", name).unwrap()
}

// The code of a method, compiled by a first call of its caller.
fn code_of(name: str) -> MODULE::MethodPtr {
    work("Call" + name).call(1);
    work(name)CODE
}

// What 20 calls each return.
fn twenty_calls(caller: str) -> i64 {
    let first = work(caller).call(5);
    for round in 1..20 {
        let result = work(caller).call(5);
        if result != first { std::panic("call {} returned {}, the first {}", round, result, first); }
    }
    first
}
"#;

struct Case {
    name: &'static str,
    /// The script's hook. In it `shake` makes a collection.
    hook: &'static str,
    /// The method that makes the hooked call. With no hook it returns 1015,
    /// and 100 more where objects move.
    caller: &'static str,
    /// What the hook adds to that.
    adds: i64,
}

const CASES: &[Case] = &[
    // Managed code that collects, and no hook.
    Case {
        name: "no_hook",
        hook: "",
        caller: "CallShaking",
        adds: 0,
    },
    Case {
        name: "let_through",
        hook: r#"code_of("Hooked").hook(|_s: OBJECT, _x: i32| { shake.call(); None });"#,
        caller: "CallHooked",
        adds: 0,
    },
    // The callback names no object, so nothing takes a handle for it.
    Case {
        name: "no_objects",
        hook: r#"code_of("Hooked").hook(|_s, _x| { shake.call(); None });"#,
        caller: "CallHooked",
        adds: 0,
    },
    Case {
        name: "arguments_rewritten",
        hook: r#"code_of("Hooked").hook_args(|s: OBJECT, x: i32| { shake.call(); (s, x + 1) });"#,
        caller: "CallHooked",
        adds: 1,
    },
    Case {
        name: "original_called",
        hook: r#"code_of("Hooked").hook(|call: hooking::Call| {
            shake.call();
            let result = call.original_unchanged();
            shake.call();
            Some(result + 1)
        });"#,
        caller: "CallHooked",
        adds: 1,
    },
    // The struct's object is moved like any other, in the call's own
    // argument and in what the original is called with.
    Case {
        name: "object_in_a_struct",
        hook: r#"code_of("Described").hook(|call: hooking::Call| {
            shake.call();
            call.original_unchanged();
            shake.call();
            call.original_unchanged();
            None
        });"#,
        caller: "CallDescribed",
        adds: 0,
    },
    Case {
        name: "object_returned",
        hook: r#"code_of("Name").hook_as::<fn(OBJECT) -> OBJECT>(|_s| {
            shake.call();
            let made = MODULE::attach().unwrap().string("made-5");
            shake.call();
            Some(made)
        }).unwrap();"#,
        caller: "CallName",
        adds: 0,
    },
];

/// Compiles the script `main` and runs it: what it returns, or its error.
fn run(frontend: &Frontend, main: &str) -> Result<i64, String> {
    let source = format!("{COMMON}\nfn main() -> i64 {{\n{main}\n}}\n")
        .replace("OBJECT", frontend.object)
        .replace("MODULE", frontend.module)
        .replace("CODE", frontend.code);
    let runtime = (frontend.start)();
    runtime
        .load_assembly_bytes(ASSEMBLY, &assembly(frontend.target))
        .unwrap();
    // What the script's `attach()` attaches to.
    assert!(hao_runtime::set_runtime(runtime).is_ok());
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
        Ok(Value::Int(value)) => Ok(value.to_i64().unwrap()),
        Ok(other) => panic!("main returned {}", other.kind()),
        Err(error) => Err(error.message().to_string()),
    }
}

/// Runs the case this process was started for, if it was started for one.
pub fn run_case_in_this_process(frontend: &Frontend) {
    let Ok(name) = std::env::var(CASE_VARIABLE) else {
        return;
    };
    let case = CASES.iter().find(|case| case.name == name).unwrap();
    let main = format!(
        "let shake = work(\"Shake\");\n{}\ntwenty_calls(\"{}\")",
        case.hook, case.caller
    );
    let unhooked = if frontend.moves { 1115 } else { 1015 };
    assert_eq!(run(frontend, &main), Ok(unhooked + case.adds));
    println!("survived {name}");
}

/// Runs every case for `frontend`, each in a process of its own, and fails
/// with how the ones that didn't get through ended.
pub fn run_every_case(frontend: &Frontend) {
    let failures: Vec<String> = CASES
        .iter()
        .filter_map(|Case { name, .. }| {
            let output = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", frontend.test, "--nocapture"])
                .env(CASE_VARIABLE, name)
                // Mono writes a crash report into the directory it dies in,
                // and runs a debugger over itself for a backtrace.
                .env("MONO_CRASH_NOFILE", "1")
                .env("MONO_DEBUG", "no-gdb-backtrace")
                .current_dir(std::env::temp_dir())
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            if output.status.success() && stdout.contains(&format!("survived {name}")) {
                return None;
            }
            let stderr = String::from_utf8_lossy(&output.stderr);
            let start: Vec<&str> = stderr.lines().take(12).collect();
            Some(format!("{name}: {}\n{}", output.status, start.join("\n")))
        })
        .collect();
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}
