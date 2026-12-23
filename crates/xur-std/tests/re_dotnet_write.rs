//! Writing a module with a chosen set of options: the writer tricks, token
//! preservation and validation collected by a `WriteOptions` builder.

mod common;

#[test]
fn a_module_writes_with_the_options_it_is_given() {
    let printed = common::output(
        r#"use std::io;
use std::re::dotnet;
fn main() -> Result<()> {
    let module = dotnet::new("App");
    module.add_static_class("App", "Program");
    let plain = module.write()?;
    let options = dotnet::write_options().preserve().unsorted_tables().shadow_heap();
    let tricked = module.write_with_options(options)?;
    io::println("{}", tricked.pe().len() > 0);
    io::println("{}", tricked.pdb());
    // The tricked image parses back as a module.
    let reread = dotnet::parse(tricked.pe())?;
    io::println("{}", reread.name());
    let _ = plain;
    Ok(())
}"#,
    );
    assert_eq!(printed, "true\nNone\nApp.dll\n");
}

#[test]
fn a_specific_shadow_heap_and_validation_are_accepted() {
    let printed = common::output(
        r#"use std::io;
use std::re::dotnet;
fn main() -> Result<()> {
    let module = dotnet::new("App");
    module.add_static_class("App", "Program");
    let options = dotnet::write_options()
        .shadow_heap(dotnet::ShadowHeapKind::UserStrings)
        .shrink_data_directories()
        .validation(false);
    let out = module.write_with_options(options)?;
    io::println("{}", out.pe().len() > 0);
    Ok(())
}"#,
    );
    assert_eq!(printed, "true\n");
}
