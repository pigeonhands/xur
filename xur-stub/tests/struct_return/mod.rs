//! Hooks on managed methods that return a struct too large for registers,
//! on either runtime. The caller passes a pointer to room for the struct,
//! which goes before the arguments or after the first one: which of the two
//! depends on the method, and on the runtime. A hook that has it wrong takes
//! the pointer for an argument, and the original writes over the object.
//!
//! Each case runs in a process of its own (the test binary, run again for
//! the one test that hosts the runtime): a wrong turn here ends a process.

use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Once};

use hao::{
    Module,
    dotnet::{
        entries::{
            Field, Method, TypeDef, TypeDefOrRef,
            well_known::{ObjectMethod, SystemType},
        },
        il::{Emitter, OpCode},
        md::streams::tables_stream::{FieldFlags, MethodFlags, MethodImplFlags, TypeAttributes},
        module::{ModuleKind, TargetRuntime},
        signature::{FieldSig, MethodSig, TypeSig},
    },
};
use hao_runtime::Runtime;
use xur_resolve::Program;
use xur_runtime::Value;
use xur_span::MemoryFileLoader;
use xur_vm::Vm;

const ASSEMBLY: &str = "StructReturn";
/// Names, for the process a case runs in, the case.
const CASE_VARIABLE: &str = "XUR_STRUCT_RETURN_CASE";

/// The runtime under test, as a script names it.
pub struct Frontend {
    pub module: &'static str,
    pub object: &'static str,
    /// What gives a method pointer's compiled code.
    pub code: &'static str,
    pub target: TargetRuntime,
    /// The test of the binary that calls [`run_case_in_this_process`].
    pub test: &'static str,
    pub start: fn() -> Runtime,
}

