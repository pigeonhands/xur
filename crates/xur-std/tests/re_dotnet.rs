//! `std::re::dotnet` from scripts.

mod common;

#[test]
fn an_emitter_method_after_finish_is_an_error_not_a_panic() {
    for step in [
        "e.ret()",
        "e.ldstr(\"late\")",
        "e.ldc_i4(1)",
        "e.ldarg(0)",
        "e.declare_local(dotnet::sig::int32())",
        "e.op(dotnet::OpCode::Add)",
        "e.finish()",
    ] {
        let error = common::error(&format!(
            "use std::re::dotnet;\nfn main() {{ let e = dotnet::il::emitter(); e.ret(); e.finish(); {step}; }}"
        ));
        assert!(error.contains("already finished"), "{step}: {error}");
    }
}

#[test]
fn ldc_i4_rejects_a_value_outside_32_bits() {
    let error = common::error(
        "use std::re::dotnet;\nfn main() { let e = dotnet::il::emitter(); e.ldc_i4(4294967296); }",
    );
    assert!(error.contains("ldc.i4"), "{error}");
}

#[test]
fn a_dependency_resolver_may_use_the_module_it_resolves_for() {
    let printed = common::run_within(
        30,
        r#"use std::io;
use std::re::dotnet;
use std::re::dotnet::AssemblyLoadResult;
fn main() -> Result<()> {
    let app = dotnet::new("App", "dll");
    app.add_assembly_ref("DepAsm");
    app.load_dependencies(|name| {
        io::println("{} {}", name, app.all_types().len() >= 0);
        AssemblyLoadResult::Ignore
    })?;
    io::println("types after: {}", app.all_types().len() > 0);
    Ok(())
}"#,
    )
    .unwrap();
    assert!(printed.contains("DepAsm true"), "{printed}");
    assert!(printed.ends_with("types after: true\n"), "{printed}");
}
