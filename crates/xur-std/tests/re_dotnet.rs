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
fn released_dependencies_are_asked_for_again() {
    let printed = common::run_within(
        30,
        r#"use std::io;
use std::re::dotnet;
use std::re::dotnet::AssemblyLoadResult;
fn load(app: dotnet::Module, library: bytes) -> Result<()> {
    app.load_dependencies(|name| {
        if name == "DepAsm" {
            io::println("asked");
            AssemblyLoadResult::Loaded(dotnet::parse(library).unwrap())
        } else {
            AssemblyLoadResult::Ignore
        }
    })?;
    io::println("loaded");
    Ok(())
}
fn main() -> Result<()> {
    let library = dotnet::new("DepAsm", dotnet::ModuleKind::Dll).write()?;
    let app = dotnet::new("App", dotnet::ModuleKind::Dll);
    app.add_assembly_ref("DepAsm");
    load(app, library)?;
    // Already linked, so the resolver isn't asked.
    load(app, library)?;
    app.release_dependencies();
    load(app, library)
}"#,
    )
    .unwrap();
    assert_eq!(printed, "asked\nloaded\nloaded\nasked\nloaded\n");
}

#[test]
fn an_emitter_picks_the_indirect_instruction_for_the_pointee() {
    let printed = common::output(
        r#"use std::io;
use std::re::dotnet;
use std::re::dotnet::sig;
fn main() -> Result<()> {
    let e = dotnet::il::emitter();
    for ty in [sig::int32(), sig::float32(), sig::string()] {
        e.ldarg(0);
        e.ldarg(1);
        e.load_indirect(ty);
        e.store_indirect(ty);
    }
    e.ret();
    for i in e.finish().list() { io::println("{}", i.opcode); }
    Ok(())
}"#,
    );
    let indirect: Vec<&str> = printed.lines().filter(|op| op.contains("ind")).collect();
    assert_eq!(
        indirect,
        [
            "ldind.i4",
            "stind.i4",
            "ldind.r4",
            "stind.r4",
            "ldind.ref",
            "stind.ref"
        ],
        "{printed}"
    );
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

/// A script over a module `App` with a class `App.Widget` that has a static
/// method `Get`, an instance field `count`, a property `Count` and an event
/// `Changed`.
fn with_widget(body: &str) -> String {
    common::output(&format!(
        r#"use std::io;
use std::re::dotnet;
fn get_body() -> dotnet::MethodBody {{
    let e = dotnet::il::emitter();
    e.ldc_i4(1);
    e.ret();
    e.finish()
}}
fn main() -> Result<()> {{
    let sig = dotnet::sig;
    let module = dotnet::new("App");
    let widget = dotnet::class(module, "App", "Widget");
    module.add_type(widget);
    let get = widget.add_method(dotnet::public_static_method("Get", sig::method_static(sig::int32(), []), get_body()));
    let count = widget.add_field("count", sig::int32());
    let property = widget.add_property(dotnet::property("Count", sig::int32(), get));
    let changed = widget.add_event(dotnet::event("Changed", widget.base_type().unwrap(), get, get));
{body}
    Ok(())
}}"#
    ))
}

#[test]
fn a_type_definition_is_renamed_and_its_flags_and_base_set() {
    let printed = with_widget(
        r#"    widget.set_name("Gadget");
    widget.set_namespace("App.Parts");
    io::println("{} {}", widget.namespace(), widget.name());
    io::println("{}", module.find_type("App.Parts.Gadget").is_some());
    let flags = widget.flags();
    widget.set_flags(flags | dotnet::type_attributes(["Sealed"])?);
    io::println("{}", dotnet::type_attributes_names(widget.flags()).contains("Sealed"));
    let base = widget.base_type();
    widget.set_base_type(None);
    io::println("{}", widget.base_type().is_none());
    widget.set_base_type(base);
    io::println("{}", widget.base_type().unwrap().full_name());
    // A copy can join the module it was copied in once it has its own name.
    let copy = widget.deep_clone();
    copy.set_name("Gizmo");
    module.add_type(copy);
    let back = dotnet::parse(module.write()?)?;
    io::println("{} {}", back.find_type("App.Parts.Gadget").is_some(), back.find_type("App.Parts.Gizmo").is_some());"#,
    );
    assert_eq!(
        printed,
        "App.Parts Gadget\ntrue\ntrue\ntrue\nSystem.Object\ntrue true\n"
    );
}

#[test]
fn members_are_removed_from_a_type_and_a_type_from_its_module() {
    let printed = with_widget(
        r#"    io::println("{} {}", get.declaring_type().unwrap().name(), count.declaring_type().unwrap().name());
    io::println("{} {}", widget.remove_method(get), widget.remove_method(get));
    io::println("{} {}", widget.remove_field(count), widget.remove_field(count));
    io::println("{} {}", widget.methods().len(), widget.fields().len());
    io::println("{}", get.declaring_type().is_none());
    io::println("{} {}", module.remove_type(widget), module.remove_type(widget));
    io::println("{}", module.find_type("App.Widget").is_none());"#,
    );
    assert_eq!(
        printed,
        "Widget Widget\ntrue false\ntrue false\n0 0\ntrue\ntrue false\ntrue\n"
    );
}

#[test]
fn a_method_is_renamed_and_its_flags_signature_and_parameters_set() {
    let printed = with_widget(
        r#"    get.set_name("Fetch");
    io::println("{}", get.name());
    get.set_flags(dotnet::method_flags(["Assem", "Static"])?);
    io::println("{} {}", get.is_public(), get.is_static());
    get.set_flags(get.flags() | dotnet::method_flags(["Final"])?);
    io::println("{}", dotnet::method_flags_names(get.flags()).contains("Final"));
    get.set_impl_flags(dotnet::method_impl_flags(["NoInlining"])?);
    io::println("{}", dotnet::method_impl_flags_names(get.impl_flags()));
    get.set_signature(sig::method_static(sig::int64(), [sig::string()]));
    io::println("{}", get.return_type());
    let value = get.add_param(1, "value");
    value.set_name("text");
    value.set_sequence(1);
    value.set_flags(dotnet::param_flags(["In"])?);
    io::println("{} {} {}", get.params(), value.sequence(), dotnet::param_flags_names(value.flags()));"#,
    );
    assert_eq!(
        printed,
        "Fetch\nfalse true\ntrue\n[\"NoInlining\"]\nPrimitive(I8)\n[\"text\"] 1 [\"In\"]\n"
    );
}

#[test]
fn a_field_is_renamed_and_its_flags_and_type_set() {
    let printed = with_widget(
        r#"    count.set_name("total");
    count.set_signature(sig::int64());
    io::println("{} {} {}", count.name(), count.field_type(), count.is_static());
    count.set_flags(count.flags() | dotnet::field_flags(["Static"])?);
    io::println("{} {}", count.is_static(), dotnet::field_flags_names(count.flags()).contains("Static"));"#,
    );
    assert_eq!(printed, "total Primitive(I8) false\ntrue true\n");
}

#[test]
fn a_property_and_an_event_are_renamed_and_their_accessors_set() {
    let printed = with_widget(
        r#"    property.set_name("Total");
    property.set_flags(dotnet::property_flags(["SpecialName"])?);
    property.set_setter(Some(get));
    property.set_getter(None);
    io::println("{} {} {} {}", property.name(), dotnet::property_flags_names(property.flags()), property.getter().is_none(), property.setter().unwrap().name());
    changed.set_name("Moved");
    changed.set_flags(dotnet::event_flags(["SpecialName"])?);
    changed.set_add(None);
    changed.set_remove(None);
    changed.set_fire(Some(get));
    changed.set_event_type(None);
    io::println("{} {} {} {} {} {}", changed.name(), dotnet::event_flags_names(changed.flags()), changed.add().is_none(), changed.remove().is_none(), changed.fire().unwrap().name(), changed.event_type().is_none());"#,
    );
    assert_eq!(
        printed,
        "Total [\"SpecialName\"] true Get\nMoved [\"SpecialName\"] true true Get true\n"
    );
}

#[test]
fn a_module_reports_its_kind_names_and_entry_point() {
    let printed = with_widget(
        r#"    io::println("{} {}", module.kind(), dotnet::new("Tool", dotnet::ModuleKind::Console).kind());
    io::println("{}", module.assembly_name());
    module.set_assembly_name("Renamed");
    io::println("{}", module.assembly_name());
    io::println("{}", module.entry_point().is_none());
    module.set_entry_point(get);
    io::println("{}", module.entry_point().unwrap().name());
    module.set_runtime_version("v2.0.50727");
    io::println("{}", module.runtime_version());
    io::println("{}", module.types().len() == module.all_types().len());"#,
    );
    assert_eq!(
        printed,
        "ModuleKind::Dll ModuleKind::Console\nApp\nRenamed\ntrue\nGet\nv2.0.50727\ntrue\n"
    );
}

#[test]
fn an_emitter_loads_a_float32_a_field_address_and_calls_through_a_pointer() {
    let printed = with_widget(
        r#"    let e = dotnet::il::emitter();
    e.ldc_r4(1.5);
    e.pop();
    e.ldarg(0);
    e.ldflda(count);
    e.pop();
    e.ldc_i4(7);
    e.ldc_i4(0);
    e.calli(sig::method_native(sig::int32(), [sig::int32()]));
    e.ret();
    for line in e.finish().instructions() { io::println("{}", line); }"#,
    );
    assert!(printed.contains("ldc.r4 1.5\n"), "{printed}");
    assert!(
        printed.contains("ldflda int32 App.Widget::count\n"),
        "{printed}"
    );
    assert!(printed.contains("calli "), "{printed}");
}

#[test]
fn a_method_body_reports_and_sets_its_header() {
    let printed = with_widget(
        r#"    let e = dotnet::il::emitter();
    let total = e.declare_local(sig::int64());
    e.ldc_i4(1);
    e.ret();
    let body = e.finish();
    io::println("{} {}", body.init_locals(), body.locals());
    body.set_init_locals(false);
    get.set_body(body);
    // The stack depth is worked out when the module is written.
    let written = dotnet::parse(module.write()?)?.find_type("App.Widget").unwrap().methods()[0].body().unwrap();
    io::println("{} {} {}", written.max_stack(), written.init_locals(), written.locals().len());"#,
    );
    assert_eq!(printed, "true [Primitive(I8)]\n1 false 1\n");
}

#[test]
fn signatures_are_built_and_taken_apart() {
    let printed = with_widget(
        r#"    let native = sig::method_native(sig::void(), [sig::ptr(sig::uint8()), sig::typed_reference()]);
    io::println("{} {} {}", native.ret().is_void(), native.params().len(), native.has_this());
    io::println("{} {}", native.params(), sig::int32().is_void());
    io::println("{}", sig::method_instance(sig::int32(), []).has_this());"#,
    );
    assert_eq!(
        printed,
        "true 2 false\n[Ptr(Primitive(U1)), Primitive(TypedByRef)] false\ntrue\n"
    );
}

#[test]
fn a_branch_to_a_replaced_instruction_reaches_the_replacement() {
    let printed = common::output(
        r#"use std::io;
use std::re::dotnet;
use std::re::dotnet::OpCode;
fn main() -> Result<()> {
    let e = dotnet::il::emitter();
    let target = e.label();
    e.branch(OpCode::Br, target);
    e.mark(target);
    e.op(OpCode::Nop);
    e.op(OpCode::Nop);
    e.ret();
    let body = e.finish();
    let replacement = dotnet::il::emitter();
    replacement.ldnull();
    replacement.pop();
    body.replace(1, 2, replacement.finish())?;
    let list = body.list();
    io::println("{} {}", list.len(), list[1].opcode);
    io::println("{}", list[0].target == Some(list[1].offset));
    // With nothing to put in its place, the branch goes to what follows.
    body.replace(1, 2, dotnet::il::emitter().finish())?;
    let list = body.list();
    io::println("{} {}", list.len(), list[0].target == Some(list[1].offset));
    Ok(())
}"#,
    );
    assert_eq!(printed, "4 ldnull\ntrue\n2 true\n");
}

#[test]
fn offsets_and_instruction_at_offset_agree_on_a_branch_too_far_for_its_short_form() {
    let printed = common::output(
        r#"use std::io;
use std::re::dotnet;
use std::re::dotnet::OpCode;
fn main() -> Result<()> {
    let e = dotnet::il::emitter();
    let end = e.label();
    e.branch(OpCode::Br_S, end);
    let i = 0;
    while i < 200 { e.op(OpCode::Nop); i += 1; }
    e.mark(end);
    e.ret();
    let body = e.finish();
    let offsets = body.offsets();
    let agree = true;
    let index = 0;
    while index < body.size() {
        if body.instruction_at_offset(offsets[index]) != Some(index) { agree = false; }
        index += 1;
    }
    // The branch is written in its long form: five bytes, and 200 one-byte
    // instructions before the last, with the body's size after them all.
    io::println("{} {} {}", agree, offsets[1], offsets[body.size()]);
    Ok(())
}"#,
    );
    assert_eq!(printed, "true 5 206\n");
}

#[test]
fn a_type_added_to_a_module_is_the_declaring_type_of_what_it_lists() {
    let printed = common::output(&format!(
        r#"use std::io;
use std::re::dotnet;
{TYPES_MODULE}
fn main() {{
    let module = build();
    let leaf = module.find_type("App.Leaf").unwrap();
    let copy = leaf.deep_clone();
    copy.set_name("Copy");
    module.add_type(copy);
    let get = copy.find_method("Get").unwrap();
    io::println("{{}}", get.declaring_type().map(|ty| ty.name()));
    io::println("{{}}", copy.find_field("count").unwrap().declaring_type().map(|ty| ty.name()));
}}"#
    ));
    assert_eq!(printed, "Some(\"Copy\")\nSome(\"Copy\")\n");
}

#[test]
fn add_assembly_ref_gives_the_reference_it_added_or_found() {
    let printed = common::output(
        r#"use std::io;
use std::re::dotnet;
fn main() {
    let module = dotnet::new("App");
    let before = module.assembly_refs().len();
    let reference = module.add_assembly_ref(("Helper", (1, 2, 3, 4)));
    io::println("{} {}", reference.name(), reference.version());
    let again = module.add_assembly_ref("Helper");
    io::println("{}", module.assembly_refs().len() - before);
    again.set_version(2, 0, 0, 0);
    io::println("{}", module.find_assembly_ref("Helper").unwrap().version().major);
    io::println("{}", module.find_assembly_ref("Missing").is_none());
}"#,
    );
    assert_eq!(printed, "Helper 1.2.3.4\n1\n2\ntrue\n");
}

#[test]
fn flags_are_read_with_the_width_they_are_set_with() {
    let tree = xur_runtime::doc::dump(&xur_std::registry(), &["std::test"]);
    let mut checked = 0;
    for module in tree
        .modules
        .iter()
        .filter(|module| module.path.starts_with("std::re::dotnet"))
    {
        for ty in &module.types {
            let read = ty.methods.iter().find(|method| method.name == "flags");
            let set = ty.methods.iter().find(|method| method.name == "set_flags");
            let (Some(read), Some(set)) = (read, set) else {
                continue;
            };
            assert_eq!(read.ret, set.params[0].ty, "{}::{}", module.path, ty.name);
            checked += 1;
        }
    }
    assert!(checked >= 6, "{checked}");
}

#[test]
fn equal_signatures_are_equal_wherever_they_are_held() {
    let printed = common::output(
        r#"use std::io;
use std::re::dotnet;
fn main() {
    let sig = dotnet::sig;
    io::println("{} {}", sig::int32() == sig::int32(), sig::int32() == sig::int64());
    io::println("{} {}", [sig::sz_array(sig::string())] == [sig::sz_array(sig::string())], [sig::int32()] == [sig::int64()]);
    io::println("{}", Some(sig::object()) == Some(sig::object()));
    io::println("{}", (sig::int32(), 1) == (sig::int32(), 1));
    let a = sig::method_static(sig::void(), [sig::int32()]);
    let b = sig::method_static(sig::void(), [sig::int32()]);
    io::println("{} {}", a == b, a.params() == b.params());
    io::println("{}", a == sig::method_instance(sig::void(), [sig::int32()]));
}"#,
    );
    assert_eq!(
        printed,
        "true false\ntrue false\ntrue\ntrue\ntrue true\nfalse\n"
    );
}

#[test]
fn an_instruction_is_formatted_with_branch_targets_by_offset_or_index() {
    let printed = common::output(
        r#"use std::io;
use std::re::dotnet;
use std::re::dotnet::OpCode;
use std::re::dotnet::il::{BranchTargetStyle, InstructionFormat};
fn main() -> Result<()> {
    let e = dotnet::il::emitter();
    let done = e.label();
    e.ldarg(0);
    e.branch(OpCode::Brfalse_S, done);
    e.ldc_i4(1000);
    e.pop();
    e.mark(done);
    e.ret();
    let body = e.finish();
    let by_offset = InstructionFormat { branch_targets: BranchTargetStyle::IlOffset };
    let by_index = InstructionFormat { branch_targets: BranchTargetStyle::Index };
    io::println("{} | {}", body.format_instruction(1, by_offset).unwrap(), body.format_instruction(1, by_index).unwrap());
    io::println("{} | {}", body.format_operand(1, by_offset).unwrap(), body.format_operand(1, by_index).unwrap());
    io::println("{} {} {}", body.format_operand(2, by_index), body.format_operand(4, by_index), body.format_instruction(5, by_index));

    // The listing and the instructions are the same text.
    io::println("{}", body.instructions());
    io::println("{}", body.at(1).unwrap().operand == body.format_operand(1, by_offset).unwrap());
    Ok(())
}"#,
    );
    assert_eq!(
        printed,
        "brfalse.s IL_0009 | brfalse.s @4\nIL_0009 | @4\nSome(\"1000\") Some(\"\") None\n\
         [\"IL_0000: ldarg.0\", \"IL_0001: brfalse.s IL_0009\", \"IL_0003: ldc.i4 1000\", \"IL_0008: pop\", \"IL_0009: ret\"]\n\
         true\n"
    );
}

#[test]
fn written_offsets_count_the_branches_writing_widens() {
    let printed = common::output(
        r#"use std::io;
use std::re::dotnet;
use std::re::dotnet::OpCode;
fn main() -> Result<()> {
    // A short branch over 200 one-byte instructions is out of its reach,
    // so it is written in its long form: five bytes, not two.
    let e = dotnet::il::emitter();
    let end = e.label();
    e.branch(OpCode::Br_S, end);
    for _ in 0..200 {
        e.op(OpCode::Nop);
    }
    e.mark(end);
    e.ret();
    let body = e.finish();

    let written = body.written_il_offsets()?;
    io::println("{} {} {}", written.instruction_offsets.len(), written.instruction_offsets[1], written.code_size);
    io::println("{} {} {}", written.offset_of(201), written.offset_of(202), written.offset_of(203));
    io::println("{} {} {}", written.instruction_at(5), written.instruction_at(3), written.instruction_at(written.code_size));
    io::println("{} {}", written.label_at(written.code_size), written.label_at(3));

    // Everything that names an offset agrees with them.
    let offsets = body.offsets();
    io::println("{} {}", offsets[1] == written.instruction_offsets[1], offsets[202] == written.code_size);
    io::println("{} {}", body.at(201).unwrap().offset, body.instructions()[0]);
    io::println("{}", body.instruction_at_offset(5));
    let cfg = body.cfg()?;
    io::println("{}", cfg.blocks[1].instructions[0].offset);
    Ok(())
}"#,
    );
    assert_eq!(
        printed,
        "202 5 206\nSome(205) Some(206) None\nSome(1) None None\nSome(202) None\n\
         true true\n205 IL_0000: br IL_00cd\nSome(1)\n5\n"
    );
}

#[test]
fn special_names_call_kinds_and_runtimes_are_enum_values() {
    let printed = common::output(
        r#"use std::io;
use std::re::dotnet;
use std::re::dotnet::{CallKind, ConsoleMethod, FieldSpecialName, MethodSpecialName, TargetRuntime};
fn main() -> Result<()> {
    let sig = dotnet::sig;
    let module = dotnet::new("App", dotnet::ModuleKind::Dll, TargetRuntime::NetFramework);
    io::println("{} {}", module.target_runtime(), module.assembly_refs().map(|reference| reference.name()));
    io::println("{}", dotnet::new("Default").target_runtime());
    io::println("{}", dotnet::new("Core", "dll", TargetRuntime::NetCoreImplementation(8)).target_runtime());

    let widget = dotnet::class(module, "App", "Widget");
    module.add_type(widget);
    let body = { let e = dotnet::il::emitter(); e.ret(); e.finish() };
    let ctor = widget.add_method(dotnet::constructor([], body));
    let plain = widget.add_method(dotnet::public_static_method("Run", sig::method_static(sig::void(), []), body));
    match ctor.special_name() {
        Some(MethodSpecialName::Ctor) => io::println("a constructor, named {}", MethodSpecialName::Ctor.name()),
        Some(MethodSpecialName::Cctor) => io::println("a type initializer"),
        None => io::println("ordinary"),
    }
    io::println("{} {}", plain.special_name(), MethodSpecialName::Cctor.name());
    let value = widget.add_field("value__", sig::int32());
    io::println("{} {} {}", value.special_name(), widget.add_field("other", sig::int32()).special_name(), FieldSpecialName::Value.name());

    io::println("{}", dotnet::well_known_call_kind(ConsoleMethod::WriteLineStr) == CallKind::Static);
    let call = { let e = dotnet::il::emitter(); e.call(plain.member_token()); e.ret(); e.finish() };
    io::println("{} {}", call.at(0).unwrap().call_kind, call.at(1).unwrap().call_kind);
    Ok(())
}"#,
    );
    assert_eq!(
        printed,
        "Some(TargetRuntime::NetFramework) [\"mscorlib\"]\nSome(TargetRuntime::NetCore(9))\n\
         Some(TargetRuntime::NetCoreImplementation(8))\n\
         a constructor, named .ctor\nNone .cctor\n\
         Some(FieldSpecialName::Value) None value__\ntrue\nSome(CallKind::Static) None\n"
    );
}

#[test]
fn binding_flags_and_exception_constructors_are_named() {
    let printed = common::output(
        r#"use std::io;
use std::re::dotnet;
use std::re::dotnet::{BindingFlags, ExceptionConstructor, ExceptionConstructorKind};
fn main() -> Result<()> {
    let flags = BindingFlags::PUBLIC | BindingFlags::STATIC;
    io::println("{} {}", flags, dotnet::binding_flags_names(flags));
    io::println("{} {}", dotnet::binding_flags(["INSTANCE", "NON_PUBLIC"])?, dotnet::binding_flags_names(BindingFlags::INSTANCE));
    io::println("{}", dotnet::binding_flags(["NOPE"]).is_err());

    let made = ExceptionConstructor::from_method(dotnet::ArgumentExceptionMethod::NewMessage).unwrap();
    io::println("{} {}", made.kind, made.kind == ExceptionConstructorKind::NewMessage);
    io::println("{}", made.method() == Some(dotnet::WellKnownMethod::ArgumentException(dotnet::ArgumentExceptionMethod::NewMessage)));
    io::println("{}", ExceptionConstructor::from_method(dotnet::ConsoleMethod::WriteLineStr));
    Ok(())
}"#,
    );
    assert_eq!(
        printed,
        "24 [\"STATIC\", \"PUBLIC\"]\n36 [\"INSTANCE\"]\ntrue\n\
         ExceptionConstructorKind::NewMessage true\ntrue\nNone\n"
    );
}