/// ```csharp
/// public struct StructReturn.Big { public long A, B, C; }
/// public class StructReturn.Holder {
///     public long seed = 40;
///     [NoInlining] public Big Instance(long x) => new Big { A = seed + x, B = x * 3, C = x * 7 };
/// }
/// public static class StructReturn.Ops {
///     public static long SeedOf(object holder) => ((Holder)holder).seed;
///     [NoInlining] public static Big OfObject(object holder, long x);  // as `Instance`
///     [NoInlining] public static Big OfInteger(long x, object holder); // as `Instance`
///     [NoInlining] public static Big OfReference(ref long seed, long x);
///     // One of these for each of the four methods:
///     public static long CallInstance(long x) {
///         Big big = new Holder().Instance(x);
///         return (big.A * 1000 + big.B) * 1000 + big.C;
///     }
/// }
/// ```
fn assembly(target: TargetRuntime) -> Vec<u8> {
    let mut module = Module::new(ASSEMBLY, ModuleKind::Dll, target);
    let object = module.corlib_type(SystemType::Object).unwrap();
    let object_constructor = module.import_well_known_method(ObjectMethod::Ctor).unwrap();
    let value_type = module.corlib_type(SystemType::ValueType).unwrap();
    let long = || FieldSig::new(TypeSig::INT64);

    let big = module.add_type(TypeDef::new(
        TypeAttributes::Public | TypeAttributes::Sealed | TypeAttributes::SequentialLayout,
        ASSEMBLY,
        "Big",
        Some(value_type),
    ));
    let [a, b, c] =
        ["A", "B", "C"].map(|name| big.add_field(Field::new(FieldFlags::Public, name, long())));
    let big = TypeSig::ValueType(TypeDefOrRef::TypeDef(big));

    let holder = module.add_type(TypeDef::new(
        TypeAttributes::Public,
        ASSEMBLY,
        "Holder",
        Some(object),
    ));
    let seed = holder.add_field(Field::new(FieldFlags::Public, "seed", long()));
    let new_holder = holder.add_method(Method::new_ctor(vec![]).with_body(Emitter::build(|e| {
        e.ldarg(0).call(object_constructor.clone());
        e.ldarg(0).ldc_i8(40).stfld(seed.clone()).ret();
    })));
    let holder_type = TypeDefOrRef::TypeDef(holder.clone());
    let seed_of_holder = |e: &mut Emitter, argument: u16| {
        e.ldarg(argument)
            .castclass(holder_type.clone())
            .ldfld(seed.clone());
    };

    // The body of each method: `push_seed` loads its seed, and `x` is the
    // argument that is its number.
    let body = |push_seed: &dyn Fn(&mut Emitter), x: u16| {
        Emitter::build(|e| {
            let made = e.declare_local(big.clone());
            e.ldloca(made);
            push_seed(e);
            e.ldarg(x).op(OpCode::Add).stfld(a.clone());
            for (field, times) in [(&b, 3), (&c, 7)] {
                e.ldloca(made).ldarg(x).ldc_i8(times).op(OpCode::Mul);
                e.stfld(field.clone());
            }
            e.ldloc(made).ret();
        })
    };
    let instance = holder.add_method(
        Method::new(
            MethodFlags::Public | MethodFlags::HideBySig,
            "Instance",
            MethodSig::new_instance(big.clone(), vec![TypeSig::INT64]),
        )
        .with_body(body(&|e| seed_of_holder(e, 0), 1)),
    );

    let ops = module.add_static_class(ASSEMBLY, "Ops").unwrap();
    ops.add_method(
        Method::public_static(
            "SeedOf",
            MethodSig::new_static(TypeSig::INT64, vec![TypeSig::OBJECT]),
        )
        .with_body(Emitter::build(|e| {
            seed_of_holder(e, 0);
            e.ret();
        })),
    );
    let add = |name: &str, params: Vec<TypeSig>, method_body| {
        ops.add_method(
            Method::public_static(name, MethodSig::new_static(big.clone(), params))
                .with_body(method_body),
        )
    };
    let of_object = add(
        "OfObject",
        vec![TypeSig::OBJECT, TypeSig::INT64],
        body(&|e| seed_of_holder(e, 0), 1),
    );
    let of_integer = add(
        "OfInteger",
        vec![TypeSig::INT64, TypeSig::OBJECT],
        body(&|e| seed_of_holder(e, 1), 0),
    );
    let of_reference = add(
        "OfReference",
        vec![TypeSig::ByRef(Box::new(TypeSig::INT64)), TypeSig::INT64],
        body(
            &|e| {
                e.ldarg(0).op(OpCode::Ldind_I8);
            },
            1,
        ),
    );
    for method in [&instance, &of_object, &of_integer, &of_reference] {
        method.get_mut().impl_flags |= MethodImplFlags::NoInlining;
    }
    let add_caller = |name: &str, call: &dyn Fn(&mut Emitter)| {
        let body = Emitter::build(|e| {
            let returned = e.declare_local(big.clone());
            call(e);
            e.stloc(returned);
            e.ldloca(returned).ldfld(a.clone());
            for field in [&b, &c] {
                e.ldc_i8(1000).op(OpCode::Mul);
                e.ldloca(returned).ldfld(field.clone()).op(OpCode::Add);
            }
            e.ret();
        });
        ops.add_method(
            Method::public_static(
                name,
                MethodSig::new_static(TypeSig::INT64, vec![TypeSig::INT64]),
            )
            .with_body(body),
        );
    };
    add_caller("CallInstance", &|e| {
        e.newobj(new_holder.clone()).ldarg(0).call(instance.clone());
    });
    add_caller("CallOfObject", &|e| {
        e.newobj(new_holder.clone())
            .ldarg(0)
            .call(of_object.clone());
    });
    add_caller("CallOfInteger", &|e| {
        e.ldarg(0)
            .newobj(new_holder.clone())
            .call(of_integer.clone());
    });
    add_caller("CallOfReference", &|e| {
        let seed = e.declare_local(TypeSig::INT64);
        e.ldc_i8(40).stloc(seed);
        e.ldloca(seed).ldarg(0).call(of_reference.clone());
    });
    module.write().unwrap()
}

/// What `Call<method>(x)` returns when the method runs with `x`.
fn returned(x: i64) -> i64 {
    ((40 + x) * 1000 + x * 3) * 1000 + x * 7
}

const METHODS: &[&str] = &["Instance", "OfObject", "OfInteger", "OfReference"];
/// The callback lets the method run, or gives it another `x`, or takes the
/// call and lets it run.
const KINDS: &[&str] = &["pass_through", "rewrite", "call_object"];

