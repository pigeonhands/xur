//! `std::re::dotnet::vm` from scripts.

mod common;

/// A module with `App.Holder`: a static `level`, `Bump()` that writes it and
/// returns 1, `Read()` that returns it, and `Fail()` that throws.
const HOLDER: &str = r#"
fn holder() -> Result<dotnet::Module> {
    let sig = dotnet::sig;
    let module = dotnet::new("App", dotnet::ModuleKind::Dll);
    let ty = dotnet::static_class(module, "App", "Holder");
    let level = ty.add_static_field("level", sig::int32());
    let bump = { let e = dotnet::il::emitter(); e.ldc_i4(5); e.stsfld(level); e.ldc_i4(1); e.ret(); e.finish() };
    ty.add_method(dotnet::public_static_method("Bump", sig::method_static(sig::int32(), []), bump));
    let read = { let e = dotnet::il::emitter(); e.ldsfld(level); e.ret(); e.finish() };
    ty.add_method(dotnet::public_static_method("Read", sig::method_static(sig::int32(), []), read));
    let ctor = module.import_corlib_method("System.InvalidOperationException", ".ctor",
        sig::method_instance(sig::void(), [sig::string()]))?;
    let fail = { let e = dotnet::il::emitter(); e.ldstr("no"); e.newobj(ctor); e.op(dotnet::OpCode::Throw); e.finish() };
    ty.add_method(dotnet::public_static_method("Fail", sig::method_static(sig::int32(), []), fail));
    module.add_type(ty);
    Ok(module)
}
"#;

#[test]
fn a_report_names_the_impurity_and_the_stop_site() {
    let printed = common::output(&format!(
        r#"use std::io;
use std::re::dotnet;
use std::re::dotnet::vm;
{HOLDER}
fn main() -> Result<()> {{
    let bump = holder()?.find_method("App.Holder", "Bump")?;
    let report = vm::run_method_report(bump, [], vm::options().purity(vm::Purity::ArgumentsOnly))?;
    match report.impurity {{
        Some(vm::Impurity::StaticWrite(field)) => io::println("static write {{}}", field),
        Some(other) => io::println("other {{}}", other),
        None => io::println("pure"),
    }}
    match report.stop {{
        Some(site) => io::println("{{}} {{}} {{}} {{}}", site.method, site.index, site.opcode, site.callee),
        None => io::println("no stop"),
    }}
    Ok(())
}}"#
    ));
    assert_eq!(
        printed,
        "static write App.Holder::level\nApp.Holder::Bump 1 OpCode::Stsfld Some(\"App.Holder::level\")\n"
    );
}

#[test]
fn a_report_gives_the_thrown_exception_and_the_statics_by_name() {
    let printed = common::output(&format!(
        r#"use std::io;
use std::re::dotnet;
use std::re::dotnet::vm;
{HOLDER}
fn main() -> Result<()> {{
    let module = holder()?;
    let fail = vm::run_method_report(module.find_method("App.Holder", "Fail")?, [], vm::options())?;
    match fail.exception {{
        Some(thrown) => io::println("{{}} | {{}}", thrown.type_name, thrown.message),
        None => io::println("nothing thrown"),
    }}
    let read = module.find_method("App.Holder", "Read")?;
    let quiet = vm::run_method_report(read, [], vm::options())?;
    io::println("{{}} {{}}", quiet.exception.is_none(), quiet.statics.is_none());
    let recorded = vm::run_method_report(read, [], vm::options().record_statics(true))?;
    let statics = recorded.statics.unwrap();
    io::println("{{}}", statics.read);
    let used = statics.types[0];
    io::println("{{}} {{}} {{}} {{}}", used.ty, used.initialization, used.method_entered, used.static_accessed);
    Ok(())
}}"#
    ));
    assert_eq!(
        printed,
        "System.InvalidOperationException | Some(\"no\")\ntrue true\n[\"App.Holder::level\"]\n\
         App.Holder Initialization::NotStarted true true\n"
    );
}

#[test]
fn a_heap_limit_stops_a_run_and_a_body_runs_as_a_methods_own() {
    let printed = common::output(&format!(
        r#"use std::io;
use std::re::dotnet;
use std::re::dotnet::vm;
{HOLDER}
fn main() -> Result<()> {{
    let sig = dotnet::sig;
    let module = holder()?;
    let concat = module.import_corlib_method("System.String", "Concat",
        sig::method_static(sig::string(), [sig::string(), sig::string()]))?;
    let alloc = {{
        let e = dotnet::il::emitter();
        e.ldstr("0123456789abcdef");
        e.ldstr("0123456789abcdef");
        e.call(concat);
        e.pop();
        e.ldc_i4(1);
        e.ret();
        e.finish()
    }};
    let report = vm::eval_report(alloc, [], vm::options().heap_bytes(4))?;
    io::println("{{}}", report.limit_hit);
    io::println("{{}}", vm::eval_with(alloc, [], vm::options().heap_bytes(1048576)));

    // A body that reads the holder's static, run as Read's own body.
    let read = module.find_method("App.Holder", "Read")?;
    let two = {{ let e = dotnet::il::emitter(); e.ldc_i4(2); e.ret(); e.finish() }};
    io::println("{{}}", vm::run_body_of(read, two, [], vm::options()));
    let report = vm::run_body_of_report(read, two, [], vm::options().record_statics(true))?;
    io::println("{{}}", report.statics.unwrap().types[0].ty);
    io::println("{{}}", vm::eval_report(two, [], vm::options().record_statics(true))?.statics.unwrap().types.len());
    Ok(())
}}"#
    ));
    assert_eq!(
        printed,
        "Some(Limit::HeapBytes)\nOk(Value::I32(1))\nOk(Value::I32(2))\nApp.Holder\n0\n"
    );
}

