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
    let app = dotnet::new("App", dotnet::ModuleKind::Dll);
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
    let module = dotnet::new("App", dotnet::ModuleKind::Dll);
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

/// A module with `App.Base`, `App.Leaf : Base` (with a static method `Get`
/// and a static field `count`), and `App.Unused`.
const TYPES_MODULE: &str = r#"
fn ret_body() -> dotnet::MethodBody {
    let e = dotnet::il::emitter();
    e.ldc_i4(1);
    e.ret();
    e.finish()
}
fn build() -> dotnet::Module {
    let sig = dotnet::sig;
    let module = dotnet::new("App", dotnet::ModuleKind::Dll);
    let leaf = dotnet::static_class(module, "App", "Leaf");
    leaf.add_method(dotnet::public_static_method("Get", sig::method_static(sig::int32(), []), ret_body()));
    leaf.add_static_field("count", sig::int32());
    module.add_type(leaf);
    module.add_type(dotnet::static_class(module, "App", "Unused"));
    module
}
"#;

#[test]
fn a_deep_clone_shares_no_members_with_the_original() {
    let printed = common::output(&format!(
        r#"use std::io;
use std::re::dotnet;
{TYPES_MODULE}
fn main() {{
    let module = build();
    let leaf = module.find_type("App.Leaf").unwrap();
    let copy = leaf.deep_clone();
    copy.add_static_field("extra", dotnet::sig::int32());
    copy.find_method("Get").unwrap().set_body({{
        let e = dotnet::il::emitter();
        e.ret();
        e.finish()
    }});
    io::println("{{}} {{}}", leaf.fields().len(), copy.fields().len());
    io::println("{{}} {{}}", leaf.find_method("Get").unwrap().body().unwrap().size(),
        copy.find_method("Get").unwrap().body().unwrap().size());
    io::println("{{}}", leaf.base_types().len());
}}"#
    ));
    assert_eq!(printed, "1 2\n2 1\n0\n");
}

#[test]
fn accessibility_is_read_and_checked_against_a_referencing_type() {
    let printed = common::output(&format!(
        r#"use std::io;
use std::re::dotnet;
use std::re::dotnet::MemberAccessibility;
{TYPES_MODULE}
fn main() {{
    let module = build();
    let leaf = module.find_type("App.Leaf").unwrap();
    let other = module.find_type("App.Unused").unwrap();
    let get = leaf.find_method("Get").unwrap();
    let count = leaf.find_field("count").unwrap();
    io::println("{{}} {{}}", get.accessibility(), count.accessibility() == MemberAccessibility::Public);
    io::println("{{}} {{}} {{}}", get.is_accessible_from(other), count.is_accessible_from(other),
        leaf.is_accessible_from(other));
    io::println("{{}}", get.member_token().is_accessible_from(other));
}}"#
    ));
    assert_eq!(
        printed,
        "MemberAccessibility::Public true\ntrue true true\ntrue\n"
    );
}

#[test]
fn retain_types_removes_what_keep_turns_down_and_keep_may_use_the_module() {
    let printed = common::run_within(
        20,
        &format!(
            r#"use std::io;
use std::re::dotnet;
{TYPES_MODULE}
fn main() {{
    let module = build();
    let leaf = module.find_type("App.Leaf").unwrap();
    io::println("{{}}", module.referenced_types(leaf).len());
    let removed = module.retain_types(|ty| module.all_types().len() > 0 && ty.name() != "Unused");
    io::println("{{}} {{}}", removed, module.find_type("App.Unused").is_none());
    io::println("{{}}", module.find_type("App.Leaf").is_some());
}}"#
        ),
    )
    .unwrap();
    assert_eq!(printed, "0\n1 true\ntrue\n");
}

