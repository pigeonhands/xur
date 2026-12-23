//! Script objects against a real CoreCLR, hosted by the test process: an
//! object a script holds stays alive and readable across compacting
//! collections, in calls, reads, hooks and after its last copy is dropped.
//! Every test passes without running anything where .NET is not installed.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};

use hao::{
    Module,
    dotnet::{
        entries::{
            Method,
            well_known::{
                ArrayListMethod, GcMethod, InvalidOperationExceptionMethod, StringMethod,
                SystemType,
            },
        },
        il::{Emitter, OpCode},
        md::streams::tables_stream::MethodImplFlags,
        module::{ModuleKind, TargetRuntime},
        signature::{MethodSig, TypeSig},
    },
};
use hao_runtime::Runtime;
use xur_runtime::Value;

use super::release;
use crate::stub::native_hook::test_scripts::{callback_from_main, load, run_main, run_main_text};

const ASSEMBLY: &str = "ScriptObjects";
const TYPE: &str = "ScriptObjects.Ops";

/// ```csharp
/// public static class ScriptObjects.Ops {
///     public static string Text() => string.Concat("item", "-7");
///     public static string TextOf(object o) => o == null ? null : o.ToString();
///     public static int Same(object a, object b) => a == b ? 1 : 0;
///     public static int SameAfter(int x, object a, object b) => a == b ? x : 0;
///     public static object[] ArrayOf(object o) => new object[] { o, o };
///     public static void Collect(int count) { while (count-- > 0) GC.Collect(); }
///     public static void Garbage(int count) { while (count-- > 0) _ = new byte[1024]; }
///     public static void Compact() => GC.Collect(2, GCCollectionMode.Forced, true, true);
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
///     public static int Throws(object o) => throw new InvalidOperationException("boom");
///     public static int Length(string s) => s.Length;
///     public static string Joined(object o, string s, int x) => string.Concat(o, s, x);
///     [NoInlining] public static int Hooked(object o, int x) => x + 1;     // long enough to patch
///     public static int CallHooked(int x) => Hooked(string.Concat("seen", "-9"), x);
///     [NoInlining] public static int Reentered(object o, int x) => x + 1;  // long enough to patch
///     public static int CallReentered(int x) => Reentered(string.Concat("seen", "-9"), x);
///     [NoInlining] public static int Resolved(object o, int x) => x + 1;   // long enough to patch
///     public static int CallResolved(int x) => Resolved(string.Concat("seen", "-9"), x);
///     // As Hooked and CallHooked: Retried, Rehooked, HookedWhileCold,
///     // HookedWrongly and Slotted.
///     public static object ListOf(object o) => new ArrayList { o, o, null };
///     public static double Weight(int x, object o) => o == null ? -1.0 : x + 0.5;
///     public static void TakesObjectThenFloat(object o, float f) { last = o == null ? -1.0 : f; }
///     public static void TakesTwoThenDouble(int x, object a, object b, double d) { last = a == b ? d + x : -1.0; }
///     public static int OnlyFromAHook(int x, int y, object a, object b) => a == b ? x + y : 0;
/// }
/// ```
fn assembly() -> Vec<u8> {
    let mut module = Module::new(
        ASSEMBLY,
        ModuleKind::Dll,
        TargetRuntime::NetCoreImplementation(9),
    );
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
    let invalid_operation = module
        .import_well_known_method(InvalidOperationExceptionMethod::NewMessage)
        .unwrap();
    let length = module
        .import_well_known_method(StringMethod::GetLength)
        .unwrap();
    let concat_objects = module
        .import_well_known_method(StringMethod::ConcatObj3)
        .unwrap();
    let new_list = module
        .import_well_known_method(ArrayListMethod::New)
        .unwrap();
    let add_to_list = module
        .import_well_known_method(ArrayListMethod::Add)
        .unwrap();
    let byte = module.corlib_type(SystemType::Byte).unwrap();
    let int32 = module.corlib_type(SystemType::Int32).unwrap();
    let object = module.corlib_type(SystemType::Object).unwrap();
    let collection_mode = module.corlib_type(SystemType::GCCollectionMode).unwrap();
    let collect_compacting = module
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
        e.ldarg(0).if_else(
            |e| {
                e.ldarg(0).callvirt(to_string.clone());
            },
            |e| {
                e.ldnull();
            },
        );
        e.ret();
    });
    add(
        "Same",
        TypeSig::INT32,
        vec![TypeSig::OBJECT, TypeSig::OBJECT],
        &|e| {
            e.ldarg(0).ldarg(1).op(OpCode::Ceq).ret();
        },
    );
    add(
        "SameAfter",
        TypeSig::INT32,
        vec![TypeSig::INT32, TypeSig::OBJECT, TypeSig::OBJECT],
        &|e| {
            e.ldarg(1).ldarg(2).op(OpCode::Ceq).ldarg(0).op(OpCode::Mul);
            e.ret();
        },
    );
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
    add("Compact", TypeSig::VOID, vec![], &|e| {
        // generation 2, GCCollectionMode.Forced, blocking, compacting
        e.ldc_i4(2).ldc_i4(1).ldc_i4(1).ldc_i4(1);
        e.call(collect_compacting.clone()).ret();
    });
    // A method to hook, and one that calls it with a fresh string.
    let add_detoured = |name: &str, caller: &str| {
        let detoured = add(
            name,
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
        add(caller, TypeSig::INT32, vec![TypeSig::INT32], &|e| {
            e.ldstr("seen").ldstr("-9").call(concat.clone());
            e.ldarg(0).call(detoured.clone()).ret();
        });
    };
    add_detoured("Detoured", "CallDetoured");
    add_detoured("Hooked", "CallHooked");
    add_detoured("Reentered", "CallReentered");
    add_detoured("Retried", "CallRetried");
    add_detoured("Resolved", "CallResolved");
    add_detoured("Rehooked", "CallRehooked");
    add_detoured("HookedWhileCold", "CallHookedWhileCold");
    add_detoured("HookedWrongly", "CallHookedWrongly");
    add_detoured("Slotted", "CallSlotted");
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
    add("Throws", TypeSig::INT32, vec![TypeSig::OBJECT], &|e| {
        e.ldstr("boom").newobj(invalid_operation.clone()).throw();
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
    add("ListOf", TypeSig::OBJECT, vec![TypeSig::OBJECT], &|e| {
        e.newobj(new_list.clone());
        e.dup().ldarg(0).callvirt(add_to_list.clone()).pop();
        e.dup().ldarg(0).callvirt(add_to_list.clone()).pop();
        e.dup().ldnull().callvirt(add_to_list.clone()).pop();
        e.ret();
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
    add(
        "TakesTwoThenDouble",
        TypeSig::VOID,
        vec![
            TypeSig::INT32,
            TypeSig::OBJECT,
            TypeSig::OBJECT,
            TypeSig::FLOAT64,
        ],
        &|e| {
            e.ldarg(1).ldarg(2).op(OpCode::Ceq).if_else(
                |e| {
                    e.ldarg(3).ldarg(0).op(OpCode::Conv_R8).op(OpCode::Add);
                },
                |e| {
                    e.ldc_r8(-1.0);
                },
            );
            e.stsfld(last.clone()).ret();
        },
    );
    add(
        "OnlyFromAHook",
        TypeSig::INT32,
        vec![
            TypeSig::INT32,
            TypeSig::INT32,
            TypeSig::OBJECT,
            TypeSig::OBJECT,
        ],
        &|e| {
            e.ldarg(2).ldarg(3).op(OpCode::Ceq);
            e.ldarg(0).ldarg(1).op(OpCode::Add).op(OpCode::Mul).ret();
        },
    );
    module.write().unwrap()
}

/// The process's CoreCLR, started once and attached as the stub's runtime;
/// `None` where .NET is not installed.
pub(super) fn runtime() -> Option<&'static Runtime> {
    static STARTED: OnceLock<bool> = OnceLock::new();
    let started = *STARTED.get_or_init(|| {
        if hao_runtime::find_dotnet_root().is_none() {
            return false;
        }
        let runtime = Runtime::coreclr().unwrap();
        runtime.load_assembly_bytes(ASSEMBLY, &assembly()).unwrap();
        // What `coreclr::attach()` attaches to.
        assert!(hao_runtime::set_runtime(runtime).is_ok());
        release::free_on(|job| {
            let taking = TAKING_JOBS.load(Ordering::Acquire);
            if taking {
                JOBS.lock().unwrap().push(job);
            }
            taking
        });
        true
    });
    started.then(|| hao_runtime::runtime().unwrap())
}

/// The jobs the stand-in main thread's queue took, while it is taking any.
static JOBS: Mutex<Vec<Box<dyn FnOnce() + Send>>> = Mutex::new(Vec::new());
static TAKING_JOBS: AtomicBool = AtomicBool::new(false);

/// One test at a time collects, counts the handles waiting to be freed and
/// calls through the hook.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

pub(super) fn one_at_a_time() -> MutexGuard<'static, ()> {
    ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub(super) fn entry(runtime: &Runtime, method: &str) -> usize {
    runtime.method_pointer(ASSEMBLY, TYPE, method).unwrap() as usize
}

/// Fills the young generation with dead arrays, collects, then collects
/// again compacting the heap, which moves what survives.
fn collect(runtime: &Runtime) {
    // SAFETY (each call): a static method of the test assembly, given the
    // arguments it declares.
    unsafe { runtime.invoke(entry(runtime, "Garbage"), &[512]) }.unwrap();
    unsafe { runtime.invoke(entry(runtime, "Collect"), &[3]) }.unwrap();
    unsafe { runtime.invoke(entry(runtime, "Compact"), &[]) }.unwrap();
}

/// The lines every script starts with: the runtime and the test methods.
const PRELUDE: &str = r#"
use std::stub::coreclr;
use std::assert;

fn ops(name: str) -> coreclr::MethodPtr {
    coreclr::attach().unwrap().method("ScriptObjects", "ScriptObjects.Ops", name).unwrap()
}

// The compiled code of a method that has run, to hook. The method's entry is
// a stub, which can lead to the code through further stubs: one
// `resolve_jit_body` follows them all.
fn code_of(name: str) -> coreclr::MethodPtr {
    let code = ops(name).resolve_jit_body().unwrap();
    assert::is_true(code.looks_jitted());
    code
}

fn collect() {
    ops("Garbage").call(512);
    ops("Collect").call(3);
    ops("Compact").call();
}
"#;

pub(super) fn script(body: &str) -> String {
    format!("{PRELUDE}\n{body}")
}

#[test]
fn an_object_a_script_holds_is_the_same_object_after_compacting_collections() {
    let Some(_runtime) = runtime() else {
        eprintln!("skipping: .NET is not installed");
        return;
    };
    let _guard = one_at_a_time();
    let vm = load(&script(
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
    assert::is_true(ops("SameAfter").call(5, text, copy) == 5);
    assert::is_true(ops("TextOf").call_string(text) == "item-7");
    assert::is_true(text.read_string().unwrap() == "item-7");
    // Another fresh string with the same text is another object.
    let other = ops("Text").call_ptr();
    assert::is_true(!text.same_object(other));
    assert::is_true(ops("Same").call(text, other) == 0);
    assert::is_true(!text.same_object(coreclr::null()));
    assert::is_true(coreclr::null().same_object(coreclr::null()));
    assert::is_true(coreclr::null().address() == 0);
    moved
}
"#,
    ));
    let moved = run_main_text(&vm);
    eprintln!("the string {moved} across the collections");
}

#[test]
fn an_object_read_out_of_another_is_rooted_too() {
    let Some(_runtime) = runtime() else {
        eprintln!("skipping: .NET is not installed");
        return;
    };
    let _guard = one_at_a_time();
    let vm = load(&script(
        r#"
fn main() -> str {
    // The helper is warmed on the attached runtime.
    let _ = coreclr::attach().unwrap();
    coreclr::warm_enumerate().unwrap();
    let array = ops("ArrayOf").call_ptr(ops("Text").call_ptr());
    // An object[]'s elements start 16 bytes in.
    let first = array.deref(16);
    let second = array.deref(24);
    let elements = coreclr::enumerate(array).unwrap();
    collect();
    assert::is_true(elements.len() == 2);
    assert::is_true(first.same_object(second));
    assert::is_true(first.same_object(elements[0]));
    assert::is_true(first.same_object(elements[1]));
    assert::is_true(array.read_i64(8).unwrap() == 2);
    // The array is the string's only other reference.
    let array = coreclr::null();
    collect();
    assert::is_true(array.is_null());
    ops("TextOf").call_string(first)
}
"#,
    ));
    assert_eq!(run_main_text(&vm), "item-7");
}

#[test]
fn from_address_roots_the_object_at_once() {
    let Some(runtime) = runtime() else {
        eprintln!("skipping: .NET is not installed");
        return;
    };
    let _guard = one_at_a_time();
    let vm = load(&script(
        r#"
fn main() -> fn(i64) -> coreclr::ManagedObject {
    let _ = coreclr::attach().unwrap();
    |address: i64| coreclr::from_address(address)
}
"#,
    ));
    let from_address = callback_from_main(&vm);
    let text = entry(runtime, "Text");
    // Compiled before the region: no helper is built while it is open.
    release::free_pending();
    let warm = from_address.call(&[Value::int(0)]).unwrap();
    drop(warm);
    // The bare address of a fresh string only this thread holds, inside a
    // no-collection region: the script's contract for `from_address`.
    assert!(runtime.suppress_gc(4 << 20).unwrap());
    // SAFETY: `string Text()` is static and takes nothing.
    let address = unsafe { runtime.invoke(text, &[]) }.unwrap();
    let object = from_address.call(&[Value::int(address as i64)]);
    runtime.resume_gc().unwrap();
    let object = object.unwrap();
    collect(runtime);
    collect(runtime);

    let vm = load(&script(
        r#"
fn main() -> fn(coreclr::ManagedObject) -> str {
    |object: coreclr::ManagedObject| ops("TextOf").call_string(object)
}
"#,
    ));
    let text_of = callback_from_main(&vm);
    match text_of.call(&[object]).unwrap() {
        Value::Str(text) => assert_eq!(&*text, "item-7"),
        other => panic!("{}", other.kind()),
    }
}

#[test]
fn an_object_a_hook_was_called_with_can_be_kept_past_the_hook() {
    let Some(runtime) = runtime() else {
        eprintln!("skipping: .NET is not installed");
        return;
    };
    let _guard = one_at_a_time();
    let vm = load(&script(
        r#"
use std::cell;

fn main() -> fn() -> str {
    let kept = cell::new(coreclr::null());
    // Compiled by a first call, then hooked at its code.
    ops("CallDetoured").call(1);
    let detoured = code_of("Detoured");
    let captured = detoured.capture_this().unwrap();
    detoured.hook(|seen: coreclr::ManagedObject, x: i64| {
        kept.set(seen);
        None
    });
    || {
        let seen = kept.get();
        if seen.is_null() { return "the hook kept nothing"; }
        if !seen.same_object(captured.get()) { return "capture_this saw another object"; }
        ops("TextOf").call_string(seen)
    }
}
"#,
    ));
    let kept_text = callback_from_main(&vm);
    let call_detoured = entry(runtime, "CallDetoured");
    // SAFETY: `int CallDetoured(int)` is static.
    let returned = unsafe { runtime.invoke(call_detoured, &[41]) }.unwrap();
    assert_eq!(returned as i32, 42);
    // The string `CallDetoured` made has no reference left but the script's.
    collect(runtime);
    collect(runtime);
    match kept_text.call(&[]).unwrap() {
        Value::Str(text) => assert_eq!(&*text, "seen-9"),
        other => panic!("{}", other.kind()),
    }
}

#[test]
fn a_hook_reads_an_object_an_integer_and_floats_and_overrides_a_double() {
    let Some(_runtime) = runtime() else {
        eprintln!("skipping: .NET is not installed");
        return;
    };
    let _guard = one_at_a_time();
    let vm = load(&script(
        r#"
use std::cell;

fn main() -> _ {
    let kept = cell::new(coreclr::null());
    // Compiled by a first call, then hooked at its code.
    assert::is_true(ops("CallMixed").call_float(3) == 3.75);
    let mixed = code_of("Mixed");
    mixed.hook(|o: coreclr::ManagedObject, x: i64, f: f32, d: f64| {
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
    ));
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
    let Some(_runtime) = runtime() else {
        eprintln!("skipping: .NET is not installed");
        return;
    };
    let _guard = one_at_a_time();
    let vm = load(&script(
        r#"
use std::cell;

fn main() -> _ {
    let kept = cell::new(coreclr::null());
    // Compiled by a first call, then hooked at its code.
    assert::is_true(ops("CallSpread").call_float(6) == 67.25);
    let spread = code_of("Spread");
    spread.hook(|o: coreclr::ManagedObject, a: i32, b: i32, c: i32, d: i32, e: i32, f: i32, g: i32, h: f64|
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
    ));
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
    let Some(_runtime) = runtime() else {
        eprintln!("skipping: .NET is not installed");
        return;
    };
    let _guard = one_at_a_time();
    let vm = load(&script(
        r#"
fn main() -> f64 {
    // Compiled by a first call, then hooked at its code.
    assert::is_true(ops("CallBlend").call_float(5) == 5.25);
    let blend = code_of("Blend");
    // The second object becomes the first, so the method sees them equal.
    blend.hook_args(|a: coreclr::ManagedObject, b: coreclr::ManagedObject, x: i64, d: f64| {
        (a, a, x + 1, d * 2.0)
    });
    ops("CallBlend").call_float(5)
}
"#,
    ));
    match run_main(&vm) {
        Value::Float(value) => assert_eq!(value.as_f64(), 1000.0 + 6.0 + 0.5),
        other => panic!("{}", other.kind()),
    }
}

#[test]
fn a_dropped_object_is_freed_later_and_not_by_the_thread_that_dropped_it() {
    let Some(runtime) = runtime() else {
        eprintln!("skipping: .NET is not installed");
        return;
    };
    let _guard = one_at_a_time();
    release::free_pending();
    assert_eq!(release::pending(), 0);

    let vm = load(&script(
        r#"
fn main() -> coreclr::ManagedObject {
    ops("Text").call_ptr()
}
"#,
    ));
    let object = run_main(&vm);
    let second = object.clone();
    // A copy dropped while another lives frees nothing.
    drop(second);
    assert_eq!(release::pending(), 0);
    // The last copy goes on a thread the runtime has never seen: the drop
    // makes no call into the runtime, and the handle waits.
    std::thread::spawn(move || drop(object)).join().unwrap();
    assert_eq!(release::pending(), 1);

    // The next operation that calls the runtime anyway frees it.
    let vm = load(&script(
        r#"
fn main() -> str {
    ops("TextOf").call_string(ops("Text").call_ptr())
}
"#,
    ));
    assert_eq!(run_main_text(&vm), "item-7");
    // That script's own objects were dropped after its last call.
    assert!(release::pending() <= 2, "{}", release::pending());
    assert!(release::free_pending() <= 2);
    assert_eq!(release::pending(), 0);
    collect(runtime);
}

#[test]
fn a_main_thread_queue_frees_dropped_objects_when_it_runs() {
    let Some(_runtime) = runtime() else {
        eprintln!("skipping: .NET is not installed");
        return;
    };
    let _guard = one_at_a_time();
    release::free_pending();
    TAKING_JOBS.store(true, Ordering::Release);
    let vm = load(&script(
        r#"
fn main() -> (coreclr::ManagedObject, coreclr::ManagedObject) {
    (ops("Text").call_ptr(), ops("Text").call_ptr())
}
"#,
    ));
    let objects = run_main(&vm);
    let before = release::pending();
    std::thread::spawn(move || drop(objects)).join().unwrap();
    assert_eq!(release::pending(), before + 2);
    // One job is queued for the whole list, and a call made meanwhile
    // leaves the list to it.
    assert_eq!(JOBS.lock().unwrap().len(), 1);
    assert_eq!(release::free_pending_here(), 0);
    let job = JOBS.lock().unwrap().pop().unwrap();
    TAKING_JOBS.store(false, Ordering::Release);
    job();
    assert_eq!(release::pending(), 0);
}

#[test]
fn a_float_or_a_double_is_passed_to_a_void_method() {
    let Some(_runtime) = runtime() else {
        eprintln!("skipping: .NET is not installed");
        return;
    };
    let _guard = one_at_a_time();
    let vm = load(&script(
        r#"
fn main() -> f64 {
    ops("TakesFloat").call_void_f(1.5);
    let float = ops("Last").call_float();
    ops("TakesDouble").call_void_f64(0.1);
    float * 100.0 + ops("Last").call_float()
}
"#,
    ));
    match run_main(&vm) {
        Value::Float(value) => assert_eq!(value.as_f64(), 150.1),
        other => panic!("{}", other.kind()),
    }
}

#[test]
fn a_method_is_found_by_its_parameter_types_and_the_runtime_names_its_version() {
    let Some(_runtime) = runtime() else {
        eprintln!("skipping: .NET is not installed");
        return;
    };
    let _guard = one_at_a_time();
    let vm = load(&script(
        r#"
fn main() -> i64 {
    let rt = coreclr::attach().unwrap();
    let same = rt.find_method_sig(
        "ScriptObjects", "ScriptObjects.Ops", "Same", ["System.Object", "System.Object"],
    ).unwrap();
    let text = ops("Text").call_ptr();
    assert::is_true(same.call(text, text) == 1);
    assert::is_true(rt.find_method_sig(
        "ScriptObjects", "ScriptObjects.Ops", "Same", ["System.Int32", "System.Object"],
    ).is_err());
    rt.dotnet_major().unwrap().unwrap()
}
"#,
    ));
    match run_main(&vm) {
        Value::Int(major) => assert!(major.to_i64().is_some_and(|major| major >= 5)),
        other => panic!("{}", other.kind()),
    }
}

#[test]
fn a_byte_and_a_64_bit_field_are_written_where_the_object_is() {
    let Some(_runtime) = runtime() else {
        eprintln!("skipping: .NET is not installed");
        return;
    };
    let _guard = one_at_a_time();
    let vm = load(&script(
        r#"
fn main() -> str {
    let text = ops("Text").call_ptr();
    collect();
    // A string's UTF-16 characters start 12 bytes in: 'i' becomes 'I'.
    text.write_u8(12, 73).unwrap();
    assert::is_true(text.write_u8(12, 300).is_err());
    // An object[]'s elements start 16 bytes in: the second element is
    // written over with the first's bits, which it already holds.
    let array = ops("ArrayOf").call_ptr(text);
    array.write_i64(24, array.read_i64(16).unwrap()).unwrap();
    assert::is_true(array.deref(24).same_object(text));
    ops("TextOf").call_string(text)
}
"#,
    ));
    assert_eq!(run_main_text(&vm), "Item-7");
}

#[test]
fn two_script_objects_are_equal_when_they_are_the_same_object() {
    let Some(_runtime) = runtime() else {
        eprintln!("skipping: .NET is not installed");
        return;
    };
    let _guard = one_at_a_time();
    let vm = load(&script(
        r#"
fn main() -> str {
    let text = ops("Text").call_ptr();
    // `string.ToString()` is the string itself, held by another handle.
    let again = ops("TextOf").call_ptr(text);
    assert::is_true(text == again);
    assert::is_true(again == text);
    // The same characters in another object.
    let other = ops("Text").call_ptr();
    assert::is_true(text != other);
    assert::is_true(coreclr::null() == coreclr::null());
    assert::is_true(text != coreclr::null());
    // Wherever a collection moved it.
    ops("Garbage").call(512);
    ops("Compact").call();
    assert::is_true(text == again);
    assert::is_true([text, other] == [again, other]);
    "done"
}
"#,
    ));
    match vm.run_fn("main").unwrap() {
        Ok(_) => {}
        Err(error) => panic!("{}", error.message()),
    }
}

#[test]
fn a_try_call_gives_the_exception_as_a_value_to_match_on() {
    let Some(_runtime) = runtime() else {
        eprintln!("skipping: .NET is not installed");
        return;
    };
    let _guard = one_at_a_time();
    let vm = load(&script(
        r#"
use std::fmt;

fn said(error: coreclr::Error) -> str {
    match error {
        coreclr::Error::Managed { type_name, message } => fmt::format("{}: {}", type_name, message),
        other => fmt::format("another error: {}", other),
    }
}

fn main() -> str {
    let boom = "System.InvalidOperationException: boom";
    match ops("Throws").try_call(()) { Err(error) => assert::is_true(said(error) == boom), Ok(_) => assert::is_true(false) }
    match ops("Throws").try_call_ptr(()) { Err(error) => assert::is_true(said(error) == boom), Ok(_) => assert::is_true(false) }
    match ops("Throws").try_call_float(()) { Err(error) => assert::is_true(said(error) == boom), Ok(_) => assert::is_true(false) }
    match ops("Throws").try_call_string(()) { Err(error) => assert::is_true(said(error) == boom), Ok(_) => assert::is_true(false) }
    // A call that returns gives its result in `Ok`.
    assert::is_true(ops("Length").try_call("four").unwrap() == 4);
    assert::is_true(ops("Text").try_call_string().unwrap() == "item-7");
    assert::is_true(ops("Length").try_call(ops("Text").try_call_ptr().unwrap()).unwrap() == 6);
    "done"
}
"#,
    ));
    match vm.run_fn("main").unwrap() {
        Ok(_) => {}
        Err(error) => panic!("{}", error.message()),
    }
}

#[test]
fn a_call_that_throws_raises_the_exception_s_type_and_message() {
    let Some(_runtime) = runtime() else {
        eprintln!("skipping: .NET is not installed");
        return;
    };
    let _guard = one_at_a_time();
    for call in [
        r#"ops("Throws").call(())"#,
        r#"ops("Throws").call("text")"#,
        r#"ops("Throws").call(ops("Text").call_ptr())"#,
        r#"ops("Throws").call_ptr(())"#,
        r#"ops("Throws").call_string(())"#,
        r#"ops("Throws").call_float(())"#,
        r#"ops("Throws").call_void_f((), 1.0)"#,
        r#"ops("Throws").call_void_f64((), 1.0)"#,
    ] {
        let vm = load(&script(&format!("fn main() {{ {call}; }}")));
        let error = vm.run_fn("main").unwrap().expect_err(call);
        assert_eq!(
            error.message(),
            "managed exception System.InvalidOperationException: boom",
            "{call}"
        );
    }
}

#[test]
fn script_text_is_passed_as_a_managed_string() {
    let Some(_runtime) = runtime() else {
        eprintln!("skipping: .NET is not installed");
        return;
    };
    let _guard = one_at_a_time();
    let vm = load(&script(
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

    // A string made once is an object like any other.
    let made = coreclr::attach().unwrap().string("made once ✓");
    collect();
    assert::is_true(!made.is_null());
    assert::is_true(made.read_string().unwrap() == "made once ✓");
    assert::is_true(ops("Length").call(made) == 11);
    assert::is_true(ops("Same").call(made, made) == 1);
    ops("Joined").call_string(made, "", 1)
}
"#,
    ));
    assert_eq!(run_main_text(&vm), "made once ✓1");
}

#[test]
fn the_string_made_for_an_argument_is_freed_after_the_call() {
    let Some(_runtime) = runtime() else {
        eprintln!("skipping: .NET is not installed");
        return;
    };
    let _guard = one_at_a_time();
    let vm = load(&script(
        r#"
fn main() -> fn(i64) -> i64 {
    let length = ops("Length");
    let joined = ops("Joined");
    let made = coreclr::attach().unwrap().string("kept");
    |which: i64| match which {
        0 => length.call("four"),
        1 => joined.call_ptr("a", "b", 2).address() * 0,
        _ => length.call(made),
    }
}
"#,
    ));
    let call = callback_from_main(&vm);
    let pending_after = |which: i64| {
        release::free_pending();
        call.call(&[Value::int(which)]).unwrap();
        release::pending()
    };
    // The one string made for the argument waits to be freed.
    assert_eq!(pending_after(0), 1);
    // Two strings made for arguments, and the result the script dropped.
    assert_eq!(pending_after(1), 3);
    // A string the script made once and keeps costs a call nothing.
    assert_eq!(pending_after(2), 0);
    release::free_pending();
}

#[test]
fn script_text_is_passed_as_a_managed_string_from_a_hook() {
    let Some(runtime) = runtime() else {
        eprintln!("skipping: .NET is not installed");
        return;
    };
    let _guard = one_at_a_time();
    let vm = load(&script(
        r#"
use std::cell;

fn main() -> fn() -> i64 {
    let lengths = cell::new(0);
    let length = ops("Length");
    let joined = ops("Joined");
    // No call of this shape (two integers, then two objects) is made but
    // from the hook, whose thread can't prepare one.
    let only_from_a_hook = ops("OnlyFromAHook");
    // Compiled by a first call, then hooked at its code.
    ops("CallHooked").call(1);
    let hooked = code_of("Hooked");
    hooked.hook(|seen: coreclr::ManagedObject, x: i64| {
        let text = joined.call_string(seen, " in a hook", x);
        let sum = only_from_a_hook.call(x, 1, seen, seen);
        lengths.set(sum * 1000000 + length.call("in a hook") * 1000 + length.call(text));
        None
    });
    || lengths.get()
}
"#,
    ));
    let lengths = callback_from_main(&vm);
    let call_hooked = entry(runtime, "CallHooked");
    // SAFETY: `int CallHooked(int)` is static.
    let returned = unsafe { runtime.invoke(call_hooked, &[41]) }.unwrap();
    assert_eq!(returned as i32, 42);
    // 41 + 1, then "in a hook" is 9 long, "seen-9 in a hook41" 18.
    match lengths.call(&[]).unwrap() {
        Value::Int(lengths) => assert_eq!(lengths.to_i64(), Some(42_009_018)),
        other => panic!("{}", other.kind()),
    }
}

#[test]
fn a_hook_can_call_through_the_pointer_being_called() {
    let Some(_runtime) = runtime() else {
        eprintln!("skipping: .NET is not installed");
        return;
    };
    let _guard = one_at_a_time();
    let vm = load(&script(
        r#"
use std::cell;

fn main() -> str {
    let outer = ops("CallReentered");
    // Compiled by a first call, then hooked at its code.
    outer.call(1);
    let hooked = ops("Reentered").resolve_jit_body().unwrap();
    let hooked = if hooked.looks_jitted() { hooked } else { hooked.resolve_jit_body().unwrap() };
    let inner = cell::new(0);
    hooked.hook(|seen: coreclr::ManagedObject, x: i64| {
        // Once: the call made here runs this hook again.
        if x == 41 { inner.set(outer.call(10)); }
        None
    });
    let result = outer.call(41);
    std::fmt::format("{} {}", result, inner.get())
}
"#,
    ));
    assert_eq!(run_main_text(&vm), "42 11");
}

#[test]
fn a_hook_can_try_a_call_through_the_pointer_being_tried() {
    let Some(_runtime) = runtime() else {
        eprintln!("skipping: .NET is not installed");
        return;
    };
    let _guard = one_at_a_time();
    let vm = load(&script(
        r#"
use std::cell;

fn main() -> str {
    let outer = ops("CallRetried");
    // Compiled by a first call, then hooked at its code.
    outer.call(1);
    let hooked = ops("Retried").resolve_jit_body().unwrap();
    let hooked = if hooked.looks_jitted() { hooked } else { hooked.resolve_jit_body().unwrap() };
    let inner = cell::new(0);
    hooked.hook(|seen: coreclr::ManagedObject, x: i64| {
        // Once: the call made here runs this hook again.
        if x == 41 { inner.set(outer.try_call(10).unwrap()); }
        None
    });
    let result = outer.try_call(41).unwrap();
    std::fmt::format("{} {}", result, inner.get())
}
"#,
    ));
    assert_eq!(run_main_text(&vm), "42 11");
}

#[test]
fn a_hooked_method_still_resolves_to_its_own_code() {
    let Some(_runtime) = runtime() else {
        eprintln!("skipping: .NET is not installed");
        return;
    };
    let _guard = one_at_a_time();
    // What a script that hooks each new version of a method relies on: were
    // the hook's own jump followed, its code would look like a new version.
    let vm = load(&script(
        r#"
use std::cell;

fn main() -> str {
    // Compiled by a first call, then hooked at its code.
    ops("CallResolved").call(1);
    let method = ops("Resolved");
    let calls = cell::new(0);
    let hooked_at = cell::new(0);
    let hooks = 0;
    for _ in 0..5 {
        let code = method.resolve_jit_body().unwrap();
        if code.looks_jitted() && code.address() != hooked_at.get() {
            hooked_at.set(code.address());
            hooks = hooks + 1;
            code.hook(|_this| { calls.set(calls.get() + 1); None });
        }
    }
    let result = ops("CallResolved").call(41);
    std::fmt::format("{} hooks, {} calls, {}", hooks, calls.get(), result)
}
"#,
    ));
    assert_eq!(run_main_text(&vm), "1 hooks, 1 calls, 42");
}

#[test]
fn a_reference_is_stored_in_a_reference_field() {
    let Some(_runtime) = runtime() else {
        eprintln!("skipping: .NET is not installed");
        return;
    };
    let _guard = one_at_a_time();
    let vm = load(&script(
        r#"
fn main() -> str {
    let first = ops("Text").call_ptr();
    let array = ops("ArrayOf").call_ptr(first);
    collect();
    // An old array is given a young string: the store has to tell the
    // collector, or the next young collection frees the string.
    array.write_object(24, ops("Text").call_ptr()).unwrap();
    collect();
    collect();
    let second = array.deref(24);
    assert::is_true(!second.same_object(first));
    assert::is_true(array.deref(16).same_object(first));
    assert::is_true(ops("TextOf").call_string(second) == "item-7");
    // Null is stored as a null reference.
    array.write_object(16, coreclr::null()).unwrap();
    assert::is_true(array.deref(16).is_null());
    assert::is_true(array.read_i64(16).unwrap() == 0);
    // A null object has no field, and neither has a negative offset.
    assert::is_true(coreclr::null().write_object(16, first).is_err());
    assert::is_true(array.write_object(-8, first).is_err());
    ops("TextOf").call_string(array.deref(24))
}
"#,
    ));
    assert_eq!(run_main_text(&vm), "item-7");
}

#[test]
fn a_float_is_passed_or_returned_beside_an_object() {
    let Some(_runtime) = runtime() else {
        eprintln!("skipping: .NET is not installed");
        return;
    };
    let _guard = one_at_a_time();
    let vm = load(&script(
        r#"
fn main() -> f64 {
    let text = ops("Text").call_ptr();
    let other = ops("Text").call_ptr();
    collect();
    assert::is_true(ops("Weight").call_float(4, text) == 4.5);
    assert::is_true(ops("Weight").call_float(4, coreclr::null()) == -1.0);
    assert::is_true(ops("Weight").call_float(7, "text") == 7.5);
    ops("TakesObjectThenFloat").call_void_f(text, 2.5);
    assert::is_true(ops("Last").call_float() == 2.5);
    ops("TakesObjectThenFloat").call_void_f(coreclr::null(), 2.5);
    assert::is_true(ops("Last").call_float() == -1.0);
    ops("TakesTwoThenDouble").call_void_f64(3, text, other, 0.25);
    assert::is_true(ops("Last").call_float() == -1.0);
    ops("TakesTwoThenDouble").call_void_f64(3, text, text, 0.25);
    ops("Last").call_float()
}
"#,
    ));
    match run_main(&vm) {
        Value::Float(value) => assert_eq!(value.as_f64(), 3.25),
        other => panic!("{}", other.kind()),
    }
}

#[test]
fn a_collection_that_is_not_an_array_is_walked_and_its_elements_rooted() {
    let Some(_runtime) = runtime() else {
        eprintln!("skipping: .NET is not installed");
        return;
    };
    let _guard = one_at_a_time();
    let vm = load(&script(
        r#"
fn main() -> str {
    let text = ops("Text").call_ptr();
    let elements = coreclr::enumerate(ops("ListOf").call_ptr(text)).unwrap();
    collect();
    assert::is_true(elements.len() == 3);
    assert::is_true(elements[0].same_object(text));
    assert::is_true(elements[1].same_object(text));
    assert::is_true(elements[2].is_null());
    // A string's elements are its characters, each boxed.
    let characters = coreclr::enumerate(text).unwrap();
    collect();
    assert::is_true(characters.len() == 6);
    assert::is_true(ops("TextOf").call_string(characters[5]) == "7");
    // Nothing is walked in null, and an object that is no collection is an
    // error.
    assert::is_true(coreclr::enumerate(coreclr::null()).unwrap().len() == 0);
    assert::is_true(coreclr::enumerate(characters[0]).is_err());
    ops("TextOf").call_string(elements[0])
}
"#,
    ));
    assert_eq!(run_main_text(&vm), "item-7");
}

#[test]
fn an_object_is_held_in_place_while_a_call_takes_its_address() {
    let Some(runtime) = runtime() else {
        eprintln!("skipping: .NET is not installed");
        return;
    };
    let _guard = one_at_a_time();
    // SAFETY: `string Text()` is static.
    let text = unsafe { runtime.call_returning_handle(entry(runtime, "Text"), &[]) }.unwrap();
    let text = super::rooted::Rooted::from_handle(text).unwrap();
    let length = super::access::with_address(&text, |address| {
        let before = address;
        collect(runtime);
        assert_eq!(text.address().unwrap(), before);
        // SAFETY: `int Length(string)` is static, and the string is at
        // `address` until this closure returns.
        unsafe { runtime.try_call_integers(entry(runtime, "Length"), &[address as u64]) }
            .map_err(super::Error::from)
    })
    .unwrap();
    assert_eq!(length as i32, 6);
}