#[test]
fn an_empty_machine_runs_only_what_is_enabled() {
    let printed = common::output(
        r#"use std::io;
use std::re::dotnet;
use std::re::dotnet::{vm, OpCode};
fn main() -> Result<()> {
    let add = { let e = dotnet::il::emitter(); e.ldc_i4(2); e.ldc_i4(3); e.op(OpCode::Add); e.ret(); e.finish() };
    let none = vm::options().machine(vm::machine_empty());
    io::println("{}", vm::eval_report(add, [], none)?.missing);
    let some = vm::machine_empty().enable(OpCode::Ldc_I4_2).enable(OpCode::Ldc_I4_3).enable(OpCode::Ret);
    io::println("{}", vm::eval_report(add, [], vm::options().machine(some))?.missing);
    some.enable(OpCode::Add);
    io::println("{}", vm::eval_with(add, [], vm::options().machine(some)));
    some.disable(OpCode::Add).enable(OpCode::Add);
    io::println("{}", vm::eval_with(add, [], vm::options().machine(some)));
    io::println("{}", vm::eval_with(add, [], vm::options().machine(vm::machine().disable(OpCode::Add))).is_err());
    Ok(())
}"#,
    );
    assert_eq!(
        printed,
        "Some(OpCode::Ldc_I4_2)\nSome(OpCode::Add)\nOk(Value::I32(5))\nOk(Value::I32(5))\ntrue\n"
    );
}

#[test]
fn a_machine_reports_what_it_refuses_before_a_run() {
    let printed = common::output(
        r#"use std::io;
use std::re::dotnet;
use std::re::dotnet::{vm, OpCode};
fn main() -> Result<()> {
    let add = { let e = dotnet::il::emitter(); e.ldc_i4(2); e.ldc_i4(3); e.op(OpCode::Add); e.ret(); e.finish() };
    let full = vm::machine();
    io::println("{} {}", full.can_run(add), full.refused_opcode(add));
    io::println("{}", full.disabled().len());
    let no_add = vm::machine().disable(OpCode::Add);
    io::println("{} {}", no_add.can_run(add), no_add.refused_opcode(add));
    io::println("{}", no_add.disabled().contains(OpCode::Add));
    let empty = vm::machine_empty();
    io::println("{}", empty.can_run(add));
    Ok(())
}"#,
    );
    assert_eq!(
        printed,
        "true None\n0\nfalse Some(OpCode::Add)\ntrue\nfalse\n"
    );
}

/// Runs `2 + 3` under `options` (a script expression) and prints the result.
fn add_under(options: &str) -> String {
    common::output(&format!(
        r#"use std::io;
use std::re::dotnet;
use std::re::dotnet::{{vm, OpCode}};
fn main() -> Result<()> {{
    let add = {{ let e = dotnet::il::emitter(); e.ldc_i4(2); e.ldc_i4(3); e.op(OpCode::Add); e.ret(); e.finish() }};
    io::println("{{}}", vm::eval_with(add, [], {options}));
    Ok(())
}}"#
    ))
}

#[test]
fn a_step_callback_cannot_change_a_slot_the_frame_does_not_have() {
    assert_eq!(
        add_under("vm::options().on_step(|f| f.set_local(99, vm::Value::I32(1)))"),
        "Err(\"on_step: no local 99: the frame has 0\")\n"
    );
    assert_eq!(
        add_under("vm::options().on_step(|f| f.set_arg(3, vm::Value::I32(1)))"),
        "Err(\"on_step: no argument 3: the frame has 0\")\n"
    );
    assert_eq!(
        add_under("vm::options().on_step(|f| f.set_stack(7, vm::Value::I32(1)))"),
        "Err(\"on_step: no stack slot 7: the stack holds 0\")\n"
    );
    assert_eq!(
        add_under("vm::options().on_step(|f| f.jump(1000))"),
        "Err(\"on_step: no instruction 1000: the body has 4\")\n"
    );
}

#[test]
fn an_override_cannot_change_a_slot_or_jump_outside_the_body() {
    let machine = |body: &str| {
        format!("vm::options().machine(vm::machine().override_op(OpCode::Add, |op| {body}))")
    };
    assert_eq!(
        add_under(&machine(
            "{ op.set_local(99, vm::Value::I32(1)); op.advance() }"
        )),
        "Err(\"override_op: no local 99: the frame has 0\")\n"
    );
    assert_eq!(
        add_under(&machine(
            "{ op.set_arg(3, vm::Value::I32(1)); op.advance() }"
        )),
        "Err(\"override_op: no argument 3: the frame has 0\")\n"
    );
    assert_eq!(
        add_under(&machine("op.jump(1000)")),
        "Err(\"override_op: no instruction 1000: the body has 4\")\n"
    );
}
