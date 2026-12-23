//! Hooks on overloads with as many parameters as each other, on either
//! runtime, in an assembly that is in no file: each hook reads its own
//! method's arguments, with no signature declared, because the runtime says
//! what method the code is.

use std::path::Path;
use std::sync::Arc;

use hao::{
    Module,
    dotnet::{
        entries::{
            Field, Method, TypeDef, TypeDefOrRef,
            well_known::{StringMethod, SystemType},
        },
        il::{Emitter, MemberToken, OpCode},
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

const ASSEMBLY: &str = "Overloads";

/// The runtime under test, as a script names it.
pub struct Frontend {
    pub module: &'static str,
    /// What gives a method pointer's compiled code.
    pub code: &'static str,
    pub target: TargetRuntime,
}

/// ```csharp
/// public struct Overloads.Optional { public bool Has; public int Value; }
/// public static class Overloads.Ops {
///     [NoInlining] public static int Pick(Optional id, int x) => id.Value * 10 + x;
///     [NoInlining] public static int Pick(string name, int x) => name.Length * 10 + x;
///     public static int PickById(int x) => Pick(new Optional { Has = true, Value = 7 }, x);
///     public static int PickByName(int x) => Pick("four", x);
/// }
/// ```
fn assembly(target: TargetRuntime) -> Vec<u8> {
    let mut module = Module::new(ASSEMBLY, ModuleKind::Dll, target);
    let value_type = module.corlib_type(SystemType::ValueType).unwrap();
    let length = module
        .import_well_known_method(StringMethod::GetLength)
        .unwrap();
    let optional = module.add_type(TypeDef::new(
        TypeAttributes::Public | TypeAttributes::Sealed | TypeAttributes::SequentialLayout,
        ASSEMBLY,
        "Optional",
        Some(value_type),
    ));
    let field = |name: &str, ty: TypeSig| {
        let field = Field::new(FieldFlags::Public, name, FieldSig::new(ty));
        MemberToken::Field(optional.add_field(field))
    };
    let has = field("Has", TypeSig::BOOL);
    let value = field("Value", TypeSig::INT32);
    let by_value = TypeSig::ValueType(TypeDefOrRef::TypeDef(optional.clone()));
    let ops = module.add_static_class(ASSEMBLY, "Ops").unwrap();
    let add = |name: &str, params: Vec<TypeSig>, body: &dyn Fn(&mut Emitter)| {
        let mut method = Method::public_static(name, MethodSig::new_static(TypeSig::INT32, params))
            .with_body(Emitter::build(|e| body(e)));
        method.impl_flags |= MethodImplFlags::NoInlining;
        ops.add_method(method)
    };
    let tens_and_x = |e: &mut Emitter| {
        e.ldc_i4(10).op(OpCode::Mul).ldarg(1).op(OpCode::Add).ret();
    };
    let by_id = add("Pick", vec![by_value.clone(), TypeSig::INT32], &|e| {
        e.ldarg(0).ldfld(value.clone());
        tens_and_x(e);
    });
    let by_name = add("Pick", vec![TypeSig::STRING, TypeSig::INT32], &|e| {
        e.ldarg(0).callvirt(length.clone());
        tens_and_x(e);
    });
    add("PickById", vec![TypeSig::INT32], &|e| {
        let id = e.declare_local(by_value.clone());
        e.ldloca(id).ldc_i4(1).stfld(has.clone());
        e.ldloca(id).ldc_i4(7).stfld(value.clone());
        e.ldloc(id).ldarg(0).call(by_id.clone()).ret();
    });
    add("PickByName", vec![TypeSig::INT32], &|e| {
        e.ldstr("four").ldarg(0).call(by_name.clone()).ret();
    });
    module.write().unwrap()
}

/// `overload(first)` is the code of the `Pick` whose first parameter is a
/// `first`.
fn script(frontend: &Frontend) -> String {
    let Frontend { module, code, .. } = frontend;
    format!(
        r#"
use std::stub::{module};
use std::stub::hooking;
use std::cell;

fn ops(name: str) -> {module}::MethodPtr {{
    {module}::attach().unwrap().method("Overloads", "Overloads.Ops", name).unwrap()
}}

fn overload(first: str) -> {module}::MethodPtr {{
    let rt = {module}::attach().unwrap();
    rt.find_method_sig("Overloads", "Overloads.Ops", "Pick", [first, "int"]).unwrap(){code}
}}

fn expect(got: i64, wanted: i64) {{
    if got != wanted {{ std::panic("got {{}}, not {{}}", got, wanted); }}
}}

fn main() -> i64 {{
    // Compiles both.
    expect(ops("PickById").call(1), 71);
    expect(ops("PickByName").call(1), 41);

    let seen = cell::new(0);
    let by_id = overload("Overloads.Optional").hook(|call: hooking::Call| {{
        seen.set(call.arg(1));
        if call.arg(1) == 5 {{ return Some(500); }}
        if call.arg(1) == 6 {{ call.set_arg(1, 4); }}
        None
    }});
    let by_name = overload("string").hook(|name, x| if x == 5 {{ Some(400) }} else {{ None }});

    expect(ops("PickById").call(3), 73);
    expect(seen.get(), 3);
    expect(ops("PickById").call(5), 500);
    expect(seen.get(), 5);
    // The struct before the replaced argument is as the caller passed it.
    expect(ops("PickById").call(6), 74);
    expect(ops("PickByName").call(3), 43);
    expect(ops("PickByName").call(5), 400);

    // What no signature given to it would say: how many there are.
    let refused = overload("string").hook(|name| None);
    0
}}
"#
    )
}

/// Hooks both overloads in this process, which `runtime` runs in.
pub fn hook_both(frontend: &Frontend, runtime: Runtime) {
    runtime
        .load_assembly_bytes(ASSEMBLY, &assembly(frontend.target))
        .unwrap();
    // What `attach()` attaches to.
    assert!(hao_runtime::set_runtime(runtime).is_ok());
    let source = script(frontend);
    let registry = Arc::new({
        let registry = xur_std::registry();
        xur_stub::register_modules(&registry);
        registry
    });
    let (program, diagnostics) = Program::load(
        Path::new("main.xur"),
        Box::new(MemoryFileLoader::new([("main.xur", source.as_str())])),
        Box::new(Arc::clone(&registry)),
        Some(xur_std::PRELUDE),
    )
    .unwrap();
    let messages: Vec<_> = diagnostics.iter().map(|d| d.message.as_str()).collect();
    assert!(diagnostics.is_empty(), "{messages:#?}");
    let vm = Vm::new(program, registry, Box::new(std::io::sink()));
    let refused = match vm.run_fn("main").expect("no main") {
        Ok(Value::Int(_)) => panic!("a callback without the last argument was accepted"),
        Ok(other) => panic!("{}", other.kind()),
        Err(error) => error.message().to_string(),
    };
    assert!(
        refused.contains("the method takes 2 arguments"),
        "{refused}"
    );
}
