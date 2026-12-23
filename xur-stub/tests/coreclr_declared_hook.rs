#![cfg(all(feature = "hao-runtime", target_arch = "x86_64"))]

//! A hook made with `std::stub::hooking` on a CoreCLR method's compiled
//! code, declaring an object argument, in a process whose runtime no other
//! hook has prepared: this test file hosts a CoreCLR of its own and makes no
//! `MethodPtr` hook. Passes without running anything where .NET is not
//! installed.

use std::path::Path;
use std::sync::Arc;

use hao::{
    Module,
    dotnet::{
        entries::{
            Method,
            well_known::{StringMethod, SystemType},
        },
        il::{Emitter, OpCode},
        md::streams::tables_stream::MethodImplFlags,
        module::{ModuleKind, TargetRuntime},
        signature::{MethodSig, TypeSig},
    },
};
use hao_runtime::Runtime;
use xur_resolve::Program;
use xur_runtime::{FromValue, Value, XurCallback};
use xur_span::MemoryFileLoader;
use xur_vm::Vm;

const ASSEMBLY: &str = "DeclaredHook";
const TYPE: &str = "DeclaredHook.Ops";

/// ```csharp
/// public static class DeclaredHook.Ops {
///     public static string TextOf(object o) => o.ToString();
///     [NoInlining] public static int Detoured(object o, int x) => x + 1;   // long enough to patch
///     public static int CallDetoured(int x) => Detoured(string.Concat("seen", "-9"), x);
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
    let to_string = module
        .import_corlib_method(
            SystemType::Object,
            "ToString",
            MethodSig::new_instance(TypeSig::STRING, vec![]),
        )
        .unwrap();
    let ty = module.add_static_class(ASSEMBLY, "Ops").unwrap();
    let add = |name: &str, returns: TypeSig, params: Vec<TypeSig>, body: &dyn Fn(&mut Emitter)| {
        ty.add_method(
            Method::public_static(name, MethodSig::new_static(returns, params))
                .with_body(Emitter::build(|e| body(e))),
        )
    };
    add("TextOf", TypeSig::STRING, vec![TypeSig::OBJECT], &|e| {
        e.ldarg(0).callvirt(to_string.clone()).ret();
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

#[test]
fn a_declared_hook_on_compiled_managed_code_gets_its_object_argument() {
    if hao_runtime::find_dotnet_root().is_none() {
        eprintln!("skipping: .NET is not installed");
        return;
    }
    let runtime = Runtime::coreclr().unwrap();
    runtime.load_assembly_bytes(ASSEMBLY, &assembly()).unwrap();
    // What `coreclr::attach()` attaches to.
    assert!(hao_runtime::set_runtime(runtime.clone()).is_ok());

    let vm = load(
        r#"
use std::stub::coreclr;
use std::stub::hooking;
use std::cell;

fn ops(name: str) -> coreclr::MethodPtr {
    coreclr::attach().unwrap().method("DeclaredHook", "DeclaredHook.Ops", name).unwrap()
}

fn main() -> fn() -> str {
    let kept = cell::new(coreclr::null());
    let text_of = ops("TextOf");
    // Compiled by a first call, then hooked at its code.
    ops("CallDetoured").call(1);
    // The method's entry is a stub, which can lead to its code through
    // further stubs: one call follows them all.
    let detoured = ops("Detoured").resolve_jit_body().unwrap();
    if !detoured.looks_jitted() { std::panic("resolve_jit_body stopped at a stub"); }
    // A float where the method takes an integer.
    match hooking::create_as::<fn(coreclr::ManagedObject, f64) -> i64>(
        detoured.address(),
        |_seen, _x| None,
    ) {
        Ok(_) => std::panic("a signature the method doesn't have was taken"),
        Err(why) => if !std::fmt::format("{}", why).contains("parameter 1") { std::panic("{}", why); },
    }
    let hook = hooking::create_as::<fn(coreclr::ManagedObject, i64) -> i64>(
        detoured.address(),
        |seen, x| {
            kept.set(seen);
            None
        },
    ).unwrap();
    hook.apply().unwrap();
    || {
        let seen = kept.get();
        if seen.is_null() { return "the hook got a null object"; }
        text_of.call_string(seen)
    }
}
"#,
    );
    let closure = match vm.run_fn("main").expect("no main") {
        Ok(value) => value,
        Err(error) => panic!("{}", error.message()),
    };
    let kept_text = XurCallback::from_value(&vm.shared_handle(), &closure).unwrap();
    let call_detoured = runtime
        .method_pointer(ASSEMBLY, TYPE, "CallDetoured")
        .unwrap() as usize;
    // SAFETY: `int CallDetoured(int)` is static.
    let returned = unsafe { runtime.invoke(call_detoured, &[41]) }.unwrap();
    assert_eq!(returned as i32, 42);
    match kept_text.call(&[]).unwrap() {
        Value::Str(text) => assert_eq!(&*text, "seen-9"),
        other => panic!("{}", other.kind()),
    }
}
