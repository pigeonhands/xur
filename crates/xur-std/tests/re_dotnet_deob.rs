//! `std::re::dotnet::deob` from scripts.

mod common;

#[test]
fn a_progress_callback_may_use_the_module_and_the_pipeline() {
    let printed = common::run_within(
        20,
        r#"use std::io;
use std::re::dotnet;
use std::re::dotnet::deob;
fn main() -> Result<()> {
    let app = dotnet::new("App", dotnet::ModuleKind::Dll);
    app.add_type(dotnet::static_class(app, "App", "Program"));
    let pipeline = deob::with_builtins();
    pipeline.on_progress(|event| {
        io::println("event {}", app.all_types().len() + pipeline.names().len() > 0);
    });
    pipeline.run(app)?;
    io::println("{}", app.find_type("App.Program").is_some());
    Ok(())
}"#,
    )
    .unwrap();
    assert!(printed.starts_with("event true\n"), "{printed}");
    assert!(printed.ends_with("\ntrue\n"), "{printed}");
}

#[test]
fn an_unknown_deobfuscator_or_pass_name_raises() {
    for step in [
        "deob::new().with_named(\"NoSuchProtector\");",
        "deob::new().force_named(\"NoSuchProtector\");",
        "deob::simplify_methods_with(dotnet::new(\"App\", \"dll\"), [\"no-such-pass\"]);",
    ] {
        let error = common::error(&format!(
            "use std::re::dotnet;\nuse std::re::dotnet::deob;\nfn main() {{ {step} }}"
        ));
        assert!(
            error.contains("no-such-pass") || error.contains("NoSuchProtector"),
            "{error}"
        );
    }
}

#[test]
fn a_pipeline_detects_reports_and_takes_its_limits() {
    let printed = common::output(
        r#"use std::io;
use std::re::dotnet;
use std::re::dotnet::deob;
fn main() -> Result<()> {
    let app = dotnet::new("App", dotnet::ModuleKind::Dll);
    app.add_type(dotnet::static_class(app, "App", "Program"));
    let pipeline = deob::with_builtins().keep_debug_info(true).max_inflated_bytes(1048576);
    io::println("detected {}", pipeline.detect(app).len());
    let report = pipeline.run_reporting(app)?;
    io::println("rounds {} limit {} ran {}", report.rounds, report.hit_round_limit, report.ran);
    io::println("kept {}", app.find_type("App.Program").is_some());
    let devirt = deob::devirtualize_report(app);
    io::println("{} {} {}", devirt.interpreter, devirt.lifted, devirt.skipped.len());
    io::println("{}", deob::unpack_all_with_limit(app, 1024));
    Ok(())
}"#,
    );
    assert_eq!(
        printed,
        "detected 0\nrounds 1 limit false ran []\nkept true\nNone 0 0\nOk(0)\n"
    );
}

#[test]
fn a_negative_byte_limit_raises() {
    for step in [
        "deob::new().max_inflated_bytes(-1);",
        "deob::unpack_all_with_limit(dotnet::new(\"App\", \"dll\"), -1);",
    ] {
        let error = common::error(&format!(
            "use std::re::dotnet;\nuse std::re::dotnet::deob;\nfn main() {{ {step} }}"
        ));
        assert!(error.contains("can't be negative"), "{error}");
    }
}

#[test]
fn a_failing_progress_callback_leaves_the_module_in_its_handle() {
    let printed = common::output(
        r#"use std::io;
use std::re::dotnet;
use std::re::dotnet::deob;
fn main() {
    let app = dotnet::new("App", dotnet::ModuleKind::Dll);
    app.add_type(dotnet::static_class(app, "App", "Program"));
    let none: Option<i64> = None;
    let result = deob::with_builtins().on_progress(|event| { none.unwrap(); }).run(app);
    io::println("{} {}", result.is_err(), app.find_type("App.Program").is_some());
}"#,
    );
    assert_eq!(printed, "true true\n");
}

#[test]
fn a_pipeline_without_cleanup_leaves_unprotected_methods_alone() {
    let printed = common::output(
        r#"use std::io;
use std::re::dotnet;
use std::re::dotnet::deob;
use std::re::dotnet::OpCode;
fn build() -> dotnet::Module {
    let sig = dotnet::sig;
    let app = dotnet::new("App", dotnet::ModuleKind::Dll);
    let program = dotnet::static_class(app, "App", "Program");
    app.add_type(program);
    let e = dotnet::il::emitter();
    e.ldc_i4(1);
    e.ldc_i4(2);
    e.op(OpCode::Add);
    e.ret();
    program.add_method(dotnet::public_static_method("Three", sig::method_static(sig::int32(), []), e.finish()));
    app
}
fn length(app: dotnet::Module) -> i64 {
    app.find_type("App.Program").unwrap().methods()[0].body().unwrap().instructions().len()
}
fn main() -> Result<()> {
    let cleaned = build();
    deob::new().run(cleaned);
    let untouched = build();
    deob::new().cleanup(false).run(untouched);
    io::println("{} {}", length(cleaned), length(untouched));
    io::println("{} {} {}", deob::vm_present(untouched), deob::remove_vm_interpreter(untouched), deob::has_module_initializer_guards(untouched));
    Ok(())
}"#,
    );
    // `1 + 2` is folded by the cleanup and kept without it; a plain module
    // has neither an interpreter nor initializer guards.
    assert_eq!(printed, "2 4\nfalse false false\n");
}