/// The callback notes what it saw: the seed of the object it was given (or
/// that `x` is itself, for the `ref` it can't read), and `x`.
fn script(frontend: &Frontend, method: &str, kind: &str) -> String {
    let Frontend {
        module,
        object,
        code,
        ..
    } = frontend;
    let declaring_type = if method == "Instance" {
        "Holder"
    } else {
        "Ops"
    };
    let (parameters, rewritten, seen, x_index) = match method {
        "OfInteger" => (
            format!("x: i64, holder: {object}"),
            "(x + 1, holder)",
            "seen.set((seed_of.call(holder), x));",
            0,
        ),
        "OfReference" => (
            "seed: i64, x: i64".to_owned(),
            "(seed, x + 1)",
            "seen.set((40, x));",
            1,
        ),
        _ => (
            format!("holder: {object}, x: i64"),
            "(holder, x + 1)",
            "seen.set((seed_of.call(holder), x));",
            1,
        ),
    };
    let hook = match kind {
        "pass_through" => format!("hook(|{parameters}| {{ {seen} None }})"),
        "rewrite" => format!("hook_args(|{parameters}| {{ {seen} {rewritten} }})"),
        "call_object" => {
            format!("hook(|call: hooking::Call| {{ seen.set((40, call.arg({x_index}))); None }})")
        }
        other => panic!("no kind {other}"),
    };
    format!(
        r#"
use std::cell;
use std::stub::hooking;
use std::stub::{module};

fn method(declaring_type: str, name: str) -> {module}::MethodPtr {{
    {module}::attach().unwrap().method("{ASSEMBLY}", "{ASSEMBLY}." + declaring_type, name).unwrap()
}}

fn main() -> i64 {{
    let seen = cell::new((0, 0));
    let seed_of = method("Ops", "SeedOf");
    let caller = method("Ops", "Call{method}");
    // Compiled by a first call, then hooked.
    caller.call(1);
    method("{declaring_type}", "{method}"){code}.{hook};
    let returned = caller.call(2);
    if seen.get() != (40, 2) {{ std::panic("the callback saw other arguments"); }}
    returned
}}
"#
    )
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

/// Hosts the runtime and runs the case this process was started for, if it
/// was started for one.
pub fn run_case_in_this_process(frontend: &Frontend) {
    let Ok(name) = std::env::var(CASE_VARIABLE) else {
        return;
    };
    let (method, kind) = name.split_once(' ').unwrap();
    // SAFETY: `setrlimit` reads the limit it is given and nothing else.
    unsafe {
        let one_byte = libc::rlimit {
            rlim_cur: 1,
            rlim_max: 1,
        };
        libc::setrlimit(libc::RLIMIT_CORE, &one_byte);
    }
    let runtime = (frontend.start)();
    runtime
        .load_assembly_bytes(ASSEMBLY, &assembly(frontend.target))
        .unwrap();
    assert!(hao_runtime::set_runtime(runtime).is_ok());
    let vm = load(&script(frontend, method, kind));
    let got = match vm.run_fn("main").expect("no main") {
        Ok(Value::Int(got)) => got.to_i64().unwrap(),
        Ok(other) => panic!("{}", other.kind()),
        Err(error) => panic!("{}", error.message()),
    };
    assert_eq!(got, returned(if kind == "rewrite" { 3 } else { 2 }));
    println!("survived {name}");
}

/// Puts the assembly beside this test binary, where a hook on a method found
/// by name reads the method's signature.
fn write_the_assembly_beside_the_test(target: TargetRuntime) {
    static WRITTEN: Once = Once::new();
    WRITTEN.call_once(|| {
        let directory = std::env::current_exe().unwrap();
        let directory = directory.parent().unwrap();
        // Renamed into place, so a process that reads it reads all of it.
        let unfinished = directory.join(format!("{ASSEMBLY}.{}.tmp", std::process::id()));
        std::fs::write(&unfinished, assembly(target)).unwrap();
        std::fs::rename(&unfinished, directory.join(format!("{ASSEMBLY}.dll"))).unwrap();
    });
}

/// Runs every case for `frontend`, each in a process of its own, and fails
/// with how the ones that didn't get through ended.
pub fn run_every_case(frontend: &Frontend) {
    write_the_assembly_beside_the_test(frontend.target);
    let names = METHODS
        .iter()
        .flat_map(|method| KINDS.iter().map(move |kind| format!("{method} {kind}")));
    let failures: Vec<String> = names
        .filter_map(|name| {
            let output = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", frontend.test, "--nocapture"])
                .args(["--test-threads", "1"])
                .env(CASE_VARIABLE, &name)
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
            let start: Vec<&str> = stderr.lines().take(8).collect();
            Some(format!("{name}: {}\n{}", output.status, start.join("\n")))
        })
        .collect();
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}
