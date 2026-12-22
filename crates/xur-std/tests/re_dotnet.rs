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

#[test]
fn an_emitter_branches_to_labels_marked_before_and_after() {
    let printed = common::output(
        r#"use std::io;
use std::re::dotnet;
use std::re::dotnet::OpCode;
fn main() -> Result<()> {
    let e = dotnet::il::emitter();
    let top = e.label();
    let done = e.label();
    e.mark(top);
    e.ldarg(0);
    e.branch(OpCode::Brfalse, done);
    e.ldarga(0);
    e.pop();
    e.ldc_i8(5000000000);
    e.pop();
    e.ldc_r8(1.5);
    e.pop();
    e.ldc_i4(0);
    e.starg(0);
    e.branch(OpCode::Br, top);
    e.mark(done);
    e.ret();
    let body = e.try_finish()?;
    for line in body.instructions() { io::println("{}", line); }
    Ok(())
}"#,
    );
    let lines: Vec<&str> = printed.lines().collect();
    assert_eq!(lines.len(), 12, "{printed}");
    assert!(lines[1].contains("brfalse"), "{printed}");
    assert!(lines[2].contains("ldarga"), "{printed}");
    assert!(
        lines[4].contains("ldc.i8") && lines[4].contains("5000000000"),
        "{printed}"
    );
    assert!(lines[6].contains("ldc.r8"), "{printed}");
    assert!(lines[9].contains("starg"), "{printed}");
    assert!(lines[10].contains("br"), "{printed}");
}

#[test]
fn an_unmarked_label_is_an_err_from_try_finish_and_raises_from_finish() {
    let source = |finish: &str| {
        format!(
            r#"use std::io;
use std::re::dotnet;
use std::re::dotnet::OpCode;
fn main() {{
    let e = dotnet::il::emitter();
    let never = e.label();
    e.branch(OpCode::Br, never);
    e.ret();
    {finish}
}}"#
        )
    };
    let printed = common::output(&source(
        "match e.try_finish() { Ok(_) => io::println(\"ok\"), Err(error) => io::println(\"err {}\", error) }",
    ));
    assert!(
        printed.starts_with("err ") && printed.contains("never marked"),
        "{printed}"
    );
    let error = common::error(&source("e.finish();"));
    assert!(error.contains("never marked"), "{error}");
}

#[test]
fn label_misuse_raises_instead_of_panicking() {
    let prelude = "use std::re::dotnet;\nuse std::re::dotnet::OpCode;\nfn main() { let e = dotnet::il::emitter(); let other = dotnet::il::emitter(); let l = e.label(); ";
    for (step, expected) in [
        ("e.mark(l); e.mark(l);", "already marked"),
        ("other.mark(l);", "another emitter"),
        ("other.branch(OpCode::Br, l);", "another emitter"),
        ("e.branch(OpCode::Add, l);", "not a branch"),
        ("e.starg(70000);", "argument"),
        ("e.ldarga(-1);", "argument"),
    ] {
        let error = common::error(&format!("{prelude}{step} }}"));
        assert!(error.contains(expected), "{step}: {error}");
    }
}

#[test]
fn sig_has_every_primitive_width() {
    let printed = common::output(
        r#"use std::io;
use std::re::dotnet::sig;
fn main() {
    io::println("{} {} {} {}", sig::int8(), sig::uint8(), sig::int16(), sig::uint16());
    io::println("{} {} {} {}", sig::uint32(), sig::uint64(), sig::float32(), sig::uintptr());
}"#,
    );
    assert_eq!(
        printed,
        "Primitive(I1) Primitive(U1) Primitive(I2) Primitive(U2)\nPrimitive(U4) Primitive(U8) Primitive(R4) Primitive(U)\n"
    );
}

