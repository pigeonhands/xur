//! Emitting instructions that name a type, a `switch`, and label-based
//! exception regions.

mod common;

#[test]
fn type_instructions_emit_their_opcodes() {
    let printed = common::output(
        r#"use std::io;
use std::re::dotnet;
fn main() -> Result<()> {
    let module = dotnet::new("App");
    let int = module.corlib_type("System.Int32")?;
    let object = module.corlib_type("System.Object")?;
    let e = dotnet::il::emitter();
    e.ldc_i4(1);
    e.newarr(int);
    e.dup();
    e.ldc_i4(0);
    e.ldc_i4(42);
    e.stelem(int);
    e.dup();
    e.ldc_i4(0);
    e.ldelem(int);
    e.box(int);
    e.castclass(object);
    e.isinst(object);
    e.pop();
    e.ldtoken(int);
    e.pop();
    e.sizeof(int);
    e.pop();
    e.constrained(int);
    e.ret();
    let body = e.finish();
    let opcodes = body.list().map(|i| i.opcode);
    for wanted in ["newarr", "stelem", "ldelem", "box", "castclass", "isinst", "ldtoken", "sizeof", "constrained."] {
        io::println("{} {}", wanted, opcodes.contains(wanted));
    }
    Ok(())
}"#,
    );
    assert_eq!(
        printed,
        "newarr true\nstelem true\nldelem true\nbox true\ncastclass true\nisinst true\nldtoken true\nsizeof true\nconstrained. true\n"
    );
}

#[test]
fn a_switch_jumps_to_the_labels_it_is_given() {
    let printed = common::output(
        r#"use std::io;
use std::re::dotnet;
fn main() -> Result<()> {
    let e = dotnet::il::emitter();
    let zero = e.label();
    let one = e.label();
    e.ldarg(0);
    e.switch([zero, one]);
    e.ldc_i4(9);
    e.ret();
    e.mark(zero);
    e.ldc_i4(0);
    e.ret();
    e.mark(one);
    e.ldc_i4(1);
    e.ret();
    let body = e.finish();
    let switch = body.list().find(|i| i.opcode == "switch")?;
    io::println("{}", switch.targets.len());
    Ok(())
}"#,
    );
    assert_eq!(printed, "2\n");
}

#[test]
fn an_exception_catch_region_round_trips_through_the_body() {
    let printed = common::output(
        r#"use std::io;
use std::re::dotnet;
fn main() -> Result<()> {
    let module = dotnet::new("App");
    let object = module.corlib_type("System.Object")?;
    let e = dotnet::il::emitter();
    let try_start = e.label();
    let try_end = e.label();
    let handler_start = e.label();
    let handler_end = e.label();
    let done = e.label();
    e.mark(try_start);
    e.ldc_i4(1);
    e.pop();
    e.branch(dotnet::OpCode::Leave, done);
    e.mark(try_end);
    e.mark(handler_start);
    e.pop();
    e.branch(dotnet::OpCode::Leave, done);
    e.mark(handler_end);
    e.mark(done);
    e.ret();
    e.exception_catch(object, try_start, try_end, handler_start, handler_end);
    let body = e.finish();
    let handlers = body.exception_handlers();
    io::println("{}", handlers.len());
    for handler in handlers { io::println("{}", handler.kind); }
    io::println("{}", body.block_graph()?.handler_entries().len());
    Ok(())
}"#,
    );
    assert_eq!(printed, "1\nCfgHandler::Catch(\"System.Object\")\n1\n");
}