#[test]
fn a_property_and_an_event_are_built_and_added() {
    let printed = common::output(&format!(
        r#"use std::io;
use std::re::dotnet;
{TYPES_MODULE}
fn main() -> Result<()> {{
    let module = build();
    let leaf = module.find_type("App.Leaf").unwrap();
    let get = leaf.find_method("Get").unwrap();
    let value = leaf.add_property(dotnet::property("Value", dotnet::sig::int32(), get));
    io::println("{{}} {{}}", value.name(), value.getter().unwrap().name());
    io::println("{{}}", value.setter().is_none());
    let handler = module.corlib_type("System.EventHandler")?;
    let changed = leaf.add_event(dotnet::event("Changed", handler));
    io::println("{{}} {{}}", changed.name(), changed.add().is_none());
    io::println("{{}} {{}}", leaf.properties().len(), leaf.events().len());
    let reread = dotnet::parse(module.write()?)?.find_type("App.Leaf").unwrap();
    io::println("{{}}", reread.properties()[0].name());
    Ok(())
}}"#
    ));
    assert_eq!(printed, "Value Get\ntrue\nChanged true\n1 1\nValue\n");
}

#[test]
fn a_block_graph_gives_up_a_region_takes_it_back_and_lays_out_a_body() {
    // A body with a try/finally, built in Rust: scripts have no emitter
    // method for exception regions.
    use hao::dotnet::il::{Emitter, OpCode};
    use hao::prelude::*;

    let mut module = Module::new("App", ModuleKind::Dll, TargetRuntime::NetCore(9));
    let object = module.corlib_type("System.Object").unwrap();
    let program = module.add_type(TypeDef::new_static_class("App", "Program", object));
    let body = Emitter::build(|e| {
        e.try_finally(
            |e| {
                e.op(OpCode::Nop);
            },
            |e| {
                e.op(OpCode::Nop);
            },
        );
        e.ret();
    });
    program.add_method(
        Method::public_static("Run", MethodSig::new_static(TypeSig::VOID, vec![])).with_body(body),
    );
    let image = module.write().unwrap();

    let registry = xur_std::registry();
    registry
        .module("fixture")
        .function("image", move || image.clone());
    let printed = common::run_with(
        registry,
        r#"use std::io;
use std::re::dotnet;
fn main() -> Result<()> {
    let body = dotnet::parse(fixture::image())?.find_method("App.Program", "Run")?.body()?;
    let graph = body.block_graph()?;
    io::println("{} {}", graph.cfg().regions.len(), graph.to_body()?.cfg()?.regions.len());
    io::println("{}", graph.remove_region(5).is_err());
    let region = graph.remove_region(0)?;
    io::println("{} {}", region.info().handler, graph.cfg().regions.len());
    let unprotected = graph.to_body()?;
    io::println("{} {}", unprotected.disassemble().contains(".try"), unprotected.size() == body.size());
    io::println("{}", graph.push_region(region)?);
    io::println("{}", graph.to_body()?.disassemble().contains(".try"));
    Ok(())
}"#,
    )
    .unwrap();
    assert_eq!(
        printed,
        "1 1\ntrue\nCfgHandler::Finally 0\nfalse true\n0\ntrue\n"
    );
}

#[test]
fn offsets_follow_an_edit_to_the_body() {
    let printed = common::output(&format!(
        r#"use std::io;
use std::re::dotnet;
{INSERTED_BODY}
fn main() -> Result<()> {{
    let body = host();
    let last = body.size() - 1;
    let before = body.at(last).unwrap().offset;
    body.insert(0, snippet())?;
    let moved = body.at(body.size() - 1).unwrap().offset;
    io::println("{{}}", moved > before);
    body.remove(0, 1)?;
    io::println("{{}}", body.at(body.size() - 1).unwrap().offset < moved);
    let copy = body.at(0).unwrap().offset;
    body.simplify_macros();
    io::println("{{}} {{}}", copy, body.at(body.size() - 1).unwrap().offset == body.offsets()[body.size() - 1]);
    Ok(())
}}"#
    ));
    assert_eq!(printed, "true\ntrue\n0 true\n");
}

#[test]
fn a_boxed_field_of_a_reflected_value_is_the_value_in_the_box() {
    use hao::dotnet::entries::CAValue;

    let registry = xur_std::registry();
    registry.module("fixture").function("argument", || {
        CAValue::Boxed(Box::new(CAValue::Enum {
            type_name: "System.AttributeTargets".to_owned(),
            value: Box::new(CAValue::I4(4)),
        }))
    });
    let printed = common::run_with(
        registry,
        r#"use std::io;
fn main() {
    let boxed = fixture::argument();
    let argument = boxed.0;
    io::println("{} {}", argument.type_name, argument.value.0 + 1);
}"#,
    )
    .unwrap();
    assert_eq!(printed, "System.AttributeTargets 5\n");
}

