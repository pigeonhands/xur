//! Building and taking apart type signatures: class/value-type/generic
//! instances, arrays, generic parameters, function pointers and custom
//! modifiers, and the readers over a `TypeSigDef`.

mod common;

#[test]
fn class_and_value_type_signatures_wrap_a_type() {
    let printed = common::output(
        r#"use std::io;
use std::re::dotnet;
fn main() -> Result<()> {
    let sig = dotnet::sig;
    let module = dotnet::new("App");
    let widget = dotnet::class(module, "App", "Widget");
    module.add_type(widget);
    let class = sig::class(widget);
    io::println("{} {}", class.kind(), class.type_ref().map(|ty| ty.full_name()));
    let object = module.corlib_type("System.Object")?;
    let value = sig::value_type(object);
    io::println("{}", value.kind());
    Ok(())
}"#,
    );
    assert_eq!(
        printed,
        "TypeSigKind::Class Some(\"App.Widget\")\nTypeSigKind::ValueType\n"
    );
}

#[test]
fn generic_instances_carry_their_arguments() {
    let printed = common::output(
        r#"use std::io;
use std::re::dotnet;
fn main() -> Result<()> {
    let sig = dotnet::sig;
    let module = dotnet::new("App");
    module.add_assembly_ref(dotnet::WellKnownModule::SystemRuntime);
    let list = module.import_type_from(dotnet::WellKnownModule::SystemRuntime, "System.Collections.Generic.List`1")?;
    let of_int = sig::generic_inst(list, [sig::int32()]);
    io::println("{}", of_int.kind());
    io::println("{}", of_int.generic_arguments().map(|arg| arg.is_void()));
    io::println("{}", of_int.generic_arguments()[0] == sig::int32());
    io::println("{}", of_int.element_type().map(|elem| elem.kind()));
    Ok(())
}"#,
    );
    assert_eq!(
        printed,
        "TypeSigKind::GenericInst\n[false]\ntrue\nSome(TypeSigKind::Class)\n"
    );
}

#[test]
fn arrays_generic_parameters_and_pointers_are_built_and_read() {
    let printed = common::output(
        r#"use std::io;
use std::re::dotnet;
fn main() -> Result<()> {
    let sig = dotnet::sig;
    let matrix = sig::array(sig::float64(), 2, [], []);
    io::println("{} {}", matrix.kind(), matrix.element_type() == Some(sig::float64()));
    let t = sig::var(0);
    let m = sig::mvar(1);
    io::println("{} {} {} {}", t.kind(), t.param_number(), m.kind(), m.param_number());
    let fp = sig::fn_ptr(sig::method_static(sig::void(), [sig::int32()]));
    io::println("{}", fp.kind());
    let p = sig::ptr(sig::int8());
    io::println("{} {}", p.kind(), p.element_type() == Some(sig::int8()));
    Ok(())
}"#,
    );
    assert_eq!(
        printed,
        "TypeSigKind::Array true\nTypeSigKind::Var Some(0) TypeSigKind::MVar Some(1)\nTypeSigKind::FnPtr\nTypeSigKind::Ptr true\n"
    );
}

#[test]
fn custom_modifiers_wrap_a_type_and_compare_equal() {
    let printed = common::output(
        r#"use std::io;
use std::re::dotnet;
fn main() -> Result<()> {
    let sig = dotnet::sig;
    let module = dotnet::new("App");
    let volatile = module.corlib_type(("System.Runtime.CompilerServices", "IsVolatile"))?;
    let required = sig::modreq(volatile, sig::int32());
    let optional = sig::modopt(volatile, sig::int32());
    io::println("{} {}", required.kind(), optional.kind());
    io::println("{}", required.element_type() == Some(sig::int32()));
    io::println("{} {}", sig::eq(sig::int32(), sig::int32()), sig::eq(sig::int32(), sig::int64()));
    io::println("{}", sig::int32() == sig::int32());
    Ok(())
}"#,
    );
    assert_eq!(
        printed,
        "TypeSigKind::Modified TypeSigKind::Modified\ntrue\ntrue false\ntrue\n"
    );
}
