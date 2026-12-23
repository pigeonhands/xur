//! A module's top-level types, module references, static classes, delegates,
//! attribute queries, type/method/field imports, body loading, resources and
//! the general type and method constructors, from scripts.

mod common;

/// A script over a module `App` with a static class `App.Leaf`.
fn with_module(body: &str) -> String {
    common::output(&format!(
        r#"use std::io;
use std::re::dotnet;
fn ret_body() -> dotnet::MethodBody {{
    let e = dotnet::il::emitter();
    e.ldc_i4(1);
    e.ret();
    e.finish()
}}
fn main() -> Result<()> {{
    let sig = dotnet::sig;
    let module = dotnet::new("App");
    let leaf = dotnet::static_class(module, "App", "Leaf");
    leaf.add_method(dotnet::public_static_method("Get", sig::method_static(sig::int32(), []), ret_body()));
    module.add_type(leaf);
{body}
    Ok(())
}}"#
    ))
}

#[test]
fn a_module_lists_its_top_level_types_and_removes_one() {
    let printed = with_module(
        r#"    module.add_type(dotnet::static_class(module, "App", "Spare"));
    io::println("{}", module.types().map(|ty| ty.name()));
    io::println("{} {}", module.all_types().len(), module.types().len());
    let spare = module.find_type("App.Spare").unwrap();
    io::println("{}", module.remove_type(spare));
    io::println("{}", module.types().map(|ty| ty.name()));"#,
    );
    assert_eq!(
        printed,
        "[\"<Module>\", \"Leaf\", \"Spare\"]\n3 3\ntrue\n[\"<Module>\", \"Leaf\"]\n"
    );
}

#[test]
fn a_static_class_and_a_delegate_are_added_to_the_module() {
    let printed = with_module(
        r#"    let log = module.add_static_class("App", "Log")?;
    log.add_static_field("count", dotnet::sig::int32());
    let handler = module.add_delegate("App", "Handler", dotnet::sig::method_instance(dotnet::sig::void(), [dotnet::sig::int32()]))?;
    io::println("{} {}", log.full_name(), module.find_type("App.Log").is_some());
    io::println("{} {}", handler.is_delegate(), handler.find_method("Invoke").is_some());
    let back = dotnet::parse(module.write()?)?;
    io::println("{} {}", back.find_type("App.Log").is_some(), back.find_type("App.Handler").unwrap().is_delegate());"#,
    );
    assert_eq!(printed, "App.Log true\ntrue true\ntrue true\n");
}

#[test]
fn types_and_methods_are_found_by_their_attribute() {
    // An `[Obsolete]` on `App.Leaf`, applied with the corlib constructor.
    let printed = with_module(
        r#"    io::println("{}", module.types_with_attribute("System.ObsoleteAttribute").len());
    io::println("{}", module.methods_with_attribute("System.ObsoleteAttribute").len());
    io::println("{}", module.resolve_serialized_type("App.Leaf").map(|ty| ty.full_name()));
    io::println("{}", module.resolve_serialized_type("App.Missing").is_none());
    io::println("{}", module.module_refs().len());"#,
    );
    assert_eq!(printed, "0\n0\nSome(\"App.Leaf\")\ntrue\n0\n");
}

#[test]
fn a_type_method_and_field_are_imported() {
    let printed = with_module(
        r#"    module.add_assembly_ref(dotnet::WellKnownModule::SystemConsole);
    let console = module.import_type_from(dotnet::WellKnownModule::SystemConsole, "System.Console")?;
    let write = module.import_method_on(console, "WriteLine", dotnet::sig::method_static(dotnet::sig::void(), [dotnet::sig::string()]))?;
    io::println("{} {}", write.name(), write.declaring_type().map(|ty| ty.full_name()));
    let object = module.import_type("System.Object")?;
    io::println("{}", object.full_name());
    let leaf = module.find_type("App.Leaf").unwrap();
    let count = leaf.add_static_field("count", dotnet::sig::int32());
    let field = module.import_field_on(leaf.as_type_ref(), "count", dotnet::sig::int32())?;
    io::println("{}", field.name());"#,
    );
    assert_eq!(
        printed,
        "WriteLine Some(\"System.Console\")\nSystem.Object\ncount\n"
    );
}

#[test]
fn bodies_are_loaded_after_a_body_skipping_parse() {
    let printed = with_module(
        r#"    let image = module.write()?;
    let lazy = dotnet::parse_with(image, dotnet::load_options().skip_method_bodies(true))?;
    let get = lazy.find_method("App.Leaf", "Get").unwrap();
    io::println("{}", get.body().is_none());
    let read = lazy.load_all_bodies()?;
    io::println("{}", get.body().is_some());
    io::println("{}", read >= 1);"#,
    );
    assert_eq!(printed, "true\ntrue\ntrue\n");
}

#[test]
fn an_embedded_resource_is_added_read_and_removed() {
    let printed = with_module(
        r#"    module.add_embedded_resource("data.bin", b"\x01\x02\x03");
    module.add_embedded_resource("secret.bin", b"\xff", false);
    io::println("{}", module.resources().map(|resource| resource.name()));
    io::println("{} {}", module.find_resource("data.bin").unwrap().is_public(), module.find_resource("secret.bin").unwrap().is_public());
    let back = dotnet::parse(module.write()?)?;
    io::println("{}", back.embedded_resource("data.bin"));
    io::println("{}", back.find_resource("missing").is_none());
    io::println("{} {}", module.remove_resource("data.bin"), module.remove_resource("data.bin"));
    io::println("{}", module.resources().map(|resource| resource.name()));

    // Of two resources with one name, by name the first goes, and by entry
    // the one given.
    module.add_embedded_resource("twin", b"\x01");
    module.add_embedded_resource("twin", b"\x02");
    let second = module.resources()[2];
    io::println("{} {}", module.remove_resource_entry(second), module.remove_resource_entry(second));
    io::println("{} {}", module.resources().len(), module.embedded_resource("twin"));
    io::println("{} {}", module.remove_resource("twin"), module.find_resource("twin").is_none());"#,
    );
    assert_eq!(
        printed,
        "[\"data.bin\", \"secret.bin\"]\ntrue false\nSome(b\"\\x01\\x02\\x03\")\ntrue\ntrue false\n[\"secret.bin\"]\n\
         true false\n2 Some(b\"\\x01\")\ntrue true\n"
    );
}

#[test]
fn the_general_type_and_method_constructors_take_flags() {
    let printed = with_module(
        r#"    let marker = dotnet::type_def("App", "IMarker", dotnet::type_attributes(["Public", "Interface", "Abstract"])?, None);
    module.add_type(marker);
    io::println("{} {}", marker.is_interface(), marker.base_type().is_none());
    let leaf = module.find_type("App.Leaf").unwrap();
    let hidden = leaf.add_method(dotnet::method("Secret", dotnet::sig::method_static(dotnet::sig::void(), []), dotnet::method_flags(["Private", "Static"])?, ret_body()));
    io::println("{} {}", hidden.is_static(), hidden.is_public());
    let abstract_method = leaf.add_method(dotnet::method("Later", dotnet::sig::method_instance(dotnet::sig::void(), []), dotnet::method_flags(["Public", "Abstract", "Virtual"])?));
    io::println("{} {}", abstract_method.is_abstract(), abstract_method.body().is_none());"#,
    );
    assert_eq!(printed, "true true\ntrue false\ntrue true\n");
}