#[test]
fn instruction_text_is_the_text_of_the_disassembly() {
    let printed = common::output(
        r#"use std::io;
use std::re::dotnet;
use std::re::dotnet::OpCode;
use std::re::dotnet::ConsoleMethod;
fn main() -> Result<()> {
    let module = dotnet::new("App");
    let write_line = module.import_well_known_method(ConsoleMethod::WriteLineStr)?;
    let e = dotnet::il::emitter();
    let done = e.label();
    e.ldarg(0);
    e.branch(OpCode::Brfalse_S, done);
    e.ldstr("a \"quoted\" word");
    e.call(write_line);
    e.ldc_r8(1.0);
    e.pop();
    e.mark(done);
    e.ret();
    let body = e.finish();
    // The listing's instruction lines are the body's instructions.
    let listed = body.disassemble().trim().split("\n");
    let lines = body.instructions();
    io::println("{}", listed.slice(listed.len() - lines.len(), listed.len()) == lines);
    for line in lines { io::println("{}", line); }
    for instruction in body.list() { io::println("[{}] [{}]", instruction.opcode, instruction.operand); }
    Ok(())
}"#,
    );
    assert_eq!(
        printed,
        r#"true
IL_0000: ldarg.0
IL_0001: brfalse.s IL_0017
IL_0003: ldstr "a \"quoted\" word"
IL_0008: call void System.Console::WriteLine(string)
IL_000d: ldc.r8 1.0
IL_0016: pop
IL_0017: ret
[ldarg.0] []
[brfalse.s] [IL_0017]
[ldstr] ["a \"quoted\" word"]
[call] [void System.Console::WriteLine(string)]
[ldc.r8] [1.0]
[pop] []
[ret] []
"#
    );
}

#[test]
fn a_new_module_takes_its_kind_as_an_enum_value_or_its_name() {
    let printed = common::output(
        r#"use std::fmt;
use std::io;
use std::re::dotnet;
use std::re::dotnet::ModuleKind;
use std::re::pe;
fn main() -> Result<()> {
    for module in [
        dotnet::new("App"),
        dotnet::new("App", ModuleKind::Dll),
        dotnet::new("App", ModuleKind::Console),
        dotnet::new("App", ModuleKind::Windows),
        dotnet::new("App", "dll"),
        dotnet::new("App", "console"),
        dotnet::new("App", "exe"),
        dotnet::new("App", "windows"),
    ] {
        let file = pe::PEFile::parse(module.write()?)?;
        let library = pe::file_characteristics_names(file.coff_header.characteristics).contains("FILE_DLL");
        let windowed = fmt::format("{}", file.optional_header).contains("subsystem: WindowsGui");
        io::println("{} {}", library, windowed);
    }
    Ok(())
}"#,
    );
    assert_eq!(
        printed,
        "true false\ntrue false\nfalse false\nfalse true\n\
         true false\nfalse false\nfalse false\nfalse true\n"
    );
    let error =
        common::error("use std::re::dotnet;\nfn main() { dotnet::new(\"App\", \"library\"); }");
    assert!(
        error.contains("library")
            && error.contains("\"dll\"")
            && error.contains("\"console\"")
            && error.contains("\"windows\""),
        "{error}"
    );
}

#[test]
fn how_a_call_dispatches_is_an_enum_value() {
    let printed = common::output(
        r#"use std::io;
use std::re::dotnet;
use std::re::dotnet::{CallKind, ConsoleMethod, ListTMethod};
fn main() -> Result<()> {
    let module = dotnet::new("App");
    let write_line = module.import_well_known_method(ConsoleMethod::WriteLineStr)?;
    let e = dotnet::il::emitter();
    e.ldstr("hi");
    e.call(write_line);
    e.ret();
    let body = e.finish();
    io::println("{} {}", body.at(0).unwrap().call_kind, body.at(1).unwrap().call_kind);
    io::println("{}", body.at(1).unwrap().call_kind == Some(CallKind::Static));
    io::println("{}", dotnet::well_known_call_kind(ListTMethod::Add) == CallKind::Virtual);
    Ok(())
}"#,
    );
    assert_eq!(printed, "None Some(CallKind::Static)\ntrue\ntrue\n");
}