/// A body with one local and a loop, to insert into another.
const INSERTED_BODY: &str = r#"
fn snippet() -> dotnet::MethodBody {
    let e = dotnet::il::emitter();
    let counter = e.declare_local(dotnet::sig::int64());
    let top = e.label();
    e.mark(top);
    e.ldloc(counter);
    e.branch(dotnet::OpCode::Brtrue, top);
    e.finish()
}
fn host() -> dotnet::MethodBody {
    let e = dotnet::il::emitter();
    let flag = e.declare_local(dotnet::sig::int32());
    e.ldloc(flag);
    e.pop();
    e.ret();
    e.finish()
}
"#;

#[test]
fn inserted_code_keeps_its_own_locals_and_branch_targets() {
    let printed = common::output(&format!(
        r#"use std::io;
use std::re::dotnet;
{INSERTED_BODY}
fn main() -> Result<()> {{
    let body = host();
    body.insert(2, snippet())?;
    for i in body.list() {{
        let local = match i.local {{ Some(used) => used.slot, None => -1 }};
        io::println("{{}} local={{}} target={{}}", i.opcode, local, i.target);
    }}
    Ok(())
}}"#
    ));
    let lines: Vec<&str> = printed.lines().collect();
    assert_eq!(lines.len(), 5, "{printed}");
    // The host's own local is still local 0.
    assert!(lines[0].contains("local=0 "), "{printed}");
    // The inserted load reads the inserted local, now local 1.
    assert!(lines[2].contains("local=1 "), "{printed}");
    // The inserted branch still goes to the inserted load (offset 2).
    assert!(lines[3].ends_with("target=Some(2)"), "{printed}");
}

#[test]
fn removing_or_replacing_past_the_end_is_an_err() {
    let printed = common::output(&format!(
        r#"use std::io;
use std::re::dotnet;
{INSERTED_BODY}
fn main() {{
    let body = host();
    io::println("{{}}", body.remove(1, 9223372036854775807).is_err());
    io::println("{{}}", body.replace(1, 9223372036854775807, snippet()).is_err());
    io::println("{{}}", body.size());
}}"#
    ));
    assert_eq!(printed, "true\ntrue\n3\n");
}

#[test]
fn a_body_disassembles_and_opcodes_are_found_by_mnemonic() {
    let printed = common::output(&format!(
        r#"use std::io;
use std::re::dotnet;
{INSERTED_BODY}
fn main() {{
    io::print("{{}}", snippet().disassemble());
    io::println("{{}} {{}}", dotnet::opcode("ldc.i4.s"), dotnet::opcode("LDARG.0"));
    io::println("{{}}", dotnet::opcode("callvirt") == Some(dotnet::OpCode::Callvirt));
}}"#
    ));
    assert_eq!(
        printed,
        ".maxstack 0\n.locals init (\n    [0] int64\n)\nIL_0000: ldloc.0\nIL_0001: brtrue IL_0000\n\
         Some(OpCode::Ldc_I4_S) None\ntrue\n"
    );
}

#[test]
fn the_handle_given_to_add_method_is_the_added_method() {
    let printed = common::output(
        r#"use std::io;
use std::re::dotnet;
fn body(value: i64) -> dotnet::MethodBody {
    let e = dotnet::il::emitter();
    e.ldc_i4(value);
    e.ret();
    e.finish()
}
fn main() {
    let sig = dotnet::sig;
    let module = dotnet::new("App", "dll");
    let first = dotnet::static_class(module, "App", "First");
    let second = dotnet::static_class(module, "App", "Second");
    let method = dotnet::public_static_method("Get", sig::method_static(sig::int32(), []), body(1));
    let added = first.add_method(method);
    // An edit through the handle that was passed in reaches the type's method.
    method.set_body(body(2));
    io::println("{}", added.body().unwrap().instructions());
    // Adding it to a second type adds a copy: the first type keeps its own.
    let copy = second.add_method(method);
    copy.set_body(body(3));
    io::println("{}", first.methods()[0].body().unwrap().instructions());
    io::println("{} {}", first.methods().len(), second.methods().len());
}"#,
    );
    assert_eq!(
        printed,
        "[\"IL_0000: ldc.i4.2\", \"IL_0001: ret\"]\n[\"IL_0000: ldc.i4.2\", \"IL_0001: ret\"]\n1 1\n"
    );
}
