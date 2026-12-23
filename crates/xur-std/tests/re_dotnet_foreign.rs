//! Importing a type, signature, method or field from one loaded module into
//! another.

mod common;

#[test]
fn a_type_and_its_members_import_from_another_module() {
    let printed = common::output(
        r#"use std::io;
use std::re::dotnet;
fn main() -> Result<()> {
    let sig = dotnet::sig;
    // A source module with App.Widget: a static field and a static method.
    let source = dotnet::new("Lib");
    let widget = dotnet::static_class(source, "App", "Widget");
    let count = widget.add_static_field("count", sig::int32());
    let body = { let e = dotnet::il::emitter(); e.ldc_i4(1); e.ret(); e.finish() };
    let bump = widget.add_method(dotnet::public_static_method("Bump", sig::method_static(sig::int32(), []), body));
    source.add_type(widget);

    let target = dotnet::new("App");
    let imported = target.import_foreign_type(widget, source)?;
    io::println("{}", imported.full_name());
    let method_ref = target.import_foreign_method(bump, source)?;
    io::println("{}", method_ref);
    let field_ref = target.import_foreign_field(count, source)?;
    io::println("{}", field_ref);
    let imported_sig = target.import_foreign_signature(sig::class(widget), source)?;
    io::println("{}", imported_sig.kind());
    Ok(())
}"#,
    );
    assert_eq!(
        printed,
        "App.Widget\nApp.Widget::Bump\nApp.Widget::count\nTypeSigKind::Class\n"
    );
}

#[test]
fn a_module_cannot_import_from_itself() {
    let printed = common::output(
        r#"use std::io;
use std::re::dotnet;
fn main() -> Result<()> {
    let module = dotnet::new("App");
    let widget = dotnet::static_class(module, "App", "Widget");
    module.add_type(widget);
    let result = module.import_foreign_type(widget, module);
    io::println("{}", result.is_err());
    Ok(())
}"#,
    );
    assert_eq!(printed, "true\n");
}
