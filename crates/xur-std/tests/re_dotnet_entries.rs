//! The parts of a module's definitions beyond names and flags: nesting,
//! interfaces, layout, generic parameters, P/Invoke maps, field data and
//! attributes, read and set from scripts.

mod common;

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
fn a_type_is_nested_in_another_and_found_by_its_path() {
    let printed = with_widget(
        r#"    let part = dotnet::class(module, "", "Part");
    part.set_flags(dotnet::type_attributes(["NestedPublic"])?);
    part.add_method(dotnet::public_static_method("Make", sig::method_static(sig::int32(), []), get_body()));
    let screw = dotnet::class(module, "", "Screw");
    screw.set_flags(dotnet::type_attributes(["NestedPublic"])?);
    io::println("{}", widget.add_nested_type(part).name());
    part.add_nested_type(screw);
    io::println("{} {}", part.declaring_type().map(|ty| ty.name()), part.find_method("Make").unwrap().declaring_type().map(|ty| ty.name()));
    io::println("{} {}", widget.find_nested_type_path(["Part", "Screw"]).map(|ty| ty.name()), widget.find_nested_type_path(["Screw"]).is_none());
    io::println("{} {}", screw.is_same_or_nested_in(widget), widget.is_same_or_nested_in(screw));
    let back = dotnet::parse(module.write()?)?;
    io::println("{}", back.find_type("App.Widget").unwrap().find_nested_type_path(["Part", "Screw"]).unwrap().full_name());"#,
    );
    assert_eq!(
        printed,
        "Part\nSome(\"Widget\") Some(\"Part\")\nSome(\"Screw\") true\ntrue false\nApp.Widget/Part/Screw\n"
    );
}

#[test]
fn a_type_declares_interfaces_and_an_explicit_layout() {
    let printed = with_widget(
        r#"    let disposable = module.corlib_type("System.IDisposable")?;
    let marker = dotnet::class(module, "App", "IMarker");
    marker.set_flags(dotnet::type_attributes(["Public", "Interface", "Abstract"])?);
    marker.set_base_type(None);
    module.add_type(marker);
    widget.add_interface(disposable);
    widget.add_interface(marker);
    io::println("{}", widget.interfaces().map(|interface| interface.full_name()));
    io::println("{} {}", widget.remove_interface(disposable), widget.remove_interface(disposable));
    io::println("{}", widget.class_layout().is_none());
    widget.set_class_layout(4, 32);
    let back = dotnet::parse(module.write()?)?;
    let read = back.find_type("App.Widget").unwrap();
    let layout = read.class_layout().unwrap();
    io::println("{} {} {}", layout.packing_size, layout.class_size, read.interfaces().map(|interface| interface.full_name()));
    widget.clear_class_layout();
    io::println("{}", widget.class_layout().is_none());
    io::println("{} {}", marker.as_type_ref().full_name(), widget.is_family_of(marker));
    io::println("{}", widget.base_types_of_instance([]).len());"#,
    );
    assert_eq!(
        printed,
        "[\"System.IDisposable\", \"App.IMarker\"]\ntrue false\ntrue\n4 32 [\"App.IMarker\"]\ntrue\nApp.IMarker false\n0\n"
    );
}

#[test]
fn a_pinvoke_map_is_read_set_and_cleared() {
    let printed = with_widget(
        r#"    let kernel = module.add_module_ref("kernel32");
    io::println("{}", kernel.name());
    let sleep = widget.add_method(dotnet::pinvoke_method("Sleep", sig::method_static(sig::void(), [sig::uint32()]), kernel, "Sleep"));
    let import = sleep.impl_map().unwrap();
    io::println("{} {}", import.import_name, import.scope.name());
    let flags = dotnet::pinvoke_map_flags(["NoMangle", "CharSetUnicode"])?;
    sleep.set_impl_map(module.add_module_ref("user32"), "SleepEx", flags);
    let back = dotnet::parse(module.write()?)?;
    let import = back.find_method("App.Widget", "Sleep").unwrap().impl_map().unwrap();
    io::println("{} {} {}", import.import_name, import.scope.name(), dotnet::pinvoke_map_flags_names(import.flags));
    sleep.set_impl_map(kernel, "Sleep");
    io::println("{}", sleep.impl_map().unwrap().flags);
    sleep.clear_impl_map();
    io::println("{} {}", sleep.impl_map().is_none(), get.impl_map().is_none());"#,
    );
    assert_eq!(
        printed,
        "kernel32\nSleep kernel32\nSleepEx user32 [\"NoMangle\", \"CharSetUnicode\"]\n0\ntrue true\n"
    );
}

