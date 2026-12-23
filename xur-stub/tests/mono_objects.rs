#![cfg(all(feature = "mono", target_arch = "x86_64"))]

//! Script objects against a real Mono, started by the test process: an
//! object a script holds stays alive and readable across collections, in
//! calls, reflective invokes, field views and hooks. Every test passes
//! without running anything where Mono is not installed.

use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use hao::{
    Module,
    dotnet::{
        entries::{
            Method, TypeDef,
            well_known::{
                GcMethod, InvalidOperationExceptionMethod, ObjectMethod, StringMethod, SystemType,
            },
        },
        flags::{MethodFlags, TypeAttributes},
        il::{Emitter, OpCode},
        md::streams::tables_stream::MethodImplFlags,
        module::{ModuleKind, TargetRuntime},
        signature::{MethodSig, TypeSig},
    },
};
use hao_runtime::{MonoOptions, Runtime};
use xur_resolve::Program;
use xur_runtime::{FromValue, Value, XurCallback};
use xur_span::MemoryFileLoader;
use xur_vm::Vm;

const ASSEMBLY: &str = "MonoScriptObjects";
const TYPE: &str = "MonoScriptObjects.Ops";

/// ```csharp
/// public static class MonoScriptObjects.Ops {
///     public static string Text() => string.Concat("item", "-7");
///     public static string TextOf(object o) => o.ToString();
///     public static int Same(object a, object b) => a == b ? 1 : 0;
///     public static object Boxed(int x) => x;
///     public static int Unboxed(object o) => (int)o;
///     public static object[] ArrayOf(object o) => new object[] { o, o };
///     public static void Collect(int count) { while (count-- > 0) GC.Collect(); }
///     public static void Garbage(int count) { while (count-- > 0) _ = new byte[1024]; }
///     [NoInlining] public static int Detoured(object o, int x) => x + 1;   // long enough to patch
///     public static int CallDetoured(int x) => Detoured(string.Concat("seen", "-9"), x);
///     [NoInlining] public static double Mixed(object o, int x, float f, double d) => x + f + d;
///     public static double CallMixed(int x) => Mixed(string.Concat("mixed", "-1"), x, 0.5f, 0.25);
///     [NoInlining] public static double Blend(object a, object b, int x, double d) => (a == b ? 1000 : 0) + x + d;
///     public static double CallBlend(int x) => Blend(string.Concat("first", "-1"), string.Concat("second", "-2"), x, 0.25);
///     [NoInlining] public static double Spread(object o, int a, int b, int c, int d, int e, int f, int g, double h) => f * 10 + g + h;
///     public static double CallSpread(int x) => Spread(string.Concat("spread", "-1"), 1, 2, 3, 4, 5, x, 7, 0.25);
///     public static void TakesFloat(float f) { last = f; }
///     public static void TakesDouble(double d) { last = d; }
///     public static double Last() => last;
///     public static int Length(string s) => s.Length;
///     public static string Joined(object o, string s, int x) => string.Concat(o, s, x);
///     public static object NewThrower() => new Thrower();
///     public static double Weight(int x, object o) => o == null ? -1.0 : x + 0.5;
///     public static void TakesObjectThenFloat(object o, float f) { last = o == null ? -1.0 : f; }
/// }
/// public class MonoScriptObjects.Thrower {
///     public int Throw() => throw new InvalidOperationException("boom");
/// }
/// ```
fn assembly() -> Vec<u8> {
    let mut module = Module::new(ASSEMBLY, ModuleKind::Dll, TargetRuntime::NetFramework);
    let concat = module
        .import_well_known_method(StringMethod::Concat2)
        .unwrap();
    let collect = module.import_well_known_method(GcMethod::Collect).unwrap();
    let to_string = module
        .import_corlib_method(
            SystemType::Object,
            "ToString",
            MethodSig::new_instance(TypeSig::STRING, vec![]),
        )
        .unwrap();
    let length = module
        .import_well_known_method(StringMethod::GetLength)
        .unwrap();
    let concat_objects = module
        .import_well_known_method(StringMethod::ConcatObj3)
        .unwrap();
    let invalid_operation = module
        .import_well_known_method(InvalidOperationExceptionMethod::NewMessage)
        .unwrap();
    let object_constructor = module.import_well_known_method(ObjectMethod::Ctor).unwrap();
    let byte = module.corlib_type(SystemType::Byte).unwrap();
    let int32 = module.corlib_type(SystemType::Int32).unwrap();
    let object = module.corlib_type(SystemType::Object).unwrap();
    let thrower = module.add_type(TypeDef::new(
        TypeAttributes::Public,
        ASSEMBLY,
        "Thrower",
        Some(object.clone()),
    ));
    let new_thrower = thrower.add_method(Method::new_ctor(vec![]).with_body(Emitter::build(|e| {
        e.ldarg(0).call(object_constructor.clone()).ret();
    })));
    thrower.add_method(
        Method::new(
            MethodFlags::Public | MethodFlags::HideBySig,
            "Throw",
            MethodSig::new_instance(TypeSig::INT32, vec![]),
        )
        .with_body(Emitter::build(|e| {
            e.ldstr("boom").newobj(invalid_operation.clone()).throw();
        })),
    );
    let ty = module.add_static_class(ASSEMBLY, "Ops").unwrap();
    let last = ty.add_field(hao::dotnet::entries::Field::public_static(
        "last",
        hao::dotnet::signature::FieldSig::new(TypeSig::FLOAT64),
    ));
    let add = |name: &str, returns: TypeSig, params: Vec<TypeSig>, body: &dyn Fn(&mut Emitter)| {
        ty.add_method(
            Method::public_static(name, MethodSig::new_static(returns, params))
                .with_body(Emitter::build(|e| body(e))),
        )
    };
    add("Text", TypeSig::STRING, vec![], &|e| {
        e.ldstr("item").ldstr("-7").call(concat.clone()).ret();
    });
    add("TextOf", TypeSig::STRING, vec![TypeSig::OBJECT], &|e| {
        e.ldarg(0).callvirt(to_string.clone()).ret();
    });
    add(
        "Same",
        TypeSig::INT32,
        vec![TypeSig::OBJECT, TypeSig::OBJECT],
        &|e| {
            e.ldarg(0).ldarg(1).op(OpCode::Ceq).ret();
        },
    );
    add("Boxed", TypeSig::OBJECT, vec![TypeSig::INT32], &|e| {
        e.ldarg(0).box_(int32.clone()).ret();
    });
    add("Unboxed", TypeSig::INT32, vec![TypeSig::OBJECT], &|e| {
        e.ldarg(0).unbox_any(int32.clone()).ret();
    });
    add(
        "ArrayOf",
        TypeSig::SzArray(Box::new(TypeSig::OBJECT)),
        vec![TypeSig::OBJECT],
        &|e| {
            e.new_array(object.clone(), 2);
            e.dup().ldc_i4(0).ldarg(0).stelem_ref();
            e.dup().ldc_i4(1).ldarg(0).stelem_ref();
            e.ret();
        },
    );
    add("Collect", TypeSig::VOID, vec![TypeSig::INT32], &|e| {
        let (top, end) = (e.label(), e.label());
        e.mark(top);
        e.ldarg(0).ldc_i4(0).branch(OpCode::Ble, end);
        e.call(collect.clone());
        e.ldarg(0).ldc_i4(1).op(OpCode::Sub).starg(0);
        e.branch(OpCode::Br, top);
        e.mark(end);
        e.ret();
    });
    add("Garbage", TypeSig::VOID, vec![TypeSig::INT32], &|e| {
        let (top, end) = (e.label(), e.label());
        e.mark(top);
        e.ldarg(0).ldc_i4(0).branch(OpCode::Ble, end);
        e.new_array(byte.clone(), 1024).pop();
        e.ldarg(0).ldc_i4(1).op(OpCode::Sub).starg(0);
        e.branch(OpCode::Br, top);
        e.mark(end);
        e.ret();
    });
    let detoured = add(
        "Detoured",
        TypeSig::INT32,
        vec![TypeSig::OBJECT, TypeSig::INT32],
        &|e| {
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
    detoured.get_mut().impl_flags |= MethodImplFlags::NoInlining;
    add("CallDetoured", TypeSig::INT32, vec![TypeSig::INT32], &|e| {
        e.ldstr("seen").ldstr("-9").call(concat.clone());
        e.ldarg(0).call(detoured.clone()).ret();
    });
    let mixed = add(
        "Mixed",
        TypeSig::FLOAT64,
        vec![
            TypeSig::OBJECT,
            TypeSig::INT32,
            TypeSig::FLOAT32,
            TypeSig::FLOAT64,
        ],
        &|e| {
            // x == (x / 7) * 7 + x % 7
            e.ldarg(1)
                .ldc_i4(7)
                .op(OpCode::Div)
                .ldc_i4(7)
                .op(OpCode::Mul);
            e.ldarg(1).ldc_i4(7).op(OpCode::Rem).op(OpCode::Add);
            e.op(OpCode::Conv_R8);
            e.ldarg(2).op(OpCode::Conv_R8).op(OpCode::Add);
            e.ldarg(3).op(OpCode::Add).ret();
        },
    );
    mixed.get_mut().impl_flags |= MethodImplFlags::NoInlining;
    add("CallMixed", TypeSig::FLOAT64, vec![TypeSig::INT32], &|e| {
        e.ldstr("mixed").ldstr("-1").call(concat.clone());
        e.ldarg(0).ldc_r4(0.5).ldc_r8(0.25);
        e.call(mixed.clone()).ret();
    });
    let blend = add(
        "Blend",
        TypeSig::FLOAT64,
        vec![
            TypeSig::OBJECT,
            TypeSig::OBJECT,
            TypeSig::INT32,
            TypeSig::FLOAT64,
        ],
        &|e| {
            e.ldarg(0)
                .ldarg(1)
                .op(OpCode::Ceq)
                .ldc_i4(1000)
                .op(OpCode::Mul);
            // x == (x / 7) * 7 + x % 7
            e.ldarg(2)
                .ldc_i4(7)
                .op(OpCode::Div)
                .ldc_i4(7)
                .op(OpCode::Mul);
            e.ldarg(2).ldc_i4(7).op(OpCode::Rem).op(OpCode::Add);
            e.op(OpCode::Add).op(OpCode::Conv_R8);
            e.ldarg(3).op(OpCode::Add).ret();
        },
    );
    blend.get_mut().impl_flags |= MethodImplFlags::NoInlining;
    let spread = add(
        "Spread",
        TypeSig::FLOAT64,
        vec![
            TypeSig::OBJECT,
            TypeSig::INT32,
            TypeSig::INT32,
            TypeSig::INT32,
            TypeSig::INT32,
            TypeSig::INT32,
            TypeSig::INT32,
            TypeSig::INT32,
            TypeSig::FLOAT64,
        ],
        &|e| {
            e.ldarg(6).ldc_i4(10).op(OpCode::Mul);
            e.ldarg(7).op(OpCode::Add).op(OpCode::Conv_R8);
            e.ldarg(8).op(OpCode::Add).ret();
        },
    );
    spread.get_mut().impl_flags |= MethodImplFlags::NoInlining;
    add("CallSpread", TypeSig::FLOAT64, vec![TypeSig::INT32], &|e| {
        e.ldstr("spread").ldstr("-1").call(concat.clone());
        e.ldc_i4(1).ldc_i4(2).ldc_i4(3).ldc_i4(4).ldc_i4(5);
        e.ldarg(0).ldc_i4(7).ldc_r8(0.25);
        e.call(spread.clone()).ret();
    });
    add("CallBlend", TypeSig::FLOAT64, vec![TypeSig::INT32], &|e| {
        e.ldstr("first").ldstr("-1").call(concat.clone());
        e.ldstr("second").ldstr("-2").call(concat.clone());
        e.ldarg(0).ldc_r8(0.25);
        e.call(blend.clone()).ret();
    });
    add("TakesFloat", TypeSig::VOID, vec![TypeSig::FLOAT32], &|e| {
        e.ldarg(0).op(OpCode::Conv_R8).stsfld(last.clone()).ret();
    });
    add("TakesDouble", TypeSig::VOID, vec![TypeSig::FLOAT64], &|e| {
        e.ldarg(0).stsfld(last.clone()).ret();
    });
    add("Last", TypeSig::FLOAT64, vec![], &|e| {
        e.ldsfld(last.clone()).ret();
    });
    add("Length", TypeSig::INT32, vec![TypeSig::STRING], &|e| {
        e.ldarg(0).callvirt(length.clone()).ret();
    });
    add(
        "Joined",
        TypeSig::STRING,
        vec![TypeSig::OBJECT, TypeSig::STRING, TypeSig::INT32],
        &|e| {
            e.ldarg(0).ldarg(1).ldarg(2).box_(int32.clone());
            e.call(concat_objects.clone()).ret();
        },
    );
    add("NewThrower", TypeSig::OBJECT, vec![], &|e| {
        e.newobj(new_thrower.clone()).ret();
    });
    add(
        "Weight",
        TypeSig::FLOAT64,
        vec![TypeSig::INT32, TypeSig::OBJECT],
        &|e| {
            e.ldarg(1).if_else(
                |e| {
                    e.ldarg(0).op(OpCode::Conv_R8).ldc_r8(0.5).op(OpCode::Add);
                },
                |e| {
                    e.ldc_r8(-1.0);
                },
            );
            e.ret();
        },
    );
    add(
        "TakesObjectThenFloat",
        TypeSig::VOID,
        vec![TypeSig::OBJECT, TypeSig::FLOAT32],
        &|e| {
            e.ldarg(0).if_else(
                |e| {
                    e.ldarg(1).op(OpCode::Conv_R8);
                },
                |e| {
                    e.ldc_r8(-1.0);
                },
            );
            e.stsfld(last.clone()).ret();
        },
    );
    module.write().unwrap()
}

/// The process's Mono, started once with the test assembly loaded; `None`
/// where Mono is not installed. Scripts reach it with `mono::attach()`.
fn runtime() -> Option<&'static Runtime> {
    static RUNTIME: OnceLock<Option<Runtime>> = OnceLock::new();
    RUNTIME
        .get_or_init(|| match Runtime::mono(&MonoOptions::default()) {
            Ok(runtime) => {
                runtime.load_assembly_bytes(ASSEMBLY, &assembly()).unwrap();
                Some(runtime)
            }
            Err(error) => {
                eprintln!("skipping: {error}");
                None
            }
        })
        .as_ref()
}

/// One test at a time collects and calls through the hook.
fn one_at_a_time() -> MutexGuard<'static, ()> {
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
    ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn entry(runtime: &Runtime, method: &str) -> usize {
    runtime.method_pointer(ASSEMBLY, TYPE, method).unwrap() as usize
}

/// Fills the nursery with dead arrays and collects: a major collection
/// moves what survives out of the nursery.
fn collect(runtime: &Runtime) {
    // SAFETY (each call): a static method of the test assembly, given the
    // arguments it declares.
    unsafe { runtime.invoke(entry(runtime, "Garbage"), &[512]) }.unwrap();
    unsafe { runtime.invoke(entry(runtime, "Collect"), &[3]) }.unwrap();
}

/// The lines every script starts with: the runtime and the test methods.
const PRELUDE: &str = r#"
use std::stub::mono;
use std::assert;

fn ops(name: str) -> mono::MethodPtr {
    mono::attach().unwrap().method("MonoScriptObjects", "MonoScriptObjects.Ops", name).unwrap()
}

fn collect() {
    ops("Garbage").call(512);
    ops("Collect").call(3);
}
"#;

/// Compiles `body` after [`PRELUDE`] against the standard library and the
/// stub's modules.
fn load(body: &str) -> Vm {
    let registry = Arc::new({
        let registry = xur_std::registry();
        xur_stub::register_modules(&registry);
        registry
    });
    let source = format!("{PRELUDE}\n{body}");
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

fn run_main(vm: &Vm) -> Value {
    match vm.run_fn("main").expect("no main") {
        Ok(value) => value,
        Err(error) => panic!("{}", error.message()),
    }
}

fn text(value: Value) -> String {
    match value {
        Value::Str(text) => text.to_string(),
        other => panic!("{}, not text", other.kind()),
    }
}

#[test]
fn an_object_a_script_holds_is_the_same_object_after_collections() {
    let Some(_runtime) = runtime() else { return };
    let _guard = one_at_a_time();
    let vm = load(
        r#"
fn main() -> str {
    let text = ops("Text").call_ptr();
    let before = text.address();
    let copy = text;
    collect();
    collect();
    let moved = if text.address() == before { "stayed" } else { "moved" };
    assert::is_true(!text.is_null());
    assert::is_true(text.same_object(copy));
    assert::is_true(ops("Same").call(text, copy) == 1);
    assert::is_true(ops("TextOf").call_string(text) == "item-7");
    assert::is_true(text.read_string().unwrap() == "item-7");
    // Another fresh string with the same text is another object.
    let other = ops("Text").call_ptr();
    assert::is_true(!text.same_object(other));
    assert::is_true(ops("Same").call(text, other) == 0);
    assert::is_true(!text.same_object(mono::null()));
    assert::is_true(mono::null().same_object(mono::null()));
    assert::is_true(mono::null().address() == 0);

    // An object[]'s elements start 32 bytes in.
    let array = ops("ArrayOf").call_ptr(text);
    let first = array.deref(32);
    collect();
    assert::is_true(first.same_object(text));
    assert::is_true(array.deref(40).same_object(first));
    moved
}
"#,
    );
    let moved = text(run_main(&vm));
    eprintln!("the string {moved} across the collections");
}

#[test]
fn a_reflective_invoke_takes_and_returns_rooted_objects() {
    let Some(_runtime) = runtime() else { return };
    let _guard = one_at_a_time();
    let vm = load(
        r#"
fn main() -> str {
    let text = ops("Text").call_ptr();
    let other = ops("Text").call_ptr();
    collect();
    // `string.ToString()` returns the string itself.
    let again = text.invoke("ToString").unwrap();
    collect();
    assert::is_true(again.same_object(text));
    // A value-type result comes back boxed, its data 16 bytes in.
    let equal = text.invoke("Equals", other).unwrap();
    assert::is_true(equal.read_u8(16).unwrap() == 1);
    let unequal = text.invoke("Equals", ops("Boxed").call_ptr(3)).unwrap();
    assert::is_true(unequal.read_u8(16).unwrap() == 0);
    assert::is_true(mono::null().invoke("ToString").is_err());
    again.read_string().unwrap()
}
"#,
    );
    assert_eq!(text(run_main(&vm)), "item-7");
}

// `Field` / `FieldOf` survive a round trip through the VM as native values:
// built in a script, then bound, set and read on a live object, whose
// contents managed code reads back.
#[test]
fn a_field_view_reads_and_writes_its_object_wherever_it_moves() {
    let Some(_runtime) = runtime() else { return };
    let _guard = one_at_a_time();
    let vm = load(
        r#"
fn main() -> i64 {
    // A boxed int's value is 16 bytes in.
    let boxed = ops("Boxed").call_ptr(41);
    let value = mono::field::<i32>(boxed, 16);
    collect();
    assert::is_true(value.get() == 41);
    assert::is_true(value.address() == boxed.address() + 16);
    value.set(-7);
    assert::is_true(ops("Unboxed").call(boxed) == -7);
    // A resolved offset+width bound to the object (what #[mono_field] makes).
    let of = mono::field_of::<i32>(16);
    collect();
    of.bind(boxed).set(of.bind(boxed).get() * 2);
    assert::is_true(boxed.read_i32(16).unwrap() == -14);
    // The view alone keeps the object alive.
    let kept = mono::field::<i32>(ops("Boxed").call_ptr(1234), 16);
    collect();
    collect();
    assert::is_true(kept.get() == 1234);
    ops("Unboxed").call(boxed)
}
"#,
    );
    match run_main(&vm) {
        Value::Int(value) => assert_eq!(value.to_i64(), Some(-14)),
        other => panic!("{}", other.kind()),
    }
}

#[test]
fn an_object_a_hook_was_called_with_can_be_kept_past_the_hook() {
    let Some(runtime) = runtime() else { return };
    let _guard = one_at_a_time();
    let vm = load(
        r#"
use std::cell;

fn main() -> fn() -> str {
    let kept = cell::new(mono::null());
    ops("Detoured").hook(|seen: mono::Object, x: i64| {
        kept.set(seen);
        None
    });
    || {
        let seen = kept.get();
        if seen.is_null() { return "the hook kept nothing"; }
        ops("TextOf").call_string(seen)
    }
}
"#,
    );
    let closure = run_main(&vm);
    let kept_text = XurCallback::from_value(&vm.shared_handle(), &closure).unwrap();
    let call_detoured = entry(runtime, "CallDetoured");
    // SAFETY: `int CallDetoured(int)` is static.
    let returned = unsafe { runtime.invoke(call_detoured, &[41]) }.unwrap();
    assert_eq!(returned as i32, 42);
    // The string `CallDetoured` made has no reference left but the script's.
    collect(runtime);
    collect(runtime);
    assert_eq!(text(kept_text.call(&[]).unwrap()), "seen-9");
}

#[test]
fn a_hook_reads_an_object_an_integer_and_floats_and_overrides_a_double() {
    let Some(_runtime) = runtime() else { return };
    let _guard = one_at_a_time();
    let vm = load(
        r#"
use std::cell;

fn main() -> _ {
    let kept = cell::new(mono::null());
    assert::is_true(ops("CallMixed").call_float(3) == 3.75);
    ops("Mixed").hook(|o: mono::Object, x: i64, f: f32, d: f64| {
        if x == 7 && f == 0.5 && d == 0.25 {
            kept.set(o);
            Some(99.5)
        } else {
            None
        }
    });
    (|x: i64| ops("CallMixed").call_float(x), || ops("TextOf").call_string(kept.get()))
}
"#,
    );
    let Value::Tuple(closures) = run_main(&vm) else {
        panic!("main returns a tuple");
    };
    let handle = vm.shared_handle();
    let call_mixed = |x: i64| match handle.call_closure(&closures[0], &[Value::int(x)]).unwrap() {
        Value::Float(value) => value.as_f64(),
        other => panic!("{}", other.kind()),
    };
    // `None`: the method runs, with its arguments as they were.
    assert_eq!(call_mixed(3), 3.75);
    assert_eq!(call_mixed(7), 99.5);
    match handle.call_closure(&closures[1], &[]).unwrap() {
        Value::Str(text) => assert_eq!(&*text, "mixed-1"),
        other => panic!("{}", other.kind()),
    }
}

#[test]
fn a_hook_that_declares_its_return_reads_arguments_past_the_registers() {
    let Some(_runtime) = runtime() else { return };
    let _guard = one_at_a_time();
    let vm = load(
        r#"
use std::cell;

fn main() -> _ {
    let kept = cell::new(mono::null());
    // Compiled by a first call, then hooked at its code.
    assert::is_true(ops("CallSpread").call_float(6) == 67.25);
    ops("Spread").hook(|o: mono::Object, a: i32, b: i32, c: i32, d: i32, e: i32, f: i32, g: i32, h: f64|
        -> Option<f64> {
        // `f` is the last argument in a register, `g` the first on the stack.
        if a == 1 && e == 5 && f == 9 && g == 7 && h == 0.25 {
            kept.set(o);
            Some(-1.5)
        } else {
            None
        }
    });
    (|x: i64| ops("CallSpread").call_float(x), || ops("TextOf").call_string(kept.get()))
}
"#,
    );
    let Value::Tuple(closures) = run_main(&vm) else {
        panic!("main returns a tuple");
    };
    let handle = vm.shared_handle();
    let call_spread = |x: i64| match handle.call_closure(&closures[0], &[Value::int(x)]).unwrap() {
        Value::Float(value) => value.as_f64(),
        other => panic!("{}", other.kind()),
    };
    // `None`: the hook itself calls the method, with every argument as it was.
    assert_eq!(call_spread(6), 67.25);
    assert_eq!(call_spread(9), -1.5);
    assert_eq!(call_spread(3), 37.25);
    match handle.call_closure(&closures[1], &[]).unwrap() {
        Value::Str(text) => assert_eq!(&*text, "spread-1"),
        other => panic!("{}", other.kind()),
    }
}

#[test]
fn a_rewriting_hook_replaces_an_object_an_integer_and_a_double() {
    let Some(_runtime) = runtime() else { return };
    let _guard = one_at_a_time();
    let vm = load(
        r#"
fn main() -> f64 {
    assert::is_true(ops("CallBlend").call_float(5) == 5.25);
    // The second object becomes the first, so the method sees them equal.
    ops("Blend").hook_args(|a: mono::Object, b: mono::Object, x: i64, d: f64| {
        (a, a, x + 1, d * 2.0)
    });
    ops("CallBlend").call_float(5)
}
"#,
    );
    match run_main(&vm) {
        Value::Float(value) => assert_eq!(value.as_f64(), 1000.0 + 6.0 + 0.5),
        other => panic!("{}", other.kind()),
    }
}

#[test]
fn a_float_or_a_double_is_passed_to_a_void_method() {
    let Some(_runtime) = runtime() else { return };
    let _guard = one_at_a_time();
    let vm = load(
        r#"
fn main() -> f64 {
    ops("TakesFloat").call_void_f(1.5);
    let float = ops("Last").call_float();
    ops("TakesDouble").call_void_f64(0.1);
    float * 100.0 + ops("Last").call_float()
}
"#,
    );
    match run_main(&vm) {
        Value::Float(value) => assert_eq!(value.as_f64(), 150.1),
        other => panic!("{}", other.kind()),
    }
}

/// ```csharp
/// public static class MonoLoadedLater.Ops { public static int Answer() => 42; }
/// ```
fn assembly_loaded_by_a_script() -> Vec<u8> {
    let mut module = Module::new(
        "MonoLoadedLater",
        ModuleKind::Dll,
        TargetRuntime::NetFramework,
    );
    let ty = module.add_static_class("MonoLoadedLater", "Ops").unwrap();
    ty.add_method(
        Method::public_static("Answer", MethodSig::new_static(TypeSig::INT32, vec![])).with_body(
            Emitter::build(|e| {
                e.ldc_i4(42).ret();
            }),
        ),
    );
    module.write().unwrap()
}

#[test]
fn a_script_loads_an_assembly_from_bytes_and_finds_a_method_by_its_first_parameter() {
    let Some(_runtime) = runtime() else { return };
    let _guard = one_at_a_time();
    let vm = load(
        r#"
fn main() -> fn(bytes) -> i64 {
    |image: bytes| {
        let rt = mono::attach().unwrap();
        mono::load_library("MonoLoadedLater", image).unwrap();
        let answer = rt.method("MonoLoadedLater", "MonoLoadedLater.Ops", "Answer").unwrap();
        let unboxed = rt.find_method_typed(
            "MonoScriptObjects", "MonoScriptObjects.Ops", "Unboxed", 1, "System.Object",
        ).unwrap();
        assert::is_true(rt.find_method_typed(
            "MonoScriptObjects", "MonoScriptObjects.Ops", "Unboxed", 1, "System.String",
        ).is_err());
        let boxed = ops("Boxed").call_ptr(1);
        // A boxed int's value is 16 bytes in.
        boxed.write_u8(16, 2).unwrap();
        answer.call() + unboxed.call(boxed)
    }
}
"#,
    );
    let closure = run_main(&vm);
    let run = XurCallback::from_value(&vm.shared_handle(), &closure).unwrap();
    match run
        .call(&[Value::bytes(assembly_loaded_by_a_script())])
        .unwrap()
    {
        Value::Int(sum) => assert_eq!(sum.to_i64(), Some(44)),
        other => panic!("{}", other.kind()),
    }
}

#[test]
fn script_text_is_passed_as_a_managed_string() {
    let Some(_runtime) = runtime() else { return };
    let _guard = one_at_a_time();
    let vm = load(
        r#"
fn main() -> str {
    // As the only argument, where an instance would be.
    assert::is_true(ops("Length").call("four") == 4);
    assert::is_true(ops("Length").call("") == 0);
    // Counted in UTF-16 code units: two for a character outside the BMP.
    assert::is_true(ops("Length").call("naïve 日本 🦀") == 11);
    assert::is_true(ops("TextOf").call_string("naïve 日本 🦀") == "naïve 日本 🦀");
    assert::is_true(ops("TextOf").call_string("") == "");
    // After an object, and as the object itself.
    let text = ops("Text").call_ptr();
    assert::is_true(ops("Joined").call_string(text, " and ", 3) == "item-7 and 3");
    assert::is_true(ops("Joined").call_string("a", "b", -1) == "ab-1");
    assert::is_true(ops("Joined").call_ptr((), "é", 0).read_string().unwrap() == "é0");
    assert::is_true(ops("Same").call("x", "x") == 0);
    // A reflective invoke takes text the same way.
    assert::is_true(text.invoke("Contains", "tem").unwrap().read_u8(16).unwrap() == 1);
    assert::is_true(text.invoke("Contains", "日本").unwrap().read_u8(16).unwrap() == 0);

    // A string made once is an object like any other.
    let made = mono::attach().unwrap().string("made once ✓");
    collect();
    collect();
    assert::is_true(!made.is_null());
    assert::is_true(made.read_string().unwrap() == "made once ✓");
    assert::is_true(ops("Length").call(made) == 11);
    assert::is_true(ops("Same").call(made, made) == 1);
    assert::is_true(made.invoke("Contains", made).unwrap().read_u8(16).unwrap() == 1);
    ops("Joined").call_string(made, "", 1)
}
"#,
    );
    assert_eq!(text(run_main(&vm)), "made once ✓1");
}

#[test]
fn two_script_objects_are_equal_when_they_are_the_same_object() {
    let Some(_runtime) = runtime() else { return };
    let _guard = one_at_a_time();
    let vm = load(
        r#"
fn main() -> str {
    let text = ops("Text").call_ptr();
    // `string.ToString()` is the string itself, held by another handle.
    let again = ops("TextOf").call_ptr(text);
    assert::is_true(text == again);
    // The same characters in another object.
    let other = ops("Text").call_ptr();
    assert::is_true(text != other);
    assert::is_true(mono::null() == mono::null());
    assert::is_true(text != mono::null());
    collect();
    assert::is_true(text == again);
    assert::is_true([text, other] == [again, other]);
    "done"
}
"#,
    );
    assert_eq!(text(run_main(&vm)), "done");
}

#[test]
fn an_exception_a_reflective_invoke_throws_is_an_error_with_its_type_and_message() {
    let Some(_runtime) = runtime() else { return };
    let _guard = one_at_a_time();
    let vm = load(
        r#"
use std::fmt;

fn main() -> str {
    let thrower = ops("NewThrower").call_ptr();
    let thrown = thrower.invoke("Throw");
    // No such method is not an exception.
    let missing = match thrower.invoke("NoSuchMethod") {
        Err(mono::Error::Clr(_)) => "not found",
        Err(mono::Error::Managed { type_name, message }) => type_name,
        _ => "another result",
    };
    assert::is_true(missing == "not found");
    match thrown {
        Err(mono::Error::Managed { type_name, message }) =>
            if type_name == "System.InvalidOperationException" {
                fmt::format("invalid operation: {}", message)
            } else {
                type_name
            },
        Err(mono::Error::Clr(message)) => fmt::format("flattened: {}", message),
        _ => "another result",
    }
}
"#,
    );
    assert_eq!(text(run_main(&vm)), "invalid operation: boom");
}

#[test]
fn a_reference_is_stored_in_a_reference_field() {
    let Some(_runtime) = runtime() else { return };
    let _guard = one_at_a_time();
    let vm = load(
        r#"
fn main() -> str {
    let first = ops("Text").call_ptr();
    let array = ops("ArrayOf").call_ptr(first);
    collect();
    // An object[]'s elements start 32 bytes in. An old array is given a
    // young string: the store has to tell the collector of it.
    array.write_object(40, ops("Text").call_ptr()).unwrap();
    collect();
    collect();
    let second = array.deref(40);
    assert::is_true(!second.same_object(first));
    assert::is_true(array.deref(32).same_object(first));
    assert::is_true(ops("TextOf").call_string(second) == "item-7");
    array.write_object(32, mono::null()).unwrap();
    assert::is_true(array.deref(32).is_null());
    assert::is_true(mono::null().write_object(32, first).is_err());
    assert::is_true(array.write_object(-8, first).is_err());
    ops("TextOf").call_string(array.deref(40))
}
"#,
    );
    assert_eq!(text(run_main(&vm)), "item-7");
}

#[test]
fn a_float_is_passed_or_returned_beside_an_object() {
    let Some(_runtime) = runtime() else { return };
    let _guard = one_at_a_time();
    let vm = load(
        r#"
fn main() -> f64 {
    let text = ops("Text").call_ptr();
    collect();
    assert::is_true(ops("Weight").call_float(4, text) == 4.5);
    assert::is_true(ops("Weight").call_float(4, mono::null()) == -1.0);
    ops("TakesObjectThenFloat").call_void_f(mono::null(), 2.5);
    assert::is_true(ops("Last").call_float() == -1.0);
    ops("TakesObjectThenFloat").call_void_f(text, 2.5);
    ops("Last").call_float()
}
"#,
    );
    match run_main(&vm) {
        Value::Float(value) => assert_eq!(value.as_f64(), 2.5),
        other => panic!("{}", other.kind()),
    }
}

#[test]
fn a_collection_is_walked_and_its_elements_rooted() {
    let Some(_runtime) = runtime() else { return };
    let _guard = one_at_a_time();
    let vm = load(
        r#"
fn main() -> str {
    let text = ops("Text").call_ptr();
    // Looked up on the attached runtime.
    mono::warm_enumerate().unwrap();
    let array = mono::enumerate(ops("ArrayOf").call_ptr(text)).unwrap();
    // A string's elements are its characters, each boxed.
    let characters = mono::enumerate(text).unwrap();
    collect();
    assert::is_true(array.len() == 2);
    assert::is_true(array[0].same_object(text));
    assert::is_true(array[1].same_object(text));
    assert::is_true(characters.len() == 6);
    assert::is_true(ops("TextOf").call_string(characters[5]) == "7");
    assert::is_true(mono::enumerate(mono::null()).unwrap().len() == 0);
    assert::is_true(mono::enumerate(ops("Boxed").call_ptr(7)).is_err());
    ops("TextOf").call_string(array[0])
}
"#,
    );
    assert_eq!(text(run_main(&vm)), "item-7");
}