#[test]
fn a_field_has_an_offset_and_initial_data() {
    let printed = with_widget(
        r#"    io::println("{} {}", count.offset(), count.initial_value());
    widget.set_flags(dotnet::type_attributes(["Public", "ExplicitLayout"])?);
    count.set_offset(Some(8));
    let data = widget.add_static_field("data", sig::int32());
    data.set_flags(data.flags() | dotnet::field_flags(["HasFieldRVA"])?);
    data.set_initial_value(Some(b"\x01\x02\x03\x04"));
    let back = dotnet::parse(module.write()?)?;
    io::println("{}", back.find_field("App.Widget", "count").unwrap().offset());
    io::println("{}", back.find_field("App.Widget", "data").unwrap().initial_value());
    count.set_offset(None);
    data.set_initial_value(None);
    io::println("{} {}", count.offset(), data.initial_value());
    io::println("{} {}", count.is_externally_visible(), get.is_externally_visible());"#,
    );
    assert_eq!(
        printed,
        "None None\nSome(8)\nSome(b\"\\x01\\x02\\x03\\x04\")\nNone None\ntrue true\n"
    );
}

#[test]
fn a_property_reports_and_changes_its_type() {
    let printed = with_widget(
        r#"    io::println("{}", property.property_type() == sig::int32());
    property.set_property_type(sig::int64());
    io::println("{}", property.property_type() == sig::int64());
    io::println("{}", get.param(1).is_none());
    get.add_param(1, "value");
    io::println("{}", get.param(1).map(|param| param.name()));"#,
    );
    assert_eq!(printed, "true\ntrue\ntrue\nSome(\"value\")\n");
}

#[test]
fn generic_parameters_are_added_named_and_constrained() {
    let printed = with_widget(
        r#"    let key = widget.add_generic_param("TKey");
    let value = widget.add_generic_param("TValue");
    io::println("{} {}", widget.generic_params().map(|param| param.name()), value.number());
    value.set_name("TItem");
    value.set_flags(dotnet::generic_param_flags(["ReferenceTypeConstraint"])?);
    value.add_constraint(module.corlib_type("System.IDisposable")?);
    key.add_constraint(widget);
    let of_method = get.add_generic_param("T");
    io::println("{} {}", get.generic_params().len(), of_method.number());
    widget.set_name("Widget`2");
    let back = dotnet::parse(module.write()?)?;
    let read = back.find_type("App.Widget`2").unwrap().generic_params();
    io::println("{} {}", read.map(|param| param.name()), dotnet::generic_param_flags_names(read[1].flags()));
    io::println("{} {}", read[1].constraints().map(|constraint| constraint.full_name()), read[0].constraints().len());
    value.set_number(1);
    io::println("{} {}", value.number(), value.custom_attributes().len());"#,
    );
    assert_eq!(
        printed,
        "[\"TKey\", \"TValue\"] 1\n1 0\n[\"TKey\", \"TItem\"] [\"ReferenceTypeConstraint\"]\n[\"System.IDisposable\"] 1\n1 0\n"
    );
}

#[test]
fn every_definition_reads_its_custom_attributes() {
    let printed = with_widget(
        r#"    let param = get.add_param(1, "value");
    io::println("{} {} {}", property.custom_attributes().len(), changed.custom_attributes().len(), param.custom_attributes().len());
    let obsolete = "System.ObsoleteAttribute";
    io::println("{} {} {} {} {} {}", widget.has_attribute(obsolete), get.has_attribute(obsolete), count.has_attribute(obsolete),
        property.has_attribute(obsolete), changed.has_attribute(obsolete), param.has_attribute(obsolete));"#,
    );
    assert_eq!(printed, "0 0 0\nfalse false false false false false\n");
}

#[test]
fn a_constant_is_built_set_read_back_and_cleared() {
    let printed = with_widget(
        r#"    let limit = widget.add_field("Limit", sig::int32());
    io::println("{} {}", limit.constant(), dotnet::field_flags_names(limit.flags()).contains("HasDefault"));
    limit.set_constant(Some(dotnet::Constant::new(dotnet::ConstantValue::I4(100))));
    io::println("{} {}", limit.constant(), dotnet::field_flags_names(limit.flags()).contains("HasDefault"));
    let raw = limit.raw_constant().unwrap();
    io::println("{} {} {} {}", raw.element_type, raw.value, raw.as_i64(), raw.as_string());

    let title = widget.add_field("Title", sig::string());
    title.set_constant(Some(dotnet::ConstantValue::String("héllo").encode()));
    let value = dotnet::ConstantValue::U8(7);
    let step = get.add_param(1, "step");
    step.set_constant(Some(dotnet::Constant::null()));
    property.set_constant(Some(dotnet::Constant::char("x").unwrap()));

    let back = dotnet::parse(module.write()?)?.find_type("App.Widget").unwrap();
    io::println("{} {}", back.find_field("Limit").unwrap().constant(), back.find_field("Title").unwrap().constant());
    let read = back.find_field("Title").unwrap().raw_constant().unwrap();
    io::println("{} {} {}", read.as_string(), read.utf16_units(), read.decode());
    io::println("{} {}", back.find_method("Get").unwrap().parameters()[0].constant(), back.properties()[0].constant());
    io::println("{} {}", back.find_field("Limit").unwrap().raw_constant().unwrap().utf16_units(), value.element_type());
    io::println("{} {} {}", value.as_i64(), value.as_string(), value.encode().value);

    // A string .NET allows and a script string cannot hold: an unpaired
    // surrogate keeps its exact units.
    let lone = dotnet::Constant::from_utf16([0x41, 0xd800]);
    io::println("{} {}", lone.utf16_units(), lone.element_type);
    io::println("{} {}", dotnet::Constant::char("😀"), dotnet::ConstantValue::char("A"));

    limit.set_constant(None);
    io::println("{} {} {}", limit.constant(), limit.raw_constant(), dotnet::field_flags_names(limit.flags()).contains("HasDefault"));"#,
    );
    assert_eq!(
        printed,
        "None false\nSome(ConstantValue::I4(100)) true\n\
         ElementType::I4 b\"d\\x00\\x00\\x00\" Some(100) None\n\
         Some(ConstantValue::I4(100)) Some(ConstantValue::String(\"héllo\"))\n\
         Some(\"héllo\") Some([104, 233, 108, 108, 111]) Some(ConstantValue::String(\"héllo\"))\n\
         Some(ConstantValue::Null) Some(ConstantValue::Char(120))\n\
         None ElementType::U8\n\
         Some(7) None b\"\\x07\\x00\\x00\\x00\\x00\\x00\\x00\\x00\"\n\
         Some([65, 55296]) ElementType::String\n\
         None Some(ConstantValue::Char(65))\n\
         None None false\n"
    );
}

#[test]
fn accessibility_is_set_on_methods_fields_and_types() {
    let printed = with_widget(
        r#"    io::println("{} {} {}", get.accessibility(), count.accessibility(), widget.accessibility());
    get.set_accessibility(dotnet::MemberAccessibility::Assembly);
    count.set_accessibility(dotnet::MemberAccessibility::Family);
    io::println("{} {} {}", get.accessibility(), get.is_static(), count.accessibility());

    // A top-level type is public or internal; only a nested one is private.
    io::println("{}", widget.set_accessibility(dotnet::MemberAccessibility::Private).is_err());
    widget.set_accessibility(dotnet::MemberAccessibility::Assembly)?;
    let part = dotnet::class(module, "", "Part");
    widget.add_nested_type(part);
    part.set_flags(dotnet::type_attributes(["NestedPublic"])?);
    part.set_accessibility(dotnet::MemberAccessibility::Private)?;
    io::println("{} {}", widget.accessibility(), part.accessibility());
    io::println("{}", dotnet::type_attributes_names(part.flags()).contains("NestedPrivate"));

    let back = dotnet::parse(module.write()?)?.find_type("App.Widget").unwrap();
    io::println("{} {}", back.accessibility(), back.find_method("Get").unwrap().accessibility());
    io::println("{} {}", back.find_field("count").unwrap().accessibility(), back.find_nested_type_path(["Part"]).unwrap().accessibility());"#,
    );
    assert_eq!(
        printed,
        "MemberAccessibility::Public MemberAccessibility::Public MemberAccessibility::Public\n\
         MemberAccessibility::Assembly true MemberAccessibility::Family\n\
         true\nMemberAccessibility::Assembly MemberAccessibility::Private\ntrue\n\
         MemberAccessibility::Assembly MemberAccessibility::Assembly\n\
         MemberAccessibility::Family MemberAccessibility::Private\n"
    );
}

#[test]
fn a_type_adopts_the_members_it_lists() {
    let printed = with_widget(
        r#"    // A deep clone's members are new entries that still name the
    // original as their declaring type, until the clone adopts them.
    let copy = widget.deep_clone();
    copy.set_name("Copy");
    let method = copy.find_method("Get").unwrap();
    let field = copy.find_field("count").unwrap();
    io::println("{} {}", method.declaring_type().map(|ty| ty.name()), field.declaring_type().map(|ty| ty.name()));
    copy.adopt_members();
    io::println("{} {}", method.declaring_type().map(|ty| ty.name()), field.declaring_type().map(|ty| ty.name()));
    io::println("{}", widget.find_method("Get").unwrap().declaring_type().map(|ty| ty.name()));"#,
    );
    assert_eq!(
        printed,
        "Some(\"Widget\") Some(\"Widget\")\nSome(\"Copy\") Some(\"Copy\")\nSome(\"Widget\")\n"
    );
}
